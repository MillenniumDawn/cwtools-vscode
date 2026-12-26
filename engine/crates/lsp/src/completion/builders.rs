//! Completion items built from the rules that apply at the cursor: keys, enum values, type
//! instances, scopes, modifiers and file paths.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;
use tower_lsp::lsp_types::*;

use cwtools_game::scope_engine::{SCOPE_ANY, ScopeId};
use cwtools_game::scope_registry::ScopeRegistry;
use cwtools_info::{InfoService, skip_root_key_matches};
use cwtools_parser::ast::{Child, ParsedFile, SourcePos, Value as AstValue};
use cwtools_rules::rules_types::{
    MatchKind, NewField, NewRule, Options, PatternKind, RootRule, RuleSet, RuleType, SkipRootKey,
    SubTypeDefinition, TypeDefinition, TypeType, ValueType,
};
use cwtools_string_table::string_table::StringTable;
use cwtools_validation::scope_matches_required;

use super::filter::{after_scope, is_global, item_rank_key, kind_prefix, rank_key};
use super::generate_node_snippet;
use super::scopes::{Scopes, data_links};
use super::snippets::{
    alias_completion_snippet, generate_named_snippet, leaf_right_placeholder, quote_if_needed,
};
use super::sort_for_kind;
use crate::state::{Modifier, ModifierScopes};

type ScopeCtx<'a> = Option<(ScopeId, &'a ScopeRegistry)>;

fn is_specific_requirement(required: &[String]) -> bool {
    !required.is_empty()
        && !required
            .iter()
            .any(|s| s.eq_ignore_ascii_case("any") || s.eq_ignore_ascii_case("all"))
}

#[derive(Clone, Copy)]
enum ScopeRank {
    SpecificMatch,
    Neutral,
    Mismatch,
}

impl ScopeRank {
    fn prefix(self, kind: CompletionItemKind) -> &'static str {
        match self {
            ScopeRank::SpecificMatch => "0_",
            ScopeRank::Neutral => kind_prefix(kind),
            ScopeRank::Mismatch => "z_",
        }
    }
}

pub(crate) struct BuildFilter<'a> {
    /// The name typed so far, with its scope: `global.EU_mem`.
    typed: &'a str,
    dropped: usize,
    /// The most items the request returns, so one ranked past it need not be built.
    keep: usize,
    /// Labels left unbuilt, which a later source must not bring back.
    pruned: FxHashSet<Cow<'a, str>>,
    /// The prefix of a link in the typed name, as `mio:` in `mio:ORG` and in `ROOT.mio:ORG`.
    prefix: &'a str,
    /// Whether this follows the `@` of another name.
    behind_at: bool,
}

/// A completion that is not built into an item yet.
pub(super) struct Candidate<'a, T> {
    /// The item's sort text is `prefix` followed by `label`.
    pub(super) prefix: &'static str,
    pub(super) label: Cow<'a, str>,
    /// What else the source needs to build the item.
    pub(super) source: T,
}

impl<'a> BuildFilter<'a> {
    /// The most candidates of one source worth hashing. Well past the cap, so that repeated
    /// labels among them cannot leave the list short.
    const THINNED: usize = 4 * super::CONTEXT_CAP;

    pub(crate) fn new(typed: &'a str) -> Self {
        Self {
            typed,
            dropped: 0,
            keep: super::CONTEXT_CAP,
            pruned: FxHashSet::default(),
            prefix: "",
            behind_at: false,
        }
    }

    /// For a caller that returns every item it gets, with no cap behind it. It gets the best
    /// [`Self::THINNED`].
    pub(crate) fn uncapped(typed: &'a str) -> Self {
        Self {
            keep: Self::THINNED,
            ..Self::new(typed)
        }
    }

    pub(crate) fn dropped(&self) -> usize {
        self.dropped
    }

    pub(super) fn has_nothing_typed(&self) -> bool {
        self.typed.is_empty()
    }

    /// Whether what is typed starts `prefix` or goes on after it.
    pub(super) fn agrees_with(&self, prefix: &str) -> bool {
        let (typed, prefix) = (self.typed.as_bytes(), prefix.as_bytes());
        let shared = typed.len().min(prefix.len());
        typed[..shared].eq_ignore_ascii_case(&prefix[..shared])
    }

    /// The name that is being typed, without the scope in front: `var:x` in `ROOT.var:x`.
    fn name(&self) -> &'a str {
        after_scope(self.typed, |separator| separator == ':')
    }

    pub(super) fn follows_scope(&self) -> bool {
        self.name().len() < self.typed.len()
    }

    pub(super) fn typed_prefix(&self) -> &'a str {
        self.prefix
    }

    /// Look for the prefix of a link in what is typed. Only the names of that link can follow it.
    fn find_prefix(&mut self, ruleset: &RuleSet) {
        let Some((prefix, _)) = self.name().split_once(':') else {
            return;
        };
        let prefix = &self.name()[..=prefix.len()];
        let is_typed = |known: &str| known.eq_ignore_ascii_case(prefix);
        if data_links(ruleset).any(|link| link.prefix.as_deref().is_some_and(is_typed)) {
            self.prefix = prefix;
        }
    }

    pub(super) fn is_behind_at(&self) -> bool {
        self.behind_at
    }

    /// What can follow the `@` that is typed after a name from one of `sets`, and the filter for
    /// that: the resources for `resource_produced@st`, and a scope for a flag or a variable that
    /// is not the game's own.
    fn after_at(&mut self, ruleset: &RuleSet, sets: &[&str]) -> Option<(Vec<NewRule>, Self)> {
        if sets.is_empty() {
            return None;
        }
        let Some((name, target)) = self.typed.rsplit_once('@') else {
            // Until an `@` is typed, nothing shows what can follow it.
            self.skip();
            return None;
        };
        let name = name
            .rsplit(['.', ':'])
            .next()
            .filter(|name| !name.is_empty())?;
        let mut fields = Vec::new();
        if sets.iter().any(|set| matches!(*set, "variable" | "array")) {
            fields = ruleset.variable_targets(name);
        }
        // `party_popularity@var:ideology` leads to a name as well.
        if fields.is_empty() || target.contains(['.', ':']) {
            fields.push(NewField::ScopeField(vec!["any".to_string()]));
        }
        let rules = fields.into_iter().map(|right| {
            let rule = RuleType::LeafValueRule { right };
            (rule, Options::default())
        });
        let flt = Self {
            behind_at: true,
            keep: self.keep,
            ..Self::new(target)
        };
        Some((rules.collect(), flt))
    }

    /// Leave out a source that would offer more once more is typed.
    pub(super) fn skip(&mut self) {
        self.dropped += 1;
    }

    /// Remove the `candidates` of one source that ranking would cut anyway, given the `items`
    /// built so far. Later sources only add competitors, so none of those can come back.
    pub(super) fn keep_best<T>(
        &mut self,
        candidates: &mut Vec<Candidate<'a, T>>,
        items: &[CompletionItem],
    ) {
        // Just past the cap, ranking costs more than building the few items it would cut.
        // Once a label is pruned every later source has to be checked against it.
        let worth_ranking = self.keep + self.keep / 4;
        if candidates.is_empty()
            || (self.pruned.is_empty() && items.len() + candidates.len() <= worth_ranking)
        {
            return;
        }
        // `Some(true)` to build, `Some(false)` ranked past the cap, `None` a repeated label or
        // one thinned out.
        let mut fates = vec![None; candidates.len()];
        {
            let mut keys: Vec<_> = candidates
                .iter()
                .enumerate()
                .map(|(i, candidate)| (rank_key(candidate.prefix, &candidate.label, self.typed), i))
                .collect();
            // Selecting costs far less than the hashing below, so thin out a huge source first.
            if keys.len() > Self::THINNED {
                keys.select_nth_unstable(Self::THINNED);
                self.dropped += keys.len() - Self::THINNED;
                keys.truncate(Self::THINNED);
                keys.sort_unstable_by_key(|&(_, i)| i);
            }
            // The first to claim a label is the one the final dedup keeps.
            let mut taken: FxHashSet<&str> = FxHashSet::default();
            taken.reserve(items.len() + keys.len());
            let mut ranked = Vec::with_capacity(items.len() + keys.len());
            for item in items {
                if !self.pruned.contains(item.label.as_str())
                    && taken.insert(&item.label)
                    && let Some(key) = item_rank_key(item, self.typed)
                {
                    // Built already, so no candidate index.
                    ranked.push((key, usize::MAX));
                }
            }
            ranked.extend(
                keys.into_iter().filter(|&((_, _, label), _)| {
                    !self.pruned.contains(label) && taken.insert(label)
                }),
            );
            if ranked.len() > self.keep {
                ranked.select_nth_unstable(self.keep);
            }
            for (place, &(_, i)) in ranked.iter().enumerate() {
                if let Some(fate) = fates.get_mut(i) {
                    *fate = Some(place < self.keep);
                }
            }
        }
        let mut fates = fates.into_iter();
        candidates.retain_mut(|candidate| {
            let fate = fates.next().flatten();
            if fate == Some(false) {
                self.pruned.insert(std::mem::take(&mut candidate.label));
                self.dropped += 1;
            }
            fate == Some(true)
        });
    }

    /// Which `names` of one source to build as `kind` items: those admitted and then not cut
    /// by [`Self::keep_best`].
    fn admit_best(
        &mut self,
        kind: CompletionItemKind,
        names: impl IntoIterator<Item: Into<Cow<'a, str>>>,
        items: &[CompletionItem],
    ) -> Vec<Cow<'a, str>> {
        let prefix = kind_prefix(kind);
        // Of all names only a variable can follow a scope: `ROOT.treasury`.
        let admits: fn(&mut Self, &str) -> bool = match kind {
            CompletionItemKind::CONSTANT => Self::admit_after_scope,
            _ => Self::admit,
        };
        let mut candidates: Vec<_> = names
            .into_iter()
            .map(Into::into)
            .filter(|name| admits(self, name))
            .map(|label| Candidate {
                prefix,
                label,
                source: (),
            })
            .collect();
        self.keep_best(&mut candidates, items);
        candidates
            .into_iter()
            .map(|candidate| candidate.label)
            .collect()
    }

    /// [`Self::admit_best`] for labels made of `prefix`, a name and `suffix`.
    fn admit_best_affixed(
        &mut self,
        kind: CompletionItemKind,
        prefix: &str,
        names: impl IntoIterator<Item: Into<Cow<'a, str>>>,
        suffix: &str,
        items: &[CompletionItem],
    ) -> Vec<Cow<'a, str>> {
        let mut candidates: Vec<_> = names
            .into_iter()
            .map(Into::into)
            .filter(|name: &Cow<'a, str>| self.admit_parts(&[prefix, name, suffix]))
            .map(|name| Candidate {
                prefix: kind_prefix(kind),
                label: format!("{prefix}{name}{suffix}").into(),
                source: (),
            })
            .collect();
        self.keep_best(&mut candidates, items);
        candidates
            .into_iter()
            .map(|candidate| candidate.label)
            .collect()
    }

    /// Whether `label` matches the typed name. A miss counts as dropped, so the caller still
    /// marks the list incomplete.
    fn admit(&mut self, label: &str) -> bool {
        self.counted(self.completes_all(label) && self.matches(label))
    }

    /// [`Self::admit`] for a label that can also follow a scope: `treasury` in `ROOT.treasury`.
    fn admit_after_scope(&mut self, label: &str) -> bool {
        self.counted(self.matches(label))
    }

    /// [`Self::admit_after_scope`] for a label that is still in `parts`.
    pub(super) fn admit_parts(&mut self, parts: &[&str]) -> bool {
        self.counted(self.matches_parts(parts))
    }

    /// Whether a `word` of the rules can stand after what is typed. There are few of those, so
    /// the finished list is soon enough to leave out the ones that do not match.
    fn admit_word(&mut self, word: &str) -> bool {
        self.counted(self.completes_all(word))
    }

    fn counted(&mut self, is_admitted: bool) -> bool {
        self.dropped += usize::from(!is_admitted);
        is_admitted
    }

    fn matches(&self, label: &str) -> bool {
        self.part(|separator| label.contains(separator))
            .is_some_and(|part| super::subsequence_match(label, part))
    }

    /// The part of the typed name that a label completes, if it can.
    fn part(&self, label_has: impl Fn(char) -> bool) -> Option<&'a str> {
        let part = after_scope(self.typed, label_has);
        (self.prefix.is_empty() || part.len() >= self.name().len()).then_some(part)
    }

    /// Whether an item with this `label` stays in the list: ranking has not cut it, and it can
    /// follow the prefix that is typed.
    fn keeps(&self, label: &str) -> bool {
        let part = self.part(|separator| label.contains(separator));
        part.is_some() && !self.pruned.contains(label)
    }

    /// Whether `label` completes all that is typed, not only what follows a scope.
    fn completes_all(&self, label: &str) -> bool {
        after_scope(self.typed, |separator| label.contains(separator)).len() == self.typed.len()
    }

    fn matches_parts(&self, parts: &[&str]) -> bool {
        let Some(typed) = self.part(|separator| parts.iter().any(|part| part.contains(separator)))
        else {
            return false;
        };
        if typed.is_empty() {
            return true;
        }
        let mut needle = typed.chars().flat_map(char::to_lowercase).peekable();
        for ch in parts
            .iter()
            .flat_map(|part| part.chars())
            .flat_map(char::to_lowercase)
        {
            let Some(&want) = needle.peek() else {
                return true;
            };
            if ch == want {
                needle.next();
            }
        }
        needle.peek().is_none()
    }
}

/// The value set that `field` takes a name of.
fn value_set_of(field: &NewField) -> Option<&str> {
    match field {
        NewField::VariableGetField(set) | NewField::VariableSetField(set) => Some(set),
        NewField::VariableField { .. } | NewField::ValueField(ValueType::MathExpr) => {
            Some("variable")
        }
        NewField::IgnoreField(inner) => value_set_of(inner),
        _ => None,
    }
}

