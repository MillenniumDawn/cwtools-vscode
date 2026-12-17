//! Semantic-token columns and lengths use the negotiated encoding (UTF-16 by default).

use std::cell::Cell;
use std::sync::Arc;

use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use cwtools_info::ReferenceHint;
use cwtools_parser::ast::{Arena, Child, ParsedFile, Value};
use cwtools_rules::rules_types::{NewField, Options, RuleSet, RuleType};
use cwtools_string_table::string_table::StringTable;
use cwtools_validation::Prepared;
use cwtools_validation::position::{
    FilePositionResolver, RuleBodyMatcher, rules_at_pos_with_resolver,
};

use crate::Backend;

const TOKEN_TYPES: [SemanticTokenType; 11] = [
    SemanticTokenType::COMMENT,     // 0
    SemanticTokenType::PROPERTY,    // 1 — a leaf/block key
    SemanticTokenType::OPERATOR,    // 2 — `=`, `>=`, `!=`, …
    SemanticTokenType::NUMBER,      // 3
    SemanticTokenType::STRING,      // 4 — unclassified scalar, LocRef, FileRef
    SemanticTokenType::KEYWORD,     // 5 — `yes` / `no`
    SemanticTokenType::TYPE,        // 6 — TypeRef value, or a type-declaring key
    SemanticTokenType::ENUM_MEMBER, // 7 — EnumRef value
    SemanticTokenType::VARIABLE,    // 8 — script variable read
    SemanticTokenType::NAMESPACE,   // 9 — scope name
    SemanticTokenType::FUNCTION,    // 10 — key resolved through an alias category
];

const TOKEN_MODIFIERS: [SemanticTokenModifier; 1] = [
    SemanticTokenModifier::DECLARATION, // bit 0 — the key names a type instance
];

const TY_COMMENT: u32 = 0;
const TY_PROPERTY: u32 = 1;
const TY_OPERATOR: u32 = 2;
const TY_NUMBER: u32 = 3;
const TY_STRING: u32 = 4;
const TY_KEYWORD: u32 = 5;
const TY_TYPE: u32 = 6;
const TY_ENUM_MEMBER: u32 = 7;
const TY_VARIABLE: u32 = 8;
const TY_NAMESPACE: u32 = 9;
const TY_FUNCTION: u32 = 10;

const MOD_NONE: u32 = 0;
const MOD_DECLARATION: u32 = 1 << 0;

const MAX_RULE_BOOTSTRAPS: u32 = 2000;

pub(crate) fn legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: TOKEN_TYPES.to_vec(),
        token_modifiers: TOKEN_MODIFIERS.to_vec(),
    }
}

/// One token at its absolute position, before delta encoding. `line` is 0-based;
/// `start` and `length` are already in the negotiated encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AbsToken {
    pub(crate) line: u32,
    pub(crate) start: u32,
    pub(crate) length: u32,
    pub(crate) token_type: u32,
    pub(crate) modifiers: u32,
}

/// Delta-encode absolute tokens into the protocol's quintuple stream. Sorts first, since one
/// out-of-order token would silently shift everything after it; zero-length tokens are
/// dropped because some clients treat them as malformed.
pub(crate) fn encode(mut tokens: Vec<AbsToken>) -> Vec<SemanticToken> {
    tokens.retain(|t| t.length > 0);
    tokens.sort_by_key(|t| (t.line, t.start));
    let mut out = Vec::with_capacity(tokens.len());
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;
    for t in tokens {
        let delta_line = t.line - prev_line;
        let delta_start = if delta_line == 0 {
            t.start - prev_start
        } else {
            t.start
        };
        out.push(SemanticToken {
            delta_line,
            delta_start,
            length: t.length,
            token_type: t.token_type,
            token_modifiers_bitset: t.modifiers,
        });
        prev_line = t.line;
        prev_start = t.start;
    }
    out
}

type LineSpan = (u32, u32);

struct Ctx<'a> {
    arena: &'a Arena,
    table: &'a StringTable,
    lines: Vec<Vec<char>>,
    first_line0: u32,
    encoding: &'a PositionEncodingKind,
    rules: Option<RuleCtx<'a>>,
    span: Option<LineSpan>,
}

struct RuleCtx<'a> {
    ast: &'a ParsedFile,
    resolver: &'a FilePositionResolver<'a>,
    prepared: &'a Prepared<'a>,
    ruleset: &'a RuleSet,
    bootstraps_left: Cell<u32>,
}

#[derive(Clone, Copy)]
enum RuleList<'a> {
    Slice(&'a [(RuleType, Options)]),
    References(&'a [&'a (RuleType, Options)]),
}

impl RuleList<'_> {
    fn matcher<'a>(self, ruleset: &RuleSet) -> RuleBodyMatcher<'a>
    where
        Self: 'a,
    {
        match self {
            Self::Slice(rules) => RuleBodyMatcher::new(rules, ruleset),
            Self::References(rules) => RuleBodyMatcher::from_references(rules),
        }
    }

    fn iter<'a>(self) -> Box<dyn Iterator<Item = &'a (RuleType, Options)> + 'a>
    where
        Self: 'a,
    {
        match self {
            Self::Slice(rules) => Box::new(rules.iter()),
            Self::References(rules) => Box::new(rules.iter().copied()),
        }
    }
}

impl RuleCtx<'_> {
    fn bootstrap(&self, children: &[Child]) -> Option<Vec<(RuleType, Options)>> {
        let left = self.bootstraps_left.get();
        if left == 0 {
            return None;
        }
        self.bootstraps_left.set(left - 1);
        block_rules_for_with_resolver(self.ast, self.prepared, self.resolver, children)
    }
}

impl Ctx<'_> {
    fn line(&self, line0: u32) -> &[char] {
        line0
            .checked_sub(self.first_line0)
            .and_then(|index| self.lines.get(index as usize))
            .map_or(&[], |l| l.as_slice())
    }

    /// Absolute token covering `[start_col, end_col)` of `line0`, converted from parser char
    /// columns into the negotiated encoding. `None` outside the request's span, so a `range`
    /// result holds only the lines that were asked for.
    fn token(
        &self,
        line0: u32,
        start_col: usize,
        end_col: usize,
        token_type: u32,
        modifiers: u32,
    ) -> Option<AbsToken> {
        if let Some((first, last)) = self.span
            && !(first..=last).contains(&(line0 + 1))
        {
            return None;
        }
        let line = self.line(line0);
        if start_col >= end_col || end_col > line.len() {
            return None;
        }
        Some(AbsToken {
            line: line0,
            start: encoded_len(&line[..start_col], self.encoding),
            length: encoded_len(&line[start_col..end_col], self.encoding),
            token_type,
            modifiers,
        })
    }
}

/// Length of `chars` in the negotiated encoding: the same conversion
/// `paths::source_column_to_lsp` does, over an already-split line so a token costs no
/// allocation.
fn encoded_len(chars: &[char], encoding: &PositionEncodingKind) -> u32 {
    if encoding == &PositionEncodingKind::UTF32 {
        chars.len() as u32
    } else {
        chars.iter().map(|c| c.len_utf16() as u32).sum()
    }
}

