//! Which rules and scopes apply at a cursor position. Hover, completion and navigation use this
//! instead of running validation.

use cwtools_game::scope_engine::{ScopeContext, ScopeId};
use cwtools_parser::{
    ast::{Child, Leaf, ParsedFile, SourcePos, SourceRange, Value},
    unquote,
};
use cwtools_rules::rules_types::*;

use crate::common::leaf_value_to_string;
use crate::ctx::{AliasBranchBudget, InlineScriptExpansionBudget, SubtypeMergeMemo, ValidationCtx};
use crate::resolve::{
    DispatchInput, PathCandidate, ResolvedType, find_rules_by_name, find_type_from_candidates,
    grandchild_candidates_for_wrapper, path_candidates_for_file, refine_grandchild_type,
    resolve_root_child,
};
use crate::rule_core::{
    MatchingCandidatesIndex, alias_overloads, alias_overloads_with_confidence,
    flattened_subtype_rules, matching_candidates, matching_candidates_from_refs,
    merged_rules_for_type,
};
use crate::scope::{BlockKey, enter_block_scope, seed_root_scope};
use crate::{Prepared, initial_scope_context};
use std::cell::RefCell;
use std::sync::Arc;

#[derive(Debug, Clone, Copy)]
pub struct ScopeTransition {
    pub range: SourceRange,
    pub ambient: ScopeId,
    pub resolved: ScopeId,
}

#[derive(Debug, Clone)]
pub struct LeafAtPos {
    pub key: String,
    pub value: String,
    pub in_value: bool,
    pub line: u32,
    pub col: u16,
}

#[derive(Debug, Clone, Default)]
pub struct RuleContext {
    pub child_rules: Vec<(RuleType, Options)>,
    pub value_rules: Vec<(RuleType, Options)>,
    pub leaf: Option<LeafAtPos>,
    pub scope: Option<ScopeContext>,
}

/// A rule-body-bound matcher that reuses its immutable key index across queries.
/// Construct one when walking the same body repeatedly (for example, semantic tokens).
pub struct RuleBodyMatcher<'a> {
    rules: RuleBody<'a>,
    index: Option<MatchingCandidatesIndex>,
}

enum RuleBody<'a> {
    Slice(&'a [(RuleType, Options)]),
    References(&'a [&'a (RuleType, Options)]),
}

impl<'a> RuleBodyMatcher<'a> {
    pub fn new(rules: &'a [(RuleType, Options)], ruleset: &RuleSet) -> Self {
        let index = (rules.len() > RULE_BODY_INDEX_MIN_RULES)
            .then(|| MatchingCandidatesIndex::new(rules, ruleset));
        Self {
            rules: RuleBody::Slice(rules),
            index,
        }
    }

    /// Match a borrowed flattened view of rules without cloning nested rule
    /// bodies into a temporary contiguous vector.
    pub fn from_references(rules: &'a [&'a (RuleType, Options)]) -> Self {
        Self {
            rules: RuleBody::References(rules),
            index: None,
        }
    }

    fn candidates(
        &self,
        key: &str,
        ruleset: &RuleSet,
        type_index: Option<&cwtools_index::TypeIndex>,
    ) -> smallvec::SmallVec<[&'a (RuleType, Options); 4]> {
        if let (RuleBody::Slice(rules), Some(index)) = (&self.rules, &self.index) {
            return index.matching_candidates(rules, key, ruleset, type_index);
        }
        match self.rules {
            RuleBody::Slice(rules) => matching_candidates(rules, key, ruleset, type_index),
            RuleBody::References(rules) => {
                matching_candidates_from_refs(rules, key, ruleset, type_index)
            }
        }
    }

    pub fn alias_category_for_key(
        &self,
        ruleset: &RuleSet,
        type_index: Option<&cwtools_index::TypeIndex>,
        key: &str,
    ) -> Option<String> {
        self.candidates(key, ruleset, type_index)
            .iter()
            .find_map(|(rt, _)| match rt {
                RuleType::LeafRule {
                    left: NewField::AliasField(cat),
                    ..
                }
                | RuleType::NodeRule {
                    left: NewField::AliasField(cat),
                    ..
                } => Some(cat.clone()),
                _ => None,
            })
    }

    pub fn value_rules_for_key(
        &self,
        ruleset: &'a RuleSet,
        type_index: Option<&cwtools_index::TypeIndex>,
        key: &str,
    ) -> Vec<&'a (RuleType, Options)> {
        value_rules_for_candidates(
            ruleset,
            type_index,
            key,
            self.candidates(key, ruleset, type_index),
        )
    }

    /// Match a semantic-token key once for both its token class and value
    /// references. Alias detection and value-rule expansion share the same
    /// candidate list instead of repeating path/index matching. A key that is
    /// only free text, such as a parameter of a text, is no alias.
    pub fn semantic_rules_for_key(
        &self,
        ruleset: &'a RuleSet,
        type_index: Option<&cwtools_index::TypeIndex>,
        key: &str,
    ) -> (Vec<&'a (RuleType, Options)>, bool) {
        let candidates = self.candidates(key, ruleset, type_index);
        let is_alias = candidates.iter().any(|(rt, _)| match rt {
            RuleType::LeafRule {
                left: NewField::AliasField(category),
                ..
            }
            | RuleType::NodeRule {
                left: NewField::AliasField(category),
                ..
            } => {
                let index = ruleset.alias_categories().get(category);
                !index.is_some_and(|index| index.takes_any_key())
            }
            _ => false,
        });
        let values = value_rules_for_candidates(ruleset, type_index, key, candidates);
        (values, is_alias)
    }
}

/// Whether a node's range holds the position, both ends included. A leaf ends where
/// the next token starts, so of two neighbors on one line that both hold a position,
/// the later one is there.
fn pos_in_range(line: u32, col: u16, range: &SourceRange) -> bool {
    let target = SourcePos { line, col };
    let (s, e) = (&range.start, &range.end);
    if target.line < s.line || target.line > e.line {
        return false;
    }
    if target.line == s.line && target.col < s.col {
        return false;
    }
    if target.line == e.line && target.col > e.col {
        return false;
    }
    true
}

/// Whether the position is in the leaf. The range of a leaf runs on to the next token, but
/// past its closing brace a block is over.
fn pos_in_leaf(line: u32, col: u16, leaf: &Leaf) -> bool {
    let end = match leaf.value {
        Value::Clause(_) => leaf.value_pos.end,
        _ => leaf.pos.end,
    };
    let start = leaf.pos.start;
    pos_in_range(line, col, &SourceRange { start, end })
}

#[tracing::instrument(skip_all, fields(line, col))]
pub fn rules_at_pos(
    ast: &ParsedFile,
    file_path: &str,
    prepared: &Prepared,
    line: u32,
    col: u16,
    for_completion: bool,
) -> Option<RuleContext> {
    FilePositionResolver::new(file_path, prepared).rules_at_pos(
        ast,
        prepared,
        line,
        col,
        for_completion,
    )
}

