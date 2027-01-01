use cwtools_game::constants::Game;
use cwtools_game::scope_engine::ScopeContext;
use cwtools_parser::{
    ast::{Child, Leaf, SourceRange, Value},
    unquote,
};
use cwtools_rules::rules_types::*;
use cwtools_string_table::string_table::StringTokens;
use smallvec::SmallVec;
use std::cell::LazyCell;
use std::sync::{Arc, LazyLock};

use crate::common::*;
use crate::ctx::ValidationCtx;
use crate::inline_script;
use crate::scope::{BlockKey, enter_block_scope, scope_matches_required};
use cwtools_error_codes as error_codes;

const INLINE_SCRIPT: &str = "inline_script";

use super::alias::validate_alias_usage;
use super::definitions::undefined_name_error;
use super::expected::{enum_names, expected};
use super::leaf::{
    accepts_unknown_name, check_key_is_set, check_modifier_value, check_required_instances,
    check_variable_get, field_accepts_unknown_name, field_matches_value, field_scope_error,
    is_formula, is_off_map, is_wrong_scope, missing_instance, missing_instance_error,
    missing_value_quotes, only_unknown_names, validate_leaf, value_quote_error,
};
use super::matching::{
    KeptMatch, MatchingCandidatesIndex, get_rule_key, is_uncollected_enum_name,
    is_uncollected_enum_value, rule_matches_keeping_alias, scan_candidates, takes_any_name,
};
use super::subtype_merge::flattened_subtype_rules;
use super::suggest::{best_suggestion, did_you_mean, guess};

fn rule_left_is_ignore(rule_type: &RuleType) -> bool {
    matches!(
        rule_type,
        RuleType::LeafRule {
            left: NewField::IgnoreField(_),
            ..
        } | RuleType::NodeRule {
            left: NewField::IgnoreField(_),
            ..
        }
    )
}

/// Whether a `[NAME]` that the game fills in is part of this key or value of a meta text.
fn is_filled_in(ctx: &ValidationCtx, text: &StringTokens) -> bool {
    ctx.in_meta_text.get()
        && ctx
            .table
            .with_string(text.normal, |text| text.contains('['))
            == Some(true)
}

fn value_is_filled_in(ctx: &ValidationCtx, value: &Value) -> bool {
    matches!(value, Value::String(text) | Value::QString(text) if is_filled_in(ctx, text))
}

/// Whether a failed overload knows the name in it, only with another subtype. That says more
/// than an overload that does not know the name at all.
fn wrong_subtype(errors: &[ValidationError]) -> bool {
    let id = error_codes::CW503_WRONG_SUBTYPE.id;
    !errors.is_empty() && errors.iter().all(|error| error.code == Some(id))
}

#[allow(clippy::too_many_arguments)]
fn validate_leaf_against_rule<'a>(
    ctx: &ValidationCtx<'a>,
    leaf: &Leaf,
    key: &str,
    rule_type: &RuleType,
    opts: &Options,
    scope_context: &mut Option<ScopeContext>,
    errors: &mut Vec<ValidationError>,
    kept: &KeptMatch<'_, 'a>,
) {
    if ctx.stop_traversal() {
        return;
    }
    if rule_left_is_ignore(rule_type) {
        return;
    }
    if let RuleType::LeafRule { left, .. } | RuleType::NodeRule { left, .. } = rule_type {
        match left {
            NewField::TypeField(type_type) => {
                crate::references::mark_type_field_use(ctx, type_type, key);
            }
            NewField::VariableGetField(namespace) => {
                check_key_is_set(ctx, namespace, leaf, key, errors);
            }
            _ => {}
        }
    }
    if let Some(sc) = scope_context.as_ref()
        && !opts.required_scopes.is_empty()
        && !scope_matches_required(sc.current(), sc.registry.as_ref(), &opts.required_scopes)
    {
        let current = sc.current();
        let code = &error_codes::CW247_RULE_WRONG_SCOPE;
        errors.push(
            ValidationError::from_code(
                code,
                ctx.file_path,
                leaf.pos.start.line,
                leaf.pos.start.col,
                &[
                    key,
                    &sc.registry.name_of(current),
                    &opts.required_scopes.join(" or "),
                ],
            )
            .with_end(key_token_end(leaf, key, ctx.table)),
        );
    }
    match rule_type {
        RuleType::LeafRule { left, .. } => {
            if let NewField::AliasField(category) = left {
                if missing_value_quotes(opts, &leaf.value) {
                    errors.push(value_quote_error(ctx, leaf.value_pos));
                    return;
                }
                let leaf_pos = (leaf.pos.start.line, leaf.pos.start.col);
                validate_alias_usage(
                    ctx,
                    category,
                    key,
                    Some(leaf),
                    None,
                    leaf_pos,
                    scope_context,
                    errors,
                    kept,
                );
            } else {
                validate_leaf(ctx, leaf, rule_type, opts, scope_context, errors);
                if let Some(default) = opts.default_bool {
                    with_leaf_value_str(&leaf.value, ctx.table, |raw| {
                        let v = raw.trim_matches('"').trim();
                        let is_default = if v.eq_ignore_ascii_case("yes")
                            || v.eq_ignore_ascii_case("true")
                        {
                            default
                        } else if v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("false") {
                            !default
                        } else {
                            false
                        };
                        if is_default {
                            let code = &error_codes::CW282_REDUNDANT_DEFAULT_BOOL;
                            let fix = cwtools_parser::fix::SuggestedFix::delete(
                                cwtools_i18n::t(cwtools_i18n::Key::ActionRemoveRedundantDefault),
                                leaf.pos,
                            );
                            errors.push(
                                ValidationError::from_code(
                                    code,
                                    ctx.file_path,
                                    leaf.pos.start.line,
                                    leaf.pos.start.col,
                                    &[v],
                                )
                                .with_fix(fix)
                                .with_end(leaf.pos.end),
                            );
                        }
                    });
                }
            }
        }
        RuleType::NodeRule {
            left,
            rules: inner_rules,
            ..
        } => {
            if let NewField::AliasField(category) = left {
                let leaf_pos = (leaf.pos.start.line, leaf.pos.start.col);
                validate_alias_usage(
                    ctx,
                    category,
                    key,
                    Some(leaf),
                    None,
                    leaf_pos,
                    scope_context,
                    errors,
                    kept,
                );
            } else if let Value::Clause(clause_children) = &leaf.value {
                let saved = scope_context.as_ref().map(|sc| sc.save());
                if let Some(sc) = scope_context.as_mut() {
                    enter_block_scope(sc, key, BlockKey::of(left), opts, ctx.game, ctx.type_index);
                }
                let outside = ctx.in_meta_text.get();
                ctx.in_meta_text.set(outside || opts.meta_text);
                validate_children(
                    ctx,
                    clause_children,
                    inner_rules,
                    scope_context,
                    (leaf.pos.start.line, leaf.pos.start.col),
                    errors,
                );
                ctx.in_meta_text.set(outside);
                if let (Some(saved), Some(ref mut sc)) = (saved, scope_context.as_mut()) {
                    sc.restore(saved);
                }
            } else {
                let val_str = leaf_value_to_string(&leaf.value, ctx.table);
                errors.push(
                    ValidationError::from_code(
                        &error_codes::CW267_UNEXPECTED_ALIAS_KEY_VALUE,
                        ctx.file_path,
                        leaf.pos.start.line,
                        leaf.pos.start.col,
                        &["block", &val_str],
                    )
                    .with_end(key_token_end(leaf, key, ctx.table)),
                );
            }
        }
        _ => {}
    }
}

