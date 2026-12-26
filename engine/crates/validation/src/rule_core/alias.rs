use cwtools_game::constants::Game;
use cwtools_game::scope_engine::ScopeContext;
use cwtools_parser::{
    ast::{Child, SourcePos, SourceRange, Value},
    unquote,
};
use cwtools_rules::rules_types::*;
use cwtools_string_table::string_table::StringTable;
use smallvec::SmallVec;

use crate::common::*;
use crate::ctx::ValidationCtx;
use crate::scope::{BlockKey, enter_block_scope, scope_matches_required};
use cwtools_error_codes as error_codes;

use super::children::{rule_right_is_math_expr, validate_children};
use super::leaf::{
    accepts_unknown_name, check_required_instances, is_modifier_switch_or_variable, is_wrong_scope,
    only_unknown_names, unknown_country_tag, unknown_country_tag_error, unknown_state_error,
    validate_leaf,
};
use super::matching::{
    AliasMatch, KeptMatch, PatternMatch, classify_pattern_match, get_rule_key, is_scope_key,
    match_alias, takes_any_name,
};

type Overloads<'a> = SmallVec<[(&'a (RuleType, Options), bool); 4]>;

const EQUIVALENT_OVERLOAD_SCAN_CAP: usize = 32;

fn push_overload<'a>(
    overloads: &mut Overloads<'a>,
    rule: &'a (RuleType, Options),
    confident: bool,
    coalesce_equivalent: bool,
) {
    if coalesce_equivalent
        && overloads.len() < EQUIVALENT_OVERLOAD_SCAN_CAP
        && let Some((_, existing_confident)) =
            overloads.iter_mut().find(|(existing, _)| *existing == rule)
    {
        *existing_confident |= confident;
        return;
    }
    overloads.push((rule, confident));
}

pub(crate) fn alias_overloads<'a>(
    ruleset: &'a RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
    category: &str,
    key: &str,
) -> Vec<&'a (RuleType, Options)> {
    alias_overloads_with_confidence(ruleset, type_index, category, key, false)
        .into_iter()
        .map(|(rule, _)| rule)
        .collect()
}

pub(crate) fn alias_overloads_with_confidence<'a>(
    ruleset: &'a RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
    category: &str,
    key: &str,
    coalesce_equivalent: bool,
) -> Overloads<'a> {
    let matched = match_alias(category, key, ruleset, type_index);
    collect_overloads(
        ruleset,
        type_index,
        category,
        key,
        coalesce_equivalent,
        matched.as_ref(),
    )
}

/// Every definition of `category` that takes `key`, given what [`match_alias`]
/// found for the same two.
fn collect_overloads<'a>(
    ruleset: &'a RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
    category: &str,
    key: &str,
    coalesce_equivalent: bool,
    matched: Option<&AliasMatch<'a>>,
) -> Overloads<'a> {
    let exact = match matched {
        None => return SmallVec::new(),
        Some(&AliasMatch::Exact(idxs)) => idxs,
        Some(AliasMatch::Pattern { .. }) => &[],
        Some(&AliasMatch::Scope(alias_idx)) => {
            return smallvec::smallvec![(&ruleset.aliases[alias_idx].1, true)];
        }
    };
    let mut overloads: Overloads<'a> = SmallVec::new();
    for &i in exact {
        push_overload(
            &mut overloads,
            &ruleset.aliases[i].1,
            true,
            coalesce_equivalent,
        );
    }
    if let Some(cat) = ruleset.alias_categories().get(category) {
        let mut patterns = cat.patterns_for_key(key);
        if let Some(&AliasMatch::Pattern { nth, confident }) = matched
            && let Some(pat) = patterns.nth(nth)
        {
            push_overload(
                &mut overloads,
                &ruleset.aliases[pat.alias_idx].1,
                confident,
                coalesce_equivalent,
            );
        }
        for pat in patterns {
            match classify_pattern_match(pat, key, ruleset, type_index) {
                PatternMatch::Confident => push_overload(
                    &mut overloads,
                    &ruleset.aliases[pat.alias_idx].1,
                    true,
                    coalesce_equivalent,
                ),
                PatternMatch::PermissiveOnly => push_overload(
                    &mut overloads,
                    &ruleset.aliases[pat.alias_idx].1,
                    false,
                    coalesce_equivalent,
                ),
                PatternMatch::No => {}
            }
        }
        // A block of its own, `capital_scope = { }`, says which scopes may use it. For a chain,
        // `ROOT.capital_scope = { }`, that is the scope it starts from, not the current one.
        if let Some(sf_idx) = cat.scope_field_idx
            && (key.contains('.') || !overloads.iter().any(|((rule, _), _)| is_block_rule(rule)))
            && is_scope_key(key, ruleset, type_index)
        {
            push_overload(
                &mut overloads,
                &ruleset.aliases[sf_idx].1,
                true,
                coalesce_equivalent,
            );
        }
    }
    // A permissive match stands in for a name the index does not hold. It must
    // not excuse a bad value on a key the rules do know.
    if overloads.iter().any(|&(_, confident)| confident) {
        overloads.retain(|&mut (_, confident)| confident);
    }
    overloads
}