#[cfg(test)]
pub(crate) fn semantic_tokens(
    file: &ParsedFile,
    table: &StringTable,
    text: &str,
    encoding: &PositionEncodingKind,
    rules: Option<(&Prepared<'_>, &str)>,
    span: Option<LineSpan>,
) -> Vec<AbsToken> {
    let line_index = crate::state::LineIndex::new(text);
    semantic_tokens_indexed(file, table, text, encoding, rules, span, &line_index)
}

pub(crate) fn semantic_tokens_indexed(
    file: &ParsedFile,
    table: &StringTable,
    text: &str,
    encoding: &PositionEncodingKind,
    rules: Option<(&Prepared<'_>, &str)>,
    span: Option<LineSpan>,
    line_index: &crate::state::LineIndex,
) -> Vec<AbsToken> {
    let first_line0 = span.map_or(0, |(first, _)| first.saturating_sub(1));
    let last_line0 = span.map_or_else(
        || line_index.line_count().saturating_sub(1),
        |(_, last)| last.saturating_sub(1),
    );
    let lines = if first_line0 < line_index.line_count() && first_line0 <= last_line0 {
        (first_line0..=last_line0.min(line_index.line_count() - 1))
            .map(|line| line_index.line(text, line).chars().collect())
            .collect()
    } else {
        Vec::new()
    };
    let position_resolver =
        rules.map(|(prepared, logical_path)| FilePositionResolver::new(logical_path, prepared));
    let cx = Ctx {
        arena: &file.arena,
        table,
        lines,
        first_line0,
        encoding,
        rules: rules
            .zip(position_resolver.as_ref())
            .map(|((prepared, _), resolver)| RuleCtx {
                ast: file,
                resolver,
                prepared,
                ruleset: prepared.ruleset,
                bootstraps_left: Cell::new(MAX_RULE_BOOTSTRAPS),
            }),
        span,
    };
    let mut out = Vec::new();
    let root_rules = cx
        .rules
        .as_ref()
        .and_then(|r| r.bootstrap(&file.root_children));
    collect(
        &file.root_children,
        &cx,
        root_rules.as_deref().map(RuleList::Slice),
        &mut out,
    );
    out
}

pub(crate) fn block_rules_for(
    ast: &ParsedFile,
    prepared: &Prepared<'_>,
    logical_path: &str,
    children: &[Child],
) -> Option<Vec<(RuleType, Options)>> {
    let resolver = FilePositionResolver::new(logical_path, prepared);
    block_rules_for_with_resolver(ast, prepared, &resolver, children)
}

fn block_rules_for_with_resolver(
    ast: &ParsedFile,
    prepared: &Prepared<'_>,
    resolver: &FilePositionResolver<'_>,
    children: &[Child],
) -> Option<Vec<(RuleType, Options)>> {
    let (line, col) = first_leaf_key_pos(children, &ast.arena)?;
    rules_at_pos_with_resolver(ast, resolver, prepared, line, col, false)
        .map(|rctx| rctx.child_rules)
}

fn first_leaf_key_pos(children: &[Child], arena: &Arena) -> Option<(u32, u16)> {
    children
        .iter()
        .find_map(|c| match c {
            Child::Leaf(i) => {
                let p = arena.leaves[*i as usize].pos.start;
                Some((p.line, p.col))
            }
            _ => None,
        })
        .or_else(|| {
            children.iter().find_map(|c| match c {
                Child::LeafValue(i) => {
                    let p = arena.leaf_values[*i as usize].pos.start;
                    Some((p.line, p.col))
                }
                _ => None,
            })
        })
}

fn collect(
    children: &[Child],
    cx: &Ctx<'_>,
    block_rules: Option<RuleList<'_>>,
    out: &mut Vec<AbsToken>,
) {
    let matcher = block_rules
        .zip(cx.rules.as_ref())
        .map(|(rules, ctx)| rules.matcher(ctx.ruleset));
    for child in children_in_span(children, cx) {
        match child {
            Child::Comment(idx) => {
                let c = &cx.arena.comments[*idx as usize];
                let line0 = c.pos.start.line.saturating_sub(1);
                if let Some(t) = cx.token(
                    line0,
                    c.pos.start.col as usize,
                    c.pos.end.col as usize,
                    TY_COMMENT,
                    MOD_NONE,
                ) {
                    out.push(t);
                }
            }
            Child::Leaf(idx) => collect_leaf(*idx, cx, block_rules, matcher.as_ref(), out),
            Child::LeafValue(idx) => {
                let lv = &cx.arena.leaf_values[*idx as usize];
                let line0 = lv.pos.start.line.saturating_sub(1);
                if let Value::Clause(inner) = &lv.value {
                    let inner_rules = block_rules.map(valueclause_body_refs);
                    collect(
                        inner,
                        cx,
                        inner_rules.as_deref().map(RuleList::References),
                        out,
                    );
                    continue;
                }
                let start = lv.pos.start.col as usize;
                let Some((s, e)) = value_token_span(cx.line(line0), start) else {
                    continue;
                };
                let ty = leaf_value_token_type(&lv.value, cx, block_rules);
                if let Some(t) = cx.token(line0, s, e, ty, MOD_NONE) {
                    out.push(t);
                }
            }
            // A conditional parameter boundary is structure, not a value to
            // color (#1205).
            Child::ConditionalParam(_) => {}
        }
    }
}

fn children_in_span<'a>(children: &'a [Child], cx: &Ctx<'_>) -> &'a [Child] {
    let Some((first, last)) = cx.span else {
        return children;
    };
    // Parser children are emitted in source order; find only the contiguous
    // overlap instead of checking every sibling in a large enclosing block.
    let start =
        children.partition_point(|child| child_source_range(child, cx.arena).end.line < first);
    let end = start
        + children[start..]
            .partition_point(|child| child_source_range(child, cx.arena).start.line <= last);
    &children[start..end]
}

fn child_source_range(child: &Child, arena: &Arena) -> cwtools_parser::ast::SourceRange {
    match child {
        Child::Leaf(i) => arena.leaves[*i as usize].pos,
        Child::LeafValue(i) => arena.leaf_values[*i as usize].pos,
        Child::Comment(i) => arena.comments[*i as usize].pos,
        Child::ConditionalParam(i) => arena.conditional_params[*i as usize].pos,
    }
}

fn collect_leaf(
    idx: u32,
    cx: &Ctx<'_>,
    block_rules: Option<RuleList<'_>>,
    matcher: Option<&RuleBodyMatcher<'_>>,
    out: &mut Vec<AbsToken>,
) {
    let leaf = &cx.arena.leaves[idx as usize];
    let line0 = leaf.pos.start.line.saturating_sub(1);
    let line = cx.line(line0);
    let raw_key = cx.table.get_string(leaf.key.normal).unwrap_or_default();
    let key_col = leaf.pos.start.col as usize;
    let key_len = raw_key.chars().count();
    let key = raw_key.trim_matches('"');

    let (matched, is_alias_key) = match (cx.rules.as_ref(), block_rules, matcher) {
        (Some(r), Some(_), Some(matcher)) => {
            matcher.semantic_rules_for_key(r.ruleset, r.prepared.type_index, key)
        }
        _ => (Vec::new(), false),
    };

    let (key_ty, key_mods) = key_token_class(cx, block_rules, &matched, is_alias_key);
    if let Some(t) = cx.token(line0, key_col, key_col + key_len, key_ty, key_mods) {
        out.push(t);
    }

    let op = leaf.op.as_str();
    let op_col = find_token_col(line, op, key_col + key_len);
    if let Some(op_col) = op_col
        && let Some(t) = cx.token(
            line0,
            op_col,
            op_col + op.chars().count(),
            TY_OPERATOR,
            MOD_NONE,
        )
    {
        out.push(t);
    }

    if let Value::Clause(inner) = &leaf.value {
        let owned_inner_rules = if block_rules.is_none() {
            cx.rules.as_ref().and_then(|r| r.bootstrap(inner))
        } else {
            None
        };
        let borrowed_inner_rules = if block_rules.is_some() {
            Some(node_body_refs(&matched))
        } else {
            None
        };
        let inner_rules = owned_inner_rules
            .as_deref()
            .map(RuleList::Slice)
            .or_else(|| borrowed_inner_rules.as_deref().map(RuleList::References));
        collect(inner, cx, inner_rules, out);
        return;
    }

    let from = op_col
        .map(|c| c + op.chars().count())
        .unwrap_or(key_col + key_len);
    let Some((s, e)) = value_token_span(line, from) else {
        return;
    };
    let ty = value_token_type(&leaf.value, &matched, cx);
    if let Some(t) = cx.token(line0, s, e, ty, MOD_NONE) {
        out.push(t);
    }
}

fn key_token_class(
    cx: &Ctx<'_>,
    block_rules: Option<RuleList<'_>>,
    matched: &[&(RuleType, Options)],
    is_alias_key: bool,
) -> (u32, u32) {
    let (Some(_), Some(_rules)) = (cx.rules.as_ref(), block_rules) else {
        return (TY_PROPERTY, MOD_NONE);
    };
    key_token_class_for_matches(matched, is_alias_key)
}

fn key_token_class_for_matches(matched: &[&(RuleType, Options)], is_alias_key: bool) -> (u32, u32) {
    if is_alias_key {
        return (TY_FUNCTION, MOD_NONE);
    }
    let declares_type = matched.iter().any(|(rt, _)| {
        matches!(
            rt,
            RuleType::LeafRule {
                left: NewField::TypeField(_),
                ..
            } | RuleType::NodeRule {
                left: NewField::TypeField(_),
                ..
            }
        )
    });
    if declares_type {
        (TY_TYPE, MOD_DECLARATION)
    } else {
        (TY_PROPERTY, MOD_NONE)
    }
}

fn value_token_type(value: &Value, matched: &[&(RuleType, Options)], cx: &Ctx<'_>) -> u32 {
    match value {
        Value::Int(_) | Value::Float(_) => TY_NUMBER,
        Value::Bool(_) => TY_KEYWORD,
        Value::Clause(_) => TY_STRING,
        Value::String(t) | Value::QString(t) => {
            let Some(r) = cx.rules.as_ref() else {
                return TY_STRING;
            };
            let text = cx.table.get_string(t.normal).unwrap_or_default();
            let text = text.trim_matches('"');
            matched
                .iter()
                .find_map(|(rt, _)| {
                    hint_token_type(&crate::hint_from_rule_right(rt, text, r.ruleset))
                })
                .unwrap_or(TY_STRING)
        }
    }
}

fn leaf_value_token_type(value: &Value, cx: &Ctx<'_>, block_rules: Option<RuleList<'_>>) -> u32 {
    match value {
        Value::Int(_) | Value::Float(_) => TY_NUMBER,
        Value::Bool(_) => TY_KEYWORD,
        _ => {
            let Some(rules) = block_rules else {
                return TY_STRING;
            };
            let leaf_values: Vec<&(RuleType, Options)> = rules
                .iter()
                .filter(|(rt, _)| matches!(rt, RuleType::LeafValueRule { .. }))
                .collect();
            value_token_type(value, &leaf_values, cx)
        }
    }
}

fn hint_token_type(hint: &ReferenceHint) -> Option<u32> {
    match hint {
        ReferenceHint::TypeRef { .. } => Some(TY_TYPE),
        ReferenceHint::EnumRef { .. } => Some(TY_ENUM_MEMBER),
        ReferenceHint::Variable { .. } => Some(TY_VARIABLE),
        ReferenceHint::ScopeName { .. } => Some(TY_NAMESPACE),
        ReferenceHint::LocRef { .. } | ReferenceHint::FileRef { .. } => None,
        ReferenceHint::Unknown => None,
    }
}

fn node_body_refs<'a>(matched: &[&'a (RuleType, Options)]) -> Vec<&'a (RuleType, Options)> {
    let mut out = Vec::new();
    for (rt, _) in matched.iter().copied() {
        if let RuleType::NodeRule { rules, .. } = rt {
            for r in rules.iter() {
                match &r.0 {
                    RuleType::SubtypeRule { rules: inner, .. } => out.extend(inner.iter()),
                    _ => out.push(r),
                }
            }
        }
    }
    out
}

