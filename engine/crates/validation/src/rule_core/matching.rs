use std::sync::Arc;

use cwtools_game::constants::Game;
use cwtools_index::PROVINCES_ENUM;
use cwtools_parser::ast::Value;
use cwtools_rules::rules_types::*;
use smallvec::SmallVec;

use super::leaf::COUNTRY_TAGS;
use crate::ctx::ValidationCtx;

#[cfg(test)]
thread_local! {
    /// Indexes built because the ruleset had none cached for the rule list.
    pub(crate) static FRESH_INDEX_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Immutable SpecificField candidates for one rule body. Validation retains this
/// beside its mutable cardinality state; cursor traversal builds it for each
/// transient merged body it visits.
pub(crate) struct MatchingCandidatesIndex {
    index: Arc<RuleBodyCandidateIndex>,
}

impl MatchingCandidatesIndex {
    pub(crate) fn new(rules: &[(RuleType, Options)], ruleset: &RuleSet) -> Self {
        let index = ruleset
            .rule_body_candidate_index(rules)
            .cloned()
            .unwrap_or_else(|| {
                #[cfg(test)]
                FRESH_INDEX_BUILDS.with(|n| n.set(n.get() + 1));
                Arc::new(RuleBodyCandidateIndex::from_rules(rules))
            });
        Self { index }
    }

    pub(crate) fn from_index(index: Arc<RuleBodyCandidateIndex>) -> Self {
        Self { index }
    }

    pub(crate) fn index(&self) -> &RuleBodyCandidateIndex {
        &self.index
    }

    pub(crate) fn matching_candidates<'a>(
        &self,
        rules: &'a [(RuleType, Options)],
        key: &str,
        ruleset: &RuleSet,
        type_index: Option<&cwtools_index::TypeIndex>,
    ) -> SmallVec<[&'a (RuleType, Options); 4]> {
        self.matching_candidates_by(rules, key, |rule_type| {
            rule_matches_leaf_key(rule_type, key, ruleset, type_index)
        })
    }

    /// `matches` decides the rules that do not spell `key` out.
    pub(super) fn matching_candidates_by<'a>(
        &self,
        rules: &'a [(RuleType, Options)],
        key: &str,
        mut matches: impl FnMut(&'a RuleType) -> bool,
    ) -> SmallVec<[&'a (RuleType, Options); 4]> {
        let specific = self
            .index
            .specific_indices_for_key(key)
            .iter()
            .filter_map(|&idx| {
                let rule = &rules[idx];
                get_rule_key(&rule.0)
                    .is_some_and(|name| name.eq_ignore_ascii_case(key))
                    .then_some(rule)
            })
            .collect::<SmallVec<[&'a (RuleType, Options); 4]>>();
        if !specific.is_empty() {
            return specific;
        }
        self.index
            .non_specific_indices()
            .iter()
            .filter_map(|&idx| {
                let rule = &rules[idx];
                matches(&rule.0).then_some(rule)
            })
            .collect()
    }
}

use crate::common::*;

pub(crate) fn matching_candidates<'a>(
    rules: &'a [(RuleType, Options)],
    key: &str,
    ruleset: &RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> SmallVec<[&'a (RuleType, Options); 4]> {
    if rules.len() > RULE_BODY_INDEX_MIN_RULES {
        return MatchingCandidatesIndex::new(rules, ruleset)
            .matching_candidates(rules, key, ruleset, type_index);
    }
    scan_candidates(rules, key, |rule_type| {
        rule_matches_leaf_key(rule_type, key, ruleset, type_index)
    })
}

/// The linear form of [`MatchingCandidatesIndex::matching_candidates_by`], for
/// short rule lists.
pub(super) fn scan_candidates<'a>(
    rules: &'a [(RuleType, Options)],
    key: &str,
    mut matches: impl FnMut(&'a RuleType) -> bool,
) -> SmallVec<[&'a (RuleType, Options); 4]> {
    let mut specific = SmallVec::<[&'a (RuleType, Options); 4]>::new();
    let mut fallback = SmallVec::<[&'a (RuleType, Options); 4]>::new();
    for rule in rules {
        let (rule_type, _) = rule;
        if let Some(name) = get_rule_key(rule_type) {
            if name.eq_ignore_ascii_case(key) {
                specific.push(rule);
            }
        } else {
            fallback.push(rule);
        }
    }
    if !specific.is_empty() {
        return specific;
    }
    fallback.retain(|&mut rule| matches(&rule.0));
    fallback
}

/// Matching over a borrowed flattened rule body must keep precedence across
/// the complete body: any matching specific fields suppress every fallback.
pub(crate) fn matching_candidates_from_refs<'a>(
    rules: &[&'a (RuleType, Options)],
    key: &str,
    ruleset: &RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> SmallVec<[&'a (RuleType, Options); 4]> {
    let mut specific = SmallVec::<[&'a (RuleType, Options); 4]>::new();
    let mut fallback = SmallVec::<[&'a (RuleType, Options); 4]>::new();
    for &rule in rules {
        if let Some(name) = get_rule_key(&rule.0) {
            if name.eq_ignore_ascii_case(key) {
                specific.push(rule);
            }
        } else {
            fallback.push(rule);
        }
    }
    if !specific.is_empty() {
        return specific;
    }
    fallback
        .into_iter()
        .filter(|(rule_type, _)| rule_matches_leaf_key(rule_type, key, ruleset, type_index))
        .collect()
}

pub(crate) fn rule_matches_leaf_key(
    rule_type: &RuleType,
    key: &str,
    ruleset: &RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> bool {
    match rule_type {
        RuleType::LeafRule { left, .. } | RuleType::NodeRule { left, .. } => {
            field_matches_key(left, key, ruleset, type_index)
        }
        _ => false,
    }
}

/// Whether `key` is a scope or a link by name, in any case.
pub(super) fn is_named_scope(key: &str, ruleset: &RuleSet) -> bool {
    is_scope_keyword(key) || scope_links_contains(ruleset, key)
}

fn is_scope_keyword(key: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "THIS",
        "ROOT",
        "PREV",
        "FROM",
        "FROMFROM",
        "FROMFROMFROM",
        "FROMFROMFROMFROM",
        "PREVPREV",
        "PREVPREVPREV",
        "OWNER",
        "CONTROLLER",
        "CAPITAL",
        "OVERLORD",
        "AND",
        "OR",
        "NOT",
        "NOR",
        "NAND",
    ];
    KEYWORDS.iter().any(|kw| key.eq_ignore_ascii_case(kw))
}

fn looks_like_scope_command(key: &str) -> bool {
    if is_scope_keyword(key) {
        return true;
    }
    // A date is dotted too, but names a history block.
    if key.contains(':') || (key.contains('.') && !is_datetime_shape(key)) {
        return true;
    }
    if !key.is_empty() && key.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let len = key.len();
    (2..=4).contains(&len)
        && key
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && key.chars().any(|c| c.is_ascii_uppercase())
}

pub(super) fn is_scope_key(
    key: &str,
    ruleset: &RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> bool {
    looks_like_scope_command(key)
        || scope_links_contains(ruleset, key)
        || type_index.is_some_and(|idx| {
            idx.is_any_instance(key)
                || ruleset
                    .scope_value_sets()
                    .iter()
                    .any(|set| idx.value_set_values.contains(set, key))
        })
}

fn scope_links_contains(ruleset: &RuleSet, key: &str) -> bool {
    if key.bytes().any(|b| b.is_ascii_uppercase()) {
        ruleset
            .scope_links
            .contains(&key.to_ascii_lowercase() as &str)
    } else {
        ruleset.scope_links.contains(key)
    }
}

/// Where [`match_alias`] found a key, so collecting its overloads does not
/// search again.
pub(super) enum AliasMatch<'a> {
    /// The definitions spelling the key out. Empty for a category the rules do
    /// not list, which takes any key.
    Exact(&'a [usize]),
    /// No exact key. The `nth` candidate pattern is the first that takes it.
    Pattern { nth: usize, confident: bool },
    /// No exact key or pattern; the scope field at this alias index takes it.
    Scope(usize),
}

/// The first alias candidate's match for one leaf, with its category.
pub(super) type KeptMatch<'r, 'a> = Option<(&'r str, AliasMatch<'a>)>;

/// [`rule_matches_leaf_key`] that also stores an alias match in `kept`.
pub(super) fn rule_matches_keeping_alias<'r, 'a>(
    rule_type: &'r RuleType,
    key: &str,
    ruleset: &'a RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
    kept: &mut KeptMatch<'r, 'a>,
) -> bool {
    let (RuleType::LeafRule {
        left: NewField::AliasField(category),
        ..
    }
    | RuleType::NodeRule {
        left: NewField::AliasField(category),
        ..
    }) = rule_type
    else {
        return rule_matches_leaf_key(rule_type, key, ruleset, type_index);
    };
    let Some(found) = match_alias(category, key, ruleset, type_index) else {
        return false;
    };
    kept.get_or_insert((category, found));
    true
}

/// How `alias[category:...]` takes `key`, stopping at the first definition that
/// does. `None` when none does.
pub(super) fn match_alias<'a>(
    category: &str,
    key: &str,
    ruleset: &'a RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> Option<AliasMatch<'a>> {
    if let Some(exact) = ruleset.alias_exact().get(category) {
        let idxs = exact.get(key).or_else(|| {
            if key.bytes().any(|b| b.is_ascii_uppercase()) {
                exact.get(key.to_ascii_lowercase().as_str())
            } else {
                None
            }
        });
        if let Some(idxs) = idxs {
            return Some(AliasMatch::Exact(idxs));
        }
    }
    let Some(cat) = ruleset.alias_categories().get(category) else {
        return Some(AliasMatch::Exact(&[]));
    };
    cat.patterns_for_key(key)
        .enumerate()
        .find_map(
            |(nth, pat)| match classify_pattern_match(pat, key, ruleset, type_index) {
                PatternMatch::No => None,
                found => Some(AliasMatch::Pattern {
                    nth,
                    confident: found == PatternMatch::Confident,
                }),
            },
        )
        .or_else(|| {
            cat.scope_field_idx
                .filter(|_| is_scope_key(key, ruleset, type_index))
                .map(AliasMatch::Scope)
        })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PatternMatch {
    No,
    Confident,
    PermissiveOnly,
}

pub(super) fn classify_pattern_match(
    pat: &ParsedAliasPattern,
    key: &str,
    ruleset: &RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> PatternMatch {
    let pre = pat.prefix.as_str();
    let suf = pat.suffix.as_str();
    if key.len() < pre.len() + suf.len() || !key.starts_with(pre) || !key.ends_with(suf) {
        return PatternMatch::No;
    }
    let middle = &key[pre.len()..key.len() - suf.len()];
    let name = pat.placeholder_name.as_str();
    match pat.kind {
        PatternKind::Type => {
            let base = name.split('.').next().unwrap_or(name);
            if type_index
                .map(|idx| idx.contains(base, middle))
                .unwrap_or(false)
            {
                PatternMatch::Confident
            } else {
                PatternMatch::No
            }
        }
        PatternKind::Enum => match ruleset.enum_by_name().get(name) {
            Some(&idx) if !ruleset.enums[idx].values.is_empty() => {
                if ruleset.enum_values_contains_ci(idx, middle) || ruleset.enum_has_at_constant(idx)
                {
                    PatternMatch::Confident
                } else {
                    PatternMatch::No
                }
            }
            _ => complex_enum_pattern_match(name, middle, type_index),
        },
        PatternKind::Value => match ruleset.value_set_lookup(name, middle) {
            Some(is_member) => {
                if is_member {
                    PatternMatch::Confident
                } else {
                    PatternMatch::No
                }
            }
            None => PatternMatch::PermissiveOnly, // value set not collected
        },
        PatternKind::Any => PatternMatch::PermissiveOnly,
    }
}

/// An enum the config leaves undefined is collected from the workspace as a
/// complex enum. A key outside the collected values is only refused once the
/// base game is loaded: without it, the key may be a vanilla value or any other
/// vanilla name.
fn complex_enum_pattern_match(
    enum_name: &str,
    middle: &str,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> PatternMatch {
    // A date is a history block's key, not a name the base game may define.
    if is_datetime_shape(middle) || (enum_name == DOLLAR_PARAMS && !middle.contains('$')) {
        return PatternMatch::No;
    }
    let Some(idx) = type_index else {
        return PatternMatch::PermissiveOnly;
    };
    // The province map decides a number, with or without the base game.
    if let Some(map) = idx.province_map(enum_name)
        && middle.parse::<i64>().is_ok()
    {
        return if map.allows(middle) {
            PatternMatch::Confident
        } else {
            PatternMatch::No
        };
    }
    collected_enum_match(idx, enum_name, middle)
}

/// How `name` fares against the values collected for `enum_name`. Only a loaded base game and
/// a non-empty collection make a miss count.
fn collected_enum_match(
    idx: &cwtools_index::TypeIndex,
    enum_name: &str,
    name: &str,
) -> PatternMatch {
    let values = &idx.complex_enum_values;
    if values.contains(enum_name, name) {
        return PatternMatch::Confident;
    }
    let mut collected = values.values(enum_name).peekable();
    if collected.peek().is_none() {
        PatternMatch::PermissiveOnly
    } else if collected.any(|value| value.eq_ignore_ascii_case(name)) {
        PatternMatch::Confident
    } else if idx.complete {
        PatternMatch::No
    } else {
        PatternMatch::PermissiveOnly
    }
}

/// Whether `value` is not among the names `field` asks for, so the rule cannot take it: what the
/// game files give an enum, or the names that `alias_keys_field[...]` takes. HOI4 only; country
/// tags and provinces have their own checks.
pub(super) fn is_uncollected_enum_value(
    ctx: &ValidationCtx,
    field: &NewField,
    value: &Value,
) -> bool {
    let (Value::String(t) | Value::QString(t)) = value else {
        return false;
    };
    with_match_text(ctx.table, t, |text| {
        is_uncollected_enum_name(ctx, field, text)
    })
}

/// [`is_uncollected_enum_value`] for a name, which may be a key.
pub(super) fn is_uncollected_enum_name(ctx: &ValidationCtx, field: &NewField, name: &str) -> bool {
    if let NewField::AliasValueKeysField(category) = field {
        return is_unknown_alias_key(ctx, category, name);
    }
    let NewField::ValueField(ValueType::Enum(enum_name)) = field else {
        return false;
    };
    // Constants, variables and parameters name the value only at run time.
    let dynamic = || {
        name.is_empty()
            || name.starts_with(['@', '['])
            || name.contains('$')
            || starts_with_ci(name, "var:")
    };
    if ctx.game != Some(Game::Hoi4)
        || enum_name == COUNTRY_TAGS
        || enum_name == PROVINCES_ENUM
        || is_listed_enum(ctx, enum_name)
        || dynamic()
    {
        return false;
    }
    ctx.type_index
        .filter(|idx| idx.complete)
        .is_some_and(|idx| collected_enum_match(idx, enum_name, name) == PatternMatch::No)
}

/// Whether the config lists the values of an enum itself. They decide in `field_matches_value`.
fn is_listed_enum(ctx: &ValidationCtx, enum_name: &str) -> bool {
    let position = ctx.ruleset.enum_by_name().get(enum_name);
    position.is_some_and(|&i| !ctx.ruleset.enums[i].values.is_empty())
}

/// Whether `field` takes the key `name` only because the base game is not loaded, which may define
/// it as something else.
pub(super) fn may_be_another_name(ctx: &ValidationCtx, field: &NewField, name: &str) -> bool {
    let NewField::ValueField(ValueType::Enum(enum_name)) = field else {
        return false;
    };
    ctx.game == Some(Game::Hoi4)
        && !is_listed_enum(ctx, enum_name)
        && ctx.type_index.is_none_or(|idx| {
            !idx.complete && collected_enum_match(idx, enum_name, name) != PatternMatch::Confident
        })
}

/// Whether no block with `alias_name[category]` can have the key `name`.
fn is_unknown_alias_key(ctx: &ValidationCtx, category: &str, name: &str) -> bool {
    // The rules keep most modifiers in a list of their own.
    let is_modifier = category == "modifier"
        && (ctx.modifier_keys).is_none_or(|names| names.contains(&name.to_ascii_lowercase()));
    ctx.game == Some(Game::Hoi4)
        && !is_modifier
        && match_alias(category, name, ctx.ruleset, ctx.type_index).is_none()
}

fn strip_affix_ci<'a>(key: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    if key.len() <= prefix.len() + suffix.len() {
        return None;
    }
    if !starts_with_ci(key, prefix) || !ends_with_ci(key, suffix) {
        return None;
    }
    Some(&key[prefix.len()..key.len() - suffix.len()])
}

fn type_instance_known_or_lenient(
    type_name: &str,
    lookup: &str,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> bool {
    let Some(idx) = type_index else {
        return true;
    };
    // Same gate as CW500 so missing vanilla does not flood false positives.
    if !idx.complete || idx.instances(type_name).is_empty() {
        return true;
    }
    idx.contains(type_name, lookup)
}

/// Keys of an enum the engine supplies from the workspace. Every other enum
/// the config leaves undefined accepts any key.
fn supplied_enum_has_key(
    enum_name: &str,
    key: &str,
    ruleset: &RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> bool {
    if let Some(map) = type_index.and_then(|idx| idx.province_map(enum_name)) {
        return map.allows(key);
    }
    if enum_name != SCRIPTED_EFFECT_PARAMS
        || !ruleset.supplies_scripted_effect_params()
        || key.contains('$')
    {
        return true;
    }
    // Same gate as CW500: without the base game, its parameters are unknown.
    let Some(idx) = type_index.filter(|idx| idx.complete) else {
        return true;
    };
    let params = &idx.complex_enum_values;
    let mut values = params.values(enum_name).peekable();
    values.peek().is_none()
        || params.contains(enum_name, key)
        || values.any(|param| param.eq_ignore_ascii_case(key))
}

fn type_field_matches_key(
    type_type: &TypeType,
    key: &str,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> bool {
    if key.starts_with('@') || key.starts_with('[') || key.contains('$') {
        return true;
    }
    let (type_name, lookup) = match type_type {
        TypeType::Simple(name) => (name.as_str(), key),
        TypeType::Complex {
            prefix,
            name,
            suffix,
        } => match strip_affix_ci(key, prefix, suffix) {
            Some(middle) => (name.as_str(), middle),
            None => return false,
        },
    };
    type_instance_known_or_lenient(type_name, lookup, type_index)
}

pub(crate) fn field_matches_key(
    field: &NewField,
    key: &str,
    ruleset: &RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> bool {
    match field {
        NewField::SpecificField(s) => s.eq_ignore_ascii_case(key),
        NewField::AliasField(category) => match_alias(category, key, ruleset, type_index).is_some(),
        NewField::SingleAliasField(alias_name) => alias_name == key,
        NewField::IgnoreField(inner) => field_matches_key(inner, key, ruleset, type_index),
        NewField::IgnoreMarkerField => true,
        NewField::ScalarField => true,
        NewField::ValueField(ValueType::Enum(enum_name)) => {
            match ruleset.enum_by_name().get(enum_name.as_str()) {
                Some(&idx) => {
                    ruleset.enums[idx].values.is_empty()
                        || ruleset.enum_values_contains_ci(idx, key)
                        || ruleset.enum_has_at_constant(idx)
                }
                None => supplied_enum_has_key(enum_name, key, ruleset, type_index),
            }
        }
        NewField::ValueField(ValueType::Int { .. }) => key.parse::<i64>().is_ok(),
        NewField::ValueField(ValueType::Float { .. } | ValueType::Percent) => {
            key.parse::<f64>().is_ok()
        }
        NewField::ValueField(ValueType::Date) => is_date_shape(key),
        NewField::ValueField(ValueType::DateTime) => is_datetime_shape(key),
        NewField::TypeField(tt) => type_field_matches_key(tt, key, type_index),
        NewField::ScopeField(_)
        | NewField::ScopeGroupField(_)
        | NewField::VariableField { .. }
        | NewField::VariableGetField(_)
        | NewField::VariableSetField(_)
        | NewField::ValueScopeField { .. }
        | NewField::ValueScopeMarkerField { .. }
        | NewField::LocalisationField { .. }
        | NewField::FilepathField { .. }
        | NewField::IconField(_)
        | NewField::AliasValueKeysField(_) => true,
        NewField::ValueField(
            ValueType::Bool | ValueType::StlNameFormat(_) | ValueType::MathExpr,
        ) => false,
        NewField::MarkerField(_) => false,
    }
}

pub(super) fn get_rule_key(rule_type: &RuleType) -> Option<&str> {
    match rule_type {
        RuleType::LeafRule { left, .. } | RuleType::NodeRule { left, .. } => field_to_key(left),
        _ => None,
    }
}

/// Whether the rule takes any name as its key, as `value_set[variable] = ...` does.
pub(super) fn takes_any_name(rule_type: &RuleType) -> bool {
    matches!(
        rule_type,
        RuleType::LeafRule { left, .. } | RuleType::NodeRule { left, .. }
            if matches!(left, NewField::VariableSetField(_) | NewField::VariableGetField(_))
    )
}

fn field_to_key(field: &NewField) -> Option<&str> {
    match field {
        NewField::SpecificField(s) => Some(s.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_index::{SourceLocation, TypeIndex, TypeInstance};
    use std::collections::HashMap;

    fn resource_index(complete: bool) -> TypeIndex {
        let mut idx = TypeIndex::new();
        let mut map = HashMap::new();
        map.insert(
            "resource".to_string(),
            vec![TypeInstance {
                name: "steel".to_string(),
                location: SourceLocation {
                    line: 1,
                    col: 0,
                    end: (1, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            }],
        );
        idx.merge("file://resources.txt", map);
        idx.complete = complete;
        idx
    }

    fn resource_field() -> NewField {
        NewField::TypeField(TypeType::Simple("resource".to_string()))
    }

    fn local_resources_field() -> NewField {
        NewField::TypeField(TypeType::Complex {
            prefix: "local_resources_".to_string(),
            name: "resource".to_string(),
            suffix: String::new(),
        })
    }

    fn left_rule(left: NewField) -> (RuleType, Options) {
        (
            RuleType::LeafRule {
                left,
                right: NewField::ScalarField,
            },
            Options::default(),
        )
    }

    #[test]
    fn matching_candidates_preserve_specific_duplicates_and_skip_fallbacks() {
        let rules = vec![
            left_rule(NewField::ScalarField),
            left_rule(NewField::SpecificField("focus".to_string())),
            left_rule(NewField::SpecificField("FOCUS".to_string())),
        ];
        let candidates = matching_candidates(&rules, "Focus", &RuleSet::default(), None);
        assert_eq!(candidates.as_slice(), [&rules[1], &rules[2]]);
    }

    #[test]
    fn matching_candidates_keep_alias_and_fallback_when_specific_does_not_match() {
        let rules = vec![
            left_rule(NewField::SpecificField("other".to_string())),
            left_rule(NewField::AliasField("unknown".to_string())),
            left_rule(NewField::ScalarField),
        ];
        let candidates = matching_candidates(&rules, "Focus", &RuleSet::default(), None);
        assert_eq!(candidates.as_slice(), [&rules[1], &rules[2]]);
    }

    #[test]
    fn indexed_matching_candidates_preserve_specific_and_alias_order() {
        let mut rules = vec![
            left_rule(NewField::ScalarField),
            left_rule(NewField::SpecificField("focus".to_string())),
            left_rule(NewField::AliasField("unknown".to_string())),
            left_rule(NewField::SpecificField("FOCUS".to_string())),
        ];
        rules.extend((0..8).map(|i| left_rule(NewField::SpecificField(format!("unrelated_{i}")))));

        let ruleset = RuleSet::default();
        let candidates = matching_candidates(&rules, "Focus", &ruleset, None);
        assert_eq!(candidates.as_slice(), [&rules[1], &rules[3]]);

        let candidates = matching_candidates(&rules, "Missing", &ruleset, None);
        assert_eq!(candidates.as_slice(), [&rules[0], &rules[2]]);
    }

    #[test]
    fn value_typed_and_marker_fields_never_match_a_key() {
        let ruleset = RuleSet::default();
        assert!(field_matches_key(
            &NewField::SpecificField("focus".to_string()),
            "Focus",
            &ruleset,
            None
        ));
        let cases = [
            (NewField::ValueField(ValueType::Bool), "yes"),
            (
                NewField::ValueField(ValueType::StlNameFormat("format".to_string())),
                "some_name",
            ),
            (NewField::ValueField(ValueType::MathExpr), "value"),
            (NewField::MarkerField(Marker::ColourField), "color"),
        ];
        for (field, key) in &cases {
            assert!(
                !field_matches_key(field, key, &ruleset, None),
                "{field:?} must not match key {key:?}"
            );
        }
    }

    #[test]
    fn type_field_keys_match_known_instances_when_index_is_complete() {
        let ruleset = RuleSet::default();
        let idx = resource_index(true);
        let field = resource_field();
        assert!(field_matches_key(&field, "steel", &ruleset, Some(&idx)));
        assert!(field_matches_key(&field, "Steel", &ruleset, Some(&idx)));
        assert!(!field_matches_key(
            &field,
            "unobtainium",
            &ruleset,
            Some(&idx)
        ));
    }

    #[test]
    fn type_field_keys_are_lenient_without_a_complete_index() {
        let ruleset = RuleSet::default();
        let field = resource_field();
        assert!(field_matches_key(&field, "unobtainium", &ruleset, None));
        let idx = resource_index(false);
        assert!(field_matches_key(
            &field,
            "unobtainium",
            &ruleset,
            Some(&idx)
        ));
    }

    #[test]
    fn complex_type_field_keys_require_the_affix() {
        let ruleset = RuleSet::default();
        let field = local_resources_field();
        assert!(!field_matches_key(&field, "foo", &ruleset, None));
        assert!(field_matches_key(
            &field,
            "local_resources_steel",
            &ruleset,
            None
        ));
        let idx = resource_index(true);
        assert!(field_matches_key(
            &field,
            "local_resources_steel",
            &ruleset,
            Some(&idx)
        ));
        assert!(!field_matches_key(
            &field,
            "local_resources_unobtainium",
            &ruleset,
            Some(&idx)
        ));
    }

    #[test]
    fn type_field_keys_are_lenient_when_the_type_has_no_instances() {
        let ruleset = RuleSet::default();
        let mut idx = TypeIndex::new();
        idx.complete = true;
        assert!(field_matches_key(
            &resource_field(),
            "unobtainium",
            &ruleset,
            Some(&idx)
        ));
    }

    #[test]
    fn complex_type_field_keys_reject_an_empty_middle() {
        let ruleset = RuleSet::default();
        assert!(!field_matches_key(
            &local_resources_field(),
            "local_resources_",
            &ruleset,
            None
        ));
    }

    #[test]
    fn complex_type_field_keys_honor_suffix_and_ascii_case() {
        let ruleset = RuleSet::default();
        let field = NewField::TypeField(TypeType::Complex {
            prefix: "GFX_".to_string(),
            name: "resource".to_string(),
            suffix: "_icon".to_string(),
        });
        let idx = resource_index(true);
        assert!(field_matches_key(
            &field,
            "GFX_steel_icon",
            &ruleset,
            Some(&idx)
        ));
        assert!(field_matches_key(
            &field,
            "gfx_Steel_ICON",
            &ruleset,
            Some(&idx)
        ));
        assert!(!field_matches_key(
            &field,
            "GFX_unobtainium_icon",
            &ruleset,
            Some(&idx)
        ));
        assert!(!field_matches_key(
            &field,
            "GFX_steel",
            &ruleset,
            Some(&idx)
        ));
    }

    #[test]
    fn type_field_keys_accept_scripted_and_interpolated_names() {
        let ruleset = RuleSet::default();
        let idx = resource_index(true);
        let field = resource_field();
        assert!(field_matches_key(
            &field,
            "@my_resource",
            &ruleset,
            Some(&idx)
        ));
        assert!(field_matches_key(&field, "$RES$", &ruleset, Some(&idx)));
        assert!(field_matches_key(
            &field,
            "[GetResource]",
            &ruleset,
            Some(&idx)
        ));
    }

    fn enum_alias_match(key: &str, idx: Option<&TypeIndex>) -> PatternMatch {
        let table = cwtools_string_table::string_table::StringTable::new();
        let parsed = cwtools_parser::parser::parse_string(
            "alias[trigger:enum[equipment_category]] = variable_field\n",
            &table,
        );
        let ruleset = cwtools_rules::rules_converter::ast_to_ruleset(&parsed, &table);
        let category = &ruleset.alias_categories()["trigger"];
        let pat = category
            .patterns_for_key(key)
            .next()
            .expect("enum alias pattern");
        classify_pattern_match(pat, key, &ruleset, idx)
    }

    #[test]
    fn complex_enum_alias_key_matches_collected_values_only() {
        let mut idx = TypeIndex::new();
        idx.complete = true;
        idx.complex_enum_values.merge_file(
            "file://script_enums.txt",
            HashMap::from([(
                "equipment_category".to_string(),
                vec!["Infantry".to_string()],
            )]),
        );
        assert_eq!(
            enum_alias_match("Infantry", Some(&idx)),
            PatternMatch::Confident
        );
        assert_eq!(
            enum_alias_match("infantry", Some(&idx)),
            PatternMatch::Confident
        );
        assert_eq!(enum_alias_match("has_war", Some(&idx)), PatternMatch::No);
        idx.complete = false;
        assert_eq!(
            enum_alias_match("has_war", Some(&idx)),
            PatternMatch::PermissiveOnly,
            "the base game may define the key"
        );
        assert_eq!(
            enum_alias_match("has_war", Some(&TypeIndex::new())),
            PatternMatch::PermissiveOnly
        );
        assert_eq!(
            enum_alias_match("has_war", None),
            PatternMatch::PermissiveOnly
        );
    }

    fn params_ruleset(extra: &str) -> RuleSet {
        let table = cwtools_string_table::string_table::StringTable::new();
        let cwt = format!(
            "alias[effect:<scripted_effect>] = {{ enum[scripted_effect_params] = scalar }}\n{extra}"
        );
        let parsed = cwtools_parser::parser::parse_string(&cwt, &table);
        cwtools_rules::rules_converter::ast_to_ruleset(&parsed, &table)
    }

    fn params_index(params: &[&str]) -> TypeIndex {
        let mut idx = TypeIndex::new();
        let values = HashMap::from([(
            SCRIPTED_EFFECT_PARAMS.to_string(),
            params.iter().map(|p| p.to_string()).collect(),
        )]);
        idx.complex_enum_values
            .merge_file("file://effects.txt", values);
        idx.complete = true;
        idx
    }

    fn params_field() -> NewField {
        NewField::ValueField(ValueType::Enum(SCRIPTED_EFFECT_PARAMS.to_string()))
    }

    #[test]
    fn supplied_scripted_effect_params_match_declared_keys_only() {
        let ruleset = params_ruleset("");
        let idx = params_index(&["ALPHA", "BETA", "GAMMA", "DELTA", "EPSILON", "ZETA"]);
        let field = params_field();
        for key in ["ALPHA", "alpha", "$PASSED$"] {
            assert!(
                field_matches_key(&field, key, &ruleset, Some(&idx)),
                "{key}"
            );
        }
        assert!(!field_matches_key(&field, "BOGUS", &ruleset, Some(&idx)));
    }

    #[test]
    fn supplied_scripted_effect_params_are_lenient_without_the_base_game() {
        let ruleset = params_ruleset("");
        let mut idx = params_index(&["ALPHA", "BETA", "GAMMA", "DELTA", "EPSILON", "ZETA"]);
        idx.complete = false;
        assert!(field_matches_key(
            &params_field(),
            "BOGUS",
            &ruleset,
            Some(&idx)
        ));
    }

    #[test]
    fn supplied_scripted_effect_params_are_lenient_without_declared_params() {
        let ruleset = params_ruleset("");
        let field = params_field();
        assert!(field_matches_key(&field, "BOGUS", &ruleset, None));
        let idx = params_index(&[]);
        assert!(field_matches_key(&field, "BOGUS", &ruleset, Some(&idx)));
    }

    #[test]
    fn scripted_effect_params_the_config_defines_keep_their_own_matching() {
        let ruleset = params_ruleset(
            "enums = { complex_enum[scripted_effect_params] = { path = game/common/x name = { enum_name = scalar } } }",
        );
        let idx = params_index(&["ALPHA"]);
        assert!(field_matches_key(
            &params_field(),
            "BOGUS",
            &ruleset,
            Some(&idx)
        ));
    }

    #[test]
    fn undefined_enums_other_than_the_supplied_one_accept_any_key() {
        let ruleset = params_ruleset("");
        let idx = params_index(&["ALPHA"]);
        let field = NewField::ValueField(ValueType::Enum("undefined".to_string()));
        assert!(field_matches_key(&field, "BOGUS", &ruleset, Some(&idx)));
    }
}