fn loop_var_default(key: &str) -> Option<&'static str> {
    match key {
        "value" => Some("v"),
        "index" => Some("i"),
        "break" => Some("break"),
        _ => None,
    }
}

fn collect_loop_vars(
    alias_inner: &[(RuleType, Options)],
    children: &[Child],
    ast: &cwtools_parser::ast::ParsedFile,
    table: &StringTable,
) -> Vec<String> {
    let mut seeded: Vec<String> = Vec::new();
    for (rule, _) in alias_inner {
        let RuleType::LeafRule {
            left: NewField::SpecificField(key),
            right: NewField::VariableSetField(_),
        } = rule
        else {
            continue;
        };
        let Some(default) = loop_var_default(key.as_str()) else {
            continue;
        };
        seeded.push(cwtools_index::VarIndex::normalize(default));
        for child in children {
            let Child::Leaf(idx) = child else { continue };
            let leaf = &ast.arena.leaves[*idx as usize];
            let matches_key = table
                .with_string(leaf.key.normal, |s| unquote(s).eq_ignore_ascii_case(key))
                .unwrap_or(false);
            if matches_key {
                let norm = with_leaf_value_str(&leaf.value, table, |name| {
                    cwtools_index::VarIndex::normalize(name)
                });
                if !norm.is_empty() {
                    seeded.push(norm);
                }
            }
        }
    }
    seeded
}

#[allow(clippy::too_many_arguments)]
#[tracing::instrument(level = "trace", skip_all)]
pub(super) fn validate_alias_usage<'a>(
    ctx: &ValidationCtx<'a>,
    category: &str,
    key: &str,
    leaf: Option<&cwtools_parser::ast::Leaf>,
    clause_children: Option<&[Child]>,
    fallback_pos: (u32, u16),
    scope_context: &mut Option<ScopeContext>,
    errors: &mut Vec<ValidationError>,
    kept: &KeptMatch<'_, 'a>,
) {
    let Some(memo_key) = ctx.alias_memo_key(category, key, leaf, clause_children, scope_context)
    else {
        validate_alias_usage_uncached(
            ctx,
            category,
            key,
            leaf,
            clause_children,
            fallback_pos,
            scope_context,
            errors,
            kept,
        );
        return;
    };
    if ctx.alias_memo_replay(&memo_key, errors) {
        return;
    }
    let mut produced = Vec::new();
    validate_alias_usage_uncached(
        ctx,
        category,
        key,
        leaf,
        clause_children,
        fallback_pos,
        scope_context,
        &mut produced,
        kept,
    );
    if !ctx.stop_traversal() {
        ctx.alias_memo_store(memo_key, &produced);
    }
    errors.append(&mut produced);
}