fn recurses_into_category(rule: &RuleType, cat: &str) -> bool {
    let is_cat = |f: &NewField| matches!(f, NewField::AliasField(c) if c == cat);
    match rule {
        RuleType::LeafRule { left, right } => is_cat(left) || is_cat(right),
        RuleType::LeafValueRule { right } => is_cat(right),
        RuleType::NodeRule { left, rules } => {
            is_cat(left) || rules.iter().any(|(r, _)| recurses_into_category(r, cat))
        }
        RuleType::ValueClauseRule { rules } | RuleType::SubtypeRule { rules, .. } => {
            rules.iter().any(|(r, _)| recurses_into_category(r, cat))
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ResolveData {
    Alias { cat: String, name: String },
    Type { t: String },
    Enum { id: String },
}

impl ResolveData {
    fn into_value(self) -> Option<Value> {
        let s = match self {
            ResolveData::Alias { cat, name } => format!("alias:{cat}:{name}"),
            ResolveData::Type { t } => format!("type:{t}"),
            ResolveData::Enum { id } => format!("enum:{id}"),
        };
        Some(Value::String(s))
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        let (kind, rest) = s.split_once(':')?;
        match kind {
            "alias" => {
                let (cat, name) = rest.split_once(':')?;
                Some(ResolveData::Alias {
                    cat: cat.to_string(),
                    name: name.to_string(),
                })
            }
            "type" => Some(ResolveData::Type {
                t: rest.to_string(),
            }),
            "enum" => Some(ResolveData::Enum {
                id: rest.to_string(),
            }),
            _ => None,
        }
    }
}

pub(crate) fn apply_label_details(items: &mut [CompletionItem]) {
    for item in items {
        let Some(data) = item.data.as_ref().and_then(|d| d.as_str()) else {
            continue;
        };
        let description = match ResolveData::parse(data) {
            Some(ResolveData::Type { t }) => t,
            Some(ResolveData::Enum { id }) => format!("enum {id}"),
            Some(ResolveData::Alias { cat, .. }) => cat,
            None => continue,
        };
        item.label_details = Some(CompletionItemLabelDetails {
            detail: None,
            description: Some(description),
        });
    }
}

/// The names of the variables that the files set. One written as `ROOT.treasury` is `treasury` in
/// any scope, while `global.treasury` is a variable of its own.
pub(crate) fn variable_names(info: &InfoService) -> impl Iterator<Item = &str> {
    let names = info.variable_counts.keys().map(|written| unscoped(written));
    names.filter(|name| !name.is_empty())
}

/// [`variable_names`], and those the game sets itself. One with a placeholder ends where that
/// starts: `opinion@` for `opinion@enum[country_tags]`.
fn readable_variables<'a>(
    ruleset: &'a RuleSet,
    info: &'a InfoService,
) -> impl Iterator<Item = &'a str> {
    let built_in = ruleset.values.get("variable").into_iter().flatten();
    variable_names(info).chain(built_in.map(|name| {
        let placeholder = ["<", "enum[", "scope[", "value["]
            .into_iter()
            .filter_map(|open| name.find(open))
            .min();
        &name[..placeholder.unwrap_or(name.len())]
    }))
}

/// The `@` constants that the script `ast` can use, with their values.
pub(crate) fn constant_items(
    ast: &cwtools_parser::ast::ParsedFile,
    table: &StringTable,
    info: &InfoService,
    language: &str,
) -> Vec<CompletionItem> {
    let mut seen = HashSet::new();
    crate::constants::usable_constants(ast, table, info, language)
        .filter(|(name, _)| seen.insert(name.clone()))
        .map(|(name, value)| CompletionItem {
            // Few and close at hand, so ahead of the names of the whole mod.
            sort_text: Some(format!("0_{name}")),
            // VS Code matches from the start of a word only, and `@` does not count as one.
            filter_text: Some(format!("{name} {}", &name[1..])),
            label: name,
            kind: Some(CompletionItemKind::CONSTANT),
            detail: value,
            ..Default::default()
        })
        .collect()
}

/// Whether a number can stand in `field`, and so a constant.
fn takes_a_number(field: &NewField) -> bool {
    matches!(
        field,
        NewField::ValueField(
            ValueType::Float { .. }
                | ValueType::Int { .. }
                | ValueType::Percent
                | ValueType::MathExpr
        ) | NewField::VariableField { .. }
            | NewField::ValueScopeField { .. }
            | NewField::ValueScopeMarkerField { .. }
    )
}

/// The names that a `value[namespace]` field takes, or a `value_set[namespace]` one if `sets`.
pub(super) fn value_set_names<'n, 'a: 'n>(
    ruleset: &'a RuleSet,
    info: &'a InfoService,
    namespace: &'n str,
    sets: bool,
) -> Box<dyn Iterator<Item = &'a str> + 'n> {
    let collected = info.type_index.value_set_values.values(namespace);
    match namespace {
        // The count is of `save_event_target_as`, but CK3 saves them with `save_scope_as`.
        "event_target" => {
            let saved = info.event_target_counts.keys().map(String::as_str);
            Box::new(saved.chain(collected))
        }
        "variable" if sets => Box::new(variable_names(info)),
        "variable" => Box::new(readable_variables(ruleset, info)),
        other => {
            let listed = ruleset.values.get(other).into_iter().flatten();
            Box::new(listed.map(String::as_str).chain(collected))
        }
    }
}

fn unscoped(written: &str) -> &str {
    if !written.contains('.') {
        return written;
    }
    let name = written.split(['@', '^', '?', '[']).next().unwrap_or("");
    match name.rsplit_once('.') {
        Some((scope, _)) if !is_global(scope) => &written[scope.len() + 1..],
        _ => written,
    }
}

#[tracing::instrument(skip_all, fields(rules = rules.len()))]
#[allow(clippy::too_many_arguments)]
pub fn completions_from_rules(
    rules: &[(RuleType, cwtools_rules::rules_types::Options)],
    ruleset: &RuleSet,
    info: &InfoService,
    language: &str,
    modifier_keys: &HashSet<String>,
    modifier_scopes: &ModifierScopes,
    registry: Option<&cwtools_game::scope_registry::ScopeRegistry>,
    current_scope: Option<ScopeId>,
    typed: &str,
) -> (Vec<CompletionItem>, usize) {
    completions_from_rules_with(
        rules,
        ruleset,
        info,
        language,
        modifier_keys,
        modifier_scopes,
        registry,
        current_scope,
        BuildFilter::new(typed),
    )
}

/// [`completions_from_rules`] with the caller's own `flt`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn completions_from_rules_with<'a>(
    rules: &[(RuleType, cwtools_rules::rules_types::Options)],
    ruleset: &'a RuleSet,
    info: &'a InfoService,
    language: &str,
    modifier_keys: &'a HashSet<String>,
    modifier_scopes: &'a ModifierScopes,
    registry: Option<&cwtools_game::scope_registry::ScopeRegistry>,
    current_scope: Option<ScopeId>,
    mut flt: BuildFilter<'a>,
) -> (Vec<CompletionItem>, usize) {
    let keys = rules.iter().filter_map(|(rule, _)| match rule {
        RuleType::LeafRule { left, .. } | RuleType::NodeRule { left, .. } => value_set_of(left),
        _ => None,
    });
    if let Some((targets, flt)) = flt.after_at(ruleset, &keys.collect::<Vec<_>>()) {
        let sets = ValueCompletionSets {
            modifier_keys,
            modifier_scopes,
            loc_keys: &HashSet::new(),
            constants: &[],
        };
        return value_completions_with(
            &targets,
            ruleset,
            info,
            registry,
            language,
            sets,
            current_scope,
            flt,
        );
    }
    let mut items: Vec<CompletionItem> = Vec::new();
    let scopes = Scopes {
        ruleset,
        info,
        language,
        registry,
        current: current_scope,
    };
    flt.find_prefix(ruleset);
    // Per-request memo so a repeated enum is only collected/sorted once (#46).
    let mut enum_cache: HashMap<String, Vec<&str>> = HashMap::new();
    let scope_ctx: ScopeCtx = match (current_scope, registry) {
        (Some(s), Some(reg)) if s != SCOPE_ANY => Some((s, reg)),
        _ => None,
    };
    // The scopes that open a block are the same whichever alias category takes them (#76).
    let mut scopes_offered = false;
    let mut seen_alias_cats: HashSet<&str> = HashSet::new();
    // Overloads repeat a type or enum, and a repeat has no label left to offer.
    let mut seen_types: HashSet<&str> = HashSet::new();
    let mut seen_enums: HashSet<&str> = HashSet::new();
    let mut seen_value_sets: HashSet<&str> = HashSet::new();

    for (rule_type, opts) in rules {
        let start = items.len();
        match rule_type {
            RuleType::LeafRule {
                left: NewField::SpecificField(k),
                right,
            } => {
                if flt.admit_word(k) {
                    push_specific_leaf_key(&mut items, k, right, opts, ruleset);
                }
            }
            RuleType::NodeRule {
                left: NewField::SpecificField(k),
                rules: inner,
            } => {
                if flt.admit_word(k) {
                    push_specific_node_key(&mut items, k, inner, opts, ruleset);
                }
            }
            RuleType::LeafRule {
                left: NewField::ValueField(ValueType::Enum(e)),
                right,
            } => {
                if seen_enums.insert(e) {
                    push_enum_keyed_leaf(
                        &mut items,
                        &mut enum_cache,
                        ruleset,
                        info,
                        e,
                        match (right, opts.value_required_quotes) {
                            (NewField::ValueField(ValueType::Bool), true) => "\"${1|yes,no|}\"",
                            (NewField::ValueField(ValueType::Bool), false) => "${1|yes,no|}",
                            (_, true) => "\"${1}\"",
                            (_, false) => "${1}",
                        },
                        &mut flt,
                    );
                }
            }
            RuleType::NodeRule {
                left: NewField::ValueField(ValueType::Enum(e)),
                ..
            } => {
                if seen_enums.insert(e) {
                    push_enum_keyed_node(&mut items, &mut enum_cache, ruleset, info, e, &mut flt);
                }
            }
            RuleType::LeafRule {
                left: NewField::TypeField(TypeType::Simple(t)),
                right: NewField::AliasField(_) | NewField::ValueField(_) | NewField::ScalarField,
            }
            | RuleType::NodeRule {
                left: NewField::TypeField(TypeType::Simple(t)),
                ..
            } => {
                let style = if matches!(rule_type, RuleType::NodeRule { .. }) {
                    TypeInstanceStyle::NodeKey
                } else {
                    TypeInstanceStyle::LeafKey {
                        quoted: opts.value_required_quotes,
                    }
                };
                if seen_types.insert(t) {
                    push_type_instances(&mut items, info, t, style, &mut flt);
                }
            }
            RuleType::LeafRule {
                left: left @ (NewField::VariableGetField(ns) | NewField::VariableSetField(ns)),
                ..
            }
            | RuleType::NodeRule {
                left: left @ (NewField::VariableGetField(ns) | NewField::VariableSetField(ns)),
                ..
            } => {
                if seen_value_sets.insert(ns) {
                    // The scope of the name can come first: `ROOT.treasury`.
                    if matches!(ns.as_str(), "variable" | "array") {
                        scopes.push(&mut items, Some(left), &mut flt);
                    }
                    let sets = matches!(left, NewField::VariableSetField(_));
                    let opens_block = matches!(rule_type, RuleType::NodeRule { .. });
                    push_value_set_keys(&mut items, ruleset, info, ns, sets, opens_block, &mut flt);
                }
            }
            RuleType::LeafValueRule {
                right: NewField::ValueField(ValueType::Enum(e)),
            } => {
                if seen_enums.insert(e) {
                    push_enum_leaf_values(&mut items, &mut enum_cache, ruleset, info, e, &mut flt);
                }
            }
            RuleType::LeafValueRule {
                right: NewField::TypeField(TypeType::Simple(t)),
            }
            | RuleType::LeafRule {
                right: NewField::TypeField(TypeType::Simple(t)),
                ..
            } => {
                if seen_types.insert(t) {
                    let style = TypeInstanceStyle::Reference;
                    push_type_instances(&mut items, info, t, style, &mut flt);
                }
            }
            RuleType::LeafRule {
                right: NewField::AliasField(cat),
                ..
            }
            | RuleType::LeafValueRule {
                right: NewField::AliasField(cat),
            }
            | RuleType::NodeRule {
                left: NewField::AliasField(cat),
                ..
            } => {
                if seen_alias_cats.insert(cat.as_str()) {
                    push_alias_keys(
                        &mut items,
                        ruleset,
                        info,
                        modifier_keys,
                        modifier_scopes,
                        cat,
                        scope_ctx,
                        &mut flt,
                        &mut enum_cache,
                    );
                }
                let opens_scopes = ruleset
                    .alias_categories()
                    .get(cat)
                    .is_some_and(|category| category.scope_field_idx.is_some());
                if opens_scopes && !scopes_offered {
                    scopes.push(&mut items, None, &mut flt);
                    scopes_offered = true;
                }
            }
            // (cwtools-vscode#65).
            RuleType::LeafRule {
                left: NewField::AliasValueKeysField(cat),
                ..
            } if seen_alias_cats.insert(cat.as_str()) => push_alias_keys(
                &mut items,
                ruleset,
                info,
                modifier_keys,
                modifier_scopes,
                cat,
                scope_ctx,
                &mut flt,
                &mut enum_cache,
            ),
            RuleType::LeafRule {
                right: field @ (NewField::ScopeField(_) | NewField::ScopeGroupField(_)),
                ..
            }
            | RuleType::LeafValueRule {
                right: field @ (NewField::ScopeField(_) | NewField::ScopeGroupField(_)),
            } => scopes.push(&mut items, Some(field), &mut flt),
            RuleType::LeafValueRule {
                right: NewField::ValueField(ValueType::Bool),
            } => push_bool_leaf_values(&mut items, &mut flt),
            _ => {}
        }
        if opts.value_required_quotes && matches!(rule_type, RuleType::LeafValueRule { .. }) {
            quote_values(&mut items[start..]);
        }
    }

    // Dedup by label: subtype flattening can repeat a field across subtypes. Keep the
    // first occurrence, which carries the most specific snippet (cwtools-vscode#66).
    let mut seen_labels: HashSet<String> = HashSet::new();
    items.retain(|item| flt.keeps(&item.label) && seen_labels.insert(item.label.clone()));

    (items, flt.dropped())
}

/// A concrete leaf key (`key = <value>`): one `FIELD` item completing to `key = ` with a
/// value-shaped placeholder (yes/no for bools, inline choices for short enums, a bare tab
/// stop otherwise; cwtools-vscode#16).
fn push_specific_leaf_key(
    items: &mut Vec<CompletionItem>,
    k: &str,
    right: &NewField,
    opts: &cwtools_rules::rules_types::Options,
    ruleset: &RuleSet,
) {
    let placeholder = leaf_right_placeholder(right, 0, ruleset, opts.value_required_quotes);
    items.push(CompletionItem {
        label: k.to_string(),
        kind: Some(CompletionItemKind::FIELD),
        detail: opts.description.clone(),
        insert_text: Some(format!("{k} = {placeholder}")),
        insert_text_format: Some(InsertTextFormat::SNIPPET),
        sort_text: sort_for_kind(Some(CompletionItemKind::FIELD), k),
        ..Default::default()
    });
}

fn push_specific_node_key(
    items: &mut Vec<CompletionItem>,
    k: &str,
    inner: &[(RuleType, cwtools_rules::rules_types::Options)],
    opts: &cwtools_rules::rules_types::Options,
    ruleset: &RuleSet,
) {
    let snippet = generate_node_snippet(k, inner, ruleset);
    let sort = if !opts.required_scopes.is_empty() {
        format!("0_{}", k)
    } else {
        format!("1_{}", k)
    };
    items.push(CompletionItem {
        label: k.to_string(),
        kind: Some(CompletionItemKind::STRUCT),
        detail: opts.description.clone(),
        insert_text: Some(snippet),
        insert_text_format: Some(InsertTextFormat::SNIPPET),
        sort_text: Some(sort),
        ..Default::default()
    });
}

fn push_enum_keyed_leaf<'a>(
    items: &mut Vec<CompletionItem>,
    enum_cache: &mut HashMap<String, Vec<&'a str>>,
    ruleset: &'a RuleSet,
    info: &'a InfoService,
    e: &str,
    snippet_value: &str,
    flt: &mut BuildFilter<'a>,
) {
    let names = all_enum_values_cached(enum_cache, ruleset, info, e, flt);
    let names = names.iter().copied();
    for v in flt.admit_best(CompletionItemKind::FIELD, names, items) {
        items.push(CompletionItem {
            kind: Some(CompletionItemKind::FIELD),
            data: ResolveData::Enum { id: e.to_string() }.into_value(),
            insert_text: Some(format!("{} = {}", v, snippet_value)),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            sort_text: sort_for_kind(Some(CompletionItemKind::FIELD), &v),
            label: v.into_owned(),
            ..Default::default()
        });
    }
}

fn push_enum_keyed_node<'a>(
    items: &mut Vec<CompletionItem>,
    enum_cache: &mut HashMap<String, Vec<&'a str>>,
    ruleset: &'a RuleSet,
    info: &'a InfoService,
    e: &str,
    flt: &mut BuildFilter<'a>,
) {
    let names = all_enum_values_cached(enum_cache, ruleset, info, e, flt);
    let names = names.iter().copied();
    for v in flt.admit_best(CompletionItemKind::STRUCT, names, items) {
        items.push(CompletionItem {
            kind: Some(CompletionItemKind::STRUCT),
            data: ResolveData::Enum { id: e.to_string() }.into_value(),
            insert_text: Some(format!("{} = {{\n\t$0\n}}", v)),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            sort_text: sort_for_kind(Some(CompletionItemKind::STRUCT), &v),
            label: v.into_owned(),
            ..Default::default()
        });
    }
}

fn push_enum_leaf_values<'a>(
    items: &mut Vec<CompletionItem>,
    enum_cache: &mut HashMap<String, Vec<&'a str>>,
    ruleset: &'a RuleSet,
    info: &'a InfoService,
    e: &str,
    flt: &mut BuildFilter<'a>,
) {
    let names = all_enum_values_cached(enum_cache, ruleset, info, e, flt);
    let names = names.iter().copied();
    for v in flt.admit_best(CompletionItemKind::ENUM_MEMBER, names, items) {
        items.push(CompletionItem {
            kind: Some(CompletionItemKind::ENUM_MEMBER),
            data: ResolveData::Enum { id: e.to_string() }.into_value(),
            sort_text: sort_for_kind(Some(CompletionItemKind::ENUM_MEMBER), &v),
            label: v.into_owned(),
            ..Default::default()
        });
    }
}