fn pick_best_candidate<F, G>(
    ctx: &ValidationCtx,
    mut validate_one: F,
    mut only_match_error: G,
    errors: &mut Vec<ValidationError>,
    candidates: &[&(RuleType, Options)],
    value: &Value,
) where
    F: FnMut(usize, &mut Vec<ValidationError>),
    G: FnMut(usize) -> Option<ValidationError>,
{
    // Prefer errors inside a declared block over an inapplicable scalar's
    // shape mismatch: HOI4 equipment has module slots of `inherit` or { ... }.
    // A block that takes any key does not declare this one.
    let named_block = matches!(value, Value::Clause(_))
        && candidates.len() > 1
        && candidates.iter().any(|(rule, _)| {
            matches!(rule, RuleType::NodeRule { left, .. }
                if !matches!(left, NewField::ScalarField | NewField::AliasField(_)))
        });
    // A text field takes a block without looking inside. It must not hide the rule for the
    // block, such as an event's `title = { trigger = { ... } text = ... }`.
    let block_of_text = named_block && ctx.game == Some(Game::Hoi4);
    // HOI4 also takes a formula for a number. Its mistakes come before the mismatches as well.
    let takes_block = |rule: &RuleType| match rule {
        RuleType::NodeRule { .. } => true,
        RuleType::LeafRule {
            right: NewField::VariableField { .. },
            ..
        } => matches!(value, Value::Clause(block) if is_formula(ctx, block)),
        _ => false,
    };
    // A rule that lists the fields of a formula checks it on its own. Both checks together would
    // double the work with every level of a nested formula.
    let formula_is_listed = ctx.game == Some(Game::Hoi4)
        && candidates.iter().any(|(rule, _)| {
            matches!(rule, RuleType::NodeRule { rules, .. }
                if rules.iter().any(|(rule, _)| get_rule_key(rule) == Some("value")))
        });
    let declared = named_block
        || candidates
            .iter()
            .any(|(rule, _)| matches!(rule, RuleType::LeafRule { .. }) && takes_block(rule));
    let mut best: Option<((bool, usize, bool), Vec<ValidationError>)> = None;
    let mut unknown_name: Option<Vec<ValidationError>> = None;
    let mut accepted_blindly = false;
    let mut only_match: Option<ValidationError> = None;
    let mut temp = Vec::new();
    for (i, (rule, _)) in candidates.iter().enumerate() {
        if ctx.stop_traversal() {
            return;
        }
        let is_left_to_block_rule = match rule {
            RuleType::LeafRule { right, .. } => match right {
                NewField::SpecificField(_) => named_block,
                NewField::LocalisationField { .. } => block_of_text,
                NewField::VariableField { .. } => formula_is_listed && takes_block(rule),
                _ => false,
            },
            _ => false,
        };
        if is_left_to_block_rule {
            continue;
        }
        temp.clear();
        validate_one(i, &mut temp);
        if ctx.stop_traversal() {
            return;
        }
        if temp.is_empty() {
            match only_match_error(i) {
                Some(custom) => {
                    if only_match.is_none() {
                        only_match = Some(custom);
                    }
                }
                None if candidates.len() > 1 && accepts_unknown_name(ctx, rule, value) => {
                    accepted_blindly = true;
                }
                None => return, // directive-free clean match — accept
            }
        } else {
            if unknown_name.is_none() && only_unknown_names(&temp) {
                unknown_name = Some(temp.clone());
            }
            let shape_mismatch = declared && !takes_block(rule);
            let says_more = is_wrong_scope(&temp)
                || wrong_subtype(&temp)
                || temp.iter().any(|error| error.fix.is_some());
            let rank = (shape_mismatch, temp.len(), !says_more);
            if best.as_ref().is_none_or(|(prev, _)| rank < *prev) {
                best = Some((rank, std::mem::take(&mut temp)));
            }
        }
    }
    if let Some(custom) = only_match {
        errors.push(custom);
    } else if accepted_blindly {
        errors.extend(unknown_name.unwrap_or_default());
    } else if let Some((_, b)) = best {
        errors.extend(b);
    }
}

pub(crate) fn validate_children(
    ctx: &ValidationCtx,
    children: &[Child],
    rules: &[(RuleType, Options)],
    scope_context: &mut Option<ScopeContext>,
    block_pos: (u32, u16),
    errors: &mut Vec<ValidationError>,
) {
    if ctx.stop_traversal() {
        return;
    }
    let flattened = flattened_subtype_rules(rules, ctx.ruleset);
    let rules: &[(RuleType, Options)] = &flattened;

    let mut unknown_field = false;
    if ctx.in_meta_text.get() {
        let arena = &ctx.ast.arena;
        for child in children {
            match child {
                // A lone `[NAME]` can become anything, even the operator between its neighbors.
                Child::LeafValue(idx)
                    if value_is_filled_in(ctx, &arena.leaf_values[*idx as usize].value) =>
                {
                    return;
                }
                Child::Leaf(idx) => {
                    unknown_field |= is_filled_in(ctx, &arena.leaves[*idx as usize].key);
                }
                _ => {}
            }
        }
    }

    let mut block = BlockRules::of(rules, ctx.ruleset, ctx.merged_body_index(rules));

    let (leafvalue_counts, valueclause_counts) =
        count_and_validate_children(ctx, children, rules, &mut block, scope_context, errors);
    // The `[NAME]` in a key can stand for the field that seems to be missing.
    if ctx.stop_traversal() || unknown_field {
        return;
    }

    enforce_cardinality(
        ctx,
        children,
        rules,
        &mut block,
        block_pos,
        &leafvalue_counts,
        &valueclause_counts,
        errors,
    );
}