#[allow(clippy::too_many_arguments)]
fn validate_alias_usage_uncached<'a>(
    ctx: &ValidationCtx<'a>,
    category: &str,
    key: &str,
    leaf: Option<&cwtools_parser::ast::Leaf>,
    clause_children: Option<&[Child]>,
    fallback_pos: (u32, u16),
    scope_context: &mut Option<ScopeContext>,
    errors: &mut Vec<ValidationError>,
    kept: &KeptMatch<'_, 'a>,
) {
    if ctx.stop_traversal() {
        return;
    }
    let table = ctx.table;
    let file_path = ctx.file_path;
    let ruleset = ctx.ruleset;
    // Borrow the kept match: copying it out stalls the exact-key path.
    let searched;
    let matched = match kept {
        Some((name, found)) if *name == category => Some(found),
        _ => {
            searched = match_alias(category, key, ruleset, ctx.type_index);
            searched.as_ref()
        }
    };
    let mut overloads_conf =
        collect_overloads(ruleset, ctx.type_index, category, key, true, matched);
    // A leaf such as `= yes`, `= <type>` or `= value_set[...]` is not a candidate for a block when
    // a block overload exists: it would accept the block, or report `{...}` as a name.
    // Likewise a block overload has nothing to say about a word or a number.
    // Exclude them from the budget and scope checks as well as validation.
    if let Some(leaf) = leaf {
        let clause = matches!(&leaf.value, Value::Clause(_));
        if clause && overloads_conf.iter().any(|((rt, _), _)| is_block_rule(rt)) {
            overloads_conf.retain(|((rt, _), _)| !is_word_leaf(rt, ctx.game));
        } else if !clause && overloads_conf.iter().any(|((rt, _), _)| !is_block_rule(rt)) {
            overloads_conf.retain(|((rt, _), _)| !is_block_rule(rt));
        }
        retain_written_form(ctx, &mut overloads_conf, &leaf.value);
    }
    if overloads_conf.is_empty() {
        return;
    }
    let key_end = leaf.map(|l| key_token_end(l, key, table));
    if overloads_conf.len() > 1 {
        let branch_pos = leaf.map(|leaf| leaf.pos.start).unwrap_or(SourcePos {
            line: fallback_pos.0,
            col: fallback_pos.1,
        });
        if !ctx.reserve_alias_branches(overloads_conf.len(), branch_pos, key_end) {
            return;
        }
    }

    if ctx.scope_checks
        && key.contains('.')
        && !looks_like_data_ref(key)
        && let Some(sc) = scope_context.as_mut()
        && !sc.registry.is_empty()
    {
        let saved = sc.save();
        let result = sc.change_scope(key);
        sc.restore(saved);
        if matches!(result, cwtools_game::scope_engine::ScopeResult::NotFound) {
            let code = &error_codes::CW248_INVALID_SCOPE_COMMAND;
            let (line, col) = leaf
                .map(|l| (l.pos.start.line, l.pos.start.col))
                .unwrap_or(fallback_pos);
            let mut err = ValidationError::from_code(code, file_path, line, col, &[key]);
            if let Some(end) = key_end {
                err = err.with_end(end);
            }
            errors.push(err);
        }
    }

    if let Some(leaf) = leaf
        && matches!(matched, Some(AliasMatch::Scope(_)))
    {
        let range = SourceRange {
            start: leaf.pos.start,
            end: key_token_end(leaf, key, table),
        };
        errors.extend(match unknown_country_tag(ctx, key) {
            Some(tag) => Some(unknown_country_tag_error(ctx, &tag, range)),
            None => unknown_state_error(ctx, "Block", key, range),
        });
    }

    if ctx.scope_checks
        && category != "modifier"
        && let Some(sc) = scope_context.as_ref()
    {
        let reg = sc.registry.as_ref();
        let current = sc.current();
        let wrong_scope = |(rule, confident): &(&(RuleType, Options), bool)| {
            *confident && !scope_matches_required(current, reg, &rule.1.required_scopes)
        };
        let confident = overloads_conf.iter().filter(|(_, c)| *c).count();
        let wrong = overloads_conf.iter().filter(|o| wrong_scope(o)).count();
        if 0 < wrong && wrong < confident {
            // An overload for another scope would accept what the ones for this scope reject.
            overloads_conf.retain(|o| !wrong_scope(o));
        } else if 0 < wrong {
            let mut expected: Vec<String> = overloads_conf
                .iter()
                .filter(|(_, c)| *c)
                .flat_map(|((_, o), _)| o.required_scopes.iter().cloned())
                .collect();
            expected.sort_unstable();
            expected.dedup();
            let code = match category {
                "trigger" => &error_codes::CW104_INCORRECT_TRIGGER_SCOPE,
                "effect" => &error_codes::CW105_INCORRECT_EFFECT_SCOPE,
                _ => &error_codes::CW106_INCORRECT_SCOPE_SCOPE,
            };
            let (line, col) = leaf
                .map(|l| (l.pos.start.line, l.pos.start.col))
                .unwrap_or(fallback_pos);
            let mut err = ValidationError::from_code(
                code,
                file_path,
                line,
                col,
                &[key, &reg.name_of(current), &expected.join(" or ")],
            );
            if let Some(end) = key_end {
                err = err.with_end(end);
            }
            errors.push(err);
        }
    }

    if let Some(leaf) = leaf
        && matches!(&leaf.value, Value::Clause(_))
        && let Some(((mrt, opts), _)) = overloads_conf
            .iter()
            .find(|((rt, opts), _)| rule_right_is_math_expr(rt) && !opts.value_required_quotes)
    {
        validate_leaf(ctx, leaf, mrt, opts, scope_context, errors);
        return;
    }

    if let Some(leaf) = leaf {
        for ((rule_type, opts), _) in &overloads_conf {
            let key = Some(leaf.key.normal);
            check_required_instances(ctx, key, &leaf.value, leaf.pos, rule_type, opts, errors);
        }
    }

    // Without the base game, a rule keyed by a list of names it defines takes any
    // modifier, so its `float` is only a guess at what this one takes.
    if category == "modifier"
        && ctx.game == Some(cwtools_game::Game::Hoi4)
        && overloads_conf.iter().all(|&(_, confident)| !confident)
        && leaf.is_some_and(|leaf| is_modifier_switch_or_variable(ctx, &leaf.value))
    {
        return;
    }

    let mut best: Option<Vec<ValidationError>> = None;
    let clause_overload = leaf.is_some_and(|leaf| matches!(&leaf.value, Value::Clause(_)));
    let mut best_is_block = false;
    let mut unknown_name: Option<Vec<ValidationError>> = None;
    let mut accepted_blindly = false;
    let mut only_match: Option<ValidationError> = None;
    let mut temp: Vec<ValidationError> = Vec::new();
    for &((rule_type, opts), _) in &overloads_conf {
        temp.clear();
        match rule_type {
            RuleType::LeafRule { .. } => {
                if let Some(leaf) = leaf {
                    validate_leaf(ctx, leaf, rule_type, opts, scope_context, &mut temp);
                } else {
                    let (line, col) = fallback_pos;
                    temp.push(alias_mismatch_error(
                        file_path,
                        "single value",
                        "{...}",
                        line,
                        col,
                        None,
                    ));
                }
            }
            RuleType::NodeRule {
                rules: alias_inner, ..
            } => {
                let children = clause_children.or_else(|| match leaf.map(|l| &l.value) {
                    Some(Value::Clause(ch)) => Some(ch.as_slice()),
                    _ => None,
                });
                if let Some(children) = children {
                    let saved = scope_context.as_ref().map(|sc| sc.save());
                    if let Some(sc) = scope_context.as_mut() {
                        enter_block_scope(sc, key, BlockKey::Scope, opts, ctx.game, ctx.type_index);
                    }
                    let loop_var_base = ctx.loop_vars.borrow().len();
                    let seeded = collect_loop_vars(alias_inner, children, ctx.ast, table);
                    if !seeded.is_empty() {
                        ctx.loop_vars.borrow_mut().extend(seeded);
                    }
                    validate_children(
                        ctx,
                        children,
                        alias_inner,
                        scope_context,
                        leaf.map(|l| (l.pos.start.line, l.pos.start.col))
                            .unwrap_or(fallback_pos),
                        &mut temp,
                    );
                    ctx.loop_vars.borrow_mut().truncate(loop_var_base);
                    if let (Some(saved), Some(sc)) = (saved, scope_context.as_mut()) {
                        sc.restore(saved);
                    }
                } else if !key.contains('$') {
                    let (value, line, col) = leaf
                        .map(|l| {
                            (
                                leaf_value_to_string(&l.value, table),
                                l.pos.start.line,
                                l.pos.start.col,
                            )
                        })
                        .unwrap_or_else(|| (String::new(), fallback_pos.0, fallback_pos.1));
                    temp.push(alias_mismatch_error(
                        file_path, "block", &value, line, col, key_end,
                    ));
                }
            }
            _ => continue,
        }

        if temp.is_empty() {
            if let Some(msg) = opts.error_if_only_match.as_ref() {
                if only_match.is_none() {
                    let sev = opts
                        .severity
                        .as_ref()
                        .map(severity_to_error)
                        .unwrap_or(ErrorSeverity::Error);
                    let (line, col) = leaf
                        .map(|l| (l.pos.start.line, l.pos.start.col))
                        .unwrap_or(fallback_pos);
                    let mut custom = ValidationError::from_code_with(
                        &error_codes::CW272_FROM_RULES_CUSTOM_ERROR,
                        sev,
                        file_path,
                        line,
                        col,
                        msg.clone(),
                    );
                    if let Some(end) = key_end {
                        custom = custom.with_end(end);
                    }
                    only_match = Some(custom);
                }
                continue;
            }
            if overloads_conf.len() > 1
                && leaf.is_some_and(|leaf| accepts_unknown_name(ctx, rule_type, &leaf.value))
            {
                accepted_blindly = true;
                continue;
            }
            return; // clean match — accept with no errors
        }
        if unknown_name.is_none() && only_unknown_names(&temp) {
            unknown_name = Some(temp.clone());
        }
        let is_block = clause_overload && matches!(rule_type, RuleType::NodeRule { .. });
        match &best {
            Some(_) if best_is_block && !is_block => {}
            Some(_) if is_block && !best_is_block => {
                best = Some(std::mem::take(&mut temp));
                best_is_block = true;
            }
            Some(b)
                if b.len() < temp.len()
                    || (b.len() == temp.len()
                        && (first_failure(b), is_wrong_scope(b))
                            >= (first_failure(&temp), is_wrong_scope(&temp))) => {}
            _ => {
                best = Some(std::mem::take(&mut temp));
                best_is_block = is_block;
            }
        }
    }

    if let Some(custom) = only_match {
        errors.push(custom);
    } else if accepted_blindly {
        errors.extend(unknown_name.unwrap_or_default());
    } else if let Some(b) = best {
        errors.extend(b);
    }
}