/// The names of a value set as keys, such as `treasury` in `check_variable = { treasury > 1 }`.
/// No operator follows the name, since `<` and `>` can be as right as `=`.
fn push_value_set_keys<'a>(
    items: &mut Vec<CompletionItem>,
    ruleset: &'a RuleSet,
    info: &'a InfoService,
    namespace: &str,
    sets: bool,
    opens_block: bool,
    flt: &mut BuildFilter<'a>,
) {
    let kind = CompletionItemKind::CONSTANT;
    let names = value_set_names(ruleset, info, namespace, sets);
    for name in flt.admit_best(kind, names, items) {
        let insert_text = opens_block.then(|| format!("{name} = {{\n\t$0\n}}"));
        items.push(CompletionItem {
            kind: Some(kind),
            detail: Some(format!("value[{namespace}]")),
            insert_text_format: insert_text.as_ref().map(|_| InsertTextFormat::SNIPPET),
            insert_text,
            sort_text: sort_for_kind(Some(kind), &name),
            label: name.into_owned(),
            ..Default::default()
        });
    }
}

enum TypeInstanceStyle {
    NodeKey,
    LeafKey { quoted: bool },
    Reference,
}

fn find_subtype<'a>(ruleset: &'a RuleSet, t: &str) -> Option<&'a SubTypeDefinition> {
    let (base, sub) = t.split_once('.')?;
    let &i = ruleset.type_by_name().get(base)?;
    ruleset.types[i].subtypes.iter().find(|st| st.name == sub)
}

/// The names of `t`'s instances: the declared ones, then the ones the game derives.
pub(super) fn instance_names<'a>(
    info: &'a InfoService,
    t: &str,
) -> impl Iterator<Item = Cow<'a, str>> {
    let declared = info.type_index.instances(t).iter();
    let derived = info.type_index.derived_members(t).into_iter();
    declared
        .map(|(_, inst)| Cow::Borrowed(inst.name.as_str()))
        .chain(derived.map(|member| Cow::Owned(member.name)))
}

#[tracing::instrument(skip_all, fields(type_name = %t))]
fn push_type_instances<'a>(
    items: &mut Vec<CompletionItem>,
    info: &'a InfoService,
    t: &str,
    style: TypeInstanceStyle,
    flt: &mut BuildFilter<'a>,
) {
    let kind = match style {
        TypeInstanceStyle::NodeKey | TypeInstanceStyle::LeafKey { .. } => {
            CompletionItemKind::STRUCT
        }
        TypeInstanceStyle::Reference => CompletionItemKind::REFERENCE,
    };
    for name in flt.admit_best(kind, instance_names(info, t), items) {
        let insert_text = match style {
            TypeInstanceStyle::NodeKey => Some(format!("{name} = {{\n\t$0\n}}")),
            TypeInstanceStyle::LeafKey { quoted: true } => Some(format!("{name} = \"${{1}}\"")),
            TypeInstanceStyle::LeafKey { quoted: false } => Some(format!("{name} = ${{1}}")),
            TypeInstanceStyle::Reference => None,
        };
        items.push(CompletionItem {
            kind: Some(kind),
            data: ResolveData::Type { t: t.to_string() }.into_value(),
            insert_text_format: insert_text.as_ref().map(|_| InsertTextFormat::SNIPPET),
            insert_text,
            sort_text: sort_for_kind(Some(kind), &name),
            label: name.into_owned(),
            ..Default::default()
        });
    }
}

pub(crate) fn type_instance_detail(
    ruleset: Option<&RuleSet>,
    info: &InfoService,
    t: &str,
    name: &str,
) -> Option<String> {
    info.type_index.contains(t, name).then(|| {
        let display_name = ruleset
            .and_then(|rs| find_subtype(rs, t))
            .and_then(|st| st.display_name.as_deref());
        match display_name {
            Some(d) => {
                let base = t.split_once('.').map_or(t, |(base, _)| base);
                format!("{}.{} instance", base, d)
            }
            None => format!("{} instance", t),
        }
    })
}

/// Expand type-pattern aliases like `alias[effect:<scripted_effect>] = yes` into one KEYWORD
/// item per instance (cwtools-vscode#64). With a known `scope`, a scope-specific match ranks
/// first (#78); the test reuses the validator's `scope_matches_required`.
#[allow(clippy::too_many_arguments)]
fn push_alias_keys<'a>(
    items: &mut Vec<CompletionItem>,
    ruleset: &'a RuleSet,
    info: &'a InfoService,
    modifier_keys: &'a HashSet<String>,
    modifier_scopes: &'a ModifierScopes,
    cat: &str,
    scope: ScopeCtx,
    flt: &mut BuildFilter<'a>,
    enum_cache: &mut HashMap<String, Vec<&'a str>>,
) {
    let prefix = format!("{}:", cat);
    let alias_index = ruleset.alias_categories().get(cat);
    let plain_alias_indices = alias_index
        .map(|index| index.plain_alias_indices.as_slice())
        .unwrap_or(&[]);
    let verdicts: Option<HashMap<&str, (bool, bool)>> = scope.map(|(current, reg)| {
        let mut m: HashMap<&str, (bool, bool)> = HashMap::new();
        for &alias_idx in plain_alias_indices {
            let (alias_name, (_, opts)) = &ruleset.aliases[alias_idx];
            let Some(k) = alias_name.strip_prefix(&prefix) else {
                continue;
            };
            if !flt.matches(k) {
                continue;
            }
            let matches = scope_matches_required(current, reg, &opts.required_scopes);
            let specific = matches && is_specific_requirement(&opts.required_scopes);
            let e = m.entry(k).or_insert((false, false));
            e.0 |= matches;
            e.1 |= specific;
        }
        m
    });
    // What follows `ROOT.` is a scope again. Only some games take a trigger there, as
    // `liege.gold > 5`, and their rules say so with a scope that has a value.
    let scope_forms = ruleset
        .alias_exact()
        .get(cat)
        .and_then(|names| names.get("scope_field"));
    let takes_value = |&i: &usize| matches!(ruleset.aliases[i].1.0, RuleType::LeafRule { .. });
    let only_scopes =
        !flt.completes_all("") && !scope_forms.is_some_and(|forms| forms.iter().any(takes_value));
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for &alias_idx in plain_alias_indices {
        let (alias_name, (rule, opts)) = &ruleset.aliases[alias_idx];
        let Some(k) = alias_name.strip_prefix(&prefix) else {
            continue;
        };
        // Plain alias labels are filtered by the request builder too. Check
        // here before allocating snippets/details.
        let is_admitted = if only_scopes {
            flt.admit(k)
        } else {
            flt.admit_after_scope(k)
        };
        if !is_admitted {
            continue;
        }
        // Scope ranking (never a drop): scope tracking is imperfect (nested/event_target/
        // half-typed contexts), so a valid key must never silently vanish (#78).
        let mut scope_rank = match verdicts.as_ref().and_then(|v| v.get(k)) {
            Some(&(false, _)) => ScopeRank::Mismatch,
            Some(&(true, true)) => ScopeRank::SpecificMatch,
            _ => ScopeRank::Neutral,
        };
        // Control-flow wrappers (`if`/`else`/`hidden_effect`/…) are valid in any scope but
        // carry no scope-specific `## scope`, so without this they sink below every
        // scope-matched plain effect (#94).
        if !matches!(scope_rank, ScopeRank::Mismatch) && recurses_into_category(rule, cat) {
            scope_rank = ScopeRank::SpecificMatch;
        }
        if let Some(&idx) = seen.get(k) {
            let item: &mut CompletionItem = &mut items[idx];
            if item.insert_text.is_none()
                && let Some(snip) =
                    alias_completion_snippet(k, rule, ruleset, opts.value_required_quotes)
            {
                item.insert_text = Some(snip);
                item.insert_text_format = Some(InsertTextFormat::SNIPPET);
            }
            continue;
        }
        seen.insert(k, items.len());
        let snippet = alias_completion_snippet(k, rule, ruleset, opts.value_required_quotes);
        let prefix = scope_rank.prefix(CompletionItemKind::KEYWORD);
        let sort_text = Some(format!("{prefix}{k}"));
        let data = if alias_has_description(ruleset, cat, k) {
            ResolveData::Alias {
                cat: cat.to_string(),
                name: k.to_string(),
            }
            .into_value()
        } else {
            None
        };
        items.push(CompletionItem {
            label: k.to_string(),
            kind: Some(CompletionItemKind::KEYWORD),
            detail: Some(cat.to_string()),
            data,
            insert_text_format: snippet.as_ref().map(|_| InsertTextFormat::SNIPPET),
            insert_text: snippet,
            sort_text,
            ..Default::default()
        });
    }

    if only_scopes {
        flt.skip();
        return;
    }
    // Instances, members and modifiers can run to thousands, so they are ranked before any is
    // built. The source is a pattern's alias index, or `None` for a modifier key.
    let mut candidates: Vec<Candidate<'a, Option<usize>>> = Vec::new();
    if let Some(cat_idx) = alias_index {
        for pattern in &cat_idx.parsed_patterns {
            let name = &pattern.placeholder_name;
            let (pre, suf) = (pattern.prefix.as_str(), pattern.suffix.as_str());
            let affixed = !pre.is_empty() || !suf.is_empty();
            let values: Box<dyn Iterator<Item = &'a str> + '_> = match pattern.kind {
                PatternKind::Type => Box::new(
                    info.type_index
                        .instances(name)
                        .iter()
                        .map(|(_, inst)| inst.name.as_str()),
                ),
                // The cache keeps only members that match the token without their affixes.
                PatternKind::Enum if affixed => Box::new(
                    enum_values_for(ruleset, name)
                        .iter()
                        .map(String::as_str)
                        .chain(info.type_index.complex_enum_members(name)),
                ),
                PatternKind::Enum => Box::new(
                    all_enum_values_cached(enum_cache, ruleset, info, name, flt)
                        .iter()
                        .copied(),
                ),
                PatternKind::Value => Box::new(info.type_index.value_set_values.values(name)),
                PatternKind::Any => continue,
            };
            for v in values {
                let label: Cow<'a, str> = if affixed {
                    // Match before building: there can be thousands of keys per keystroke.
                    if !flt.matches_parts(&[pre, v, suf]) {
                        flt.dropped += 1;
                        continue;
                    }
                    let key = format!("{pre}{v}{suf}");
                    // The modifier list below offers the same key, ranked by scope.
                    if cat == "modifier" && modifier_keys.contains(&key.to_lowercase()) {
                        continue;
                    }
                    key.into()
                } else {
                    v.into()
                };
                if seen.contains_key(label.as_ref()) || !flt.admit_after_scope(&label) {
                    continue;
                }
                candidates.push(Candidate {
                    prefix: kind_prefix(CompletionItemKind::KEYWORD),
                    label,
                    source: Some(pattern.alias_idx),
                });
            }
        }
    }

    if cat == "modifier" {
        // Rank by `supported_scopes`: a scope-specific modifier ranks ahead and a mismatched
        // one sinks, never dropped (#78).
        // The keys of a category share one scope list, so each list is matched once.
        let mut ranks = FxHashMap::default();
        for (key, Modifier { spelling, scopes }) in modifier_scopes {
            if !flt.admit_after_scope(key) {
                continue;
            }
            let scope_rank = *ranks
                .entry(Arc::as_ptr(scopes))
                .or_insert_with(|| match scope {
                    Some((current, reg)) if !scope_matches_required(current, reg, scopes) => {
                        ScopeRank::Mismatch
                    }
                    Some(_) if is_specific_requirement(scopes) => ScopeRank::SpecificMatch,
                    _ => ScopeRank::Neutral,
                });
            candidates.push(Candidate {
                prefix: scope_rank.prefix(CompletionItemKind::FIELD),
                label: spelling.as_deref().unwrap_or(key).into(),
                source: None,
            });
        }
    }

    flt.keep_best(&mut candidates, items);
    items.extend(candidates.into_iter().map(
        |Candidate {
             prefix,
             label,
             source,
         }| {
            let sort_text = Some(format!("{prefix}{label}"));
            let (kind, detail, snippet) = match source {
                Some(alias_idx) => {
                    let (_, (rule, opts)) = &ruleset.aliases[alias_idx];
                    let snippet =
                        alias_completion_snippet(&label, rule, ruleset, opts.value_required_quotes);
                    (CompletionItemKind::KEYWORD, cat, snippet)
                }
                None => (
                    CompletionItemKind::FIELD,
                    "modifier",
                    Some(format!("{label} = $0")),
                ),
            };
            CompletionItem {
                label: label.into_owned(),
                kind: Some(kind),
                detail: Some(detail.to_string()),
                insert_text_format: snippet.as_ref().map(|_| InsertTextFormat::SNIPPET),
                insert_text: snippet,
                sort_text,
                ..Default::default()
            }
        },
    ));
}

/// The [`ModifierScopes`] entry for a key defined as `defined`.
fn modifier_entry(defined: String, scopes: &Arc<[String]>) -> (String, Modifier) {
    let key = defined.to_lowercase();
    let spelling = (key != defined).then(|| defined.into());
    let scopes = Arc::clone(scopes);
    (key, Modifier { spelling, scopes })
}

pub fn expanded_modifier_scopes(
    ruleset: &RuleSet,
    type_index: &cwtools_info::TypeIndex,
) -> ModifierScopes {
    let by_category: HashMap<_, Arc<[String]>> = ruleset
        .modifier_categories
        .iter()
        .map(|(category, scopes)| (category, Arc::from(scopes.as_slice())))
        .collect();
    let unknown = Arc::default();
    let mut map = ModifierScopes::new();
    for (name, category) in &ruleset.modifiers {
        let scopes = by_category.get(category).unwrap_or(&unknown);
        // Mirrors `build_modifier_keys`, so every offered key finds its scopes (#1685).
        if let Some((pre, rest)) = name.split_once("enum[")
            && let Some((enum_name, suf)) = rest.split_once(']')
        {
            let listed = ruleset
                .enum_by_name()
                .get(enum_name)
                .map_or(&[][..], |&idx| ruleset.enums[idx].values.as_slice());
            let collected = type_index.complex_enum_members(enum_name);
            for value in listed.iter().map(String::as_str).chain(collected) {
                let (key, entry) = modifier_entry(format!("{pre}{value}{suf}"), scopes);
                map.insert(key, entry);
            }
            continue;
        }
        match (name.find('<'), name.find('>')) {
            (Some(open), Some(close)) if open < close => {
                let tn = &name[open + 1..close];
                let pre = &name[..open];
                let suf = &name[close + 1..];
                for (_, inst) in type_index.instances(tn) {
                    let (key, entry) = modifier_entry(format!("{pre}{}{suf}", inst.name), scopes);
                    map.insert(key, entry);
                }
            }
            _ => {
                let (key, entry) = modifier_entry(name.clone(), scopes);
                map.insert(key, entry);
            }
        }
    }
    for td in &ruleset.types {
        for modifier in &td.modifiers {
            if !modifier.is_template {
                continue;
            }
            let scopes = by_category.get(&modifier.category).unwrap_or(&unknown);
            for (_, inst) in type_index.instances(&td.name) {
                let name = format!("{}{}{}", modifier.prefix, inst.name, modifier.suffix);
                let (key, entry) = modifier_entry(name, scopes);
                // A concrete key can be declared both globally and from a
                // type template. Preserve the established global entry when
                // present; only add scope metadata for generated-only keys.
                map.entry(key).or_insert(entry);
            }
        }
    }
    map
}

pub(crate) fn alias_documentation(ruleset: &RuleSet, cat: &str, name: &str) -> Option<String> {
    let indices = ruleset.alias_exact().get(cat)?.get(name)?;
    indices
        .iter()
        .find_map(|&i| ruleset.aliases[i].1.1.description.clone())
}

fn alias_has_description(ruleset: &RuleSet, cat: &str, name: &str) -> bool {
    ruleset
        .alias_exact()
        .get(cat)
        .and_then(|m| m.get(name))
        .is_some_and(|indices| {
            indices
                .iter()
                .any(|&i| ruleset.aliases[i].1.1.description.is_some())
        })
}