#[derive(Clone, Copy)]
struct KeyCard<'a> {
    key: &'a str,
    min: i32,
    max: i32,
    strict_min: bool,
    severity: ErrorSeverity,
}

// Wide rule lists reuse the cardinality table cached with their candidate
// index (`shared`), so only the per-block counts are built here. Short lists
// keep a borrowed linear table in `local`: building a map or cloning an Arc
// loses until the rule list is wide.
struct BlockRules<'a> {
    shared: Option<MatchingCandidatesIndex>,
    local: SmallVec<[KeyCard<'a>; 8]>,
    counts: SmallVec<[i32; 8]>,
    leafvalue: bool,
    valueclause: bool,
}

const KEY_MAP_MIN_RULES: usize = RULE_BODY_INDEX_MIN_RULES;

impl<'a> BlockRules<'a> {
    /// `prebuilt` is an index the caller already holds for `rules`, such as a
    /// memoized subtype merge's.
    fn of(
        rules: &'a [(RuleType, Options)],
        ruleset: &RuleSet,
        prebuilt: Option<Arc<RuleBodyCandidateIndex>>,
    ) -> Self {
        if rules.len() > KEY_MAP_MIN_RULES {
            let shared = match prebuilt {
                Some(index) => MatchingCandidatesIndex::from_index(index),
                None => MatchingCandidatesIndex::new(rules, ruleset),
            };
            let index = shared.index();
            return BlockRules {
                counts: smallvec::smallvec![0; index.cardinalities().len()],
                leafvalue: index.has_leaf_value(),
                valueclause: index.has_value_clause(),
                shared: Some(shared),
                local: SmallVec::new(),
            };
        }
        let local = local_cards(rules);
        BlockRules {
            shared: None,
            counts: smallvec::smallvec![0; local.len()],
            leafvalue: rules
                .iter()
                .any(|(rt, _)| matches!(rt, RuleType::LeafValueRule { .. })),
            valueclause: rules
                .iter()
                .any(|(rt, _)| matches!(rt, RuleType::ValueClauseRule { .. })),
            local,
        }
    }

    fn card_index(&self, rules: &[(RuleType, Options)], key: &str) -> Option<usize> {
        match &self.shared {
            Some(shared) => shared.index().cardinality_index(rules, key),
            None => self
                .local
                .iter()
                .position(|c| c.key.eq_ignore_ascii_case(key)),
        }
    }

    fn card(&self, rules: &'a [(RuleType, Options)], i: usize) -> KeyCard<'a> {
        let Some(shared) = &self.shared else {
            return self.local[i];
        };
        let card = &shared.index().cardinalities()[i];
        KeyCard {
            key: get_rule_key(&rules[card.rule_index].0).unwrap_or_default(),
            min: card.min,
            max: card.max,
            strict_min: card.strict_min,
            severity: card
                .severity
                .as_ref()
                .map(severity_to_error)
                .unwrap_or(ErrorSeverity::Warning),
        }
    }

    fn any(&self) -> bool {
        !self.counts.is_empty() || self.leafvalue || self.valueclause
    }

    /// Leaves in `kept` what the first alias candidate found, so resolving it
    /// does not search again.
    fn matching_candidates<'s>(
        &self,
        rules: &'a [(RuleType, Options)],
        key: &str,
        ruleset: &'s RuleSet,
        type_index: Option<&cwtools_index::TypeIndex>,
        kept: &mut KeptMatch<'a, 's>,
    ) -> SmallVec<[&'a (RuleType, Options); 4]> {
        let matches = |rule_type: &'a RuleType| {
            rule_matches_keeping_alias(rule_type, key, ruleset, type_index, kept)
        };
        match &self.shared {
            Some(shared) => shared.matching_candidates_by(rules, key, matches),
            None => scan_candidates(rules, key, matches),
        }
    }
}

fn local_cards(rules: &[(RuleType, Options)]) -> SmallVec<[KeyCard<'_>; 8]> {
    let mut cards: SmallVec<[KeyCard<'_>; 8]> = SmallVec::new();
    for (rule_type, opts) in rules {
        let Some(key) = get_rule_key(rule_type) else {
            continue;
        };
        if let Some(c) = cards.iter_mut().find(|c| c.key.eq_ignore_ascii_case(key)) {
            c.min = c.min.min(opts.min);
            c.max = c.max.max(opts.max);
            c.strict_min = c.strict_min && opts.strict_min;
        } else {
            cards.push(KeyCard {
                key,
                min: opts.min,
                max: opts.max,
                strict_min: opts.strict_min,
                severity: opts
                    .severity
                    .as_ref()
                    .map(severity_to_error)
                    .unwrap_or(ErrorSeverity::Warning),
            });
        }
    }
    cards
}

const MODIFIER_ALIAS: &str = "modifier";

/// Whether the rule is `alias_name[modifier] = ...`, which takes modifiers.
fn is_modifier_alias(rule: &RuleType) -> bool {
    matches!(
        rule,
        RuleType::LeafRule {
            left: NewField::AliasField(category),
            ..
        } | RuleType::NodeRule {
            left: NewField::AliasField(category),
            ..
        } if category == MODIFIER_ALIAS
    )
}

fn candidates_are_modifier_alias_only(candidates: &[&(RuleType, Options)]) -> bool {
    !candidates.is_empty() && candidates.iter().all(|(rule, _)| is_modifier_alias(rule))
}

fn push_zero_modifier(
    file_path: &FilePath,
    leaf: &Leaf,
    key: &str,
    errors: &mut Vec<ValidationError>,
) {
    errors.push(
        ValidationError::from_code(
            &error_codes::CW235_ZERO_MODIFIER,
            file_path,
            leaf.pos.start.line,
            leaf.pos.start.col,
            &[key],
        )
        .with_end(leaf.pos.end),
    );
}

pub(crate) fn rule_right_is_math_expr(rule_type: &RuleType) -> bool {
    matches!(
        rule_type,
        RuleType::LeafRule {
            right: NewField::ValueField(ValueType::MathExpr),
            ..
        }
    )
}

static MATH_CLAUSE_RULES: LazyLock<Vec<(RuleType, Options)>> = LazyLock::new(|| {
    let many = Options {
        min: 0,
        max: i32::MAX,
        ..Default::default()
    };
    vec![
        (
            RuleType::LeafRule {
                left: NewField::SpecificField("value".to_string()),
                right: NewField::ValueField(ValueType::MathExpr),
            },
            Options {
                max: 1,
                ..many.clone()
            },
        ),
        (
            RuleType::LeafRule {
                left: NewField::SpecificField("tooltip".to_string()),
                right: NewField::ScalarField,
            },
            many.clone(),
        ),
        (
            RuleType::LeafRule {
                left: NewField::AliasField("mathexpr".to_string()),
                right: NewField::AliasField("mathexpr".to_string()),
            },
            many,
        ),
    ]
});

pub(crate) fn math_clause_rules() -> &'static [(RuleType, Options)] {
    &MATH_CLAUSE_RULES
}