fn is_block_rule(rule: &RuleType) -> bool {
    matches!(rule, RuleType::NodeRule { .. })
}

/// The rules inside the block that `rule` takes.
fn block_rules(rule: &RuleType) -> &[(RuleType, Options)] {
    match rule {
        RuleType::NodeRule { rules, .. } => rules,
        _ => &[],
    }
}

/// Whether `rule` takes a block such as `{ x = 5 }`, with any name for the `x`.
fn is_short_form(rule: &RuleType) -> bool {
    block_rules(rule)
        .iter()
        .any(|(rule, _)| takes_any_name(rule))
}

/// Whether `rule` takes a block such as `{ var = x value = 5 }`, with fixed names only.
fn is_long_form(rule: &RuleType) -> bool {
    is_block_rule(rule)
        && block_rules(rule)
            .iter()
            .all(|(rule, _)| get_rule_key(rule).is_some())
}

/// Drops the overloads for the form that `block` is not written in. The short form would read
/// `{ var = x valu = 5 }` as two names, and all the long form knows about a mistake inside
/// `{ x = { ... } }` is that it has no field `x`.
fn retain_written_form(ctx: &ValidationCtx, overloads: &mut Overloads, block: &Value) {
    let Value::Clause(children) = block else {
        return;
    };
    if ctx.game != Some(Game::Hoi4) || !overloads.iter().any(|((rt, _), _)| is_short_form(rt)) {
        return;
    }
    let fields_of = |form: fn(&RuleType) -> bool| {
        let rules = overloads.iter().map(|((rule, _), _)| rule);
        rules
            .filter(move |rule| form(rule))
            .flat_map(block_rules)
            .filter_map(|(rule, _)| get_rule_key(rule))
    };
    let is_long = fields_of(is_long_form).any(|field| {
        children
            .iter()
            .any(|child| child_key_matches(child, ctx.ast, ctx.table, field))
            && !fields_of(is_short_form).any(|shared| shared.eq_ignore_ascii_case(field))
    });
    let other_form = if is_long { is_short_form } else { is_long_form };
    overloads.retain(|((rule, _), _)| !other_form(rule));
}