fn push_bool_leaf_values(items: &mut Vec<CompletionItem>, flt: &mut BuildFilter) {
    for v in ["yes", "no"] {
        if flt.admit_word(v) {
            items.push(CompletionItem {
                label: v.to_string(),
                kind: Some(CompletionItemKind::KEYWORD),
                detail: Some("bool".to_string()),
                sort_text: sort_for_kind(Some(CompletionItemKind::KEYWORD), v),
                ..Default::default()
            });
        }
    }
}

pub(crate) fn enum_values_for<'a>(ruleset: &'a RuleSet, enum_name: &str) -> &'a [String] {
    if let Some(&idx) = ruleset.enum_by_name().get(enum_name) {
        return &ruleset.enums[idx].values;
    }
    &[]
}

fn all_enum_values_cached<'c, 'a>(
    cache: &'c mut HashMap<String, Vec<&'a str>>,
    ruleset: &'a RuleSet,
    info: &'a InfoService,
    enum_name: &str,
    flt: &mut BuildFilter,
) -> &'c [&'a str] {
    if !cache.contains_key(enum_name) {
        let mut values = Vec::new();
        let mut consider = |value: &'a str| {
            if flt.admit(value) {
                values.push(value);
            }
        };
        for value in enum_values_for(ruleset, enum_name) {
            // `<building>_cost` is a pattern and no value.
            if !value.contains('<') {
                consider(value);
            }
        }
        for value in info.type_index.complex_enum_members(enum_name) {
            consider(value);
        }
        values.sort_unstable();
        values.dedup();
        cache.insert(enum_name.to_string(), values);
    }
    cache.get(enum_name).expect("enum cache entry was inserted")
}

pub(crate) fn enum_member_detail(
    ruleset: &RuleSet,
    info: &InfoService,
    id: &str,
    v: &str,
) -> Option<String> {
    let in_static = enum_values_for(ruleset, id).iter().any(|s| s == v);
    let in_dynamic = info
        .type_index
        .complex_enum_members(id)
        .any(|member| member == v);
    (in_static || in_dynamic).then(|| format!("enum {}", id))
}

fn normalized_path_part(value: &str) -> String {
    value
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}

fn filepath_values<'a>(
    index: &'a cwtools_info::FileIndex,
    prefix: Option<&str>,
    extension: Option<&str>,
    flt: &mut BuildFilter,
) -> Vec<&'a str> {
    let prefix = prefix
        .map(normalized_path_part)
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_string();
    let extension = extension
        .filter(|extension| !extension.is_empty())
        .map(|extension| {
            format!(
                ".{}",
                extension.trim_start_matches('.').to_ascii_lowercase()
            )
        })
        .unwrap_or_default();
    let mut values: Vec<&str> = index
        .paths()
        .filter_map(|path| {
            let mut value = path.as_str();
            if !prefix.is_empty() {
                value = value.strip_prefix(&prefix)?;
                if !value.starts_with('/') {
                    return None;
                }
            }
            if !extension.is_empty() {
                value = value.strip_suffix(&extension)?;
            }
            let value = value.trim_start_matches('/');
            if value.is_empty() || !flt.admit(value) {
                return None;
            }
            Some(value)
        })
        .collect();
    values.sort_unstable();
    values.dedup();
    values
}

fn icon_values<'a>(
    index: &'a cwtools_info::FileIndex,
    folder: &str,
    flt: &mut BuildFilter,
) -> Vec<&'a str> {
    let prefix = normalized_path_part(folder)
        .trim_end_matches('/')
        .to_string();
    let mut values: Vec<&str> = index
        .paths()
        .filter_map(|path| {
            let mut value = path.as_str();
            if !prefix.is_empty() {
                value = value.strip_prefix(&prefix)?;
                if !value.starts_with('/') {
                    return None;
                }
                value = value.trim_start_matches('/');
            }
            let extension = [".dds", ".tga", ".png"]
                .into_iter()
                .find(|extension| value.ends_with(extension))?;
            let value = value.strip_suffix(extension)?;
            if value.is_empty() || !flt.admit(value) {
                return None;
            }
            Some(value)
        })
        .collect();
    values.sort_unstable();
    values.dedup();
    values
}

#[derive(Clone, Copy)]
pub struct ValueCompletionSets<'a> {
    pub modifier_keys: &'a HashSet<String>,
    pub modifier_scopes: &'a ModifierScopes,
    pub loc_keys: &'a HashSet<String>,
    /// The `@` constants of the open file, for a field that takes a number.
    pub constants: &'a [CompletionItem],
}

pub(crate) fn value_rules_need_loc_keys(
    value_rules: &[(RuleType, cwtools_rules::rules_types::Options)],
) -> bool {
    fn field_needs_loc_keys(field: &NewField) -> bool {
        match field {
            NewField::LocalisationField { .. } => true,
            NewField::IgnoreField(inner) => field_needs_loc_keys(inner),
            _ => false,
        }
    }

    value_rules.iter().any(|(rule, _)| match rule {
        RuleType::LeafRule { right, .. } | RuleType::LeafValueRule { right } => {
            field_needs_loc_keys(right)
        }
        _ => false,
    })
}

fn quote_values(items: &mut [CompletionItem]) {
    for item in items {
        item.insert_text
            .get_or_insert_with(|| format!("\"{}\"", item.label));
    }
}

#[tracing::instrument(skip_all, fields(value_rules = value_rules.len()))]
#[allow(clippy::too_many_arguments)]
pub fn value_completions(
    value_rules: &[(RuleType, cwtools_rules::rules_types::Options)],
    ruleset: &RuleSet,
    info: &InfoService,
    registry: Option<&cwtools_game::scope_registry::ScopeRegistry>,
    language: &str,
    sets: ValueCompletionSets<'_>,
    current_scope: Option<ScopeId>,
    typed: &str,
) -> (Vec<CompletionItem>, usize) {
    value_completions_with(
        value_rules,
        ruleset,
        info,
        registry,
        language,
        sets,
        current_scope,
        BuildFilter::new(typed),
    )
}

/// [`value_completions`] with the caller's own `flt`.
#[allow(clippy::too_many_arguments)]
fn value_completions_with<'a>(
    value_rules: &[(RuleType, cwtools_rules::rules_types::Options)],
    ruleset: &'a RuleSet,
    info: &'a InfoService,
    registry: Option<&cwtools_game::scope_registry::ScopeRegistry>,
    language: &str,
    sets: ValueCompletionSets<'a>,
    current_scope: Option<ScopeId>,
    mut flt: BuildFilter<'a>,
) -> (Vec<CompletionItem>, usize) {
    let fields = value_rules.iter().filter_map(|(rule, _)| match rule {
        RuleType::LeafRule { right, .. } | RuleType::LeafValueRule { right } => value_set_of(right),
        _ => None,
    });
    if let Some((targets, flt)) = flt.after_at(ruleset, &fields.collect::<Vec<_>>()) {
        return value_completions_with(
            &targets,
            ruleset,
            info,
            registry,
            language,
            sets,
            current_scope,
            flt,
        );
    }
    let mut items: Vec<CompletionItem> = Vec::new();
    let scopes = Scopes {
        ruleset,
        info,
        language,
        registry,
        current: current_scope,
    };
    flt.find_prefix(ruleset);
    let mut seen: HashSet<String> = HashSet::new();
    let mut seen_alias_cats: HashSet<&str> = HashSet::new();
    let mut seen_fields: Vec<&NewField> = Vec::new();
    // Per-request memo so a repeated enum is only collected/sorted once (#46).
    let mut enum_cache: HashMap<String, Vec<&str>> = HashMap::new();
    let mut push = |label: String,
                    kind: CompletionItemKind,
                    detail: Option<String>,
                    data: Option<Value>,
                    insert_text: Option<String>,
                    items: &mut Vec<CompletionItem>| {
        if seen.insert(label.clone()) {
            let sort_label = label.clone();
            items.push(CompletionItem {
                label,
                kind: Some(kind),
                detail,
                data,
                insert_text,
                sort_text: sort_for_kind(Some(kind), &sort_label),
                ..Default::default()
            });
        }
    };

    // Dedup keeps the first spelling, so offer permissive overloads first.
    let rules = value_rules.iter();
    for (rule_type, opts) in rules
        .clone()
        .filter(|(_, opts)| !opts.value_required_quotes)
        .chain(rules.filter(|(_, opts)| opts.value_required_quotes))
    {
        let start = items.len();
        let right = match rule_type {
            RuleType::LeafRule { right, .. } => right,
            RuleType::LeafValueRule { right } => right,
            _ => continue,
        };
        // Overloads repeat a field, and a repeat has no label left to offer.
        if seen_fields.contains(&right) {
            continue;
        }
        seen_fields.push(right);
        match right {
            NewField::SpecificField(value) => {
                if flt.admit_word(value) {
                    let quoted = quote_if_needed(value);
                    push(
                        value.clone(),
                        CompletionItemKind::VALUE,
                        Some("literal".to_string()),
                        None,
                        (quoted != *value).then_some(quoted),
                        &mut items,
                    );
                }
            }
            NewField::TypeField(TypeType::Simple(t)) => {
                let names = instance_names(info, t);
                for name in flt.admit_best(CompletionItemKind::REFERENCE, names, &items) {
                    push(
                        name.into_owned(),
                        CompletionItemKind::REFERENCE,
                        None,
                        ResolveData::Type { t: t.to_string() }.into_value(),
                        None,
                        &mut items,
                    );
                }
            }
            NewField::TypeField(TypeType::Complex {
                prefix,
                name,
                suffix,
            }) => {
                let kind = CompletionItemKind::REFERENCE;
                let names = instance_names(info, name);
                for label in flt.admit_best_affixed(kind, prefix, names, suffix, &items) {
                    push(
                        label.into_owned(),
                        kind,
                        Some(format!("{} instance", name)),
                        None,
                        None,
                        &mut items,
                    );
                }
            }
            NewField::ValueField(ValueType::Enum(e)) => {
                let names = all_enum_values_cached(&mut enum_cache, ruleset, info, e, &mut flt);
                let names = names.iter().copied();
                for v in flt.admit_best(CompletionItemKind::ENUM_MEMBER, names, &items) {
                    let quoted = quote_if_needed(&v);
                    let insert_text = (quoted != *v).then_some(quoted);
                    push(
                        v.into_owned(),
                        CompletionItemKind::ENUM_MEMBER,
                        None,
                        ResolveData::Enum { id: e.to_string() }.into_value(),
                        insert_text,
                        &mut items,
                    );
                }
            }
            // A free localisation name (`name = localisation`): offer known loc keys
            // (workspace entities) rather than falling through to the flat variable
            // dump (cwtools-vscode#74).
            NewField::LocalisationField { .. } => {
                for k in sets.loc_keys {
                    if !flt.admit(k) {
                        continue;
                    }
                    push(
                        k.clone(),
                        CompletionItemKind::TEXT,
                        Some("loc key".to_string()),
                        None,
                        None,
                        &mut items,
                    );
                }
            }
            NewField::FilepathField { prefix, extension } => {
                let values = filepath_values(
                    &info.type_index.file_index,
                    prefix.as_deref(),
                    extension.as_deref(),
                    &mut flt,
                );
                for value in flt.admit_best(CompletionItemKind::FILE, values, &items) {
                    let quoted = quote_if_needed(&value);
                    let insert_text = (quoted != *value).then_some(quoted);
                    push(
                        value.into_owned(),
                        CompletionItemKind::FILE,
                        Some("file path".to_string()),
                        None,
                        insert_text,
                        &mut items,
                    );
                }
            }
            NewField::IconField(folder) => {
                let values = icon_values(&info.type_index.file_index, folder, &mut flt);
                for value in flt.admit_best(CompletionItemKind::FILE, values, &items) {
                    let quoted = quote_if_needed(&value);
                    let insert_text = (quoted != *value).then_some(quoted);
                    push(
                        value.into_owned(),
                        CompletionItemKind::FILE,
                        Some("icon".to_string()),
                        None,
                        insert_text,
                        &mut items,
                    );
                }
            }
            NewField::ValueField(ValueType::Bool) => {
                for v in ["yes", "no"] {
                    if flt.admit_word(v) {
                        push(
                            v.to_string(),
                            CompletionItemKind::KEYWORD,
                            Some("bool".to_string()),
                            None,
                            None,
                            &mut items,
                        );
                    }
                }
            }
            NewField::ScopeField(_)
            | NewField::ScopeGroupField(_)
            | NewField::ValueScopeField { .. }
            | NewField::ValueScopeMarkerField { .. } => {
                scopes.push(&mut items, Some(right), &mut flt)
            }
            NewField::VariableGetField(ns) | NewField::VariableSetField(ns) => {
                if matches!(ns.as_str(), "variable" | "array") {
                    scopes.push(&mut items, Some(right), &mut flt);
                }
                let sets = matches!(right, NewField::VariableSetField(_));
                let names = value_set_names(ruleset, info, ns, sets);
                for v in flt.admit_best(CompletionItemKind::CONSTANT, names, &items) {
                    push(
                        v.into_owned(),
                        CompletionItemKind::CONSTANT,
                        Some(format!("value[{}]", ns)),
                        None,
                        None,
                        &mut items,
                    );
                }
            }
            NewField::AliasField(cat) | NewField::AliasValueKeysField(cat) => {
                if !seen_alias_cats.insert(cat.as_str()) {
                    continue;
                }
                let scope_ctx = match (current_scope, registry) {
                    (Some(scope), Some(reg)) if scope != SCOPE_ANY => Some((scope, reg)),
                    _ => None,
                };
                let from = items.len();
                push_alias_keys(
                    &mut items,
                    ruleset,
                    info,
                    sets.modifier_keys,
                    sets.modifier_scopes,
                    cat,
                    scope_ctx,
                    &mut flt,
                    &mut enum_cache,
                );
                for item in &mut items[from..] {
                    let quoted = quote_if_needed(&item.label);
                    item.insert_text = (quoted != item.label).then_some(quoted);
                    item.insert_text_format = None;
                }
            }
            NewField::VariableField { .. } => {
                scopes.push(&mut items, Some(right), &mut flt);
                let names = readable_variables(ruleset, info);
                for v in flt.admit_best(CompletionItemKind::CONSTANT, names, &items) {
                    push(
                        v.into_owned(),
                        CompletionItemKind::CONSTANT,
                        Some("variable".to_string()),
                        None,
                        None,
                        &mut items,
                    );
                }
            }
            NewField::ValueField(ValueType::MathExpr) => {
                scopes.push(&mut items, Some(right), &mut flt);
                let names = readable_variables(ruleset, info);
                for v in flt.admit_best(CompletionItemKind::CONSTANT, names, &items) {
                    push(
                        v.into_owned(),
                        CompletionItemKind::CONSTANT,
                        Some("variable".to_string()),
                        None,
                        None,
                        &mut items,
                    );
                }
                let kind = CompletionItemKind::VARIABLE;
                let names = info.event_target_counts.keys().map(String::as_str);
                for label in flt.admit_best_affixed(kind, "event_target:", names, "", &items) {
                    push(
                        label.into_owned(),
                        kind,
                        Some("event target".to_string()),
                        None,
                        None,
                        &mut items,
                    );
                }
            }
            NewField::IgnoreField(inner) => {
                let nested_rules = vec![(
                    RuleType::LeafValueRule {
                        right: (**inner).clone(),
                    },
                    cwtools_rules::rules_types::Options::default(),
                )];
                // Uncapped: the nested list cannot see the labels already in `items`.
                let (nested, nested_dropped) = value_completions_with(
                    &nested_rules,
                    ruleset,
                    info,
                    registry,
                    language,
                    sets,
                    current_scope,
                    BuildFilter::uncapped(flt.typed),
                );
                flt.dropped += nested_dropped;
                items.extend(nested);
            }
            NewField::SingleAliasField(_)
            | NewField::ScalarField
            | NewField::ValueField(
                ValueType::Float { .. }
                | ValueType::Int { .. }
                | ValueType::Percent
                | ValueType::Date
                | ValueType::DateTime
                | ValueType::Ck2Dna
                | ValueType::Ck2DnaProperty
                | ValueType::IrFamilyName
                | ValueType::StlNameFormat(_),
            )
            | NewField::MarkerField(_)
            | NewField::IgnoreMarkerField => {}
        }
        if opts.value_required_quotes {
            quote_values(&mut items[start..]);
        }
        if takes_a_number(right) {
            items.extend_from_slice(sets.constants);
        }
    }

    let mut final_seen = HashSet::new();
    items.retain(|item| flt.keeps(&item.label) && final_seen.insert(item.label.clone()));
    (items, flt.dropped())
}