pub(crate) fn node_bodies(matched: &[&(RuleType, Options)]) -> Vec<(RuleType, Options)> {
    node_body_refs(matched).into_iter().cloned().collect()
}

fn valueclause_body_refs<'a>(rules: RuleList<'a>) -> Vec<&'a (RuleType, Options)> {
    rules
        .iter()
        .filter_map(|(rt, _)| match rt {
            RuleType::ValueClauseRule { rules } => Some(rules.iter()),
            _ => None,
        })
        .flatten()
        .collect()
}

pub(crate) fn valueclause_bodies(rules: &[(RuleType, Options)]) -> Vec<(RuleType, Options)> {
    rules
        .iter()
        .filter_map(|(rt, _)| match rt {
            RuleType::ValueClauseRule { rules } => Some(rules.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn find_token_col(line: &[char], needle: &str, from: usize) -> Option<usize> {
    let needle_len = needle.chars().count();
    if needle_len == 0 || line.len() < needle_len {
        return None;
    }
    (from..=line.len().saturating_sub(needle_len))
        .find(|&i| line[i..i + needle_len].iter().copied().eq(needle.chars()))
}

fn value_token_span(line: &[char], from: usize) -> Option<(usize, usize)> {
    let mut i = from.min(line.len());
    while i < line.len() && line[i].is_whitespace() {
        i += 1;
    }
    if i >= line.len() || line[i] == '#' || line[i] == '{' || line[i] == '}' {
        return None;
    }
    let start = i;
    if line[i] == '"' {
        i += 1;
        while i < line.len() {
            if line[i] == '\\' && i + 1 < line.len() && matches!(line[i + 1], '\\' | '"') {
                i += 2;
            } else if line[i] == '"' {
                i += 1;
                break;
            } else {
                i += 1;
            }
        }
    } else {
        while i < line.len() && !line[i].is_whitespace() && !matches!(line[i], '#' | '{' | '}') {
            i += 1;
        }
    }
    Some((start, i))
}

fn compute_semantic_delta(
    prev: &[SemanticToken],
    next: &[SemanticToken],
) -> Vec<SemanticTokensEdit> {
    if prev == next {
        return Vec::new();
    }
    let mut prefix = 0usize;
    while prefix < prev.len() && prefix < next.len() && prev[prefix] == next[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < prev.len() - prefix
        && suffix < next.len() - prefix
        && prev[prev.len() - 1 - suffix] == next[next.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let start = (prefix * 5) as u32;
    let delete_count = ((prev.len() - prefix - suffix) * 5) as u32;
    let data = next[prefix..next.len() - suffix].to_vec();
    let data_opt = if data.is_empty() { None } else { Some(data) };
    vec![SemanticTokensEdit {
        start,
        delete_count,
        data: data_opt,
    }]
}

impl Backend {
    fn next_semantic_result_id(&self) -> String {
        self.state
            .semantic_tokens_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .to_string()
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn semantic_tokens_full_impl(
        &self,
        params: SemanticTokensParams,
    ) -> Result<Option<SemanticTokensResult>> {
        let uri = params.text_document.uri.to_string();
        let text = self.file_text_for(&uri).await;
        let Some(text) = text else {
            return Ok(None);
        };
        // Hashing and a cache-hit stream copy can both be substantial (#1181).
        let (hash, hit) = tokio::task::block_in_place(|| {
            let hash = cwtools_cache::workspace::content_hash(&text);
            let mut cache = self.state.semantic_tokens_cache.lock();
            let hit = cache
                .refresh(&uri, hash, None, || self.next_semantic_result_id())
                .map(|entry| (entry.result_id.clone(), entry.data.clone()));
            (hash, hit)
        });
        if let Some((result_id, data)) = hit {
            return Ok(Some(SemanticTokensResult::Tokens(SemanticTokens {
                result_id: Some(result_id),
                data,
            })));
        }
        let Some(data) = self.tokens_for_text(&uri, text, None).await else {
            return Ok(None);
        };
        let result_id = self
            .state
            .semantic_tokens_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .to_string();
        tokio::task::block_in_place(|| {
            self.state.semantic_tokens_cache.lock().insert(
                uri.clone(),
                crate::SemanticCacheEntry {
                    result_id: result_id.clone(),
                    data: data.clone(),
                    hash,
                },
            );
        });
        Ok(Some(SemanticTokensResult::Tokens(SemanticTokens {
            result_id: Some(result_id),
            data,
        })))
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn semantic_tokens_full_delta_impl(
        &self,
        params: SemanticTokensDeltaParams,
    ) -> Result<Option<SemanticTokensFullDeltaResult>> {
        let uri = params.text_document.uri.to_string();
        let text = self.file_text_for(&uri).await;
        let previous_result_id = params.previous_result_id;
        let Some(text) = text else {
            return Ok(None);
        };
        let (hash, unchanged_id) = tokio::task::block_in_place(|| {
            let hash = cwtools_cache::workspace::content_hash(&text);
            let mut cache = self.state.semantic_tokens_cache.lock();
            let unchanged_id = cache
                .refresh(&uri, hash, Some(&previous_result_id), || {
                    self.next_semantic_result_id()
                })
                .map(|entry| entry.result_id.clone());
            (hash, unchanged_id)
        });
        if let Some(result_id) = unchanged_id {
            return Ok(Some(SemanticTokensFullDeltaResult::TokensDelta(
                SemanticTokensDelta {
                    result_id: Some(result_id),
                    edits: Vec::new(),
                },
            )));
        }
        let Some(new_data) = self.tokens_for_text(&uri, text, None).await else {
            return Ok(None);
        };
        let result_id = self
            .state
            .semantic_tokens_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .to_string();
        let response = tokio::task::block_in_place(|| {
            let mut cache = self.state.semantic_tokens_cache.lock();
            if let Some(entry) = cache.get(&uri)
                && entry.result_id == previous_result_id
            {
                let edits = compute_semantic_delta(&entry.data, &new_data);
                cache.insert(
                    uri,
                    crate::SemanticCacheEntry {
                        result_id: result_id.clone(),
                        data: new_data,
                        hash,
                    },
                );
                return SemanticTokensFullDeltaResult::TokensDelta(SemanticTokensDelta {
                    result_id: Some(result_id),
                    edits,
                });
            }
            cache.insert(
                uri,
                crate::SemanticCacheEntry {
                    result_id: result_id.clone(),
                    data: new_data.clone(),
                    hash,
                },
            );
            SemanticTokensFullDeltaResult::Tokens(SemanticTokens {
                result_id: Some(result_id),
                data: new_data,
            })
        });
        Ok(Some(response))
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn semantic_tokens_range_impl(
        &self,
        params: SemanticTokensRangeParams,
    ) -> Result<Option<SemanticTokensRangeResult>> {
        let uri = params.text_document.uri.to_string();
        let end = params.range.end;
        let last = if end.character == 0 {
            end.line.saturating_sub(1)
        } else {
            end.line
        };
        let span = (params.range.start.line + 1, last + 1);
        Ok(self.tokens_for(&uri, Some(span)).await.map(|data| {
            SemanticTokensRangeResult::Tokens(SemanticTokens {
                result_id: None,
                data,
            })
        }))
    }

    async fn tokens_for(&self, uri: &str, span: Option<LineSpan>) -> Option<Vec<SemanticToken>> {
        let text = self.file_text_for(uri).await?;
        self.tokens_for_text(uri, text, span).await
    }

    async fn tokens_for_text(
        &self,
        uri: &str,
        text: Arc<str>,
        span: Option<LineSpan>,
    ) -> Option<Vec<SemanticToken>> {
        if crate::paths::has_loc_ext(uri) || crate::paths::is_cwt_file(uri) {
            return None;
        }
        let ast = self.ast_for(uri)?;
        let (game, scope_checks, var_checks, encoding, ws_prefix) = {
            let cfg = self.state.config.read();
            (
                cfg.game(),
                cfg.scope_checks,
                cfg.var_checks,
                cfg.position_encoding.clone(),
                cfg.workspace_prefix.clone(),
            )
        };
        let logical_path = crate::paths::logical_path_from_uri(uri, &ws_prefix);
        let (ruleset, modifier_keys, scope_registry) = {
            let rules = self.state.rules.read();
            (
                rules.ruleset.clone(),
                rules.modifier_keys.clone(),
                rules.scope_registry.clone(),
            )
        };

        let table = self.table_for(&ast);
        let line_index = {
            let docs = self.state.documents.lock();
            docs.line_index_for_text(uri, &text)
                .unwrap_or_else(|| Arc::new(crate::state::LineIndex::new(&text)))
        };
        let state = Arc::clone(&self.state);
        let tokens = match tokio::task::spawn_blocking(move || match ruleset {
            Some(ruleset) => {
                let info = state.info_service.read();
                let inline_guard = state.inline_scripts.read();
                let tokens = {
                    let prepared = crate::validate::make_prepared(
                        &ruleset,
                        &table,
                        game,
                        &info.type_index,
                        &modifier_keys,
                        None,
                        None,
                        Some(&inline_guard),
                        scope_registry.as_ref(),
                        scope_checks,
                        var_checks,
                    );
                    semantic_tokens_indexed(
                        &ast,
                        &table,
                        &text,
                        &encoding,
                        Some((&prepared, logical_path.as_str())),
                        span,
                        &line_index,
                    )
                };
                drop(inline_guard);
                drop(info);
                encode(tokens)
            }
            None => encode(semantic_tokens_indexed(
                &ast,
                &table,
                &text,
                &encoding,
                None,
                span,
                &line_index,
            )),
        })
        .await
        {
            Ok(tokens) => tokens,
            Err(error) => {
                tracing::error!(%uri, %error, "semantic token worker failed");
                return None;
            }
        };

        Some(tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens_for(text: &str) -> Vec<AbsToken> {
        let table = StringTable::new();
        let ast = cwtools_parser::parser::parse_string(text, &table);
        semantic_tokens(&ast, &table, text, &PositionEncodingKind::UTF16, None, None)
    }

    fn tokens_in_span(text: &str, span: LineSpan) -> Vec<AbsToken> {
        let table = StringTable::new();
        let ast = cwtools_parser::parser::parse_string(text, &table);
        semantic_tokens(
            &ast,
            &table,
            text,
            &PositionEncodingKind::UTF16,
            None,
            Some(span),
        )
    }

    #[test]
    fn borrowed_nested_rules_keep_specific_precedence_and_token_class() {
        let specific = (
            RuleType::LeafRule {
                left: NewField::SpecificField("always".to_string()),
                right: NewField::ScalarField,
            },
            Options::default(),
        );
        let scalar = (
            RuleType::LeafRule {
                left: NewField::ScalarField,
                right: NewField::ScalarField,
            },
            Options::default(),
        );
        let alias = (
            RuleType::LeafRule {
                left: NewField::AliasField("trigger".to_string()),
                right: NewField::ScalarField,
            },
            Options::default(),
        );
        let rules = vec![specific, scalar, alias];
        let references: Vec<_> = rules.iter().collect();
        let ruleset = RuleSet::default();

        let borrowed = RuleBodyMatcher::from_references(&references);
        let (borrowed_matches, borrowed_is_alias) =
            borrowed.semantic_rules_for_key(&ruleset, None, "always");
        let owned = RuleBodyMatcher::new(&rules, &ruleset);
        let (owned_matches, owned_is_alias) =
            owned.semantic_rules_for_key(&ruleset, None, "always");

        assert_eq!(borrowed_matches, owned_matches);
        assert!(!borrowed_is_alias);
        assert_eq!(borrowed_is_alias, owned_is_alias);
        assert_eq!(borrowed_matches, vec![&rules[0]]);
        assert_eq!(
            key_token_class_for_matches(&borrowed_matches, borrowed_is_alias),
            (TY_PROPERTY, MOD_NONE),
            "the specific property must suppress alias fallback classification"
        );
    }

    fn at(tokens: &[AbsToken], line: u32, start: u32) -> AbsToken {
        *tokens
            .iter()
            .find(|t| t.line == line && t.start == start)
            .unwrap_or_else(|| panic!("no token at {line}:{start} in {tokens:#?}"))
    }

    fn abs_token(line: u32, start: u32, length: u32, token_type: u32) -> AbsToken {
        AbsToken {
            line,
            start,
            length,
            token_type,
            modifiers: MOD_NONE,
        }
    }

    #[test]
    fn encode_first_token_is_absolute() {
        let out = encode(vec![abs_token(3, 7, 4, TY_PROPERTY)]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].delta_line, 3, "first line delta is from line 0");
        assert_eq!(out[0].delta_start, 7, "first start is absolute");
        assert_eq!(out[0].length, 4);
        assert_eq!(out[0].token_type, TY_PROPERTY);
    }

    #[test]
    fn encode_same_line_deltas_start_relative_to_previous() {
        let out = encode(vec![
            abs_token(0, 0, 3, TY_PROPERTY),
            abs_token(0, 4, 1, TY_OPERATOR),
            abs_token(0, 6, 3, TY_STRING),
        ]);
        let deltas: Vec<(u32, u32, u32)> = out
            .iter()
            .map(|t| (t.delta_line, t.delta_start, t.length))
            .collect();
        assert_eq!(deltas, vec![(0, 0, 3), (0, 4, 1), (0, 2, 3)]);
    }

    #[test]
    fn encode_new_line_resets_start_to_absolute() {
        let out = encode(vec![
            abs_token(0, 10, 2, TY_PROPERTY),
            abs_token(2, 4, 2, TY_PROPERTY),
        ]);
        assert_eq!((out[1].delta_line, out[1].delta_start), (2, 4));
    }

    #[test]
    fn encode_sorts_out_of_order_input() {
        let sorted = encode(vec![
            abs_token(0, 0, 1, TY_PROPERTY),
            abs_token(1, 0, 1, TY_PROPERTY),
            abs_token(1, 5, 1, TY_PROPERTY),
        ]);
        let shuffled = encode(vec![
            abs_token(1, 5, 1, TY_PROPERTY),
            abs_token(0, 0, 1, TY_PROPERTY),
            abs_token(1, 0, 1, TY_PROPERTY),
        ]);
        assert_eq!(sorted, shuffled);
    }

    #[test]
    fn encode_round_trips_back_to_absolute_positions() {
        let input = vec![
            abs_token(0, 0, 3, TY_PROPERTY),
            abs_token(0, 4, 1, TY_OPERATOR),
            abs_token(0, 6, 3, TY_STRING),
            abs_token(1, 2, 5, TY_COMMENT),
            abs_token(9, 0, 1, TY_NUMBER),
        ];
        let encoded = encode(input.clone());
        let mut line = 0u32;
        let mut start = 0u32;
        let decoded: Vec<AbsToken> = encoded
            .iter()
            .map(|t| {
                line += t.delta_line;
                start = if t.delta_line == 0 {
                    start + t.delta_start
                } else {
                    t.delta_start
                };
                AbsToken {
                    line,
                    start,
                    length: t.length,
                    token_type: t.token_type,
                    modifiers: t.token_modifiers_bitset,
                }
            })
            .collect();
        assert_eq!(decoded, input);
    }

    #[test]
    fn encode_drops_zero_length_tokens() {
        let out = encode(vec![
            abs_token(0, 0, 0, TY_PROPERTY),
            abs_token(0, 4, 2, TY_STRING),
        ]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].delta_start, 4, "the dropped token leaves no gap");
    }

    #[test]
    fn encode_carries_the_modifier_bitset() {
        let out = encode(vec![AbsToken {
            line: 0,
            start: 0,
            length: 3,
            token_type: TY_TYPE,
            modifiers: MOD_DECLARATION,
        }]);
        assert_eq!(out[0].token_modifiers_bitset, 1);
    }

    #[test]
    fn encode_of_nothing_is_empty() {
        assert!(encode(Vec::new()).is_empty());
    }

    #[test]
    fn key_operator_and_value_are_separate_tokens() {
        let tokens = tokens_for("cost = 5\n");
        assert_eq!(at(&tokens, 0, 0).token_type, TY_PROPERTY);
        assert_eq!(at(&tokens, 0, 0).length, 4);
        assert_eq!(at(&tokens, 0, 5).token_type, TY_OPERATOR);
        assert_eq!(at(&tokens, 0, 5).length, 1);
        assert_eq!(at(&tokens, 0, 7).token_type, TY_NUMBER);
        assert_eq!(at(&tokens, 0, 7).length, 1);
    }

    #[test]
    fn comparison_operators_are_located_whole() {
        let tokens = tokens_for("threat >= 0.5\n");
        let op = at(&tokens, 0, 7);
        assert_eq!(op.token_type, TY_OPERATOR);
        assert_eq!(op.length, 2);
        assert_eq!(at(&tokens, 0, 10).token_type, TY_NUMBER);
    }

    #[test]
    fn booleans_are_keywords_and_quoted_values_keep_their_quotes() {
        let tokens = tokens_for("a = yes\nb = \"hi there\"\n");
        assert_eq!(at(&tokens, 0, 4).token_type, TY_KEYWORD);
        let quoted = at(&tokens, 1, 4);
        assert_eq!(quoted.token_type, TY_STRING);
        assert_eq!(quoted.length, 10, "the span covers both quotes");
    }

    #[test]
    fn comments_are_tokenised_leading_and_trailing() {
        let tokens = tokens_for("# lead\na = b # trail\n");
        assert_eq!(at(&tokens, 0, 0).token_type, TY_COMMENT);
        assert_eq!(at(&tokens, 0, 0).length, 6);
        let trail = at(&tokens, 1, 6);
        assert_eq!(trail.token_type, TY_COMMENT);
        assert_eq!(trail.length, 7);
        assert_eq!(at(&tokens, 1, 4).length, 1);
    }

    #[test]
    fn nested_blocks_and_bare_list_values_are_tokenised() {
        let text = "focus = {\n    id = my_focus\n    list = { a 2 }\n}\n";
        let tokens = tokens_for(text);
        assert_eq!(at(&tokens, 0, 0).token_type, TY_PROPERTY, "outer key");
        assert_eq!(at(&tokens, 1, 4).token_type, TY_PROPERTY, "nested key");
        assert_eq!(at(&tokens, 1, 9).token_type, TY_STRING, "nested value");
        assert_eq!(at(&tokens, 2, 13).token_type, TY_STRING, "bare string");
        assert_eq!(at(&tokens, 2, 15).token_type, TY_NUMBER, "bare number");
    }

    #[test]
    fn a_clause_key_emits_no_value_token() {
        let tokens = tokens_for("focus = {\n    x = 1\n}\n");
        assert!(
            !tokens.iter().any(|t| t.line == 0 && t.start > 7),
            "nothing past the `=` on the clause line: {tokens:#?}"
        );
    }

    #[test]
    fn encoded_stream_of_a_real_file_decodes_to_the_source_columns() {
        let text = "a = 1\nbb = 22\n";
        let encoded = encode(tokens_for(text));
        let mut line = 0u32;
        let mut start = 0u32;
        let mut spans = Vec::new();
        for t in &encoded {
            line += t.delta_line;
            start = if t.delta_line == 0 {
                start + t.delta_start
            } else {
                t.delta_start
            };
            spans.push((line, start, t.length));
        }
        assert_eq!(
            spans,
            vec![
                (0, 0, 1), // a
                (0, 2, 1), // =
                (0, 4, 1), // 1
                (1, 0, 2), // bb
                (1, 3, 1), // =
                (1, 5, 2), // 22
            ]
        );
    }

    const THREE_ENTITIES: &str = "a = {\n  x = 1\n}\nb = {\n  y = 2\n}\nc = {\n  z = 3\n}\n";

    #[test]
    fn a_span_keeps_only_the_entities_it_covers() {
        let tokens = tokens_in_span(THREE_ENTITIES, (4, 6));
        assert!(
            tokens.iter().all(|t| (3..=5).contains(&t.line)),
            "tokens outside the span leaked: {tokens:#?}"
        );
        assert_eq!(tokens.len(), 5, "{tokens:#?}");
    }

    #[test]
    fn a_span_produces_the_same_tokens_full_would() {
        let full = tokens_for(THREE_ENTITIES);
        let ranged = tokens_in_span(THREE_ENTITIES, (4, 6));
        let expected: Vec<AbsToken> = full
            .into_iter()
            .filter(|t| (3..=5).contains(&t.line))
            .collect();
        assert_eq!(ranged, expected);
    }

    #[test]
    fn a_narrow_span_matches_full_tokens_with_many_distant_siblings() {
        let mut text = String::new();
        for i in 0..2_000 {
            text.push_str(&format!(
                "event_{i} = {{\n  label = \"β😀 {i}\"\n  cost = {i}\n}}\n"
            ));
        }
        let full = tokens_for(&text);
        let range = tokens_in_span(&text, (4_000, 4_004));
        let expected: Vec<_> = full
            .into_iter()
            .filter(|token| (3_999..=4_003).contains(&token.line))
            .collect();
        assert_eq!(range, expected);
    }

    #[test]
    fn a_span_inside_an_entity_still_gets_its_lines() {
        let tokens = tokens_in_span(THREE_ENTITIES, (5, 5));
        assert!(
            tokens.iter().all(|t| t.line == 4),
            "only the requested line: {tokens:#?}"
        );
        assert_eq!(tokens.len(), 3, "{tokens:#?}");
    }

    // ── Position encoding ────────────────────────────────────────────────────

    #[test]
    fn utf16_columns_and_lengths_count_code_units() {
        // 😀 is one char to the parser but two UTF-16 code units, so every column after it
        // shifts by one and the token itself is length 2.
        let text = "a = 😀\n";
        let table = StringTable::new();
        let ast = cwtools_parser::parser::parse_string(text, &table);
        let tokens = semantic_tokens(&ast, &table, text, &PositionEncodingKind::UTF16, None, None);
        let value = tokens.iter().find(|t| t.token_type == TY_STRING).unwrap();
        assert_eq!((value.start, value.length), (4, 2));
    }

    #[test]
    fn utf32_columns_and_lengths_count_scalars() {
        let text = "a = 😀\n";
        let table = StringTable::new();
        let ast = cwtools_parser::parser::parse_string(text, &table);
        let tokens = semantic_tokens(&ast, &table, text, &PositionEncodingKind::UTF32, None, None);
        let value = tokens.iter().find(|t| t.token_type == TY_STRING).unwrap();
        assert_eq!((value.start, value.length), (4, 1));
    }

    #[test]
    fn a_non_bmp_char_before_a_token_shifts_its_utf16_column() {
        let text = "😀 = 1\n";
        let table = StringTable::new();
        let ast = cwtools_parser::parser::parse_string(text, &table);
        let tokens = semantic_tokens(&ast, &table, text, &PositionEncodingKind::UTF16, None, None);
        let number = tokens.iter().find(|t| t.token_type == TY_NUMBER).unwrap();
        assert_eq!(number.start, 5, "char col 4 is UTF-16 col 5");
    }

    const PAST_EQ: usize = 3;

    #[test]
    fn value_span_skips_whitespace_and_stops_at_a_comment() {
        let line: Vec<char> = "a =   b # c".chars().collect();
        assert_eq!(value_token_span(&line, PAST_EQ), Some((6, 7)));
    }

    #[test]
    fn value_span_is_none_at_a_clause_or_end_of_line() {
        let brace: Vec<char> = "a = {".chars().collect();
        assert_eq!(value_token_span(&brace, PAST_EQ), None);
        let bare: Vec<char> = "a =".chars().collect();
        assert_eq!(value_token_span(&bare, PAST_EQ), None);
        let comment: Vec<char> = "a = # x".chars().collect();
        assert_eq!(value_token_span(&comment, PAST_EQ), None);
    }

    #[test]
    fn value_span_covers_a_quoted_string_including_spaces() {
        let line: Vec<char> = r#"a = "two words" # c"#.chars().collect();
        assert_eq!(value_token_span(&line, PAST_EQ), Some((4, 15)));
    }

    #[test]
    fn value_span_respects_quoted_escape_rules() {
        for (text, expected) in [
            (r#"a = "a\"b" # c"#, r#""a\"b""#),
            (r#"a = "a\\" # c"#, r#""a\\""#),
            (r#"a = "unfinished\"x"#, r#""unfinished\"x"#),
            (r#"a = "plain" # c"#, r#""plain""#),
        ] {
            let line: Vec<char> = text.chars().collect();
            let (start, end) = value_token_span(&line, PAST_EQ).unwrap();
            assert_eq!(line[start..end].iter().collect::<String>(), expected);
        }
    }

    #[test]
    fn escaped_quotes_produce_full_utf16_semantic_span() {
        let text = "a = \"😀\\\"x\"\n";
        let tokens = tokens_for(text);
        assert_eq!(at(&tokens, 0, 4).length, 7);
        let table = StringTable::new();
        let ast = cwtools_parser::parser::parse_string(text, &table);
        let utf32 = semantic_tokens(&ast, &table, text, &PositionEncodingKind::UTF32, None, None);
        assert_eq!(at(&utf32, 0, 4).length, 6);
        let before_text = "a = \"😀\"\n";
        let before_ast = cwtools_parser::parser::parse_string(before_text, &table);
        let before = encode(semantic_tokens(
            &before_ast,
            &table,
            before_text,
            &PositionEncodingKind::UTF16,
            None,
            None,
        ));
        let after = encode(tokens);
        let edit = &compute_semantic_delta(&before, &after)[0];
        let mut reconstructed = before;
        reconstructed.splice(
            (edit.start / 5) as usize..((edit.start + edit.delete_count) / 5) as usize,
            edit.data.clone().unwrap_or_default(),
        );
        assert_eq!(reconstructed, after);
    }

    #[test]
    fn operator_lookup_starts_after_the_key() {
        let line: Vec<char> = "a = b".chars().collect();
        assert_eq!(find_token_col(&line, "=", 1), Some(2));
        assert_eq!(find_token_col(&line, "!=", 1), None);
    }

    const DOC_URI: &str = if cfg!(windows) {
        "file:///C:/ws/common/ideas/00_ideas.txt"
    } else {
        "file:///ws/common/ideas/00_ideas.txt"
    };

    fn backend_with_open_doc() -> Backend {
        let backend = crate::testing::test_backend();
        backend
            .state
            .documents
            .lock()
            .open(
                DOC_URI.to_string(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: std::sync::Arc::from("idea = { cost = 1 }"),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        backend
    }

    fn full_params() -> SemanticTokensParams {
        SemanticTokensParams {
            text_document: TextDocumentIdentifier {
                uri: Url::parse(DOC_URI).unwrap(),
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        }
    }

    /// Run `f` on its own thread and fail if it hasn't returned in 30s. A self-deadlock wedges
    /// the thread that hit it, and `tokio::time::timeout` can't help since it blocks in `poll`.
    fn must_finish(name: &str, f: impl FnOnce() + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            f();
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(30)).is_ok(),
            "{name} deadlocked on the semantic-token cache mutex"
        );
    }

    // The fast path probed the cache in the `if let` scrutinee and re-locked it in the body;
    // the mutex is not reentrant, so a repeat request wedged tower-lsp's loop silently (#334).
    #[test]
    fn repeat_full_request_does_not_deadlock_on_the_cache() {
        must_finish("semantic_tokens_full", || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let backend = backend_with_open_doc();
                backend
                    .semantic_tokens_full_impl(full_params())
                    .await
                    .unwrap();
                backend
                    .semantic_tokens_full_impl(full_params())
                    .await
                    .unwrap();
            });
        });
    }

    #[test]
    fn repeat_delta_request_does_not_deadlock_on_the_cache() {
        must_finish("semantic_tokens_full_delta", || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let backend = backend_with_open_doc();
                let first = backend
                    .semantic_tokens_full_impl(full_params())
                    .await
                    .unwrap();
                let previous_result_id = match first {
                    Some(SemanticTokensResult::Tokens(tokens)) => tokens.result_id.unwrap(),
                    other => panic!("expected full tokens, got {other:?}"),
                };
                backend
                    .semantic_tokens_full_delta_impl(SemanticTokensDeltaParams {
                        text_document: TextDocumentIdentifier {
                            uri: Url::parse(DOC_URI).unwrap(),
                        },
                        previous_result_id,
                        work_done_progress_params: Default::default(),
                        partial_result_params: Default::default(),
                    })
                    .await
                    .unwrap();
            });
        });
    }

    #[test]
    fn full_and_delta_requests_advance_the_cached_result_id() {
        must_finish("semantic token result ids", || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let backend = backend_with_open_doc();
                let cached = || {
                    let cache = backend.state.semantic_tokens_cache.lock();
                    let entry = cache.get(DOC_URI).expect("a cached entry");
                    (entry.result_id.clone(), entry.data.clone())
                };
                let seq = |id: &str| id.parse::<u64>().unwrap();
                let delta = |previous_result_id: String| {
                    backend.semantic_tokens_full_delta_impl(SemanticTokensDeltaParams {
                        text_document: TextDocumentIdentifier {
                            uri: Url::parse(DOC_URI).unwrap(),
                        },
                        previous_result_id,
                        work_done_progress_params: Default::default(),
                        partial_result_params: Default::default(),
                    })
                };

                let Some(SemanticTokensResult::Tokens(first)) = backend
                    .semantic_tokens_full_impl(full_params())
                    .await
                    .unwrap()
                else {
                    panic!("expected full tokens");
                };
                let first_id = first.result_id.clone().unwrap();
                assert!(!first.data.is_empty(), "the fixture must produce tokens");

                let Some(SemanticTokensResult::Tokens(hit)) = backend
                    .semantic_tokens_full_impl(full_params())
                    .await
                    .unwrap()
                else {
                    panic!("expected full tokens on a cache hit");
                };
                let hit_id = hit.result_id.clone().unwrap();
                assert!(seq(&hit_id) > seq(&first_id));
                assert_eq!(hit.data, first.data);
                assert_eq!(cached(), (hit_id.clone(), first.data.clone()));

                let Some(SemanticTokensFullDeltaResult::TokensDelta(unchanged)) =
                    delta(hit_id.clone()).await.unwrap()
                else {
                    panic!("expected a delta on an unchanged document");
                };
                let unchanged_id = unchanged.result_id.clone().unwrap();
                assert!(unchanged.edits.is_empty());
                assert!(seq(&unchanged_id) > seq(&hit_id));
                assert_eq!(cached(), (unchanged_id.clone(), first.data.clone()));

                backend
                    .state
                    .documents
                    .lock()
                    .change(
                        DOC_URI,
                        2,
                        std::sync::Arc::from("idea = { cost = 1 }\nother = { cost = 2 }"),
                    )
                    .unwrap();
                let Some(SemanticTokensFullDeltaResult::TokensDelta(edited)) =
                    delta(unchanged_id.clone()).await.unwrap()
                else {
                    panic!("expected a delta against the previous result id");
                };
                let edited_id = edited.result_id.clone().unwrap();
                assert!(seq(&edited_id) > seq(&unchanged_id));
                let [edit] = edited.edits.as_slice() else {
                    panic!("expected one edit, got {:?}", edited.edits);
                };
                let mut expected = first.data.clone();
                let start = edit.start as usize / 5;
                let end = start + edit.delete_count as usize / 5;
                expected.splice(start..end, edit.data.clone().unwrap_or_default());
                assert_ne!(expected, first.data, "the edit must change the tokens");
                assert_eq!(cached(), (edited_id.clone(), expected.clone()));

                let Some(SemanticTokensFullDeltaResult::Tokens(stale)) =
                    delta("stale".to_string()).await.unwrap()
                else {
                    panic!("expected full tokens for an unknown result id");
                };
                let stale_id = stale.result_id.clone().unwrap();
                assert!(seq(&stale_id) > seq(&edited_id));
                assert_eq!(stale.data, expected);
                assert_eq!(cached(), (stale_id, expected));
            });
        });
    }

    async fn delta_for(
        backend: &Backend,
        previous_result_id: &str,
    ) -> SemanticTokensFullDeltaResult {
        backend
            .semantic_tokens_full_delta_impl(SemanticTokensDeltaParams {
                text_document: TextDocumentIdentifier {
                    uri: Url::parse(DOC_URI).unwrap(),
                },
                previous_result_id: previous_result_id.to_string(),
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .unwrap()
            .expect("a delta response")
    }

    async fn full_id(backend: &Backend) -> String {
        match backend
            .semantic_tokens_full_impl(full_params())
            .await
            .unwrap()
        {
            Some(SemanticTokensResult::Tokens(tokens)) => tokens.result_id.unwrap(),
            other => panic!("expected full tokens, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn known_result_id_gets_a_delta_and_an_oversized_one_gets_full_tokens() {
        let backend = backend_with_open_doc();
        let id = full_id(&backend).await;
        assert!(matches!(
            delta_for(&backend, &id).await,
            SemanticTokensFullDeltaResult::TokensDelta(_)
        ));

        // A budget too small for the stream behaves like an eviction: the id is unknown.
        *backend.state.semantic_tokens_cache.lock() = crate::state::SemanticCache::with_budget(0);
        let evicted = full_id(&backend).await;
        assert!(backend.state.semantic_tokens_cache.lock().is_empty());
        assert!(matches!(
            delta_for(&backend, &evicted).await,
            SemanticTokensFullDeltaResult::Tokens(_)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn changing_the_rules_directory_makes_a_previous_result_id_unknown() {
        let backend = backend_with_open_doc();
        let id = full_id(&backend).await;
        let rules = tempfile::tempdir().unwrap();
        std::fs::write(rules.path().join("types.cwt"), "types = { }\n").unwrap();
        backend
            .did_change_configuration_impl(DidChangeConfigurationParams {
                settings: serde_json::json!({ "rulesCache": rules.path() }),
            })
            .await;
        assert_eq!(
            backend.state.config.read().rules_dir.as_deref(),
            Some(rules.path())
        );
        assert!(backend.state.semantic_tokens_cache.lock().is_empty());
        assert!(matches!(
            delta_for(&backend, &id).await,
            SemanticTokensFullDeltaResult::Tokens(_)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cached_tokens_keep_the_negotiated_encoding_across_eviction() {
        let mut streams = Vec::new();
        for encoding in [PositionEncodingKind::UTF16, PositionEncodingKind::UTF32] {
            let backend = crate::testing::test_backend();
            backend.state.config.write().position_encoding = encoding;
            crate::testing::open_document(&backend, DOC_URI, "name = \"🌍\" cost = 1");
            let id = full_id(&backend).await;
            let first = backend
                .state
                .semantic_tokens_cache
                .lock()
                .get(DOC_URI)
                .unwrap()
                .data
                .clone();
            assert!(matches!(
                delta_for(&backend, &id).await,
                SemanticTokensFullDeltaResult::TokensDelta(delta) if delta.edits.is_empty()
            ));
            let budget = std::mem::size_of_val(first.as_slice());
            *backend.state.semantic_tokens_cache.lock() =
                crate::state::SemanticCache::with_budget(budget);
            let last = full_id(&backend).await;
            assert!(
                backend
                    .state
                    .semantic_tokens_cache
                    .lock()
                    .contains_key(DOC_URI)
            );
            let mut other = full_params();
            other.text_document.uri = other.text_document.uri.join("other.txt").unwrap();
            let other_uri = other.text_document.uri.to_string();
            crate::testing::open_document(&backend, &other_uri, "name = \"🌍\" cost = 1");
            backend
                .semantic_tokens_full_impl(other)
                .await
                .unwrap()
                .unwrap();
            {
                let cache = backend.state.semantic_tokens_cache.lock();
                assert!(cache.contains_key(&other_uri));
                assert!(!cache.contains_key(DOC_URI));
            }
            let SemanticTokensFullDeltaResult::Tokens(full) = delta_for(&backend, &last).await
            else {
                panic!("missing stream requires a full response");
            };
            assert_eq!(full.data, first);
            streams.push(first);
        }
        assert_ne!(
            streams[0], streams[1],
            "the astral character takes two UTF-16 units"
        );
    }

    /// A cache-hit request must not keep the runtime's only async worker busy (#1181).
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn cache_hit_full_request_leaves_the_async_worker_free() {
        use std::sync::mpsc;
        use std::time::Duration;

        let stream = vec![
            SemanticToken {
                delta_line: 0,
                delta_start: 1,
                length: 2,
                token_type: TY_PROPERTY,
                token_modifiers_bitset: MOD_NONE,
            };
            3
        ];
        let backend = backend_with_open_doc();
        let hash = cwtools_cache::workspace::content_hash("idea = { cost = 1 }");
        backend.state.semantic_tokens_cache.lock().insert(
            DOC_URI.to_string(),
            crate::SemanticCacheEntry {
                result_id: "warm".to_string(),
                data: stream.clone(),
                hash,
            },
        );

        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let state = Arc::clone(&backend.state);
        let holder_state = Arc::clone(&backend.state);
        let holder = std::thread::spawn(move || {
            // The cache probe and stream copy run under this lock, after hashing.
            let _guard = holder_state.semantic_tokens_cache.lock();
            locked_tx.send(()).expect("lock-ready receiver");
            // The timeout releases a broken request without relying on its blocked runtime.
            release_rx.recv_timeout(Duration::from_secs(5))
        });
        locked_rx.await.expect("cache lock held");

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let request = tokio::spawn(async move {
            started_tx.send(()).expect("request-start receiver");
            backend.semantic_tokens_full_impl(full_params()).await
        });
        started_rx.await.expect("request started");
        let progress = tokio::spawn(async move { release_tx.send(()) });
        let response = request
            .await
            .expect("cache-hit request task")
            .expect("cache-hit request");
        assert!(
            holder.join().expect("lock holder").is_ok(),
            "the async worker could not release the lock while the request was running"
        );
        progress
            .await
            .expect("progress task")
            .expect("lock release");

        let Some(SemanticTokensResult::Tokens(tokens)) = response else {
            panic!("a cache hit answers with full tokens");
        };
        assert_eq!(
            tokens.data, stream,
            "the hit answers with the cached full stream unchanged"
        );
        let cache = state.semantic_tokens_cache.lock();
        let entry = cache.get(DOC_URI).expect("the hit keeps its cache entry");
        assert_eq!(entry.hash, hash, "the cached hash is unchanged");
        assert_eq!(
            entry.result_id,
            tokens
                .result_id
                .clone()
                .expect("a full hit has a result id"),
            "the hit still bumps the cached result id"
        );
        assert_eq!(entry.data, stream, "the cached stream is unchanged");
    }

    #[test]
    fn semantic_delta_edit_reconstructs_the_changed_flat_token_stream() {
        let token = |delta_start, length, token_type| SemanticToken {
            delta_line: 0,
            delta_start,
            length,
            token_type,
            token_modifiers_bitset: 0,
        };
        let before = vec![token(0, 3, 1), token(4, 1, 2), token(2, 5, 3)];
        let after = vec![before[0], token(4, 1, 4), before[2]];
        let edits = compute_semantic_delta(&before, &after);

        assert_eq!(edits.len(), 1, "the changed token is one wire edit");
        let edit = &edits[0];
        assert_eq!(
            edit.start, 5,
            "edits index the flat array, not token tuples"
        );
        assert_eq!(edit.delete_count, 5, "one token is five integers");
        let replacement = edit.data.as_ref().expect("replacement token");
        assert_eq!(replacement, &[after[1]]);

        let flatten = |tokens: &[SemanticToken]| {
            tokens
                .iter()
                .flat_map(|t| {
                    [
                        t.delta_line,
                        t.delta_start,
                        t.length,
                        t.token_type,
                        t.token_modifiers_bitset,
                    ]
                })
                .collect::<Vec<_>>()
        };
        let mut reconstructed = flatten(&before);
        let replacement = flatten(replacement);
        let start = edit.start as usize;
        let end = start + edit.delete_count as usize;
        reconstructed.splice(start..end, replacement);
        assert_eq!(reconstructed, flatten(&after));
    }
}