/// Whether `rule` takes a single word, which says nothing about a block.
fn is_word_leaf(rule: &RuleType, game: Option<Game>) -> bool {
    let RuleType::LeafRule { right, .. } = rule else {
        return false;
    };
    match right {
        NewField::SpecificField(_)
        | NewField::TypeField(_)
        | NewField::VariableGetField(_)
        | NewField::VariableSetField(_) => true,
        NewField::LocalisationField { .. } | NewField::ScalarField => game == Some(Game::Hoi4),
        _ => false,
    }
}

/// Where an overload first fails. Cardinality errors are end-of-block checks,
/// so they rank after every leaf: an overload that only lacks a field got
/// further than one that rejects a leaf.
fn first_failure(errors: &[ValidationError]) -> (u32, u16) {
    const END: (u32, u16) = (u32::MAX, u16::MAX);
    errors
        .iter()
        .map(|e| match e.code {
            Some(id) if id == error_codes::CW242_WRONG_NUMBER.id => END,
            _ => (e.line, e.col),
        })
        .min()
        .unwrap_or(END)
}

fn alias_mismatch_error(
    file_path: &crate::FilePath,
    expected: &str,
    value: &str,
    line: u32,
    col: u16,
    end: Option<SourcePos>,
) -> ValidationError {
    let code = &error_codes::CW267_UNEXPECTED_ALIAS_KEY_VALUE;
    let err = ValidationError::from_code(code, file_path, line, col, &[expected, value]);
    match end {
        Some(end) => err.with_end(end),
        None => err,
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        CancelFlag, FilePaths, Prepared, ValidationError, build_scope_registry_arc,
        validate_prepared_cancellable, validate_prepared_inner,
    };
    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_converter::ast_to_ruleset;
    use cwtools_string_table::string_table::StringTable;

    const RECURSIVE_RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[effect] = alias_match_left[effect] }