pub(super) fn validate_math_clause(
    ctx: &ValidationCtx,
    children: &[Child],
    scope_context: &mut Option<ScopeContext>,
    pos: (u32, u16),
    errors: &mut Vec<ValidationError>,
) {
    validate_children(
        ctx,
        children,
        math_clause_rules(),
        scope_context,
        pos,
        errors,
    );
}

/// An `Unexpected bare value` for one that none of the `rules` takes, with what they do take and
/// a fix that writes a similar name in its place.
fn unexpected_bare_value(
    ctx: &ValidationCtx,
    rules: &[(RuleType, Options)],
    text: &str,
    pos: SourceRange,
) -> ValidationError {
    let fields = rules.iter().filter_map(|(rule, _)| match rule {
        RuleType::LeafValueRule { right } => Some(right),
        _ => None,
    });
    let mut message = format!("Unexpected bare value '{text}'");
    let mut names = Vec::new();
    for (nth, field) in fields.enumerate() {
        message += if nth == 0 { ", expected " } else { " or " };
        message += &expected(ctx, field, text);
        if let NewField::ValueField(ValueType::Enum(name)) = field {
            names.extend(enum_names(ctx, name));
        }
    }
    let error = ValidationError::from_code(
        &error_codes::CW264_UNEXPECTED_PROPERTY_LEAF_VALUE,
        ctx.file_path,
        pos.start.line,
        pos.start.col,
        &[&message],
    )
    .with_end(pos.end);
    match best_suggestion(unquote(text), names) {
        Some(name) => error.with_fix(did_you_mean(text, name, pos)),
        None => error,
    }
}

/// An `Unexpected block` or `Unexpected field` for a key no rule takes, with a fix that
/// writes `suggestion` in its place.
pub(crate) fn unexpected_property(
    ctx: &ValidationCtx,
    leaf: &Leaf,
    key: &str,
    suggestion: Option<&str>,
) -> ValidationError {
    let key_end = key_token_end(leaf, key, ctx.table);
    let (msg, code, end) = if matches!(leaf.value, Value::Clause(_)) {
        (
            format!("Unexpected block '{key}'"),
            &error_codes::CW262_UNEXPECTED_PROPERTY_NODE,
            key_end,
        )
    } else {
        (
            format!("Unexpected field '{key}'"),
            &error_codes::CW263_UNEXPECTED_PROPERTY_LEAF,
            leaf.pos.end,
        )
    };
    let err = ValidationError::from_code_with(
        code,
        ErrorSeverity::Error,
        ctx.file_path,
        leaf.pos.start.line,
        leaf.pos.start.col,
        msg,
    )
    .with_end(end);
    let Some(name) = suggestion else {
        return err;
    };
    let key_range = SourceRange {
        start: leaf.pos.start,
        end: key_end,
    };
    err.with_fix(guess(name, key_range, name))
}

/// Suggests for each of the `unknown` fields, which are errors at the given places, the most
/// similar one that the block still has room for. `block` has counted all of its fields.
fn suggest_fields<'r>(
    ctx: &ValidationCtx,
    rules: &'r [(RuleType, Options)],
    block: &BlockRules<'r>,
    unknown: Vec<(usize, &Leaf)>,
    errors: &mut [ValidationError],
) {
    let has_room = |name: &str| {
        let card = block.card_index(rules, name);
        card.is_none_or(|i| block.counts[i] < block.card(rules, i).max)
    };
    let names = rules.iter().filter_map(|(rule, _)| get_rule_key(rule));
    let names: Vec<&str> = names.filter(|name| has_room(name)).collect();
    for (error, leaf) in unknown {
        let text = ctx.table.get_string(leaf.key.normal).unwrap_or_default();
        let key = unquote(&text);
        let suggestion = best_suggestion(key, names.iter().copied());
        if suggestion.is_some() {
            errors[error] = unexpected_property(ctx, leaf, key, suggestion);
        }
    }
}