/// The keys of the blocks around `cursor`, outermost first. `None` where a value is due, so
/// that no block can start.
fn keys_around(file: &ParsedFile, table: &StringTable, cursor: (u32, u16)) -> Option<Vec<String>> {
    let at = |pos: SourcePos| (pos.line, pos.col);
    let mut keys = Vec::new();
    let mut children = &file.root_children[..];
    while let Some((leaf, key)) = children.iter().rev().find_map(|child| {
        let Child::Leaf(idx) = child else { return None };
        let leaf = &file.arena.leaves[*idx as usize];
        let (line, col) = at(leaf.pos.start);
        if cursor <= (line, col) || at(leaf.value_pos.end) < cursor {
            return None;
        }
        let key = table.get_string(leaf.key.normal)?;
        let past_key = (line, col + key.chars().count() as u16) < cursor;
        past_key.then_some((leaf, key))
    }) {
        match &leaf.value {
            AstValue::Clause(nested) if at(leaf.value_pos.start) < cursor => {
                keys.push(key);
                children = nested;
            }
            _ => return None,
        }
    }
    Some(keys)
}

/// What can open a block at `cursor`, going by the types of the file. That is for where no rule
/// applies: at the outermost level, and in a word that only wraps the blocks of a type, such as
/// `characters = { ... }`. `None` when no type covers the file.
#[tracing::instrument(skip_all, fields(logical_path = %logical_path))]
pub(crate) fn root_type_snippets(
    ruleset: &RuleSet,
    info: &InfoService,
    table: &StringTable,
    file: &ParsedFile,
    logical_path: &str,
    cursor: (u32, u16),
    token: &str,
) -> Option<(Vec<CompletionItem>, usize)> {
    let matches_path = cwtools_info::path_matcher(logical_path);
    let mut types = ruleset
        .types
        .iter()
        .filter(|td| matches_path(&td.path_options))
        .peekable();
    types.peek()?;
    let Some(around) = keys_around(file, table, cursor) else {
        return Some((Vec::new(), 0));
    };

    let mut items = Vec::new();
    let mut wrappers: Vec<&String> = Vec::new();
    let mut flt = BuildFilter::new(token);
    for td in types {
        let Some((passed, left)) = td.skip_root_key.split_at_checked(around.len()) else {
            continue;
        };
        if !passed
            .iter()
            .zip(&around)
            .all(|(skip, key)| skip_root_key_matches(skip, key))
        {
            continue;
        }
        match left.first() {
            None => push_type_openers(&mut items, ruleset, td),
            Some(SkipRootKey::SpecificKey(word)) => wrappers.push(word),
            Some(SkipRootKey::MultipleKeys(words, MatchKind::Equals)) => wrappers.extend(words),
            // The block around decisions has the name of their category.
            Some(SkipRootKey::AnyKey) if td.name == "decision" => {
                let style = TypeInstanceStyle::NodeKey;
                push_type_instances(&mut items, info, "decision_category", style, &mut flt);
            }
            Some(SkipRootKey::AnyKey | SkipRootKey::MultipleKeys(..)) => {}
        }
    }
    for word in wrappers {
        items.push(opener_item(word, format!("{word} = {{\n\t$0\n}}"), None));
    }

    let mut seen = HashSet::new();
    items.retain(|item| seen.insert(item.label.clone()));
    Some((items, flt.dropped()))
}

/// The words that open a block of `td`, each with the fields such a block needs.
fn push_type_openers(items: &mut Vec<CompletionItem>, ruleset: &RuleSet, td: &TypeDefinition) {
    // A whole file is one instance, or the type only picks blocks of another type.
    if td.type_per_file || td.name_prefix.is_some() {
        return;
    }
    let rules = ruleset
        .root_rules
        .iter()
        .find_map(|root| match root {
            RootRule::TypeRule(name, (RuleType::NodeRule { rules, .. }, _)) if *name == td.name => {
                Some(&rules[..])
            }
            _ => None,
        })
        .unwrap_or_default();
    let detail = || Some(format!("type {} instance", td.name));

    let words = match &td.type_key_filter {
        Some((keys, false)) => keys.clone(),
        _ => td
            .subtypes
            .iter()
            .flat_map(|subtype| subtype.type_key_filter.iter().cloned())
            .collect(),
    };
    for word in &words {
        let snippet = generate_node_snippet(word, rules, ruleset);
        items.push(opener_item(word, snippet, detail()));
    }
    if matches!(td.type_key_filter, Some((_, false))) {
        return;
    }
    if td.name_field.is_none() {
        // The key is the name of the new instance.
        let snippet = generate_named_snippet(&td.name, rules, ruleset);
        items.push(opener_item(&td.name, snippet, detail()));
    } else if words.is_empty() {
        let snippet = generate_node_snippet(&td.name, rules, ruleset);
        items.push(opener_item(&td.name, snippet, detail()));
    }
}

fn opener_item(word: &str, snippet: String, detail: Option<String>) -> CompletionItem {
    CompletionItem {
        label: word.to_string(),
        kind: Some(CompletionItemKind::STRUCT),
        detail,
        insert_text: Some(snippet),
        insert_text_format: Some(InsertTextFormat::SNIPPET),
        sort_text: Some(format!("0_{word}")),
        ..Default::default()
    }
}

#[cfg(test)]
mod resolve_data_tests {

    use std::sync::Arc;

    use crate::completion::prepare_context_items;
    use cwtools_rules::rules_types::{EnumDefinition, Options};

    use super::*;

    #[test]
    fn label_details_describe_origin_from_resolve_data() {
        let mut items = vec![
            CompletionItem {
                label: "MY_FOCUS".to_string(),
                data: ResolveData::Type {
                    t: "focus".to_string(),
                }
                .into_value(),
                ..Default::default()
            },
            CompletionItem {
                label: "army".to_string(),
                data: ResolveData::Enum {
                    id: "stat".to_string(),
                }
                .into_value(),
                ..Default::default()
            },
            CompletionItem {
                label: "add_political_power".to_string(),
                data: ResolveData::Alias {
                    cat: "effect".to_string(),
                    name: "add_political_power".to_string(),
                }
                .into_value(),
                ..Default::default()
            },
            CompletionItem {
                label: "plain".to_string(),
                ..Default::default()
            },
        ];
        apply_label_details(&mut items);
        let desc = |i: usize| {
            items[i]
                .label_details
                .as_ref()
                .and_then(|d| d.description.as_deref())
        };
        assert_eq!(desc(0), Some("focus"));
        assert_eq!(desc(1), Some("enum stat"));
        assert_eq!(desc(2), Some("effect"));
        assert!(items[3].label_details.is_none());
    }

    #[test]
    fn alias_item_defers_documentation() {
        let mut rs = RuleSet::new();
        rs.aliases.push((
            "effect:add_political_power".to_string(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("alias[effect:add_political_power]".to_string()),
                    right: NewField::ScalarField,
                },
                Options {
                    description: Some("Adds political power to the country.".to_string()),
                    ..Options::default()
                },
            ),
        ));
        rs.reindex();
        let info = InfoService::new();
        let rules = vec![(
            RuleType::LeafRule {
                left: NewField::AliasField("effect".to_string()),
                right: NewField::AliasField("effect".to_string()),
            },
            Options::default(),
        )];
        let items = completions_from_rules(
            &rules,
            &rs,
            &info,
            "hoi4",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;
        let item = items
            .iter()
            .find(|i| i.label == "add_political_power")
            .expect("'add_political_power' item");
        assert!(
            item.documentation.is_none(),
            "documentation must be deferred out of the built item, got: {:?}",
            item.documentation
        );
        assert_eq!(
            item.data,
            Some(serde_json::Value::String(
                "alias:effect:add_political_power".to_string()
            ))
        );
        assert_eq!(
            alias_documentation(&rs, "effect", "add_political_power").as_deref(),
            Some("Adds political power to the country.")
        );
    }

    #[test]
    fn alias_item_without_description_carries_no_data() {
        let mut rs = RuleSet::new();
        rs.aliases.push((
            "effect:add_political_power".to_string(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("alias[effect:add_political_power]".to_string()),
                    right: NewField::ScalarField,
                },
                Options::default(),
            ),
        ));
        rs.reindex();
        let info = InfoService::new();
        let rules = vec![(
            RuleType::LeafRule {
                left: NewField::AliasField("effect".to_string()),
                right: NewField::AliasField("effect".to_string()),
            },
            Options::default(),
        )];
        let items = completions_from_rules(
            &rules,
            &rs,
            &info,
            "hoi4",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;
        let item = items
            .iter()
            .find(|i| i.label == "add_political_power")
            .expect("'add_political_power' item");
        assert!(
            item.data.is_none(),
            "a doc-less alias must carry no data, got: {:?}",
            item.data
        );
    }

    #[test]
    fn alias_completion_uses_category_index_and_filters_before_snippets() {
        let mut rs = RuleSet::new();
        for (name, required_scopes) in [
            ("effect:focus_power", vec!["state"]),
            ("effect:other", vec![]),
            ("unused:focus_noise", vec![]),
            ("effect:focus_power", vec!["country"]),
        ] {
            rs.aliases.push((
                name.to_string(),
                (
                    RuleType::LeafRule {
                        left: NewField::SpecificField(format!("alias[{name}]")),
                        right: NewField::ScalarField,
                    },
                    Options {
                        required_scopes: required_scopes.into_iter().map(str::to_string).collect(),
                        ..Options::default()
                    },
                ),
            ));
        }
        rs.reindex();
        let registry = ScopeRegistry::from_config(
            &[cwtools_game::scope_registry::ScopeInput {
                name: "Country".to_string(),
                aliases: vec!["country".to_string()],
                is_subscope_of: Vec::new(),
            }],
            &[],
            cwtools_game::constants::Game::Stellaris,
        );
        let country = registry.id_of("country").unwrap();
        let rule = vec![(
            RuleType::LeafRule {
                left: NewField::AliasField("effect".to_string()),
                right: NewField::AliasField("effect".to_string()),
            },
            Options::default(),
        )];
        let (items, dropped) = completions_from_rules(
            &rule,
            &rs,
            &InfoService::new(),
            "hoi4",
            &HashSet::new(),
            &Default::default(),
            Some(&registry),
            Some(country),
            "focus",
        );
        assert_eq!(
            items
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            ["focus_power"]
        );
        assert!(items[0].insert_text.is_some());
        assert_eq!(items[0].sort_text.as_deref(), Some("0_focus_power"));
        assert_eq!(dropped, 1);
        let (items, incomplete, strategy) = prepare_context_items(
            items,
            dropped,
            "focus",
            true,
            super::super::CONTEXT_COMPLETE_THRESHOLD,
            super::super::CONTEXT_CAP,
        );
        assert!(incomplete);
        assert_eq!(strategy, "filtered");
        assert_eq!(items.len(), 1);
        assert_eq!(rs.alias_categories()["effect"].plain_alias_indices.len(), 3);
    }

    #[test]
    fn filter_admits_concatenated_parts_like_the_allocated_label() {
        for (parts, token) in [
            (&["event_target:", "Leader"] as &[&str], "event_le"),
            (&["tag_", "München", "_done"], "tag_mün"),
            (&["prefix", "suffix"], "xqz"),
            (&["plain"], ""),
        ] {
            let label = parts.concat();
            let expected = super::super::subsequence_match(&label, token);
            assert_eq!(BuildFilter::new(token).matches_parts(parts), expected);
        }

        let mut filter = BuildFilter::new("match");
        assert!(!filter.admit_parts(&["unrelated", "name"]));
        assert_eq!(filter.dropped(), 1);
        assert!(filter.admit_parts(&["pre", "MATCH"]));
        assert_eq!(filter.dropped(), 1);
    }

    #[test]
    fn no_match_filtering_does_not_store_large_candidate_universes() {
        const CANDIDATES: usize = 10_000;
        let mut index = cwtools_info::FileIndex::new();
        index.add_paths(
            (0..CANDIDATES)
                .map(|i| format!("common/ships/ship_{i:05}.txt"))
                .chain((0..CANDIDATES).map(|i| format!("gfx/interface/icons/icon_{i:05}.dds"))),
        );

        let mut filepath_filter = BuildFilter::new("no_such_candidate");
        let paths = filepath_values(
            &index,
            Some("common/ships"),
            Some("txt"),
            &mut filepath_filter,
        );
        assert!(paths.is_empty());
        assert_eq!(
            paths.capacity(),
            0,
            "unmatched paths should not allocate a candidate buffer"
        );
        assert_eq!(filepath_filter.dropped(), CANDIDATES);

        let mut icon_filter = BuildFilter::new("no_such_candidate");
        let icons = icon_values(&index, "gfx/interface/icons", &mut icon_filter);
        assert!(icons.is_empty());
        assert_eq!(
            icons.capacity(),
            0,
            "unmatched icons should not allocate a candidate buffer"
        );
        assert_eq!(icon_filter.dropped(), CANDIDATES);

        let mut ruleset = RuleSet::new();
        ruleset.enums.push(EnumDefinition {
            key: "large".to_string(),
            description: String::new(),
            values: (0..CANDIDATES)
                .map(|i| format!("enum_value_{i:05}"))
                .collect(),
        });
        ruleset.reindex();
        let info = InfoService::new();
        let mut enum_filter = BuildFilter::new("no_such_candidate");
        let mut enum_cache = HashMap::new();
        let values =
            all_enum_values_cached(&mut enum_cache, &ruleset, &info, "large", &mut enum_filter);
        assert!(values.is_empty());
        assert_eq!(enum_cache["large"].capacity(), 0);
        assert_eq!(enum_filter.dropped(), CANDIDATES);
    }