alias[effect:recurse] = { alias_name[effect] = alias_match_left[effect] }
## severity = warning
alias[effect:recurse] = { alias_name[effect] = alias_match_left[effect] }
"#;

    fn recursive_script(depth: usize) -> String {
        let mut script = String::from("foo = {\n");
        for _ in 0..depth {
            script.push_str("recurse = {\n");
        }
        script.push_str("bad = nope\n");
        for _ in 0..=depth {
            script.push_str("}\n");
        }
        script
    }

    fn prepared_for(rules_src: &str) -> (StringTable, cwtools_rules::rules_types::RuleSet) {
        let table = StringTable::new();
        let ruleset = ast_to_ruleset(&parse_string(rules_src, &table), &table);
        (table, ruleset)
    }

    fn branches_for(depth: usize) -> (Vec<ValidationError>, usize) {
        let (table, ruleset) = prepared_for(RECURSIVE_RULES);
        let parsed = parse_string(&recursive_script(depth), &table);
        let registry = build_scope_registry_arc(&ruleset, None);
        let prepared = Prepared {
            ruleset: &ruleset,
            table: &table,
            game: None,
            type_index: None,
            modifier_keys: None,
            loc_index: None,
            extra_loc_keys: None,
            inline_scripts: None,
            registry: registry.as_ref(),
            scope_checks: false,
            var_checks: false,
        };
        validate_prepared_inner(
            &parsed,
            FilePaths::same("game/common/foo/test.txt"),
            &prepared,
            None,
            None,
        )
    }

    #[test]
    fn alias_overloads_keep_declaration_order_and_drop_permissive_matches() {
        let (_, ruleset) = prepared_for(
            r#"
enums = { enum[resource] = { oil steel } }
alias[effect:add_oil] = scalar
alias[effect:add_value[flags]] = int
alias[effect:add_enum[resource]] = int
alias[effect:add_enum[resource]] = int
alias[effect:add_value[other]] = scalar
alias[effect:set_enum[resource]] = int
alias[effect:set_value[flags]] = int
alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
"#,
        );
        for (category, key, expected) in [
            // An exact key still collects the patterns that take it.
            ("effect", "add_oil", vec![(0, true), (2, true)]),
            ("effect", "Add_Oil", vec![(0, true)]),
            // A permissive pattern comes first and a later confident one drops it.
            ("effect", "add_steel", vec![(2, true)]),
            ("effect", "add_wood", vec![(1, false), (4, false)]),
            // The first candidate pattern rejects the key.
            ("effect", "set_wood", vec![(6, false)]),
            ("effect", "ROOT", vec![(7, true)]),
            ("effect", "nothing", vec![]),
            ("unlisted", "anything", vec![]),
        ] {
            let overloads: Vec<_> =
                super::alias_overloads_with_confidence(&ruleset, None, category, key, true)
                    .into_iter()
                    .map(|(rule, confident)| {
                        let idx = ruleset
                            .aliases
                            .iter()
                            .position(|(_, alias)| std::ptr::eq(alias, rule));
                        (idx.expect("overload from this ruleset"), confident)
                    })
                    .collect();
            assert_eq!(overloads, expected, "{category}:{key}");
        }
    }

    fn clause_overload_errors(rules: &str) -> Vec<ValidationError> {
        overload_errors(
            rules,
            "foo = { recurse = { unexpected_a = yes unexpected_b = yes } }\n",
        )
    }

    fn overload_errors(rules: &str, script: &str) -> Vec<ValidationError> {
        let source = format!(
            "types = {{ type[foo] = {{ path = \"game/common/foo\" }} }}\nfoo = {{ alias_name[effect] = alias_match_left[effect] }}\n{rules}"
        );
        let (table, ruleset) = prepared_for(&source);
        let parsed = parse_string(script, &table);
        let registry = build_scope_registry_arc(&ruleset, None);
        let prepared = Prepared {
            ruleset: &ruleset,
            table: &table,
            game: None,
            type_index: None,
            modifier_keys: None,
            loc_index: None,
            extra_loc_keys: None,
            inline_scripts: None,
            registry: registry.as_ref(),
            scope_checks: false,
            var_checks: false,
        };
        validate_prepared_inner(
            &parsed,
            FilePaths::same("game/common/foo/test.txt"),
            &prepared,
            None,
            None,
        )
        .0
    }

    #[test]
    fn failed_clause_overload_beats_leaf_shape_mismatch_in_either_order() {
        const LEAF_FIRST: &str = r#"
            alias[effect:recurse] = bool
            alias[effect:recurse] = { known = scalar }
        "#;
        const BLOCK_FIRST: &str = r#"
            alias[effect:recurse] = { known = scalar }
            alias[effect:recurse] = bool
        "#;

        for rules in [LEAF_FIRST, BLOCK_FIRST] {
            let errors = clause_overload_errors(rules);
            assert_eq!(
                errors
                    .iter()
                    .filter(|error| error.code == Some("CW263"))
                    .count(),
                2,
                "the two unexpected fields should be retained: {errors:?}"
            );
            assert!(
                errors.iter().all(|error| error.code != Some("CW240")),
                "the leaf shape mismatch should not hide the clause errors: {errors:?}"
            );
        }
    }

    /// `= yes` accepts a block in `field_matches_value`, so it must not shadow
    /// the block overload for the same key (#1202).
    const YES_AND_BLOCK: &str = r#"
        alias[effect:recurse] = yes
        alias[effect:recurse] = { known = scalar }
    "#;

    fn codes(errors: &[ValidationError]) -> Vec<Option<&str>> {
        errors.iter().map(|error| error.code).collect()
    }

    #[test]
    fn specific_leaf_overload_does_not_shadow_the_block_overload() {
        let reversed = r#"
            alias[effect:recurse] = { known = scalar }
            alias[effect:recurse] = yes
        "#;
        for rules in [YES_AND_BLOCK, reversed] {
            let errors = overload_errors(
                rules,
                "foo = { recurse = { known = 1 unexpected = yes } }\n",
            );
            assert_eq!(
                codes(&errors),
                [Some("CW263")],
                "the undeclared field must reach the block overload: {errors:?}"
            );
        }
    }

    #[test]
    fn specific_leaf_overload_still_accepts_its_own_value() {
        let errors = overload_errors(YES_AND_BLOCK, "foo = { recurse = yes }\n");
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn block_overload_accepts_its_declared_fields() {
        let errors = overload_errors(YES_AND_BLOCK, "foo = { recurse = { known = 1 } }\n");
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn specific_leaf_overload_alone_keeps_accepting_a_block() {
        let errors = overload_errors(
            "alias[effect:recurse] = yes\n",
            "foo = { recurse = { unexpected = yes } }\n",
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn type_leaf_overload_does_not_shadow_the_block_overload() {
        for rules in [
            "alias[effect:recurse] = <event.country>\nalias[effect:recurse] = { known = scalar }\n",
            "alias[effect:recurse] = { known = scalar }\nalias[effect:recurse] = <event.country>\n",
        ] {
            let errors = overload_errors(
                rules,
                "foo = { recurse = { known = 1 unexpected = yes } }\n",
            );
            assert_eq!(codes(&errors), [Some("CW263")], "{errors:?}");
            let errors = overload_errors(rules, "foo = { recurse = my_event.1 }\n");
            assert!(errors.is_empty(), "{errors:?}");
        }
    }

    #[test]
    fn ignored_specific_leaf_neither_waives_block_scope_nor_consumes_branch_budget() {
        let (table, ruleset) = prepared_for(
            r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[effect] = alias_match_left[effect] }
## scope = country
alias[effect:pick] = yes
## scope = state
alias[effect:pick] = { known = scalar }
"#,
        );
        let game = cwtools_game::constants::Game::Hoi4;
        let registry = build_scope_registry_arc(&ruleset, Some(game));
        let prepared = Prepared {
            ruleset: &ruleset,
            table: &table,
            game: Some(game),
            type_index: None,
            modifier_keys: None,
            loc_index: None,
            extra_loc_keys: None,
            inline_scripts: None,
            registry: registry.as_ref(),
            scope_checks: true,
            var_checks: false,
        };
        let validate = |text| {
            let parsed = parse_string(text, &table);
            validate_prepared_inner(
                &parsed,
                FilePaths::same("game/common/foo/test.txt"),
                &prepared,
                None,
                None,
            )
        };

        let (errors, block_branches) = validate("foo = { pick = { known = 1 } }");
        assert_eq!(codes(&errors), [Some("CW105")], "{errors:?}");
        assert_eq!(block_branches, 0, "only the block overload is eligible");

        let (errors, scalar_branches) = validate("foo = { pick = yes }");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(scalar_branches, 0, "only the plain overload is eligible");
    }

    #[test]
    fn recursive_overloads_memoize_instead_of_exhausting_the_budget() {
        let (errors, branches) = branches_for(20);
        assert!(
            errors.iter().all(|error| error.code != Some("CW277")),
            "the memo must keep the file under the branch limit: {errors:?}"
        );
        assert!(
            errors.iter().any(|error| error.code == Some("CW263")),
            "the file must validate to the deepest invalid field: {errors:?}"
        );
        assert!(
            branches < 65_536,
            "expected fewer branches than the budget, evaluated {branches}"
        );
    }

    #[test]
    fn memoized_recursion_does_not_grow_exponentially_with_depth() {
        let (_, shallow) = branches_for(20);
        let (_, deeper) = branches_for(24);
        assert!(
            deeper - shallow <= 32,
            "four more levels should cost a few branches, went from {shallow} to {deeper}"
        );
    }

    /// A cancelled run must stop inside the nested alias expansion and never
    /// report its partial result (#1196).
    #[test]
    fn cancellation_stops_nested_alias_traversal_early_without_partial_results() {
        const DEPTH: usize = 20;
        let (table, ruleset) = prepared_for(RECURSIVE_RULES);
        let parsed = parse_string(&recursive_script(DEPTH), &table);
        let registry = build_scope_registry_arc(&ruleset, None);
        let prepared = Prepared {
            ruleset: &ruleset,
            table: &table,
            game: None,
            type_index: None,
            modifier_keys: None,
            loc_index: None,
            extra_loc_keys: None,
            inline_scripts: None,
            registry: registry.as_ref(),
            scope_checks: false,
            var_checks: false,
        };
        let path = "game/common/foo/test.txt";

        let control = CancelFlag::default();
        let (full_errors, full_branches) = validate_prepared_inner(
            &parsed,
            FilePaths::same(path),
            &prepared,
            None,
            Some(&control),
        );
        assert!(
            full_errors.iter().any(|error| error.code == Some("CW263")),
            "the control must reach the deepest invalid field: {full_errors:?}"
        );
        assert!(
            control.polls() > 2,
            "the traversal must poll: {}",
            control.polls()
        );

        // Half the control's polls lands deep inside the nested expansion.
        let trip = control.polls() / 2;
        let tripped = CancelFlag::default();
        tripped.cancel_at_poll(trip);
        let (partial_errors, partial_branches) = validate_prepared_inner(
            &parsed,
            FilePaths::same(path),
            &prepared,
            None,
            Some(&tripped),
        );
        assert!(
            tripped.polls() < control.polls(),
            "the cancelled traversal must exit early: {} vs {}",
            tripped.polls(),
            control.polls()
        );
        assert!(
            partial_branches > 0 && partial_branches < full_branches,
            "the trip must land mid-expansion, after some branches and before all: \
             {partial_branches} of {full_branches}"
        );
        assert!(
            partial_errors.len() < full_errors.len(),
            "the cancelled run must leave later blocks unvisited"
        );

        // The public entry point reports cancellation, never the partial errors.
        let tripped = CancelFlag::default();
        tripped.cancel_at_poll(trip);
        assert!(
            validate_prepared_cancellable(&parsed, FilePaths::same(path), &prepared, &tripped)
                .is_none(),
            "a cancelled nested-alias traversal must not return partial success"
        );
    }
}