#[tracing::instrument(level = "trace", skip_all)]
fn count_and_validate_children<'r>(
    ctx: &ValidationCtx,
    children: &[Child],
    rules: &'r [(RuleType, Options)],
    block: &mut BlockRules<'r>,
    scope_context: &mut Option<ScopeContext>,
    errors: &mut Vec<ValidationError>,
) -> (Vec<usize>, Vec<usize>) {
    let ast = ctx.ast;
    let table = ctx.table;
    let file_path = ctx.file_path;
    let ruleset = ctx.ruleset;
    let type_index = ctx.type_index;
    let modifier_keys = ctx.modifier_keys;
    let key_is_modifier = |key: &str| {
        modifier_keys.is_some_and(|mk| {
            if !key.is_ascii() {
                mk.contains(&key.to_lowercase())
            } else if key.bytes().any(|b| b.is_ascii_uppercase()) {
                mk.contains(&key.to_ascii_lowercase())
            } else {
                mk.contains(key)
            }
        })
    };

    // The rules list most modifiers by name, and no rule in the block matches those.
    let takes_modifiers = LazyCell::new(|| {
        ctx.game != Some(Game::Hoi4) || rules.iter().any(|(rule, _)| is_modifier_alias(rule))
    });

    let any_keyed = !block.counts.is_empty();
    let any_leafvalue = block.leafvalue;
    let any_valueclause = block.valueclause;
    let grouped_bare = LazyCell::new(|| {
        rules.iter().any(|(rt, _)| {
            matches!(
                rt,
                RuleType::LeafValueRule {
                    right: NewField::ScopeGroupField(_)
                }
            )
        })
    });

    let mut leafvalue_counts: Vec<usize> = if any_leafvalue {
        vec![0usize; rules.len()]
    } else {
        Vec::new()
    };
    let mut valueclause_counts: Vec<usize> = if any_valueclause {
        vec![0usize; rules.len()]
    } else {
        Vec::new()
    };

    let mut names_taken = 0;
    let mut unknown = Vec::new();

    for child in children {
        if ctx.stop_traversal() {
            break;
        }
        match child {
            Child::Leaf(idx) => {
                let leaf = &ast.arena.leaves[*idx as usize];
                let mut keybuf: SmallVec<[u8; 24]> = SmallVec::new();
                table.with_string(leaf.key.normal, |s| {
                    keybuf.extend_from_slice(unquote(s).as_bytes())
                });
                let key: &str = std::str::from_utf8(&keybuf).unwrap_or_default();
                if key.eq_ignore_ascii_case(INLINE_SCRIPT) {
                    expand_inline_script_call(
                        ctx,
                        leaf,
                        key,
                        rules,
                        block,
                        scope_context,
                        &mut leafvalue_counts,
                        &mut valueclause_counts,
                        errors,
                    );
                    continue;
                }
                if is_filled_in(ctx, &leaf.key) {
                    continue;
                }
                if any_keyed && let Some(i) = block.card_index(rules, key) {
                    block.counts[i] += 1;
                }
                let mut kept = None;
                let mut candidates =
                    block.matching_candidates(rules, key, ruleset, type_index, &mut kept);
                if ctx.game == Some(Game::Hoi4)
                    && !candidates.is_empty()
                    && candidates.iter().all(|(rule, _)| takes_any_name(rule))
                {
                    // `add_to_variable = { x = 5 toltip = my_text }` has a name too many.
                    names_taken += 1;
                    if candidates.iter().all(|(_, opts)| names_taken > opts.max) {
                        candidates.clear();
                    }
                }
                candidates.retain(|(rule_type, _)| match rule_type {
                    RuleType::LeafRule { left, .. } | RuleType::NodeRule { left, .. } => {
                        !is_uncollected_enum_name(ctx, left, key)
                    }
                    _ => true,
                });
                let is_modifier = LazyCell::new(|| *takes_modifiers && key_is_modifier(key));
                // A block rule cannot take a scalar, so a known modifier with a
                // scalar value is a modifier even where a lenient `<type> = { }`
                // or `enum[...] = { }` rule also matched its key. A block rule
                // that spells the key out still reports the scalar.
                if modifier_keys.is_some() && !matches!(leaf.value, Value::Clause(_)) {
                    candidates.retain(|(rule_type, _)| {
                        !matches!(rule_type, RuleType::NodeRule { .. })
                            || get_rule_key(rule_type).is_some()
                            || !*is_modifier
                    });
                }
                if let Value::Clause(math_children) = &leaf.value
                    && candidates.iter().any(|(rt, opts)| {
                        rule_right_is_math_expr(rt) && !opts.value_required_quotes
                    })
                {
                    let pos = (leaf.pos.start.line, leaf.pos.start.col);
                    validate_math_clause(ctx, math_children, scope_context, pos, errors);
                    continue;
                }
                if candidates.is_empty() {
                    if value_is_zero(&leaf.value) && *is_modifier {
                        push_zero_modifier(file_path, leaf, key, errors);
                    }
                    if *is_modifier {
                        check_modifier_value(ctx, leaf, errors);
                    }
                    let is_placeholder = key.starts_with('@') || key.contains('$');
                    if !is_placeholder && !*is_modifier {
                        unknown.push((errors.len(), leaf));
                        errors.push(unexpected_property(ctx, leaf, key, None));
                    }
                } else if !value_is_filled_in(ctx, &leaf.value) {
                    if value_is_zero(&leaf.value)
                        && candidates_are_modifier_alias_only(&candidates)
                        && *is_modifier
                    {
                        push_zero_modifier(file_path, leaf, key, errors);
                    }
                    pick_best_candidate(
                        ctx,
                        |i, out| {
                            let (rt, opts) = candidates[i];
                            validate_leaf_against_rule(
                                ctx,
                                leaf,
                                key,
                                rt,
                                opts,
                                scope_context,
                                out,
                                &kept,
                            );
                        },
                        |i| {
                            let (_, opts) = candidates[i];
                            opts.error_if_only_match.as_ref().map(|msg| {
                                let sev = opts
                                    .severity
                                    .as_ref()
                                    .map(severity_to_error)
                                    .unwrap_or(ErrorSeverity::Error);
                                ValidationError::from_code_with(
                                    &error_codes::CW272_FROM_RULES_CUSTOM_ERROR,
                                    sev,
                                    file_path,
                                    leaf.pos.start.line,
                                    leaf.pos.start.col,
                                    msg.clone(),
                                )
                                .with_end(key_token_end(leaf, key, table))
                            })
                        },
                        errors,
                        &candidates,
                        &leaf.value,
                    );
                    for (rule_type, opts) in &candidates {
                        let key = Some(leaf.key.normal);
                        check_required_instances(
                            ctx,
                            key,
                            &leaf.value,
                            leaf.pos,
                            rule_type,
                            opts,
                            errors,
                        );
                    }
                }
            }
            Child::LeafValue(lvidx) => {
                let lv = &ast.arena.leaf_values[*lvidx as usize];
                if let Value::Clause(clause_children) = &lv.value {
                    if any_valueclause {
                        for (rule_idx, (rule_type, _)) in rules.iter().enumerate() {
                            if matches!(rule_type, RuleType::ValueClauseRule { .. }) {
                                valueclause_counts[rule_idx] += 1;
                            }
                        }
                    }
                    let mut matched = false;
                    for (rule_type, _) in rules {
                        if let RuleType::ValueClauseRule { rules: vc_rules } = rule_type {
                            matched = true;
                            validate_children(
                                ctx,
                                clause_children,
                                vc_rules,
                                scope_context,
                                (lv.pos.start.line, lv.pos.start.col),
                                errors,
                            );
                            break;
                        }
                    }
                    if !matched {
                        errors.push(
                            ValidationError::from_code(
                                &error_codes::CW265_UNEXPECTED_PROPERTY_VALUE_CLAUSE,
                                file_path,
                                lv.pos.start.line,
                                lv.pos.start.col,
                                &["Unexpected bare block"],
                            )
                            .with_end(lv.pos.end),
                        );
                    }
                } else {
                    let mut first_match = None;
                    let mut missing = None;
                    let mut known = false;
                    let mut rejected_group = None;
                    let mut needs_quotes = false;
                    for (rule_idx, (rule_type, opts)) in rules.iter().enumerate() {
                        let RuleType::LeafValueRule { right } = rule_type else {
                            continue;
                        };
                        if !field_matches_value(right, &lv.value, table, ruleset)
                            || is_off_map(right, &lv.value, table, type_index)
                            || is_uncollected_enum_value(ctx, right, &lv.value)
                        {
                            continue;
                        }
                        if missing_value_quotes(opts, &lv.value) {
                            needs_quotes = true;
                            continue;
                        }
                        // With grouped alternatives, a plain scope must also accept the target.
                        if matches!(
                            right,
                            NewField::ScopeGroupField(_) | NewField::ScopeField(_)
                        ) && *grouped_bare
                            && let Some(error) =
                                field_scope_error(ctx, right, &lv.value, lv.pos, scope_context)
                        {
                            rejected_group.get_or_insert(error);
                            continue;
                        }
                        // Count every eligible rule, but use the first one for value checks.
                        if any_leafvalue {
                            leafvalue_counts[rule_idx] += 1;
                        }
                        if first_match.is_none() {
                            first_match = Some(right);
                        }
                        check_required_instances(
                            ctx, None, &lv.value, lv.pos, rule_type, opts, errors,
                        );
                        if ctx.game != Some(Game::Hoi4) {
                            continue;
                        }
                        let error = match (right, &lv.value) {
                            (NewField::TypeField(type_type), value) => {
                                with_leaf_value_str(value, table, |raw| {
                                    missing_instance(ctx, type_type, unquote(raw)).map(|name| {
                                        let subject = "Bare value";
                                        missing_instance_error(
                                            ctx, subject, type_type, name, opts, lv.pos,
                                        )
                                    })
                                })
                            }
                            (
                                NewField::VariableGetField(set),
                                Value::String(name) | Value::QString(name),
                            ) => undefined_name_error(ctx, set, name.normal, lv.pos, lv.pos),
                            _ => None,
                        };
                        known |=
                            error.is_none() && !field_accepts_unknown_name(ctx, right, &lv.value);
                        // The set that has the name as another subtype, or a similar name, is the
                        // one meant.
                        let found = [missing, error].into_iter().flatten();
                        missing = found.min_by_key(|error| {
                            error.fix.is_none() && !wrong_subtype(std::slice::from_ref(error))
                        });
                    }
                    if !known {
                        errors.extend(missing);
                    }
                    if let Some(right) = first_match {
                        if let NewField::VariableGetField(ns) = right {
                            with_leaf_value_str(&lv.value, table, |raw| {
                                check_variable_get(
                                    ctx,
                                    ns,
                                    raw,
                                    lv.pos.start.line,
                                    lv.pos.start.col,
                                    lv.pos.end,
                                    errors,
                                );
                            });
                        }
                        if let NewField::TypeField(type_type) = right {
                            with_leaf_value_str(&lv.value, table, |raw| {
                                crate::references::mark_type_field_use(ctx, type_type, raw);
                            });
                        }
                    } else if needs_quotes {
                        errors.push(value_quote_error(ctx, lv.pos));
                    } else if let Some(error) = rejected_group {
                        errors.push(error);
                    } else {
                        let text = leaf_value_to_string(&lv.value, table);
                        if !text.contains('$') {
                            errors.push(unexpected_bare_value(ctx, rules, &text, lv.pos));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if !unknown.is_empty() {
        suggest_fields(ctx, rules, block, unknown, errors);
    }

    (leafvalue_counts, valueclause_counts)
}

#[allow(clippy::too_many_arguments)]
fn expand_inline_script_call<'r>(
    ctx: &ValidationCtx,
    leaf: &Leaf,
    key: &str,
    rules: &'r [(RuleType, Options)],
    block: &mut BlockRules<'r>,
    scope_context: &mut Option<ScopeContext>,
    leafvalue_counts: &mut [usize],
    valueclause_counts: &mut [usize],
    errors: &mut Vec<ValidationError>,
) {
    let Some(scripts) = ctx.inline_scripts else {
        return;
    };
    let end = key_token_end(leaf, key, ctx.table);
    if ctx.inline_script_expansion_budget_exhausted()
        || !ctx.reserve_inline_script_expansion(leaf.pos.start, Some(end))
    {
        return;
    }
    let expanded = {
        let stack = ctx.inline_stack.borrow();
        inline_script::expand(leaf, &ctx.ast.arena, ctx.table, scripts, &stack)
    };
    let expanded = match expanded {
        Ok(expanded) => expanded,
        Err(failure) => {
            errors.push(
                ValidationError::from_code(
                    &error_codes::CW274_INLINE_SCRIPT_ERROR,
                    ctx.file_path,
                    leaf.pos.start.line,
                    leaf.pos.start.col,
                    &[&failure.to_string()],
                )
                .with_end(end),
            );
            return;
        }
    };

    ctx.inline_stack.borrow_mut().push(expanded.name);
    let body = ctx.for_inline_body(&expanded.ast);
    let mut body_errors = Vec::new();
    let (body_leafvalues, body_valueclauses) = count_and_validate_children(
        &body,
        &expanded.ast.root_children,
        rules,
        block,
        scope_context,
        &mut body_errors,
    );
    ctx.inline_stack.borrow_mut().pop();

    for (slot, count) in leafvalue_counts.iter_mut().zip(body_leafvalues) {
        *slot += count;
    }
    for (slot, count) in valueclause_counts.iter_mut().zip(body_valueclauses) {
        *slot += count;
    }

    errors.extend(body_errors.into_iter().map(|mut error| {
        error.message = format!(
            "{} (in {}:{})",
            error.message, expanded.logical_path, error.line
        );
        error.line = leaf.pos.start.line;
        error.col = leaf.pos.start.col;
        error.end = Some((end.line, end.col));
        error.fix = None;
        error.related.clear();
        error
    }));
}

#[allow(clippy::too_many_arguments)]
fn enforce_cardinality<'r>(
    ctx: &ValidationCtx,
    children: &[Child],
    rules: &'r [(RuleType, Options)],
    block: &mut BlockRules<'r>,
    block_pos: (u32, u16),
    leafvalue_counts: &[usize],
    valueclause_counts: &[usize],
    errors: &mut Vec<ValidationError>,
) {
    if !block.any() {
        return;
    }

    let ast = ctx.ast;
    let table = ctx.table;
    let file_path = ctx.file_path;

    let (block_line, block_col) = if block_pos != (0, 0) {
        block_pos
    } else {
        children
            .iter()
            .find_map(|c| child_start_pos(c, ast))
            .unwrap_or(block_pos)
    };

    for i in 0..block.counts.len() {
        let card = block.card(rules, i);
        let count = block.counts[i];
        if count < card.min && card.strict_min {
            errors.push(ValidationError::from_code_with(
                &error_codes::CW242_WRONG_NUMBER,
                card.severity,
                file_path,
                block_line,
                block_col,
                format!(
                    "Field '{}' appears {} time(s), expected at least {}",
                    card.key, count, card.min
                ),
            ));
        }
        if count > card.max {
            let (line, col) = children
                .iter()
                .find(|c| child_key_matches(c, ast, table, card.key))
                .and_then(|c| child_start_pos(c, ast))
                .unwrap_or((block_line, block_col));
            errors.push(ValidationError::from_code_with(
                &error_codes::CW242_WRONG_NUMBER,
                card.severity,
                file_path,
                line,
                col,
                format!(
                    "Field '{}' appears {} time(s), expected at most {}",
                    card.key, count, card.max
                ),
            ));
        }
    }

    for (rule_idx, (rule_type, opts)) in rules.iter().enumerate() {
        let card_sev = opts
            .severity
            .as_ref()
            .map(severity_to_error)
            .unwrap_or(ErrorSeverity::Warning);
        let missing_sev = card_sev;
        let max_sev = card_sev;

        match rule_type {
            RuleType::LeafValueRule { right } => {
                let count = leafvalue_counts[rule_idx] as i32;
                let subject = || match right {
                    NewField::ScalarField => "Bare value".to_string(),
                    _ => format!("Bare value ({})", expected(ctx, right, "")),
                };
                if count < opts.min && opts.strict_min {
                    errors.push(ValidationError::from_code_with(
                        &error_codes::CW242_WRONG_NUMBER,
                        missing_sev,
                        file_path,
                        block_line,
                        block_col,
                        format!(
                            "{} appears {} time(s), expected at least {}",
                            subject(),
                            count,
                            opts.min
                        ),
                    ));
                }
                if count > opts.max {
                    errors.push(ValidationError::from_code_with(
                        &error_codes::CW242_WRONG_NUMBER,
                        max_sev,
                        file_path,
                        block_line,
                        block_col,
                        format!(
                            "{} appears {} time(s), expected at most {}",
                            subject(),
                            count,
                            opts.max
                        ),
                    ));
                }
            }
            RuleType::ValueClauseRule { .. } => {
                let count = valueclause_counts[rule_idx] as i32;
                if count < opts.min && opts.strict_min {
                    errors.push(ValidationError::from_code_with(
                        &error_codes::CW242_WRONG_NUMBER,
                        missing_sev,
                        file_path,
                        block_line,
                        block_col,
                        format!(
                            "Bare block appears {} time(s), expected at least {}",
                            count, opts.min
                        ),
                    ));
                }
                if count > opts.max {
                    errors.push(ValidationError::from_code_with(
                        &error_codes::CW242_WRONG_NUMBER,
                        max_sev,
                        file_path,
                        block_line,
                        block_col,
                        format!(
                            "Bare block appears {} time(s), expected at most {}",
                            count, opts.max
                        ),
                    ));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::{BlockRules, KEY_MAP_MIN_RULES};
    use crate::rule_core::matching::FRESH_INDEX_BUILDS;
    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_converter::ast_to_ruleset;
    use cwtools_rules::rules_types::{NewField, Options, RuleSet, RuleType};
    use cwtools_string_table::string_table::StringTable;

    // The accepted-block fallback on a lone literal is a compatibility constraint.
    #[test]
    fn plain_key_selects_its_block_without_masking_nested_findings() {
        let date = "death = date_field";
        let yes = "death = yes";
        let block = "death = { known = scalar }";
        let check = |rules: &str, value: &str| {
            let table = StringTable::new();
            let rules = format!(
                "types = {{ type[thing] = {{ path = \"game/common/things\" }} }}\nthing = {{\n{rules}\n}}"
            );
            let ruleset = ast_to_ruleset(&parse_string(&rules, &table), &table);
            let input = format!("entry = {{ death = {value} }}");
            crate::validate_ast(
                &parse_string(&input, &table),
                &ruleset,
                &table,
                "game/common/things/test.txt",
                None,
                None,
                None,
            )
            .into_iter()
            .map(|e| e.code)
            .collect::<Vec<_>>()
        };
        for rules in [
            format!("{yes}\n{date}\n{block}"),
            format!("{block}\n{date}\n{yes}"),
        ] {
            assert_eq!(
                check(&rules, "{ known = x typo = yes another_typo = no }"),
                [Some("CW263"), Some("CW263")]
            );
            for input in ["yes", "1066.10.14", "{ known = x }"] {
                assert!(check(&rules, input).is_empty(), "{input}");
            }
        }
        assert!(check(yes, "{ old_content = yes }").is_empty());
    }

    #[test]
    fn enum_key_selects_its_block_over_a_literal() {
        let slot = "enum[slot] = { known = int }";
        let inherit = "enum[slot] = inherit";
        let check = |rules: &str, value: &str| {
            let table = StringTable::new();
            let rules = format!(
                "types = {{ type[thing] = {{ path = \"game/common/things\" }} }}\n\
                 enums = {{ enum[slot] = {{ turret }} }}\nthing = {{\n{rules}\n}}"
            );
            let ruleset = ast_to_ruleset(&parse_string(&rules, &table), &table);
            crate::validate_ast(
                &parse_string(&format!("entry = {{ turret = {value} }}"), &table),
                &ruleset,
                &table,
                "game/common/things/test.txt",
                None,
                None,
                None,
            )
            .into_iter()
            .map(|e| e.code)
            .collect::<Vec<_>>()
        };
        for rules in [format!("{slot}\n{inherit}"), format!("{inherit}\n{slot}")] {
            assert_eq!(check(&rules, "{ known = x }"), [Some("CW240")]);
            assert_eq!(check(&rules, "{ known = 1 typo = 1 }"), [Some("CW263")]);
            assert!(check(&rules, "{ known = 1 }").is_empty());
            assert!(check(&rules, "inherit").is_empty());
        }
    }

    fn builds_for_blocks(fields: usize, blocks: usize) -> usize {
        let table = StringTable::new();
        let mut cwt = String::from(
            "types = { type[thing] = { path = \"game/common/things\" } }\nthing = {\n",
        );
        for i in 0..fields {
            cwt.push_str(&format!("    field_{i} = int\n"));
        }
        cwt.push_str("}\n");
        let ruleset = ast_to_ruleset(&parse_string(&cwt, &table), &table);
        let mut script = String::new();
        for b in 0..blocks {
            script.push_str(&format!("ent_{b} = {{\n"));
            for i in 0..fields {
                script.push_str(&format!("    field_{i} = {b}\n"));
            }
            script.push_str("}\n");
        }
        let ast = parse_string(&script, &table);
        FRESH_INDEX_BUILDS.with(|n| n.set(0));
        let errors = crate::validate_ast(
            &ast,
            &ruleset,
            &table,
            "game/common/things/test.txt",
            None,
            None,
            None,
        );
        assert!(errors.is_empty(), "{errors:?}");
        FRESH_INDEX_BUILDS.with(Cell::get)
    }

    #[test]
    fn wide_rule_list_reuses_cached_dispatch_for_repeated_blocks() {
        // Before the cardinality table was cached with the index, each of the 50 blocks built its own.
        assert_eq!(builds_for_blocks(KEY_MAP_MIN_RULES + 12, 50), 0);
    }

    /// Blocks of a type whose body merges a subtype and nests the same subtype
    /// in a wide `option`, the shape of HOI4 events (#1669).
    fn builds_for_subtyped_blocks(blocks: usize) -> usize {
        let table = StringTable::new();
        let fields: String = (0..KEY_MAP_MIN_RULES + 4)
            .map(|i| format!("    field_{i} = int\n"))
            .collect();
        let cwt = format!(
            "types = {{ type[thing] = {{ path = \"game/common/things\" subtype[a] = {{ kind = a }} }} }}\n\
             thing = {{\n    kind = scalar\n{fields}    subtype[a] = {{ extra = int }}\n\
             ## cardinality = 0..inf\n    option = {{\n{fields}        subtype[a] = {{ extra = int }}\n    }}\n}}\n"
        );
        let ruleset = ast_to_ruleset(&parse_string(&cwt, &table), &table);
        let values: String = (0..KEY_MAP_MIN_RULES + 4)
            .map(|i| format!(" field_{i} = 1"))
            .collect();
        let script: String = (0..blocks)
            .map(|b| {
                format!(
                    "ent_{b} = {{ kind = a extra = 1{values} option = {{ extra = 1{values} }} }}\n"
                )
            })
            .collect();
        let ast = parse_string(&script, &table);
        FRESH_INDEX_BUILDS.with(|n| n.set(0));
        let errors = crate::validate_ast(
            &ast,
            &ruleset,
            &table,
            "game/common/things/test.txt",
            None,
            None,
            None,
        );
        assert!(errors.is_empty(), "{errors:?}");
        FRESH_INDEX_BUILDS.with(Cell::get)
    }

    #[test]
    fn merged_and_nested_subtype_bodies_reuse_their_indexes() {
        assert_eq!(builds_for_subtyped_blocks(20), 0);
    }

    #[test]
    fn compact_rule_list_never_builds_a_map() {
        assert_eq!(builds_for_blocks(KEY_MAP_MIN_RULES, 50), 0);
    }

    fn specific(name: &str) -> (RuleType, Options) {
        (
            RuleType::LeafRule {
                left: NewField::SpecificField(name.to_string()),
                right: NewField::ScalarField,
            },
            Options::default(),
        )
    }

    #[test]
    fn wide_rule_list_folds_case_through_the_map() {
        let rules: Vec<_> = (0..KEY_MAP_MIN_RULES + 1)
            .map(|i| specific(&format!("field_{i}")))
            .collect();
        let block = BlockRules::of(&rules, &RuleSet::default(), None);
        assert!(block.shared.is_some());
        assert_eq!(block.card_index(&rules, "FIELD_0"), Some(0));
        assert_eq!(block.card_index(&rules, "no_such_field"), None);
    }

    #[test]
    fn matching_candidates_keep_duplicates_and_original_order() {
        let mut rules: Vec<_> = (0..KEY_MAP_MIN_RULES + 1)
            .map(|i| specific(&format!("field_{i}")))
            .collect();
        rules.insert(1, specific("FIELD_0"));
        let fallback = (
            RuleType::LeafRule {
                left: NewField::ScalarField,
                right: NewField::ScalarField,
            },
            Options::default(),
        );
        rules.insert(0, fallback.clone());
        let block = BlockRules::of(&rules, &RuleSet::default(), None);
        let ruleset = RuleSet::default();
        let candidates = block.matching_candidates(&rules, "Field_0", &ruleset, None, &mut None);

        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0], &rules[1]);
        assert_eq!(candidates[1], &rules[2]);

        let candidates = block.matching_candidates(&rules, "missing", &ruleset, None, &mut None);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0], &fallback);
    }

    #[test]
    fn short_rule_list_keeps_the_linear_scan() {
        let rules = vec![specific("icon")];
        let block = BlockRules::of(&rules, &RuleSet::default(), None);
        assert!(block.shared.is_none());
        assert_eq!(block.card_index(&rules, "ICON"), Some(0));
    }
}