    #[test]
    fn alias_value_items_insert_bare_values() {
        let mut rs = RuleSet::new();
        rs.aliases.push((
            "modifier:build cost".to_string(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("alias[modifier:build cost]".to_string()),
                    right: NewField::ScalarField,
                },
                Options::default(),
            ),
        ));
        rs.reindex();
        let info = InfoService::new();
        for right in [
            NewField::AliasField("modifier".to_string()),
            NewField::AliasValueKeysField("modifier".to_string()),
        ] {
            let rules = vec![(RuleType::LeafValueRule { right }, Options::default())];
            let items = value_completions(
                &rules,
                &rs,
                &info,
                None,
                "hoi4",
                ValueCompletionSets {
                    modifier_keys: &HashSet::new(),
                    modifier_scopes: &Default::default(),
                    loc_keys: &HashSet::new(),
                    constants: &[],
                },
                None,
                "",
            )
            .0;
            let item = items
                .iter()
                .find(|item| item.label == "build cost")
                .expect("alias value");
            assert_eq!(item.insert_text.as_deref(), Some("\"build cost\""));
            assert_eq!(item.insert_text_format, None);
        }
    }

    #[test]
    fn localisation_values_use_the_localisation_index() {
        let rs = RuleSet::new();
        let info = InfoService::new();
        let rules = vec![(
            RuleType::LeafValueRule {
                right: NewField::LocalisationField {
                    synced: false,
                    is_inline: false,
                },
            },
            Options::default(),
        )];
        let loc_keys = HashSet::from(["known_key".to_string()]);
        let items = value_completions(
            &rules,
            &rs,
            &info,
            None,
            "hoi4",
            ValueCompletionSets {
                modifier_keys: &HashSet::new(),
                modifier_scopes: &Default::default(),
                loc_keys: &loc_keys,
                constants: &[],
            },
            None,
            "",
        )
        .0;
        assert!(items.iter().any(|item| item.label == "known_key"));
        assert!(value_rules_need_loc_keys(&rules));
    }

    #[test]
    fn localisation_token_filter_preserves_incomplete_signal() {
        let rules = vec![(
            RuleType::LeafValueRule {
                right: NewField::LocalisationField {
                    synced: false,
                    is_inline: false,
                },
            },
            Options::default(),
        )];
        let loc_keys = HashSet::from(["focus_name".to_string(), "unrelated_name".to_string()]);
        let (items, dropped) = value_completions(
            &rules,
            &RuleSet::new(),
            &InfoService::new(),
            None,
            "hoi4",
            ValueCompletionSets {
                modifier_keys: &HashSet::new(),
                modifier_scopes: &Default::default(),
                loc_keys: &loc_keys,
                constants: &[],
            },
            None,
            "focus",
        );
        assert_eq!(
            items
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            ["focus_name"]
        );
        assert_eq!(dropped, 1);
        let (_, incomplete, strategy) = prepare_context_items(
            items,
            dropped,
            "focus",
            true,
            super::super::CONTEXT_COMPLETE_THRESHOLD,
            super::super::CONTEXT_CAP,
        );
        assert!(incomplete);
        assert_eq!(strategy, "filtered");
    }

    #[test]
    fn literal_value_completion_quotes_the_inserted_value() {
        let (items, dropped) = field_value_items(
            NewField::SpecificField("build cost".into()),
            &RuleSet::new(),
            &InfoService::new(),
            "",
        );
        assert_completion_items(
            &items,
            &[(
                "build cost",
                CompletionItemKind::VALUE,
                Some("\"build cost\""),
            )],
        );
        assert_eq!(items[0].detail.as_deref(), Some("literal"));
        assert_eq!(dropped, 0);
    }

    #[test]
    fn complex_type_value_completion_preserves_prefix_and_suffix() {
        let mut info = InfoService::new();
        merge_one_instance(&mut info, "focus", "alpha");
        let field = NewField::TypeField(TypeType::Complex {
            prefix: "tag_".into(),
            name: "focus".into(),
            suffix: "_done".into(),
        });
        let (items, dropped) = field_value_items(field.clone(), &RuleSet::new(), &info, "tag_");
        assert_completion_items(
            &items,
            &[("tag_alpha_done", CompletionItemKind::REFERENCE, None)],
        );
        assert_eq!(items[0].detail.as_deref(), Some("focus instance"));
        assert_eq!(dropped, 0);
        let (items, dropped) = field_value_items(field, &RuleSet::new(), &info, "missing");
        assert!(items.is_empty());
        assert_eq!(dropped, 1);
    }

    #[test]
    fn copied_equipment_names_are_completed_like_declared_ones() {
        let mut info = InfoService::new();
        merge_one_instance(&mut info, "equipment", "tank_chassis_1");
        let copy = cwtools_info::DuplicateArchetype {
            type_name: "equipment".into(),
            name: "flame_tank_chassis".into(),
            source: "tank_chassis".into(),
            location: cwtools_info::SourceLocation {
                line: 1,
                col: 0,
                end: (1, 0),
            },
        };
        let derived = cwtools_info::DerivedNames {
            duplicates: vec![copy],
            ..Default::default()
        };
        Arc::make_mut(&mut info.type_index).merge_derived("file:///copies.txt", derived);
        let rules = RuleSet::new();
        let kind = CompletionItemKind::REFERENCE;

        let simple = NewField::TypeField(TypeType::Simple("equipment".into()));
        let (items, _) = field_value_items(simple, &rules, &info, "flame");
        assert_completion_items(&items, &[("flame_tank_chassis_1", kind, None)]);

        let complex = NewField::TypeField(TypeType::Complex {
            prefix: "GFX_".into(),
            name: "equipment".into(),
            suffix: "_medium".into(),
        });
        let (items, _) = field_value_items(complex, &rules, &info, "GFX_flame");
        assert_completion_items(&items, &[("GFX_flame_tank_chassis_1_medium", kind, None)]);

        let mut keys = Vec::new();
        let style = TypeInstanceStyle::Reference;
        let mut filter = BuildFilter::new("flame");
        push_type_instances(&mut keys, &info, "equipment", style, &mut filter);
        assert_completion_items(&keys, &[("flame_tank_chassis_1", kind, None)]);
        let detail = type_instance_detail(None, &info, "equipment", "flame_tank_chassis_1");
        assert_eq!(detail.as_deref(), Some("equipment instance"));
    }

    #[test]
    fn filepath_value_completion_quotes_and_filters_paths() {
        let (_root, info) = file_completion_info(&[
            "common/ships/alpha.txt",
            "common/ships/with space.TXT",
            "common/shipyard/wrong.txt",
        ]);
        let field = NewField::FilepathField {
            prefix: Some("common/ships/".into()),
            extension: Some(".txt".into()),
        };
        let (items, dropped) = field_value_items(field.clone(), &RuleSet::new(), &info, "");
        assert_completion_items(
            &items,
            &[
                ("alpha", CompletionItemKind::FILE, None),
                (
                    "with space",
                    CompletionItemKind::FILE,
                    Some("\"with space\""),
                ),
            ],
        );
        assert!(
            items
                .iter()
                .all(|item| item.detail.as_deref() == Some("file path"))
        );
        assert_eq!(dropped, 0);
        let (items, dropped) = field_value_items(field, &RuleSet::new(), &info, "alpha");
        assert_completion_items(&items, &[("alpha", CompletionItemKind::FILE, None)]);
        assert_eq!(dropped, 1);
    }

    #[test]
    fn icon_value_completion_deduplicates_stems_and_quotes_spaces() {
        let (_root, info) = file_completion_info(&[
            "gfx/interface/icons/alpha.dds",
            "gfx/interface/icons/alpha.png",
            "gfx/interface/icons/with space.tga",
            "gfx/interface/iconography/wrong.dds",
        ]);
        let field = NewField::IconField("gfx\\interface\\icons\\".into());
        let (items, dropped) = field_value_items(field.clone(), &RuleSet::new(), &info, "");
        assert_completion_items(
            &items,
            &[
                ("alpha", CompletionItemKind::FILE, None),
                (
                    "with space",
                    CompletionItemKind::FILE,
                    Some("\"with space\""),
                ),
            ],
        );
        assert!(
            items
                .iter()
                .all(|item| item.detail.as_deref() == Some("icon"))
        );
        assert_eq!(dropped, 0);
        let (items, dropped) = field_value_items(field, &RuleSet::new(), &info, "alpha");
        assert_completion_items(&items, &[("alpha", CompletionItemKind::FILE, None)]);
        assert_eq!(dropped, 1);
    }

    #[test]
    fn bool_value_completion_returns_plain_keywords() {
        let (items, dropped) = field_value_items(
            NewField::ValueField(ValueType::Bool),
            &RuleSet::new(),
            &InfoService::new(),
            "",
        );
        assert_completion_items(
            &items,
            &[
                ("yes", CompletionItemKind::KEYWORD, None),
                ("no", CompletionItemKind::KEYWORD, None),
            ],
        );
        assert!(
            items
                .iter()
                .all(|item| item.detail.as_deref() == Some("bool"))
        );
        assert_eq!(dropped, 0);
    }

    #[test]
    fn scope_value_completions_include_the_game_prelude() {
        for field in [
            NewField::ScopeField(vec!["country".into()]),
            NewField::ValueScopeField {
                is_int: false,
                min: 0.0,
                max: 100.0,
            },
            NewField::ValueScopeMarkerField {
                is_int: true,
                min: 0.0,
                max: 100.0,
            },
        ] {
            let (items, dropped) =
                field_value_items(field, &RuleSet::new(), &InfoService::new(), "");
            assert_completion_items(
                &items,
                &[
                    ("THIS", CompletionItemKind::VALUE, None),
                    ("ROOT", CompletionItemKind::VALUE, None),
                    ("PREV", CompletionItemKind::VALUE, None),
                    ("FROM", CompletionItemKind::VALUE, None),
                ],
            );
            assert!(
                items
                    .iter()
                    .all(|item| item.detail.as_deref() == Some("scope"))
            );
            // `ROOT.` is not at its end, so the editor has to ask again.
            assert!(dropped > 0);
        }
    }

    #[test]
    fn variable_value_completion_uses_and_filters_indexed_variables() {
        let mut info = InfoService::new();
        info.variable_counts.insert("score".into(), 1);
        info.variable_counts.insert("other".into(), 1);
        let field = NewField::VariableField {
            is_int: false,
            is_32bit: false,
            min: 0.0,
            max: 100.0,
        };
        let (items, dropped) = field_value_items(field, &RuleSet::new(), &info, "score");
        let score = ("score", CompletionItemKind::CONSTANT, None);
        assert_completion_items(&items, &with_scope_words(&[score]));
        // `ROOT.score` starts with a scope.
        assert_eq!(detail_of(&items, "ROOT"), "scope");
        assert_eq!(detail_of(&items, "score"), "variable");
        assert!(dropped > 0);
    }

    #[test]
    fn the_games_own_variables_are_offered_where_one_is_read() {
        let mut info = InfoService::new();
        info.variable_counts.insert("score".into(), 1);
        let mut ruleset = RuleSet::new();
        let built_in = ["political_power", "opinion@enum[tags]", "sabotaged_<oil>"];
        ruleset
            .values
            .insert("variable".into(), built_in.map(String::from).to_vec());
        let variable = |set: bool| match set {
            true => NewField::VariableSetField("variable".into()),
            false => NewField::VariableGetField("variable".into()),
        };
        let own = |label| (label, CompletionItemKind::CONSTANT, None);
        let (items, _) = field_value_items(variable(false), &ruleset, &info, "");
        let readable = ["score", "political_power", "opinion@", "sabotaged_"].map(own);
        assert_completion_items(&items, &with_scope_words(&readable));
        let (items, _) = field_value_items(variable(true), &ruleset, &info, "");
        assert_completion_items(&items, &with_scope_words(&[own("score")]));
    }

    #[test]
    fn the_names_of_a_value_set_are_offered_as_keys() {
        let mut info = InfoService::new();
        info.variable_counts.insert("ROOT.score".into(), 1);
        let mut ruleset = RuleSet::new();
        ruleset.values.insert("flag".into(), vec!["a_flag".into()]);
        let keys = |rule| {
            let (items, dropped) = rule_key_items(rule, &ruleset, &info, "");
            // `a_flag@` goes on, so the editor has to ask again.
            assert!(dropped > 0);
            items
        };
        let constant = CompletionItemKind::CONSTANT;

        for left in [
            NewField::VariableGetField("variable".into()),
            NewField::VariableSetField("variable".into()),
        ] {
            let items = keys(RuleType::LeafRule {
                left,
                right: NewField::ScalarField,
            });
            assert_completion_items(&items, &with_scope_words(&[("score", constant, None)]));
        }
        let items = keys(RuleType::NodeRule {
            left: NewField::VariableGetField("variable".into()),
            rules: Arc::default(),
        });
        let score = ("score", constant, Some("score = {\n\t$0\n}"));
        assert_completion_items(&items, &with_scope_words(&[score]));
        let items = keys(RuleType::LeafRule {
            left: NewField::VariableGetField("flag".into()),
            right: NewField::ScalarField,
        });
        assert_completion_items(&items, &[("a_flag", constant, None)]);
    }

    #[test]
    fn math_value_completion_includes_prefixed_event_targets() {
        let mut info = InfoService::new();
        info.variable_counts.insert("score".into(), 1);
        info.event_target_counts.insert("leader".into(), 1);
        let complete = |token| {
            let field = NewField::ValueField(ValueType::MathExpr);
            field_value_items(field, &RuleSet::new(), &info, token).0
        };
        let score = ("score", CompletionItemKind::CONSTANT, None);
        let leader = ("event_target:leader", CompletionItemKind::VARIABLE, None);
        assert_completion_items(&complete(""), &with_scope_words(&[score, leader]));
        assert_eq!(
            detail_of(&complete(""), "event_target:leader"),
            "event target"
        );
        let leader = ("event_target:leader", CompletionItemKind::REFERENCE, None);
        assert_completion_items(&complete("event_target:le"), &[leader]);
        assert_completion_items(&complete("score"), &with_scope_words(&[score]));
    }

    #[test]
    fn ignore_value_completion_preserves_nested_items_and_drop_counts() {
        let mut info = InfoService::new();
        merge_one_instance(&mut info, "focus", "alpha");
        let field = NewField::IgnoreField(Box::new(NewField::TypeField(TypeType::Simple(
            "focus".into(),
        ))));
        let (items, dropped) = field_value_items(field.clone(), &RuleSet::new(), &info, "alpha");
        assert_completion_items(&items, &[("alpha", CompletionItemKind::REFERENCE, None)]);
        assert_eq!(items[0].data, Some(serde_json::json!("type:focus")));
        assert_eq!(dropped, 0);
        let (items, dropped) = field_value_items(field, &RuleSet::new(), &info, "missing");
        assert!(items.is_empty());
        assert_eq!(dropped, 1);
    }

    #[test]
    fn enum_keyed_node_completions_include_block_snippets() {
        let mut ruleset = RuleSet::new();
        ruleset.enums.push(EnumDefinition {
            key: "unit".into(),
            description: String::new(),
            values: vec!["army".into(), "navy".into()],
        });
        ruleset.reindex();
        let rule = RuleType::NodeRule {
            left: NewField::ValueField(ValueType::Enum("unit".into())),
            rules: Vec::new().into(),
        };
        let (items, dropped) = rule_key_items(rule, &ruleset, &InfoService::new(), "army");
        assert_completion_items(
            &items,
            &[(
                "army",
                CompletionItemKind::STRUCT,
                Some("army = {\n\t$0\n}"),
            )],
        );
        assert_eq!(items[0].insert_text_format, Some(InsertTextFormat::SNIPPET));
        assert_eq!(items[0].data, Some(serde_json::json!("enum:unit")));
        assert_eq!(dropped, 1);
    }

    #[test]
    fn scope_key_completions_include_the_game_prelude() {
        let rule = RuleType::LeafValueRule {
            right: NewField::ScopeField(vec!["country".into()]),
        };
        let (items, dropped) = rule_key_items(rule, &RuleSet::new(), &InfoService::new(), "");
        assert_completion_items(
            &items,
            &[
                ("THIS", CompletionItemKind::VALUE, None),
                ("ROOT", CompletionItemKind::VALUE, None),
                ("PREV", CompletionItemKind::VALUE, None),
                ("FROM", CompletionItemKind::VALUE, None),
            ],
        );
        assert!(
            items
                .iter()
                .all(|item| item.detail.as_deref() == Some("scope"))
        );
        assert!(dropped > 0);
    }

    #[test]
    fn bool_leaf_key_completions_are_plain_keywords() {
        let rule = RuleType::LeafValueRule {
            right: NewField::ValueField(ValueType::Bool),
        };
        let (items, dropped) = rule_key_items(rule, &RuleSet::new(), &InfoService::new(), "");
        assert_completion_items(
            &items,
            &[
                ("yes", CompletionItemKind::KEYWORD, None),
                ("no", CompletionItemKind::KEYWORD, None),
            ],
        );
        assert!(
            items
                .iter()
                .all(|item| item.detail.as_deref() == Some("bool"))
        );
        assert!(items.iter().all(|item| item.insert_text_format.is_none()));
        assert_eq!(dropped, 0);
    }

    #[test]
    fn named_groups_filter_value_and_bare_completions_but_not_explicit_any() {
        use cwtools_game::constants::Game;
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        use cwtools_string_table::string_table::StringTable;

        let table = StringTable::new();
        let ast = parse_string(
            r#"scopes = {
                planet = { aliases = { planet } }
                ship = { aliases = { ship } }
                country = { aliases = { country } }
            }
            links = {
                to_planet = { output_scope = planet input_scopes = country }
                to_country = { output_scope = country input_scopes = country }
            }
            scope_groups = { objects = { planet ship } malformed = { planet typo } }"#,
            &table,
        );
        let rs = ast_to_ruleset(&ast, &table);
        let reg = ScopeRegistry::from_config(&rs.scope_inputs, &rs.link_inputs, Game::Stellaris);
        let info = InfoService::new();
        for (field, known_group, unrestricted) in [
            (NewField::ScopeGroupField("objects".into()), true, false),
            (NewField::ScopeGroupField("missing".into()), false, false),
            (NewField::ScopeGroupField("malformed".into()), false, false),
            (NewField::ScopeField(vec!["planet".into()]), true, false),
            (NewField::ScopeField(vec!["any".into()]), false, true),
        ] {
            let rules = [(RuleType::LeafValueRule { right: field }, Options::default())];
            let (at_value, _) = value_completions(
                &rules,
                &rs,
                &info,
                Some(&reg),
                "stellaris",
                ValueCompletionSets {
                    modifier_keys: &HashSet::new(),
                    modifier_scopes: &HashMap::new(),
                    loc_keys: &HashSet::new(),
                    constants: &[],
                },
                None,
                "",
            );
            let (at_key, _) = completions_from_rules(
                &rules,
                &rs,
                &info,
                "stellaris",
                &HashSet::new(),
                &HashMap::new(),
                Some(&reg),
                None,
                "",
            );
            for items in [at_value, at_key] {
                let has = |label: &str| items.iter().any(|item| item.label == label);
                for label in ["to_planet", "root"] {
                    assert_eq!(
                        has(label),
                        known_group || unrestricted,
                        "{label}: {items:?}"
                    );
                }
                assert_eq!(has("to_country"), unrestricted, "to_country: {items:?}");
                // A scope type's own name is not a value a script can write.
                for label in ["planet", "ship", "country"] {
                    assert!(!has(label), "{label}: {items:?}");
                }
            }
        }
    }

    fn field_value_items(
        field: NewField,
        ruleset: &RuleSet,
        info: &InfoService,
        token: &str,
    ) -> (Vec<CompletionItem>, usize) {
        let rules = [(
            RuleType::LeafRule {
                left: NewField::SpecificField("field".into()),
                right: field,
            },
            Options::default(),
        )];
        value_completions(
            &rules,
            ruleset,
            info,
            None,
            "hoi4",
            ValueCompletionSets {
                modifier_keys: &HashSet::new(),
                modifier_scopes: &HashMap::new(),
                loc_keys: &HashSet::new(),
                constants: &[],
            },
            None,
            token,
        )
    }

    fn rule_key_items(
        rule: RuleType,
        ruleset: &RuleSet,
        info: &InfoService,
        token: &str,
    ) -> (Vec<CompletionItem>, usize) {
        completions_from_rules(
            &[(rule, Options::default())],
            ruleset,
            info,
            "hoi4",
            &HashSet::new(),
            &HashMap::new(),
            None,
            None,
            token,
        )
    }

    type Expected<'a> = (&'a str, CompletionItemKind, Option<&'a str>);

    /// `expected`, and the words that can stand before the name of a variable.
    fn with_scope_words<'a>(expected: &[Expected<'a>]) -> Vec<Expected<'a>> {
        let words = ["THIS", "ROOT", "PREV", "FROM"];
        let mut all = expected.to_vec();
        all.extend(words.map(|word| (word, CompletionItemKind::VALUE, None)));
        all
    }

    fn detail_of<'a>(items: &'a [CompletionItem], label: &str) -> &'a str {
        let item = items.iter().find(|item| item.label == label);
        item.and_then(|item| item.detail.as_deref()).unwrap()
    }

    fn assert_completion_items(items: &[CompletionItem], expected: &[Expected]) {
        let mut actual: Vec<_> = items
            .iter()
            .map(|item| {
                (
                    item.label.as_str(),
                    item.kind.expect("completion kind"),
                    item.insert_text.as_deref(),
                )
            })
            .collect();
        actual.sort_by_key(|item| item.0);
        let mut expected = expected.to_vec();
        expected.sort_by_key(|item| item.0);
        assert_eq!(actual, expected);
    }

    fn file_completion_info(paths: &[&str]) -> (tempfile::TempDir, InfoService) {
        let root = tempfile::tempdir().unwrap();
        for path in paths {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let mut info = InfoService::new();
        Arc::make_mut(&mut info.type_index)
            .file_index
            .add_root(root.path());
        (root, info)
    }

    #[test]
    fn filepath_and_icon_values_follow_validation_shapes() {
        let root = tempfile::tempdir().unwrap();
        for path in [
            "common/ships/alpha.txt",
            "common/ships/nested/beta.TXT",
            "common/ships/with space.txt",
            "common/shipyard/not-a-ship.txt",
            "gfx/interface/icons/alpha.dds",
            "gfx/interface/icons/alpha.png",
            "gfx/interface/icons/nested/beta.tga",
            "gfx/interface/iconography/wrong.dds",
        ] {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let mut index = cwtools_info::FileIndex::new();
        index.add_root(root.path());
        let mut file_filter = BuildFilter::new("");

        assert_eq!(
            filepath_values(
                &index,
                Some("common/ships/"),
                Some(".txt"),
                &mut file_filter,
            ),
            vec!["alpha", "nested/beta", "with space"]
        );
        assert_eq!(file_filter.dropped(), 0);
        let mut icon_filter = BuildFilter::new("");
        assert_eq!(
            icon_values(&index, "gfx\\interface\\icons\\", &mut icon_filter),
            vec!["alpha", "nested/beta"]
        );
        assert_eq!(icon_filter.dropped(), 0);
    }

    #[test]
    fn type_instance_item_defers_detail() {
        let mut info = InfoService::new();
        let mut per_type: HashMap<String, Vec<cwtools_info::TypeInstance>> = HashMap::new();
        per_type.insert(
            "state".to_string(),
            vec![cwtools_info::TypeInstance {
                name: "STATE_1".to_string(),
                location: cwtools_info::SourceLocation {
                    line: 1,
                    col: 0,
                    end: (1, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            }],
        );
        Arc::make_mut(&mut info.type_index).merge("file:///states/s.txt", per_type);

        let mut items = Vec::new();
        push_type_instances(
            &mut items,
            &info,
            "state",
            TypeInstanceStyle::Reference,
            &mut BuildFilter::new(""),
        );
        let item = items.first().expect("one item");
        assert!(
            item.detail.is_none(),
            "detail must be deferred out of the built item, got: {:?}",
            item.detail
        );
        assert_eq!(
            item.data,
            Some(serde_json::Value::String("type:state".to_string()))
        );
        assert_eq!(
            type_instance_detail(None, &info, "state", "STATE_1").as_deref(),
            Some("state instance")
        );
    }

    #[test]
    fn a_variable_is_offered_without_the_scope_it_was_written_in() {
        for (written, offered) in [
            ("treasury", "treasury"),
            ("ROOT.treasury", "treasury"),
            ("event_target:home.treasury", "treasury"),
            ("CZE.fund^0", "fund^0"),
            ("global.EU_member", "global.EU_member"),
            ("Global.EU_member^0", "Global.EU_member^0"),
            ("popular_@ROOT.party", "popular_@ROOT.party"),
            ("slot^THIS.index", "slot^THIS.index"),
            ("[ROOT.GetTag]_opinion", "[ROOT.GetTag]_opinion"),
        ] {
            assert_eq!(unscoped(written), offered);
        }
    }

    /// `var = ROOT.` is indexed while its name is not typed yet.
    #[test]
    fn a_scope_without_a_name_is_not_offered() {
        let mut info = InfoService::new();
        for written in ["ROOT.", "ROOT.treasury"] {
            info.variable_counts.insert(written.to_string(), 1);
        }
        assert_eq!(variable_names(&info).collect::<Vec<_>>(), ["treasury"]);
    }

    fn merge_one_instance(info: &mut InfoService, key: &str, name: &str) {
        let mut per_type: HashMap<String, Vec<cwtools_info::TypeInstance>> = HashMap::new();
        per_type.insert(
            key.to_string(),
            vec![cwtools_info::TypeInstance {
                name: name.to_string(),
                location: cwtools_info::SourceLocation {
                    line: 1,
                    col: 0,
                    end: (1, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            }],
        );
        Arc::make_mut(&mut info.type_index).merge("file:///x.txt", per_type);
    }

    #[test]
    fn type_instance_detail_prefers_subtype_display_name() {
        let rs = crate::testing::ruleset_with_subtype("event", "country", Some("Country Event"));
        let mut info = InfoService::new();
        merge_one_instance(&mut info, "event.country", "my_event");

        assert_eq!(
            type_instance_detail(Some(&rs), &info, "event.country", "my_event").as_deref(),
            Some("event.Country Event instance")
        );
    }

    #[test]
    fn type_instance_detail_unchanged_without_display_name() {
        let rs = crate::testing::ruleset_with_subtype("event", "country", None);
        let mut info = InfoService::new();
        merge_one_instance(&mut info, "event.country", "my_event");

        assert_eq!(
            type_instance_detail(Some(&rs), &info, "event.country", "my_event").as_deref(),
            Some("event.country instance")
        );
    }

    #[test]
    fn enum_member_item_defers_detail() {
        let mut rs = RuleSet::new();
        rs.enums.push(EnumDefinition {
            key: "my_enum".to_string(),
            description: String::new(),
            values: vec!["alpha".to_string()],
        });
        rs.reindex();
        let info = InfoService::new();

        let mut items = Vec::new();
        let mut cache = HashMap::new();
        push_enum_leaf_values(
            &mut items,
            &mut cache,
            &rs,
            &info,
            "my_enum",
            &mut BuildFilter::new(""),
        );
        let item = items.first().expect("one item");
        assert!(
            item.detail.is_none(),
            "detail must be deferred out of the built item, got: {:?}",
            item.detail
        );
        assert_eq!(
            item.data,
            Some(serde_json::Value::String("enum:my_enum".to_string()))
        );
        assert_eq!(
            enum_member_detail(&rs, &info, "my_enum", "alpha").as_deref(),
            Some("enum my_enum")
        );
    }
}

/// Pruning before building must not change what a request answers: each case runs the builders
/// capped and uncapped over the same indexes and compares the answers.
#[cfg(test)]
mod cap_tests {
    use cwtools_game::constants::Game;
    use cwtools_game::scope_registry::{LinkInput, ScopeInput};
    use cwtools_rules::rules_types::{EnumDefinition, NewRule, Options};

    use super::*;
    use crate::completion::{
        CONTEXT_CAP, CONTEXT_COMPLETE_THRESHOLD, anchor_items, prepare_context_items,
    };

    /// What a request on a clean, current document answers from a builder's output.
    fn respond(
        (items, dropped): (Vec<CompletionItem>, usize),
        token: &str,
    ) -> (Vec<CompletionItem>, bool) {
        let (mut items, incomplete, _) = prepare_context_items(
            items,
            dropped,
            token,
            true,
            CONTEXT_COMPLETE_THRESHOLD,
            CONTEXT_CAP,
        );
        anchor_items(&mut items, Range::default());
        (items, incomplete)
    }

    /// Returns how many items the capped and uncapped builds produced.
    fn assert_same_answer(
        capped: (Vec<CompletionItem>, usize),
        whole: (Vec<CompletionItem>, usize),
        token: &str,
        case: &str,
    ) -> (usize, usize) {
        let built = (capped.0.len(), whole.0.len());
        let (got, got_incomplete) = respond(capped, token);
        let (want, want_incomplete) = respond(whole, token);
        let labels = |items: &[CompletionItem]| {
            items
                .iter()
                .map(|item| item.label.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&got), labels(&want), "{case}, token {token:?}");
        assert!(got == want, "item contents differ: {case}, token {token:?}");
        assert_eq!(got_incomplete, want_incomplete, "{case}, token {token:?}");
        built
    }

    fn info_with(flags: Vec<String>, types: Vec<(&str, Vec<String>)>) -> InfoService {
        let mut info = InfoService::new();
        let index = Arc::make_mut(&mut info.type_index);
        index
            .value_set_values
            .merge_file("file:///flags.txt", HashMap::from([("flag".into(), flags)]));
        let instance = |name| cwtools_info::TypeInstance {
            name,
            location: cwtools_info::SourceLocation {
                line: 1,
                col: 0,
                end: (1, 0),
            },
            primary_loc_key: None,
            required_loc_keys: Vec::new(),
        };
        let per_type = types
            .into_iter()
            .map(|(t, names)| (t.to_string(), names.into_iter().map(instance).collect()))
            .collect();
        index.merge("file:///types.txt", per_type);
        info
    }

    fn value_parity(
        rules: &[NewRule],
        ruleset: &RuleSet,
        info: &InfoService,
        token: &str,
    ) -> (usize, usize) {
        let modifier_keys = HashSet::new();
        let modifier_scopes = HashMap::new();
        let loc_keys = HashSet::new();
        let sets = ValueCompletionSets {
            modifier_keys: &modifier_keys,
            modifier_scopes: &modifier_scopes,
            loc_keys: &loc_keys,
            constants: &[],
        };
        assert_same_answer(
            value_completions(rules, ruleset, info, None, "hoi4", sets, None, token),
            value_completions_with(
                rules,
                ruleset,
                info,
                None,
                "hoi4",
                sets,
                None,
                BuildFilter::uncapped(token),
            ),
            token,
            &format!("{rules:?}"),
        )
    }

    fn value_rule(right: NewField) -> NewRule {
        (RuleType::LeafValueRule { right }, Options::default())
    }

    fn flag_set_field() -> NewField {
        NewField::VariableGetField("flag".into())
    }

    fn flag_set() -> NewRule {
        value_rule(flag_set_field())
    }

    const TOKENS: [&str; 8] = [
        "",
        "flag_00042",
        "flag_0",
        "FLAG_0",
        "fg9",
        "2",
        "zzz_none",
        "eff_",
    ];

    #[test]
    fn a_constant_shows_its_value() {
        let table = StringTable::new();
        let text = "@cap = 5\nidea = {\n\t@inner = 0.25\n}\n";
        let ast = cwtools_parser::parser::parse_string(text, &table);
        let items = constant_items(&ast, &table, &InfoService::new(), "hoi4");
        let values: Vec<_> = items
            .iter()
            .map(|item| (item.label.as_str(), item.detail.as_deref()))
            .collect();
        assert_eq!(values, [("@cap", Some("5")), ("@inner", Some("0.25"))]);
        // VS Code only matches from the start of a word, and `@` starts none.
        assert_eq!(items[0].filter_text.as_deref(), Some("@cap cap"));
    }

    #[test]
    fn value_set_answers_match_around_and_past_the_cap() {
        let unranked = CONTEXT_CAP + CONTEXT_CAP / 4;
        for size in [
            100,
            751,
            CONTEXT_CAP,
            CONTEXT_CAP + 1,
            unranked,
            unranked + 1,
            3_000,
            13_000,
        ] {
            let info = info_with((0..size).map(|i| format!("flag_{i:05}")).collect(), vec![]);
            for token in TOKENS {
                let (built, whole) = value_parity(&[flag_set()], &RuleSet::new(), &info, token);
                let expected = if whole <= unranked {
                    whole
                } else {
                    CONTEXT_CAP
                };
                assert_eq!(built, expected, "size {size}, token {token:?}");
            }
        }
        // Every match is ranked, and the uncapped list keeps the best 4,000.
        let info = info_with(
            (0..13_000).map(|i| format!("flag_{i:05}")).collect(),
            vec![],
        );
        assert_eq!(
            value_parity(&[flag_set()], &RuleSet::new(), &info, ""),
            (CONTEXT_CAP, BuildFilter::THINNED)
        );
    }

    #[test]
    fn the_cap_keeps_the_best_of_every_match() {
        // Each source has far more matches than the cap, in hash order or worst first.
        let names = |prefix: &str| {
            (0..13_000)
                .rev()
                .map(|i| format!("{prefix}_{i:05}"))
                .collect::<Vec<_>>()
        };
        let mut info = info_with(names("flag"), vec![("thing", names("thing"))]);
        info.variable_counts = names("var").into_iter().map(|name| (name, 1)).collect();
        let mut ruleset = RuleSet::new();
        for name in names("mod") {
            ruleset.modifiers.push((name, "country".into()));
        }
        ruleset.aliases.push((
            "effect:<thing>".into(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("alias[effect:<thing>]".into()),
                    right: NewField::ScalarField,
                },
                Options::default(),
            ),
        ));
        ruleset.reindex();
        let sets = ValueCompletionSets {
            modifier_keys: &cwtools_validation::build_modifier_keys(&ruleset, &info.type_index),
            modifier_scopes: &expanded_modifier_scopes(&ruleset, &info.type_index),
            loc_keys: &HashSet::new(),
            constants: &[],
        };

        let values = |field| {
            let rules = [value_rule(field)];
            value_completions(&rules, &ruleset, &info, None, "hoi4", sets, None, "")
        };
        let thing = || NewField::TypeField(TypeType::Simple("thing".into()));
        let affixed = NewField::TypeField(TypeType::Complex {
            prefix: "pre_".into(),
            name: "thing".into(),
            suffix: String::new(),
        });
        let listed = completions_from_rules(
            &[value_rule(thing())],
            &ruleset,
            &info,
            "hoi4",
            sets.modifier_keys,
            sets.modifier_scopes,
            None,
            None,
            "",
        );

        for (source, built, prefix) in [
            ("value set", values(flag_set_field()), "flag"),
            (
                "variables",
                values(NewField::VariableGetField("variable".into())),
                "var",
            ),
            ("instances", values(thing()), "thing"),
            ("instances in a list", listed, "thing"),
            ("affixed instances", values(affixed), "pre_thing"),
            (
                "alias pattern",
                values(NewField::AliasField("effect".into())),
                "thing",
            ),
            (
                "modifiers",
                values(NewField::AliasField("modifier".into())),
                "mod",
            ),
        ] {
            let (mut offered, incomplete) = respond(built, "");
            assert_eq!(offered.len(), CONTEXT_CAP, "{source}");
            // `ROOT` can stand before a variable.
            offered.retain(|item| item.detail.as_deref() != Some("scope"));
            let labels: Vec<_> = offered.into_iter().map(|item| item.label).collect();
            let best: Vec<_> = (0..labels.len())
                .map(|i| format!("{prefix}_{i:05}"))
                .collect();
            assert!(labels == best, "{source} starts with {:?}", &labels[..3]);
            assert!(incomplete, "{source}");
        }
    }

    #[test]
    fn defined_things_outrank_variables() {
        // `ruling_party = <ideology>` takes a variable too, and a mod can have thousands.
        let mut info = info_with(vec![], vec![("ideology", vec!["democratic".into()])]);
        info.variable_counts = (0..13_000).map(|i| (format!("a_{i:05}"), 1)).collect();
        let rules = [
            value_rule(NewField::VariableGetField("variable".into())),
            value_rule(NewField::TypeField(TypeType::Simple("ideology".into()))),
        ];
        let sets = ValueCompletionSets {
            modifier_keys: &HashSet::new(),
            modifier_scopes: &Default::default(),
            loc_keys: &HashSet::new(),
            constants: &[],
        };
        let built = value_completions(&rules, &RuleSet::new(), &info, None, "hoi4", sets, None, "");
        let (offered, _) = respond(built, "");
        let first: Vec<_> = offered[..6].iter().map(|item| &item.label).collect();
        let in_order = ["democratic", "FROM", "PREV", "ROOT", "THIS", "a_00000"];
        assert_eq!(first, in_order);
    }

    #[test]
    fn a_repeated_field_is_ranked_once() {
        // `set_variable` has many overloads, and each names the whole variable list.
        let info = info_with(
            (0..13_000).map(|i| format!("flag_{i:05}")).collect(),
            vec![],
        );
        let dropped = |rules: &[NewRule]| {
            let sets = ValueCompletionSets {
                modifier_keys: &HashSet::new(),
                modifier_scopes: &Default::default(),
                loc_keys: &HashSet::new(),
                constants: &[],
            };
            value_completions(rules, &RuleSet::new(), &info, None, "hoi4", sets, None, "").1
        };
        let once = dropped(&[flag_set()]);
        assert!(once >= 12_000);
        assert_eq!(dropped(&[flag_set(), flag_set()]), once);
    }

    #[test]
    fn a_repeated_key_does_not_offer_its_value() {
        let info = info_with(vec![], vec![("thing", vec!["a_thing".into()])]);
        let leaf = |left, right| (RuleType::LeafRule { left, right }, Options::default());
        let effect = NewField::SpecificField("alias[effect:an_effect]".into());
        let mut ruleset = RuleSet::new();
        ruleset.aliases.push((
            "effect:an_effect".into(),
            leaf(effect, NewField::ScalarField),
        ));
        ruleset.enums.push(EnumDefinition {
            key: "sort".into(),
            description: String::new(),
            values: vec!["a_sort".into()],
        });
        ruleset.reindex();

        for (key, label) in [
            (
                NewField::ValueField(ValueType::Enum("sort".into())),
                "a_sort",
            ),
            (
                NewField::TypeField(TypeType::Simple("thing".into())),
                "a_thing",
            ),
        ] {
            let (items, _) = completions_from_rules(
                &[
                    leaf(key.clone(), NewField::ScalarField),
                    leaf(key, NewField::AliasField("effect".into())),
                ],
                &ruleset,
                &info,
                "hoi4",
                &HashSet::new(),
                &Default::default(),
                None,
                None,
                "",
            );
            let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
            assert_eq!(labels, [label]);
        }
    }

    #[test]
    fn type_enum_and_variable_answers_match_past_the_cap() {
        let names = |prefix: &str| {
            (0..1_500)
                .map(|i| format!("{prefix}{i:05}"))
                .collect::<Vec<_>>()
        };
        // Some enum members need quoting, so their edits differ from their labels.
        let mut members = names("member_");
        members.extend((0..50).map(|i| format!("member value {i}")));
        let mut info = info_with(vec![], vec![("thing", names("thing_"))]);
        info.variable_counts = names("var_").into_iter().map(|name| (name, 1)).collect();
        info.event_target_counts.insert("leader".into(), 1);
        let mut ruleset = RuleSet::new();
        ruleset.enums.push(EnumDefinition {
            key: "members".into(),
            description: String::new(),
            values: members,
        });
        ruleset.reindex();

        let sources = [
            NewField::TypeField(TypeType::Simple("thing".into())),
            NewField::ValueField(ValueType::Enum("members".into())),
            NewField::VariableField {
                is_int: false,
                is_32bit: false,
                min: 0.0,
                max: 1.0,
            },
            NewField::VariableGetField("variable".into()),
            NewField::ValueField(ValueType::MathExpr),
        ]
        .map(value_rule);
        let tokens = ["", "thing_00", "member", "var_0", "ar_1", "zzz_none"];
        for source in &sources {
            for token in tokens {
                let (built, whole) =
                    value_parity(std::slice::from_ref(source), &ruleset, &info, token);
                // One event target and four scopes sit beside the capped variables.
                assert!(
                    whole <= CONTEXT_CAP + CONTEXT_CAP / 4 || built <= CONTEXT_CAP + 5,
                    "{source:?} {token:?}: {built} of {whole}"
                );
            }
        }

        // All sources at once, after literals that repeat names the cap cuts.
        let literal = |label: &str| value_rule(NewField::SpecificField(label.into()));
        let mut rules = sources.to_vec();
        rules.extend([literal("var_01499"), literal("thing_01499")]);
        for token in tokens {
            value_parity(&rules, &ruleset, &info, token);
        }
    }

    #[test]
    fn value_answers_match_when_sources_repeat_a_label() {
        // Case variants tie on match quality, and the config repeats some indexed names.
        let flags = (0..2_500)
            .map(|i| format!("flag_{i:05}"))
            .chain((0..300).map(|i| format!("FLAG_{i:05}")))
            .collect();
        let info = info_with(flags, vec![("flag_type", vec!["flag_00001".into()])]);
        let mut ruleset = RuleSet::new();
        ruleset.values.insert(
            "flag".into(),
            vec![
                "flag_00001".into(),
                "Flag_00042".into(),
                "flag_00001".into(),
            ],
        );
        ruleset.enums.push(EnumDefinition {
            key: "picks".into(),
            description: String::new(),
            values: vec!["flag_00000".into(), "flag_02499".into(), "eff_a".into()],
        });
        ruleset.aliases.push((
            "effect:flag_02498".into(),
            (
                RuleType::LeafValueRule {
                    right: NewField::ScalarField,
                },
                Options::default(),
            ),
        ));
        ruleset.reindex();

        // `flag_02499` sorts last in the set, so the cap cuts it there, while a literal or enum
        // member of the same name would rank first if it were let back in.
        let literal = |label: &str| value_rule(NewField::SpecificField(label.into()));
        let picks = || value_rule(NewField::ValueField(ValueType::Enum("picks".into())));
        let quoted_set = || {
            (
                RuleType::LeafValueRule {
                    right: NewField::VariableSetField("flag".into()),
                },
                Options {
                    value_required_quotes: true,
                    ..Options::default()
                },
            )
        };
        let instances = || value_rule(NewField::TypeField(TypeType::Simple("flag_type".into())));
        let aliases = || value_rule(NewField::AliasField("effect".into()));
        let ignored = || {
            value_rule(NewField::IgnoreField(Box::new(NewField::VariableGetField(
                "flag".into(),
            ))))
        };
        for rules in [
            vec![flag_set(), literal("flag_02499"), literal("flag_00000")],
            vec![literal("flag_00000"), literal("flag_02499"), flag_set()],
            vec![flag_set(), picks()],
            vec![picks(), flag_set()],
            vec![instances(), flag_set(), quoted_set()],
            vec![quoted_set()],
            vec![aliases(), flag_set()],
            vec![flag_set(), aliases()],
            vec![literal("flag_02497"), ignored(), flag_set()],
            vec![flag_set(), ignored(), literal("flag_02499")],
            vec![flag_set(), flag_set()],
        ] {
            for token in TOKENS {
                value_parity(&rules, &ruleset, &info, token);
            }
        }
    }

    #[test]
    fn alias_key_answers_match() {
        let alias = |name: String, scopes: &[&str]| {
            (
                name.clone(),
                (
                    RuleType::LeafRule {
                        left: NewField::SpecificField(format!("alias[{name}]")),
                        right: NewField::ScalarField,
                    },
                    Options {
                        required_scopes: scopes.iter().map(ToString::to_string).collect(),
                        ..Options::default()
                    },
                ),
            )
        };
        let mut ruleset = RuleSet::new();
        for i in 0..200 {
            let scopes: &[&str] = [&["country"][..], &["state"], &[]][i % 3];
            ruleset
                .aliases
                .push(alias(format!("effect:eff_{i:03}"), scopes));
        }
        for name in [
            "effect:<scripted_effect>",
            "effect:<other_effect>",
            "effect:enum[picks]",
            "effect:value[flag]",
            "effect:scope_field",
        ] {
            ruleset.aliases.push(alias(name.into(), &[]));
        }
        ruleset.enums.push(EnumDefinition {
            key: "picks".into(),
            description: String::new(),
            values: vec!["se_00001".into(), "pick_a".into()],
        });
        ruleset.link_inputs.push(LinkInput {
            name: "state".into(),
            output_scope: None,
            input_scopes: Vec::new(),
            prefix: Some("token:".into()),
            from_data: true,
            data_source: vec!["<state>".into()],
            is_value: false,
        });
        let names = |prefix: &str, range: std::ops::Range<usize>| {
            range.map(|i| format!("{prefix}{i:05}")).collect::<Vec<_>>()
        };
        for scope in ["country", "state"] {
            ruleset
                .modifier_categories
                .insert(scope.into(), vec![scope.into()]);
        }
        for (i, name) in names("mod_", 0..1_500).into_iter().enumerate() {
            let category = ["country", "state", "unscoped"][i % 3];
            ruleset.modifiers.push((name, category.into()));
        }
        ruleset.reindex();

        let mut scripted = names("se_", 0..1_500);
        scripted.push("eff_000".into());
        let info = info_with(
            names("flag_", 0..600),
            vec![
                ("scripted_effect", scripted),
                ("other_effect", names("se_", 0..50)),
                ("state", names("", 0..300)),
            ],
        );

        let registry = ScopeRegistry::from_config(
            &["country", "state"].map(|name| ScopeInput {
                name: name.into(),
                aliases: vec![name.into()],
                is_subscope_of: Vec::new(),
            }),
            &[],
            Game::Stellaris,
        );
        let country = registry.id_of("country").expect("country scope");
        let modifier_keys = cwtools_validation::build_modifier_keys(&ruleset, &info.type_index);
        let modifier_scopes = expanded_modifier_scopes(&ruleset, &info.type_index);

        let usage = |cat: &str| value_rule(NewField::AliasField(cat.into()));
        // Keys that repeat a candidate the cap cuts, from a bucket that ranks ahead of it.
        let key = |name: &str| {
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField(name.into()),
                    right: NewField::ScalarField,
                },
                Options::default(),
            )
        };
        let effects = vec![usage("effect"), key("se_01499"), key("token:00299")];
        let mut both = effects.clone();
        both.extend([usage("modifier"), key("mod_01499")]);

        // With no token, the most items each rule list may build and the fewest it holds whole.
        // Sources built one after another cannot take back what an earlier one built.
        for (rules, most_built, least_whole) in [
            (effects, CONTEXT_CAP + 200, 2_500),
            (both, 2 * CONTEXT_CAP, 4_000),
        ] {
            for token in [
                "", "se_", "se_00042", "SE_0004", "s19", "mod_00", "token:", "eff_1", "flag",
                "zzz_none",
            ] {
                for scope in [None, Some(country)] {
                    let (built, whole) = assert_same_answer(
                        completions_from_rules(
                            &rules,
                            &ruleset,
                            &info,
                            "stellaris",
                            &modifier_keys,
                            &modifier_scopes,
                            Some(&registry),
                            scope,
                            token,
                        ),
                        completions_from_rules_with(
                            &rules,
                            &ruleset,
                            &info,
                            "stellaris",
                            &modifier_keys,
                            &modifier_scopes,
                            Some(&registry),
                            scope,
                            BuildFilter::uncapped(token),
                        ),
                        token,
                        &format!("{} rules, scope {scope:?}", rules.len()),
                    );
                    if token.is_empty() {
                        assert!(built <= most_built, "{built} built");
                        assert!(whole > least_whole, "{whole} whole");
                    }
                }
            }
        }
    }

    #[test]
    fn affixed_alias_keys_are_offered_once() {
        // #1795: `value[idea_slot]_cost_factor` was skipped for having a suffix.
        let mut ruleset = RuleSet::new();
        ruleset.enums.push(EnumDefinition {
            key: "category".into(),
            description: String::new(),
            values: vec!["naval".into()],
        });
        for name in [
            "modifier:value[flag]_cost_factor",
            "modifier:enum[category]_cost_factor",
            "modifier:pre_<unit>",
        ] {
            ruleset.aliases.push((
                name.into(),
                (
                    RuleType::LeafRule {
                        left: NewField::SpecificField(format!("alias[{name}]")),
                        right: NewField::ScalarField,
                    },
                    Options::default(),
                ),
            ));
        }
        // The modifier list has two of the same keys, one in another case.
        for name in ["economy_cost_factor", "pre_heavy_tank"] {
            ruleset.modifiers.push((name.into(), "country".into()));
        }
        ruleset.reindex();
        let info = info_with(
            vec!["corruption".into(), "economy".into()],
            vec![("unit", vec!["infantry".into(), "Heavy_Tank".into()])],
        );
        let modifier_keys = cwtools_validation::build_modifier_keys(&ruleset, &info.type_index);
        let modifier_scopes = expanded_modifier_scopes(&ruleset, &info.type_index);
        let rules = vec![value_rule(NewField::AliasField("modifier".into()))];
        let offered = |token: &str| {
            let mut sort_texts: Vec<_> = completions_from_rules(
                &rules,
                &ruleset,
                &info,
                "hoi4",
                &modifier_keys,
                &modifier_scopes,
                None,
                None,
                token,
            )
            .0
            .into_iter()
            .filter_map(|item| item.sort_text)
            .collect();
            sort_texts.sort_unstable();
            sort_texts
        };

        // `1_` comes from the modifier list, which ranks by scope, and `3_` from an alias.
        assert_eq!(
            offered(""),
            [
                "1_economy_cost_factor",
                "1_pre_heavy_tank",
                "3_corruption_cost_factor",
                "3_naval_cost_factor",
                "3_pre_infantry",
            ]
        );
        assert_eq!(offered("corr"), ["3_corruption_cost_factor"]);
        assert_eq!(offered("pre_inf"), ["3_pre_infantry"]);
        // An enum member matches as a whole key, suffix included.
        assert_eq!(offered("naval_cost"), ["3_naval_cost_factor"]);
    }
}