pub fn rules_at_pos_with_resolver(
    ast: &ParsedFile,
    resolver: &FilePositionResolver<'_>,
    prepared: &Prepared<'_>,
    line: u32,
    col: u16,
    for_completion: bool,
) -> Option<RuleContext> {
    resolver.rules_at_pos(ast, prepared, line, col, for_completion)
}

/// Reuses path dispatch data for repeated cursor-position rule lookups in one
/// file. The mutable validation and scope context remains per lookup.
pub struct FilePositionResolver<'a> {
    file_path: String,
    path_candidates: Vec<PathCandidate<'a>>,
    subtype_merge_memo: RefCell<SubtypeMergeMemo>,
}

impl<'a> FilePositionResolver<'a> {
    pub fn new(file_path: &str, prepared: &'a Prepared<'a>) -> Self {
        let file_path_lower = file_path.to_lowercase();
        Self {
            file_path: file_path.to_string(),
            path_candidates: path_candidates_for_file(&file_path_lower, prepared.ruleset),
            subtype_merge_memo: RefCell::new(SubtypeMergeMemo::default()),
        }
    }

    pub fn rules_at_pos(
        &self,
        ast: &ParsedFile,
        prepared: &Prepared<'a>,
        line: u32,
        col: u16,
        for_completion: bool,
    ) -> Option<RuleContext> {
        rules_at_pos_from_candidates(
            ast,
            &self.file_path,
            prepared,
            line,
            col,
            for_completion,
            &self.path_candidates,
            &self.subtype_merge_memo,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn rules_at_pos_from_candidates(
    ast: &ParsedFile,
    file_path: &str,
    prepared: &Prepared,
    line: u32,
    col: u16,
    for_completion: bool,
    path_candidates: &[PathCandidate<'_>],
    subtype_merge_memo: &RefCell<SubtypeMergeMemo>,
) -> Option<RuleContext> {
    let ruleset = prepared.ruleset;
    let table = prepared.table;
    let mut scope_context = initial_scope_context(file_path, prepared.registry);
    let file_arc: crate::FilePath = std::sync::Arc::from(file_path);
    let alias_branch_budget = std::cell::RefCell::new(AliasBranchBudget::default());
    let inline_script_expansion_budget =
        std::cell::RefCell::new(InlineScriptExpansionBudget::default());
    let inline_stack = std::cell::RefCell::new(Vec::new());
    let ctx = ValidationCtx {
        ast,
        ruleset,
        table,
        file_path: &file_arc,
        logical_path: file_path,
        game: prepared.game,
        type_index: prepared.type_index,
        modifier_keys: prepared.modifier_keys,
        loc_index: prepared.loc_index,
        extra_loc_keys: prepared.extra_loc_keys,
        inline_scripts: prepared.inline_scripts,
        scope_checks: prepared.scope_checks,
        var_checks: prepared.var_checks,
        loop_vars: std::cell::RefCell::new(Vec::new()),
        in_meta_text: Default::default(),
        alias_branch_budget: &alias_branch_budget,
        inline_script_expansion_budget: &inline_script_expansion_budget,
        inline_stack: &inline_stack,
        alias_memo: std::cell::RefCell::new(crate::ctx::AliasMemo::default()),
        subtype_merge_memo: std::cell::RefCell::new(std::mem::take(
            &mut *subtype_merge_memo.borrow_mut(),
        )),
        type_uses: None,
        // Position resolution is request-scoped and never cancelled (#1196).
        cancel: None,
    };

    let result = (|| {
        let path_type = find_type_from_candidates(path_candidates, None);
        if let Some(td) = path_type
            && td.type_per_file
        {
            let inner_rules = find_rules_by_name(&td.name, ruleset);
            if inner_rules.is_empty() {
                return None;
            }
            return Some(enter_entity(
                &ctx,
                td,
                &ast.root_children,
                inner_rules,
                None,
                &mut scope_context,
                line,
                col,
                for_completion,
            ));
        }

        let child = root_child_at_pos(ast, line, col)?;

        let Child::Leaf(leaf_idx) = child else {
            return None;
        };
        let leaf = &ast.arena.leaves[*leaf_idx as usize];
        let Value::Clause(children) = &leaf.value else {
            return None;
        };
        let root_key = table.get_string(leaf.key.normal).unwrap_or_default();
        if line == leaf.pos.start.line
            && (col as usize) <= leaf.pos.start.col as usize + root_key.chars().count()
        {
            return None;
        }

        let dispatch = DispatchInput {
            ruleset,
            file_path,
            path_candidates,
        };
        match resolve_root_child(&dispatch, &root_key) {
            ResolvedType::Entity {
                type_def,
                inner_rules,
            } => Some(enter_entity(
                &ctx,
                type_def,
                children,
                inner_rules,
                Some(&root_key),
                &mut scope_context,
                line,
                col,
                for_completion,
            )),
            ResolvedType::Wrapper {
                type_def,
                inner_rules,
                skip_tail,
            } => descend_wrapper(
                &ctx,
                children,
                path_candidates,
                type_def,
                &root_key,
                inner_rules,
                skip_tail,
                &mut scope_context,
                line,
                col,
                for_completion,
            ),
            ResolvedType::None => None,
        }
    })();
    *subtype_merge_memo.borrow_mut() = ctx.subtype_merge_memo.into_inner();
    result
}

fn root_child_at_pos(ast: &ParsedFile, line: u32, col: u16) -> Option<&Child> {
    let children = &ast.root_children;
    let start =
        children.partition_point(|child| child_source_range(child, &ast.arena).end.line < line);
    children[start..]
        .iter()
        .take_while(|child| child_source_range(child, &ast.arena).start.line <= line)
        .filter(|child| match child {
            Child::Leaf(idx) => pos_in_leaf(line, col, &ast.arena.leaves[*idx as usize]),
            Child::LeafValue(idx) => {
                pos_in_range(line, col, &ast.arena.leaf_values[*idx as usize].pos)
            }
            Child::Comment(_) | Child::ConditionalParam(_) => false,
        })
        .last()
}

fn child_source_range(child: &Child, arena: &cwtools_parser::ast::Arena) -> SourceRange {
    match child {
        Child::Leaf(idx) => arena.leaves[*idx as usize].pos,
        Child::LeafValue(idx) => arena.leaf_values[*idx as usize].pos,
        Child::Comment(idx) => arena.comments[*idx as usize].pos,
        Child::ConditionalParam(idx) => arena.conditional_params[*idx as usize].pos,
    }
}

pub fn scope_transitions_with_limit(
    ast: &ParsedFile,
    file_path: &str,
    prepared: &Prepared<'_>,
    start_line: u32,
    end_line: u32,
    max_transitions: usize,
) -> Vec<ScopeTransition> {
    if max_transitions == 0 {
        return Vec::new();
    }
    let Some(mut scope_context) = initial_scope_context(file_path, prepared.registry) else {
        return Vec::new();
    };
    let file_arc: crate::FilePath = Arc::from(file_path);
    let alias_branch_budget = RefCell::new(AliasBranchBudget::default());
    let inline_script_expansion_budget = RefCell::new(InlineScriptExpansionBudget::default());
    let inline_stack = RefCell::new(Vec::new());
    let ctx = ValidationCtx {
        ast,
        ruleset: prepared.ruleset,
        table: prepared.table,
        file_path: &file_arc,
        logical_path: file_path,
        game: prepared.game,
        type_index: prepared.type_index,
        modifier_keys: prepared.modifier_keys,
        loc_index: prepared.loc_index,
        extra_loc_keys: prepared.extra_loc_keys,
        inline_scripts: prepared.inline_scripts,
        scope_checks: prepared.scope_checks,
        var_checks: prepared.var_checks,
        loop_vars: RefCell::new(Vec::new()),
        in_meta_text: Default::default(),
        alias_branch_budget: &alias_branch_budget,
        inline_script_expansion_budget: &inline_script_expansion_budget,
        inline_stack: &inline_stack,
        alias_memo: RefCell::new(crate::ctx::AliasMemo::default()),
        subtype_merge_memo: RefCell::new(crate::ctx::SubtypeMergeMemo::default()),
        type_uses: None,
        cancel: None,
    };
    let path_candidates = path_candidates_for_file(&file_path.to_lowercase(), prepared.ruleset);
    let mut out = Vec::new();

    if let Some(type_def) = find_type_from_candidates(&path_candidates, None)
        && type_def.type_per_file
    {
        let inner_rules = find_rules_by_name(&type_def.name, prepared.ruleset);
        collect_entity_scope(
            &ctx,
            type_def,
            &ast.root_children,
            inner_rules,
            None,
            None,
            &mut scope_context,
            start_line,
            end_line,
            max_transitions,
            &mut out,
        );
        return out;
    }

    let dispatch = DispatchInput {
        ruleset: prepared.ruleset,
        file_path,
        path_candidates: &path_candidates,
    };
    for child in &ast.root_children {
        if out.len() >= max_transitions {
            break;
        }
        let Child::Leaf(idx) = child else { continue };
        let leaf = &ast.arena.leaves[*idx as usize];
        let Value::Clause(children) = &leaf.value else {
            continue;
        };
        let key = prepared
            .table
            .get_string(leaf.key.normal)
            .unwrap_or_default();
        match resolve_root_child(&dispatch, &key) {
            ResolvedType::Entity {
                type_def,
                inner_rules,
            } => collect_entity_scope(
                &ctx,
                type_def,
                children,
                inner_rules,
                Some(&key),
                Some(leaf.pos),
                &mut scope_context,
                start_line,
                end_line,
                max_transitions,
                &mut out,
            ),
            ResolvedType::Wrapper {
                type_def,
                inner_rules,
                skip_tail,
            } => collect_wrapper_scope(
                &ctx,
                children,
                &path_candidates,
                type_def,
                &key,
                inner_rules,
                skip_tail,
                &mut scope_context,
                start_line,
                end_line,
                max_transitions,
                &mut out,
            ),
            ResolvedType::None => {}
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn collect_entity_scope(
    ctx: &ValidationCtx<'_>,
    type_def: &TypeDefinition,
    children: &[Child],
    inner_rules: &[(RuleType, Options)],
    node_key: Option<&str>,
    node_range: Option<SourceRange>,
    scope_context: &mut ScopeContext,
    start_line: u32,
    end_line: u32,
    max_transitions: usize,
    out: &mut Vec<ScopeTransition>,
) {
    if node_range.is_some_and(|range| range.end.line < start_line) {
        return;
    }
    let (merged, matched, subtype_scope) =
        merged_rules_for_type(ctx, type_def, children, inner_rules, node_key, false);
    if matched.is_empty() && merged.is_empty() && node_range.is_some() {
        return;
    }
    let saved = scope_context.save();
    let ambient = scope_context.current();
    seed_root_scope(
        scope_context,
        type_def,
        subtype_scope,
        node_key,
        ctx.ruleset,
        ctx.game,
    );
    let resolved = scope_context.current();
    if let Some(range) = node_range
        && range.start.line >= start_line
        && range.start.line <= end_line
        && resolved != ambient
        && out.len() < max_transitions
    {
        out.push(ScopeTransition {
            range,
            ambient,
            resolved,
        });
    }
    collect_scope_children(
        ctx,
        children,
        merged.as_ref(),
        scope_context,
        start_line,
        end_line,
        max_transitions,
        out,
    );
    scope_context.restore(saved);
}

#[allow(clippy::too_many_arguments)]
fn collect_wrapper_scope(
    ctx: &ValidationCtx<'_>,
    grandchildren: &[Child],
    path_candidates: &[PathCandidate<'_>],
    type_def: &TypeDefinition,
    wrapper_root_key: &str,
    inner_rules: &[(RuleType, Options)],
    skip_tail: &[SkipRootKey],
    scope_context: &mut ScopeContext,
    start_line: u32,
    end_line: u32,
    max_transitions: usize,
    out: &mut Vec<ScopeTransition>,
) {
    let candidates = grandchild_candidates_for_wrapper(path_candidates, wrapper_root_key);
    for child in grandchildren {
        if out.len() >= max_transitions {
            return;
        }
        let (key, children, range) = match child {
            Child::Leaf(idx) => {
                let leaf = &ctx.ast.arena.leaves[*idx as usize];
                let Value::Clause(children) = &leaf.value else {
                    continue;
                };
                (
                    ctx.table.get_string(leaf.key.normal).unwrap_or_default(),
                    children.as_slice(),
                    leaf.pos,
                )
            }
            _ => continue,
        };
        if range.end.line < start_line {
            continue;
        }
        if let [next, rest @ ..] = skip_tail {
            if cwtools_index::skip_root_key_matches(next, &key) {
                collect_wrapper_scope(
                    ctx,
                    children,
                    path_candidates,
                    type_def,
                    &key,
                    inner_rules,
                    rest,
                    scope_context,
                    start_line,
                    end_line,
                    max_transitions,
                    out,
                );
            }
            continue;
        }
        let Some((child_type, child_rules)) =
            refine_grandchild_type(&candidates, &key, type_def, inner_rules, ctx.ruleset)
        else {
            continue;
        };
        collect_entity_scope(
            ctx,
            child_type,
            children,
            child_rules,
            Some(&key),
            Some(range),
            scope_context,
            start_line,
            end_line,
            max_transitions,
            out,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_scope_children(
    ctx: &ValidationCtx<'_>,
    children: &[Child],
    rules: &[(RuleType, Options)],
    scope_context: &mut ScopeContext,
    start_line: u32,
    end_line: u32,
    max_transitions: usize,
    out: &mut Vec<ScopeTransition>,
) {
    let flattened = flattened_subtype_rules(rules, ctx.ruleset);
    let rules: &[(RuleType, Options)] = &flattened;
    let matcher = RuleBodyMatcher::new(rules, ctx.ruleset);
    for child in children {
        if out.len() >= max_transitions {
            return;
        }
        let Child::Leaf(idx) = child else {
            if let Child::LeafValue(idx) = child {
                let lv = &ctx.ast.arena.leaf_values[*idx as usize];
                if let Value::Clause(inner) = &lv.value {
                    let next = valueclause_bodies(rules);
                    if !next.is_empty() {
                        collect_scope_children(
                            ctx,
                            inner,
                            &next,
                            scope_context,
                            start_line,
                            end_line,
                            max_transitions,
                            out,
                        );
                    }
                }
            }
            continue;
        };
        let leaf = &ctx.ast.arena.leaves[*idx as usize];
        if leaf.pos.start.line > end_line {
            return;
        }
        let Value::Clause(inner) = &leaf.value else {
            continue;
        };
        let raw_key = ctx.table.get_string(leaf.key.normal).unwrap_or_default();
        let key = unquote(&raw_key);
        let candidates = matcher.candidates(key, ctx.ruleset, ctx.type_index);
        let mut next = Vec::new();
        let mut scope_options: Vec<(&Options, BlockKey)> = Vec::new();
        let mut math_expression = false;
        let mut ambiguous_body = false;
        for (rule, opts) in candidates {
            match rule {
                RuleType::NodeRule {
                    left: NewField::AliasField(category),
                    ..
                }
                | RuleType::LeafRule {
                    left: NewField::AliasField(category),
                    ..
                } => {
                    let aliases = alias_overloads_with_confidence(
                        ctx.ruleset,
                        ctx.type_index,
                        category,
                        key,
                        false,
                    );
                    if aliases.len() > 1
                        && !ctx.reserve_alias_branches(
                            aliases.len(),
                            leaf.pos.start,
                            Some(leaf.pos.end),
                        )
                    {
                        return;
                    }
                    let mut first_node_alias = None;
                    for (alias, confident) in aliases {
                        if !confident {
                            continue;
                        }
                        if let RuleType::NodeRule { rules: body, .. } = &alias.0 {
                            if first_node_alias
                                .as_ref()
                                .is_some_and(|first| *first != alias.0)
                            {
                                ambiguous_body = true;
                            } else {
                                first_node_alias = Some(alias.0.clone());
                            }
                            next.extend(body.iter().cloned());
                            scope_options.push((&alias.1, BlockKey::Scope));
                        }
                    }
                }
                RuleType::NodeRule {
                    left, rules: body, ..
                } => {
                    next.extend(body.iter().cloned());
                    scope_options.push((opts, BlockKey::of(left)));
                }
                rule if crate::rule_core::rule_right_is_math_expr(rule) => {
                    next.extend(crate::rule_core::math_clause_rules().iter().cloned());
                    math_expression = true;
                }
                _ => {}
            }
        }
        if math_expression {
            let math_rules = crate::rule_core::math_clause_rules();
            collect_scope_children(
                ctx,
                inner,
                math_rules,
                scope_context,
                start_line,
                end_line,
                max_transitions,
                out,
            );
            continue;
        }
        if scope_options.is_empty() {
            continue;
        }
        let saved = scope_context.save();
        let ambient = scope_context.current();
        let mut resolved_context = None;
        let mut conflict = false;
        for (opts, role) in &scope_options {
            scope_context.restore(saved.clone());
            enter_block_scope(scope_context, key, *role, opts, ctx.game, ctx.type_index);
            // Probes never change the registry, so the saved state is the whole comparison.
            let candidate = scope_context.save();
            if let Some(previous) = &resolved_context {
                conflict |= previous != &candidate;
            } else {
                resolved_context = Some(candidate);
            }
        }
        if conflict {
            scope_context.restore(saved);
            continue;
        }
        let Some(resolved_context) = resolved_context else {
            scope_context.restore(saved);
            continue;
        };
        scope_context.restore(resolved_context);
        let resolved = scope_context.current();
        if leaf.pos.start.line >= start_line
            && leaf.pos.start.line <= end_line
            && resolved != ambient
        {
            out.push(ScopeTransition {
                range: leaf.pos,
                ambient,
                resolved,
            });
        }
        if !ambiguous_body && !next.is_empty() && leaf.pos.end.line >= start_line {
            collect_scope_children(
                ctx,
                inner,
                &next,
                scope_context,
                start_line,
                end_line,
                max_transitions,
                out,
            );
        }
        scope_context.restore(saved);
    }
}

#[allow(clippy::too_many_arguments)]
fn descend_wrapper(
    ctx: &ValidationCtx,
    grandchildren: &[Child],
    path_candidates: &[PathCandidate],
    type_def: &TypeDefinition,
    wrapper_root_key: &str,
    inner_rules: &[(RuleType, Options)],
    skip_tail: &[SkipRootKey],
    scope_context: &mut Option<ScopeContext>,
    line: u32,
    col: u16,
    for_completion: bool,
) -> Option<RuleContext> {
    let candidates = grandchild_candidates_for_wrapper(path_candidates, wrapper_root_key);
    for grandchild in grandchildren.iter().rev() {
        let Child::Leaf(gc_idx) = grandchild else {
            continue;
        };
        let gc_leaf = &ctx.ast.arena.leaves[*gc_idx as usize];
        if !pos_in_leaf(line, col, gc_leaf) {
            continue;
        }
        let Value::Clause(gc_children) = &gc_leaf.value else {
            return None;
        };
        let gc_key = ctx.table.get_string(gc_leaf.key.normal).unwrap_or_default();
        if line == gc_leaf.pos.start.line
            && (col as usize) <= gc_leaf.pos.start.col as usize + gc_key.chars().count()
        {
            return None;
        }

        if let [next_level, deeper_tail @ ..] = skip_tail {
            if cwtools_index::skip_root_key_matches(next_level, &gc_key) {
                return descend_wrapper(
                    ctx,
                    gc_children,
                    path_candidates,
                    type_def,
                    &gc_key,
                    inner_rules,
                    deeper_tail,
                    scope_context,
                    line,
                    col,
                    for_completion,
                );
            }
            return None;
        }

        let (gc_type_def, gc_rules) =
            refine_grandchild_type(&candidates, &gc_key, type_def, inner_rules, ctx.ruleset)?;
        return Some(enter_entity(
            ctx,
            gc_type_def,
            gc_children,
            gc_rules,
            Some(&gc_key),
            scope_context,
            line,
            col,
            for_completion,
        ));
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn enter_entity(
    ctx: &ValidationCtx,
    type_def: &TypeDefinition,
    children: &[Child],
    inner_rules: &[(RuleType, Options)],
    node_key: Option<&str>,
    scope_context: &mut Option<ScopeContext>,
    line: u32,
    col: u16,
    for_completion: bool,
) -> RuleContext {
    let (merged, _matched, subtype_scope) = merged_rules_for_type(
        ctx,
        type_def,
        children,
        inner_rules,
        node_key,
        for_completion,
    );
    if let Some(sc) = scope_context.as_mut() {
        seed_root_scope(sc, type_def, subtype_scope, node_key, ctx.ruleset, ctx.game);
    }
    descend(ctx, children, merged.as_ref(), scope_context, line, col)
}

fn descend(
    ctx: &ValidationCtx,
    children: &[Child],
    rules: &[(RuleType, Options)],
    scope_context: &mut Option<ScopeContext>,
    line: u32,
    col: u16,
) -> RuleContext {
    let flattened = flattened_subtype_rules(rules, ctx.ruleset);
    let rules: &[(RuleType, Options)] = &flattened;
    let matcher = RuleBodyMatcher::new(rules, ctx.ruleset);

    for child in children.iter().rev() {
        match child {
            Child::Leaf(idx) => {
                let leaf = &ctx.ast.arena.leaves[*idx as usize];
                if !pos_in_leaf(line, col, leaf) {
                    continue;
                }
                let raw_key = ctx.table.get_string(leaf.key.normal).unwrap_or_default();
                let key = unquote(&raw_key).to_string();
                let on_key = line == leaf.pos.start.line
                    && (col as usize) <= leaf.pos.start.col as usize + raw_key.chars().count();

                if let Value::Clause(clause_children) = &leaf.value {
                    if on_key {
                        return leaf_context(
                            ctx,
                            rules,
                            scope_context,
                            leaf,
                            &key,
                            String::new(),
                            false,
                        );
                    }
                    let candidates = matcher.candidates(&key, ctx.ruleset, ctx.type_index);
                    let mut next: Vec<(RuleType, Options)> = Vec::new();
                    let mut entered: Option<(&Options, BlockKey)> = None;
                    for (rule_type, opts) in &candidates {
                        match rule_type {
                            RuleType::NodeRule {
                                left: NewField::AliasField(cat),
                                ..
                            }
                            | RuleType::LeafRule {
                                left: NewField::AliasField(cat),
                                ..
                            } => {
                                for (ort, oopts) in
                                    alias_overloads(ctx.ruleset, ctx.type_index, cat, &key)
                                {
                                    if let RuleType::NodeRule { rules: body, .. } = ort {
                                        next.extend(body.iter().cloned());
                                        entered.get_or_insert((oopts, BlockKey::Scope));
                                    }
                                }
                            }
                            RuleType::NodeRule {
                                left, rules: body, ..
                            } => {
                                next.extend(body.iter().cloned());
                                entered.get_or_insert((opts, BlockKey::of(left)));
                            }
                            rt if crate::rule_core::rule_right_is_math_expr(rt) => {
                                next.extend(crate::rule_core::math_clause_rules().iter().cloned());
                                entered.get_or_insert((opts, BlockKey::Field));
                            }
                            _ => {}
                        }
                    }
                    if next.is_empty() {
                        return RuleContext {
                            scope: scope_context.clone(),
                            ..Default::default()
                        };
                    }
                    if let (Some(sc), Some((opts, role))) = (scope_context.as_mut(), entered) {
                        enter_block_scope(sc, &key, role, opts, ctx.game, ctx.type_index);
                    }
                    return descend(ctx, clause_children, &next, scope_context, line, col);
                }

                if line != leaf.pos.start.line {
                    continue;
                }
                let value = leaf_value_to_string(&leaf.value, ctx.table);
                return leaf_context(ctx, rules, scope_context, leaf, &key, value, !on_key);
            }
            Child::LeafValue(idx) => {
                let lv = &ctx.ast.arena.leaf_values[*idx as usize];
                if !pos_in_range(line, col, &lv.pos) {
                    continue;
                }
                if let Value::Clause(ch) = &lv.value {
                    let next = valueclause_bodies(rules);
                    if next.is_empty() {
                        return RuleContext {
                            scope: scope_context.clone(),
                            ..Default::default()
                        };
                    }
                    return descend(ctx, ch, &next, scope_context, line, col);
                }
                let value = leaf_value_to_string(&lv.value, ctx.table);
                let value_rules: Vec<(RuleType, Options)> = rules
                    .iter()
                    .filter(|(rt, _)| matches!(rt, RuleType::LeafValueRule { .. }))
                    .cloned()
                    .collect();
                return RuleContext {
                    child_rules: rules.to_vec(),
                    value_rules,
                    leaf: Some(LeafAtPos {
                        key: String::new(),
                        value,
                        in_value: true,
                        line: lv.pos.start.line,
                        col: lv.pos.start.col,
                    }),
                    scope: scope_context.clone(),
                };
            }
            _ => {}
        }
    }

    RuleContext {
        child_rules: rules.to_vec(),
        value_rules: Vec::new(),
        leaf: None,
        scope: scope_context.clone(),
    }
}

fn valueclause_bodies(rules: &[(RuleType, Options)]) -> Vec<(RuleType, Options)> {
    let mut next = Vec::new();
    for (rt, _) in rules {
        if let RuleType::ValueClauseRule { rules: body } = rt {
            next.extend(body.iter().cloned());
        }
    }
    next
}

fn leaf_context(
    ctx: &ValidationCtx,
    rules: &[(RuleType, Options)],
    scope_context: &Option<ScopeContext>,
    leaf: &Leaf,
    key: &str,
    value: String,
    in_value: bool,
) -> RuleContext {
    RuleContext {
        child_rules: rules.to_vec(),
        value_rules: value_rules_for_key(ctx.ruleset, ctx.type_index, rules, key)
            .into_iter()
            .cloned()
            .collect(),
        leaf: Some(LeafAtPos {
            key: key.to_string(),
            value,
            in_value,
            line: leaf.pos.start.line,
            col: leaf.pos.start.col,
        }),
        scope: scope_context.clone(),
    }
}

pub fn alias_category_for_key(
    ruleset: &RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
    child_rules: &[(RuleType, Options)],
    key: &str,
) -> Option<String> {
    RuleBodyMatcher::new(child_rules, ruleset).alias_category_for_key(ruleset, type_index, key)
}

pub fn value_rules_for_key<'a>(
    ruleset: &'a RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
    child_rules: &'a [(RuleType, Options)],
    key: &str,
) -> Vec<&'a (RuleType, Options)> {
    RuleBodyMatcher::new(child_rules, ruleset).value_rules_for_key(ruleset, type_index, key)
}

fn value_rules_for_candidates<'a>(
    ruleset: &'a RuleSet,
    type_index: Option<&cwtools_index::TypeIndex>,
    key: &str,
    candidates: impl IntoIterator<Item = &'a (RuleType, Options)>,
) -> Vec<&'a (RuleType, Options)> {
    let mut out: Vec<&(RuleType, Options)> = Vec::new();
    for rule in candidates {
        match &rule.0 {
            RuleType::LeafRule {
                left: NewField::AliasField(cat),
                ..
            }
            | RuleType::NodeRule {
                left: NewField::AliasField(cat),
                ..
            } => out.extend(alias_overloads(ruleset, type_index, cat, key)),
            RuleType::LeafRule { .. } | RuleType::NodeRule { .. } => out.push(rule),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::ast::{SourcePos, SourceRange};

    fn range(sl: u32, sc: u16, el: u32, ec: u16) -> SourceRange {
        SourceRange {
            start: SourcePos { line: sl, col: sc },
            end: SourcePos { line: el, col: ec },
        }
    }

    #[test]
    fn pos_in_range_is_inclusive_on_both_ends() {
        let r = range(5, 3, 5, 10);
        assert!(pos_in_range(5, 3, &r), "start is inclusive");
        assert!(pos_in_range(5, 10, &r), "end is inclusive");
        assert!(pos_in_range(5, 5, &r));
        assert!(!pos_in_range(5, 2, &r), "one before start");
        assert!(!pos_in_range(5, 11, &r), "one after end");
    }

    #[test]
    fn pos_in_range_handles_multiline() {
        let r = range(2, 0, 4, 5);
        assert!(pos_in_range(2, 0, &r));
        assert!(pos_in_range(3, 100, &r), "middle line any col");
        assert!(pos_in_range(4, 5, &r));
        assert!(!pos_in_range(4, 6, &r));
        assert!(!pos_in_range(1, 0, &r), "before start line");
        assert!(!pos_in_range(5, 0, &r), "after end line");
    }

    #[test]
    fn pos_in_range_zero_width_point() {
        let r = range(1, 5, 1, 5);
        assert!(pos_in_range(1, 5, &r));
        assert!(!pos_in_range(1, 4, &r));
        assert!(!pos_in_range(1, 6, &r));
    }

    #[test]
    fn a_free_text_key_is_no_alias_key() {
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        use cwtools_string_table::string_table::StringTable;

        let table = StringTable::new();
        let rules = "foo = { alias_name[parameter] = alias_match_left[parameter] }
            alias[parameter:scalar] = localisation";
        let ruleset = ast_to_ruleset(&parse_string(rules, &table), &table);
        let matcher = RuleBodyMatcher::new(find_rules_by_name("foo", &ruleset), &ruleset);
        let (matched, is_alias) = matcher.semantic_rules_for_key(&ruleset, None, "NAME");
        assert_eq!(matched.len(), 1, "the value rule still applies");
        assert!(!is_alias);
    }

    #[test]
    fn semantic_rule_match_reuses_candidates_for_alias_and_value_rules() {
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        use cwtools_string_table::string_table::StringTable;

        let table = StringTable::new();
        let ast = parse_string(
            "foo = {\n  alias_name[trigger] = alias_match_left[trigger]\n}\n",
            &table,
        );
        let ruleset = ast_to_ruleset(&ast, &table);
        let rules = find_rules_by_name("foo", &ruleset);
        let matcher = RuleBodyMatcher::new(rules, &ruleset);
        let (matched, is_alias) = matcher.semantic_rules_for_key(&ruleset, None, "always");
        assert_eq!(
            is_alias,
            matcher
                .alias_category_for_key(&ruleset, None, "always")
                .is_some()
        );
        assert_eq!(
            matched,
            matcher.value_rules_for_key(&ruleset, None, "always")
        );
        assert!(is_alias, "trigger alias should classify as an alias key");

        let references: Vec<_> = rules.iter().collect();
        let borrowed = RuleBodyMatcher::from_references(&references);
        assert_eq!(
            borrowed.value_rules_for_key(&ruleset, None, "always"),
            matched
        );
    }

    #[test]
    fn root_child_position_lookup_skips_distant_siblings() {
        use cwtools_parser::parser::parse_string;
        use cwtools_string_table::string_table::StringTable;

        let table = StringTable::new();
        let mut text = String::new();
        for i in 0..2_000 {
            text.push_str(&format!("root_{i} = {{\n  value = yes\n}}\n"));
        }
        let ast = parse_string(&text, &table);
        let line = 5_998;
        let child = root_child_at_pos(&ast, line, 2).expect("middle top-level root child");
        let Child::Leaf(idx) = child else {
            panic!("expected a root leaf")
        };
        assert_eq!(
            table.get_string(ast.arena.leaves[*idx as usize].key.normal),
            Some("root_1999".to_string())
        );
    }

    #[test]
    fn scope_transitions_follow_rule_push_scope() {
        use cwtools_game::constants::Game;
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        use cwtools_string_table::string_table::StringTable;
        let table = StringTable::new();
        let rules = parse_string(
            "types = { type[foo] = { path = \"common/foo\" } }\n\
             scopes = { Country = { aliases = { country } } Character = { aliases = { character } } }\n\
             links = { owner = { output_scope = character input_scopes = country } controller = { output_scope = country input_scopes = character } }\n\
             foo = {\n                 ## push_scope = character\n                 custom = {\n                     add = int\n                 }\n             }\n\
             alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }\n",
            &table,
        );
        let ruleset = ast_to_ruleset(&rules, &table);
        let registry = crate::build_scope_registry_arc(&ruleset, Some(Game::Hoi4));
        let prepared = crate::Prepared {
            ruleset: &ruleset,
            table: &table,
            game: Some(Game::Hoi4),
            type_index: None,
            modifier_keys: None,
            loc_index: None,
            extra_loc_keys: None,
            inline_scripts: None,
            registry: registry.as_ref(),
            scope_checks: true,
            var_checks: false,
        };
        assert!(
            ruleset.type_rules_idx().contains_key("foo"),
            "{:#?}",
            ruleset.type_rules_idx()
        );
        assert!(!find_rules_by_name("foo", &ruleset).is_empty());
        assert!(
            registry
                .as_ref()
                .and_then(|r| r.id_of("character"))
                .is_some()
        );
        let ast = parse_string(
            "foo = {\n    custom = {\n        add = { }\n    }\n}\n",
            &table,
        );
        let transitions =
            scope_transitions_with_limit(&ast, "common/foo/test.txt", &prepared, 1, 5, usize::MAX);
        assert_eq!(transitions.len(), 1, "got: {transitions:?}");
        assert_eq!(transitions[0].range.start.line, 2);
        assert_eq!(transitions[0].resolved, ScopeId(101));
    }

    #[test]
    fn scope_transitions_restore_and_compare_multiple_candidate_states() {
        use cwtools_game::constants::Game;
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        use cwtools_string_table::string_table::StringTable;

        fn transitions(second_scope: &str) -> Vec<ScopeTransition> {
            let table = StringTable::new();
            let rules = parse_string(
                &format!(
                    "types = {{ type[foo] = {{ path = \"common/foo\" }} }}\n\
                     scopes = {{ Country = {{ aliases = {{ country }} }} Character = {{ aliases = {{ character }} }} }}\n\
                     foo = {{\n\
                         ## push_scope = character\n\
                         custom = {{ add = int }}\n\
                         ## push_scope = {second_scope}\n\
                         custom = {{ add = int }}\n\
                     }}\n"
                ),
                &table,
            );
            let ruleset = ast_to_ruleset(&rules, &table);
            let registry = crate::build_scope_registry_arc(&ruleset, Some(Game::Hoi4));
            let prepared = crate::Prepared {
                ruleset: &ruleset,
                table: &table,
                game: Some(Game::Hoi4),
                type_index: None,
                modifier_keys: None,
                loc_index: None,
                extra_loc_keys: None,
                inline_scripts: None,
                registry: registry.as_ref(),
                scope_checks: true,
                var_checks: false,
            };
            let ast = parse_string("foo = { custom = { add = 1 } }\n", &table);
            scope_transitions_with_limit(&ast, "common/foo/test.txt", &prepared, 1, 2, usize::MAX)
        }

        let agreeing = transitions("character");
        assert_eq!(agreeing.len(), 1, "agreeing candidates: {agreeing:?}");
        assert_eq!(agreeing[0].resolved, ScopeId(101));

        let conflicting = transitions("country");
        assert!(
            conflicting.is_empty(),
            "conflicting candidates must not emit a transition: {conflicting:?}"
        );
    }

    #[test]
    fn scope_transitions_include_empty_scope_changing_blocks() {
        use cwtools_game::constants::Game;
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        use cwtools_string_table::string_table::StringTable;
        let table = StringTable::new();
        let rules = parse_string(
            "types = { type[foo] = { path = \"common/foo\" } }\n\
             scopes = { Country = { aliases = { country } } Character = { aliases = { character } } }\n\
             foo = {
                 ## push_scope = character
                 custom = { }
             }
",
            &table,
        );
        let ruleset = ast_to_ruleset(&rules, &table);
        assert!(ruleset.type_rules_idx().contains_key("foo"));
        let registry = crate::build_scope_registry_arc(&ruleset, Some(Game::Hoi4));
        let prepared = crate::Prepared {
            ruleset: &ruleset,
            table: &table,
            game: Some(Game::Hoi4),
            type_index: None,
            modifier_keys: None,
            loc_index: None,
            extra_loc_keys: None,
            inline_scripts: None,
            registry: registry.as_ref(),
            scope_checks: true,
            var_checks: false,
        };
        let ast = parse_string("foo = { custom = { } }\n", &table);
        let transitions =
            scope_transitions_with_limit(&ast, "common/foo/test.txt", &prepared, 1, 1, usize::MAX);
        assert_eq!(transitions.len(), 1);
        assert_eq!(transitions[0].resolved, ScopeId(101));
    }

    #[test]
    fn scope_transitions_respect_visible_start_and_end_lines() {
        use cwtools_game::constants::Game;
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        use cwtools_string_table::string_table::StringTable;
        let table = StringTable::new();
        let rules = parse_string(
            "types = { type[foo] = { path = \"common/foo\" } }\n\
             scopes = { Country = { aliases = { country } } Character = { aliases = { character } } }\n\
             links = { owner = { output_scope = character input_scopes = country } }\n\
             foo = { alias_name[effect] = alias_match_left[effect] }\n\
             alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }\n",
            &table,
        );
        let ruleset = ast_to_ruleset(&rules, &table);
        let registry = crate::build_scope_registry_arc(&ruleset, Some(Game::Hoi4));
        let prepared = crate::Prepared {
            ruleset: &ruleset,
            table: &table,
            game: Some(Game::Hoi4),
            type_index: None,
            modifier_keys: None,
            loc_index: None,
            extra_loc_keys: None,
            inline_scripts: None,
            registry: registry.as_ref(),
            scope_checks: true,
            var_checks: false,
        };
        let ast = parse_string("foo = {\n    owner = { }\n}\n", &table);
        assert!(
            scope_transitions_with_limit(&ast, "common/foo/test.txt", &prepared, 1, 1, usize::MAX)
                .is_empty()
        );
        assert_eq!(
            scope_transitions_with_limit(&ast, "common/foo/test.txt", &prepared, 1, 2, usize::MAX)
                .len(),
            1
        );
    }

    #[test]
    fn scope_transitions_treat_a_type_per_file_file_as_the_entity() {
        use cwtools_game::constants::Game;
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        use cwtools_string_table::string_table::StringTable;
        let table = StringTable::new();
        let rules = parse_string(
            "types = { type[foo] = { path = \"common/foo\" type_per_file = yes } }\n\
             scopes = { Country = { aliases = { country } } Character = { aliases = { character } } }\n\
             foo = {\n    ## push_scope = character\n    custom = { }\n}\n",
            &table,
        );
        let ruleset = ast_to_ruleset(&rules, &table);
        let registry = crate::build_scope_registry_arc(&ruleset, Some(Game::Hoi4));
        let prepared = crate::Prepared {
            ruleset: &ruleset,
            table: &table,
            game: Some(Game::Hoi4),
            type_index: None,
            modifier_keys: None,
            loc_index: None,
            extra_loc_keys: None,
            inline_scripts: None,
            registry: registry.as_ref(),
            scope_checks: true,
            var_checks: false,
        };
        let country = registry.as_ref().and_then(|r| r.id_of("country"));
        let character = registry.as_ref().and_then(|r| r.id_of("character"));
        let ast = parse_string("plain = { }\ncustom = { }\n", &table);
        let transitions =
            scope_transitions_with_limit(&ast, "common/foo/test.txt", &prepared, 1, 2, usize::MAX);
        assert_eq!(transitions.len(), 1, "got: {transitions:?}");
        assert_eq!(transitions[0].range.start.line, 2);
        assert_eq!(Some(transitions[0].ambient), country);
        assert_eq!(Some(transitions[0].resolved), character);
    }

    #[test]
    fn scope_transitions_walk_instances_inside_a_wrapper_block() {
        use cwtools_game::constants::Game;
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        use cwtools_string_table::string_table::StringTable;
        let table = StringTable::new();
        let rules = parse_string(
            "types = { type[foo] = { path = \"common/foo\" skip_root_key = wrapper } }\n\
             scopes = { Country = { aliases = { country } } Character = { aliases = { character } } }\n\
             foo = {\n    ## push_scope = character\n    custom = { }\n}\n",
            &table,
        );
        let ruleset = ast_to_ruleset(&rules, &table);
        let registry = crate::build_scope_registry_arc(&ruleset, Some(Game::Hoi4));
        let prepared = crate::Prepared {
            ruleset: &ruleset,
            table: &table,
            game: Some(Game::Hoi4),
            type_index: None,
            modifier_keys: None,
            loc_index: None,
            extra_loc_keys: None,
            inline_scripts: None,
            registry: registry.as_ref(),
            scope_checks: true,
            var_checks: false,
        };
        let country = registry.as_ref().and_then(|r| r.id_of("country"));
        let character = registry.as_ref().and_then(|r| r.id_of("character"));
        let ast = parse_string(
            "wrapper = {\n    item_a = {\n        custom = { }\n    }\n    item_b = {\n        custom = { }\n    }\n}\n",
            &table,
        );
        let path = "common/foo/test.txt";

        let all = scope_transitions_with_limit(&ast, path, &prepared, 1, 8, usize::MAX);
        let lines: Vec<u32> = all.iter().map(|t| t.range.start.line).collect();
        assert_eq!(lines, [3, 6], "got: {all:?}");
        for transition in &all {
            assert_eq!(Some(transition.ambient), country);
            assert_eq!(Some(transition.resolved), character);
        }

        let capped = scope_transitions_with_limit(&ast, path, &prepared, 1, 8, 1);
        let lines: Vec<u32> = capped.iter().map(|t| t.range.start.line).collect();
        assert_eq!(lines, [3], "got: {capped:?}");

        let visible = scope_transitions_with_limit(&ast, path, &prepared, 5, 8, usize::MAX);
        let lines: Vec<u32> = visible.iter().map(|t| t.range.start.line).collect();
        assert_eq!(lines, [6], "got: {visible:?}");
    }

    #[test]
    fn scope_transitions_walk_instances_inside_nested_wrapper_blocks() {
        use cwtools_game::constants::Game;
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        use cwtools_string_table::string_table::StringTable;
        let table = StringTable::new();
        let rules = parse_string(
            "types = { type[foo] = { path = \"common/foo\" skip_root_key = { wrapper inner } } }\n\
             scopes = { Country = { aliases = { country } } Character = { aliases = { character } } }\n\
             foo = {\n    ## push_scope = character\n    custom = { }\n}\n",
            &table,
        );
        let ruleset = ast_to_ruleset(&rules, &table);
        let registry = crate::build_scope_registry_arc(&ruleset, Some(Game::Hoi4));
        let prepared = crate::Prepared {
            ruleset: &ruleset,
            table: &table,
            game: Some(Game::Hoi4),
            type_index: None,
            modifier_keys: None,
            loc_index: None,
            extra_loc_keys: None,
            inline_scripts: None,
            registry: registry.as_ref(),
            scope_checks: true,
            var_checks: false,
        };
        let character = registry.as_ref().and_then(|r| r.id_of("character"));
        let ast = parse_string(
            "wrapper = {\n    inner = {\n        item_a = {\n            custom = { }\n        }\n    }\n    other = {\n        item_b = {\n            custom = { }\n        }\n    }\n}\n",
            &table,
        );
        let transitions =
            scope_transitions_with_limit(&ast, "common/foo/test.txt", &prepared, 1, 12, usize::MAX);
        assert_eq!(transitions.len(), 1, "got: {transitions:?}");
        assert_eq!(transitions[0].range.start.line, 4);
        assert_eq!(Some(transitions[0].resolved), character);
    }

    #[test]
    fn rules_at_pos_distinguishes_on_key_from_in_value() {
        use cwtools_file_manager::file_manager::ScanBudget;
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::ruleset_loader::load_ruleset_from_dir;
        use cwtools_string_table::string_table::StringTable;
        let table = StringTable::new();
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        std::fs::write(
            dir.join("focus.cwt"),
            "types = { type[focus] = { path = \"common/national_focus\" } }\n\
             focus = { id = scalar x = int }\n",
        )
        .expect("write focus.cwt");
        let (ruleset, _) = load_ruleset_from_dir(dir, &table, ScanBudget::default());
        let prepared = crate::Prepared {
            ruleset: &ruleset,
            table: &table,
            game: None,
            type_index: None,
            modifier_keys: None,
            loc_index: None,
            extra_loc_keys: None,
            inline_scripts: None,
            registry: None,
            scope_checks: false,
            var_checks: false,
        };
        let file_path = "common/national_focus/test.txt";
        let text = "my_focus = {\n    id = my_id\n}\n";
        let ast = parse_string(text, &table);
        let on_key = rules_at_pos(&ast, file_path, &prepared, 2, 4, false);
        let in_val = rules_at_pos(&ast, file_path, &prepared, 2, 9, false);
        let a = on_key.expect("cursor on key must resolve");
        let b = in_val.expect("cursor on value must resolve");
        assert!(a.leaf.is_some() && b.leaf.is_some());
        assert!(!a.leaf.as_ref().unwrap().in_value, "cursor on key");
        assert!(b.leaf.as_ref().unwrap().in_value, "cursor on value");
        assert_eq!(a.leaf.as_ref().unwrap().key, "id");
        assert_eq!(b.leaf.as_ref().unwrap().key, "id");
        let root_key = rules_at_pos(&ast, file_path, &prepared, 1, 0, false);
        assert!(
            root_key.is_none(),
            "root key itself is not inside an entity"
        );
    }

    #[test]
    fn rules_at_pos_takes_the_later_of_two_neighbors_where_they_meet() {
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        use cwtools_string_table::string_table::StringTable;
        let table = StringTable::new();
        for (options, text) in [
            ("", "one = { id = a x = 1 } two = { x = 2 id = b }"),
            (
                "skip_root_key = all",
                "all = { one = { id = a x = 1 } two = { x = 2 id = b } }",
            ),
        ] {
            let schema = format!(
                "types = {{ type[focus] = {{ path = \"common/focus\" {options} }} }}\n\
                 focus = {{ id = scalar x = int }}"
            );
            let ruleset = ast_to_ruleset(&parse_string(&schema, &table), &table);
            let prepared = crate::Prepared {
                ruleset: &ruleset,
                table: &table,
                game: None,
                type_index: None,
                modifier_keys: None,
                loc_index: None,
                extra_loc_keys: None,
                inline_scripts: None,
                registry: None,
                scope_checks: false,
                var_checks: false,
            };
            let ast = parse_string(text, &table);
            let at = |needle: &str| {
                let col = text.find(needle).expect("needle") as u16;
                rules_at_pos(&ast, "common/focus/a.txt", &prepared, 1, col, false)
            };
            let leaf = at("x = 1").expect("in the first entity").leaf.unwrap();
            assert_eq!((&*leaf.key, leaf.in_value), ("x", false), "{text}");
            let leaf = at("id = b").expect("in the second entity").leaf.unwrap();
            assert_eq!((&*leaf.key, leaf.in_value), ("id", false), "{text}");
            assert!(at("two").is_none(), "on the second entity's key: {text}");
        }
    }
}
