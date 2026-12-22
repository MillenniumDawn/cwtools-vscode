use cwtools_game::scope_engine::ScopeContext;
use cwtools_parser::{
    ast::{Child, SourcePos, Value},
    unquote,
};
use cwtools_rules::rules_types::*;
use cwtools_string_table::string_table::StringTable;
use smallvec::SmallVec;

use crate::common::*;
use crate::ctx::ValidationCtx;
use crate::scope::{enter_block_scope, scope_matches_required};
use cwtools_error_codes as error_codes;

use super::children::{rule_right_is_math_expr, validate_children};
use super::leaf::validate_leaf;
use super::matching::{AliasMatch, PatternMatch, classify_pattern_match, is_scope_key};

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

/// The definitions that spell `key` out, falling back to its lowercase form.
fn push_exact_overloads<'a>(
    overloads: &mut Overloads<'a>,
    ruleset: &'a RuleSet,
    category: &str,
    key: &str,
    coalesce_equivalent: bool,
) {
    let Some(exact) = ruleset.alias_exact().get(category) else {
        return;
    };
    let idxs = exact.get(key).or_else(|| {
        if key.bytes().any(|b| b.is_ascii_uppercase()) {
            exact.get(key.to_ascii_lowercase().as_str())
        } else {
            None
        }
    });
    for &i in idxs.into_iter().flatten() {
        push_overload(overloads, &ruleset.aliases[i].1, true, coalesce_equivalent);
    }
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
    resume_alias_overloads(
        ruleset,
        type_index,
        category,
        key,
        coalesce_equivalent,
        None,
    )
}

/// [`alias_overloads_with_confidence`] starting from where `matched`, the
/// candidate test for the same category and key, stopped.
fn resume_alias_overloads<'a>(
    ruleset: &'a RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
    category: &str,
    key: &str,
    coalesce_equivalent: bool,
    matched: Option<AliasMatch<'a>>,
) -> Overloads<'a> {
    let mut overloads: Overloads<'a> = SmallVec::new();
    let unsearched = match matched {
        Some(AliasMatch::Scope(alias_idx)) => {
            push_overload(
                &mut overloads,
                &ruleset.aliases[alias_idx].1,
                true,
                coalesce_equivalent,
            );
            None
        }
        Some(AliasMatch::Pattern {
            category,
            alias_idx,
            confident,
            rest,
        }) => {
            push_overload(
                &mut overloads,
                &ruleset.aliases[alias_idx].1,
                confident,
                coalesce_equivalent,
            );
            Some((category, rest))
        }
        Some(AliasMatch::Direct) | None => {
            push_exact_overloads(&mut overloads, ruleset, category, key, coalesce_equivalent);
            ruleset
                .alias_categories()
                .get(category)
                .map(|cat| (cat, cat.patterns_for_key(key)))
        }
    };
    if let Some((cat, patterns)) = unsearched {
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
        if let Some(sf_idx) = cat.scope_field_idx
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
    matched: Option<AliasMatch<'a>>,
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
            matched,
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
        matched,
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
    matched: Option<AliasMatch<'a>>,
) {
    if ctx.stop_traversal() {
        return;
    }
    let table = ctx.table;
    let file_path = ctx.file_path;
    let ruleset = ctx.ruleset;
    let mut overloads_conf =
        resume_alias_overloads(ruleset, ctx.type_index, category, key, true, matched);
    // The specific leaf is not a candidate for a block when a block overload
    // exists. Exclude it from the budget and scope checks as well as validation.
    if leaf.is_some_and(|leaf| matches!(&leaf.value, Value::Clause(_)))
        && overloads_conf
            .iter()
            .any(|((rt, _), _)| matches!(rt, RuleType::NodeRule { .. }))
    {
        overloads_conf.retain(|((rt, _), _)| {
            !matches!(
                rt,
                RuleType::LeafRule {
                    right: NewField::SpecificField(_),
                    ..
                }
            )
        });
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

    if ctx.scope_checks
        && category != "modifier"
        && let Some(sc) = scope_context.as_ref()
    {
        let reg = sc.registry.as_ref();
        let current = sc.current();
        let mut any_confident = false;
        let mut any_ok = false;
        for &((_, opts), confident) in &overloads_conf {
            if !confident {
                continue;
            }
            any_confident = true;
            if scope_matches_required(current, reg, &opts.required_scopes) {
                any_ok = true;
                break;
            }
        }
        if any_confident && !any_ok {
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

    let mut best: Option<Vec<ValidationError>> = None;
    let clause_overload = leaf.is_some_and(|leaf| matches!(&leaf.value, Value::Clause(_)));
    let mut best_is_block = false;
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
                        file_path, category, "{...}", line, col, None,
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
                        enter_block_scope(sc, key, opts, ctx.game, true, ctx.type_index);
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
                } else {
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
                        file_path, category, &value, line, col, key_end,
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
            return; // clean match — accept with no errors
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
                    || (b.len() == temp.len() && first_failure(b) >= first_failure(&temp)) => {}
            _ => {
                best = Some(std::mem::take(&mut temp));
                best_is_block = is_block;
            }
        }
    }

    if let Some(custom) = only_match {
        errors.push(custom);
    } else if let Some(b) = best {
        errors.extend(b);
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
    category: &str,
    value: &str,
    line: u32,
    col: u16,
    end: Option<SourcePos>,
) -> ValidationError {
    let code = &error_codes::CW267_UNEXPECTED_ALIAS_KEY_VALUE;
    let err = ValidationError::from_code(code, file_path, line, col, &[category, value]);
    match end {
        Some(end) => err.with_end(end),
        None => err,
    }
}

#[cfg(test)]
mod tests {
    use crate::rule_core::matching::match_alias;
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
    fn resuming_the_candidate_match_resolves_like_a_fresh_search() {
        let (_, ruleset) = prepared_for(
            r#"
enums = { enum[resource] = { oil } }
alias[effect:add_manpower] = int
alias[effect:add_value[flags]] = int
alias[effect:add_enum[resource]] = int
alias[effect:add_enum[resource]] = int
alias[effect:add_value[other]] = scalar
alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
"#,
        );
        for (category, key, takes_key, overloads) in [
            ("effect", "add_manpower", true, 1),
            ("effect", "Add_Manpower", true, 1),
            // A permissive pattern comes first and a later confident one drops it.
            ("effect", "add_oil", true, 1),
            ("effect", "add_wood", true, 2),
            ("effect", "ROOT", true, 1),
            ("effect", "nothing", false, 0),
            ("unlisted", "anything", true, 0),
        ] {
            let resolve = |matched| {
                super::resume_alias_overloads(&ruleset, None, category, key, true, matched)
                    .into_iter()
                    .map(|(rule, confident)| (std::ptr::from_ref(rule), confident))
                    .collect::<Vec<_>>()
            };
            let matched = match_alias(category, key, &ruleset, None);
            assert_eq!(matched.is_some(), takes_key, "{category}:{key}");
            let fresh = resolve(None);
            assert_eq!(fresh.len(), overloads, "{category}:{key}");
            assert_eq!(resolve(matched), fresh, "{category}:{key}");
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
        assert!(scalar_branches > block_branches);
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
