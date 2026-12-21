use crate::cache_format::*;
use crate::io::CacheError;
use cwtools_parser::ast::{
    Arena, Child, ColorPrefix, Comment, CommentRange, ConditionalParam, Leaf, LeafValue, Operator,
    ParseError, SourcePos, SourceRange, Value,
};
use cwtools_parser::parser::MAX_CLAUSE_DEPTH;
use cwtools_string_table::string_table::{StringId, StringTable, StringTokens};
use rkyv::primitive::ArchivedU32;
use rustc_hash::FxHashMap;
use std::sync::Arc;

/// [`MAX_CLAUSE_DEPTH`] levels it descends into, plus the empty clause it leaves
const MAX_CACHED_CLAUSE_DEPTH: u32 = MAX_CLAUSE_DEPTH + 1;

const UNRESOLVED_DEPTH: u32 = u32::MAX;

pub fn arena_to_cached(
    arena: &Arena,
    root_children: &[Child],
    string_table: &StringTable,
) -> CachedFile {
    // Leaves, then leaf values, then params: the order fixes the pool's layout.
    let mut pool = StringPool::with_capacity(arena.leaves.len() + arena.leaf_values.len());
    let leaves: Vec<CachedLeaf> = arena
        .leaves
        .iter()
        .map(|l| leaf_to_cached(l, &mut pool))
        .collect();
    let leaf_values: Vec<CachedLeafValue> = arena
        .leaf_values
        .iter()
        .map(|lv| leaf_value_to_cached(lv, &mut pool))
        .collect();
    let conditional_params: Vec<CachedConditionalParam> = arena
        .conditional_params
        .iter()
        .map(|p| conditional_param_to_cached(p, &mut pool))
        .collect();
    let strings = pool.resolve(string_table);

    let mut comment_text_pool = String::new();
    let mut comments = Vec::with_capacity(arena.comments.len());
    for c in &arena.comments {
        let text_start = comment_text_pool.len() as u32;
        if let Some(text) = arena.comment_text(c) {
            comment_text_pool.push_str(text);
        }
        let (sl, sc, el, ec) = range_to_cached(&c.pos);
        comments.push(CachedComment {
            text_start,
            text_end: comment_text_pool.len() as u32,
            start_line: sl,
            start_col: sc,
            end_line: el,
            end_col: ec,
        });
    }

    CachedFile {
        root_children: children_to_cached(root_children),
        leaves,
        leaf_values,
        comments,
        conditional_params,
        comment_text_pool,
        strings,
    }
}

/// The distinct string ids of one file, numbered in first-use order.
struct StringPool {
    index_of: FxHashMap<StringId, u32>,
    ids: Vec<StringId>,
}

impl StringPool {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            index_of: FxHashMap::with_capacity_and_hasher(capacity, Default::default()),
            ids: Vec::with_capacity(capacity),
        }
    }

    /// The pool index of `token`'s original spelling, added on first use.
    fn index(&mut self, token: StringTokens) -> u32 {
        let ids = &mut self.ids;
        *self.index_of.entry(token.normal).or_insert_with(|| {
            ids.push(token.normal);
            (ids.len() - 1) as u32
        })
    }

    fn resolve(self, string_table: &StringTable) -> Vec<String> {
        // Only byte copies run under the shard read locks; the per-string
        // allocations wait until they are released (#494).
        let mut text = String::new();
        let mut ends = Vec::with_capacity(self.ids.len());
        string_table.with_read(|table| {
            for id in &self.ids {
                text.push_str(table.get(*id).unwrap_or_default());
                ends.push(text.len());
            }
        });
        let mut start = 0;
        ends.into_iter()
            .map(|end| {
                let string = text[start..end].to_string();
                start = end;
                string
            })
            .collect()
    }
}

pub fn errors_to_cached(errors: &[ParseError], source: Option<CachedSource>) -> CachedErrors {
    CachedErrors {
        errors: errors
            .iter()
            .map(|ParseError::Pos(line, col, message)| {
                CachedParseError::Pos(*line, *col, message.clone())
            })
            .collect(),
        source,
    }
}

pub fn cached_errors_to_parse(cached: CachedErrors) -> Vec<ParseError> {
    cached
        .errors
        .into_iter()
        .map(|CachedParseError::Pos(line, col, message)| ParseError::Pos(line, col, message))
        .collect()
}

/// Rebuild an arena AST from the rkyv archived view. The string pool is
/// interned once, in one batch, and every site takes its token by index.
pub fn archived_to_arena(
    cached: &ArchivedCachedFile,
    string_table: &StringTable,
) -> Result<(Arena, Vec<Child>), CacheError> {
    validate_archived_child_bounds(cached)?;
    validate_archived_clause_depth(cached)?;
    validate_archived_comment_pool(cached)?;
    validate_archived_string_bounds(cached)?;

    let pool = string_table.intern_batch(cached.strings.iter().map(|s| s.as_str()));

    let mut arena = Arena::with_capacity(
        cached.leaves.len(),
        cached.leaf_values.len(),
        cached.comments.len(),
        cached.conditional_params.len(),
    );
    arena.comment_pool = (!cached.comment_text_pool.is_empty())
        .then(|| Arc::new(cached.comment_text_pool.as_str().to_owned()));
    for l in cached.leaves.iter() {
        arena.push_leaf(Leaf {
            key: pooled(&pool, &l.key),
            value: archived_value_to_value(&l.value, &pool),
            op: archived_op_to_op(&l.op),
            pos: cached_to_range(
                l.start_line.to_native(),
                l.start_col.to_native(),
                l.end_line.to_native(),
                l.end_col.to_native(),
            ),
            value_pos: cached_to_range(
                l.value_start_line.to_native(),
                l.value_start_col.to_native(),
                l.value_end_line.to_native(),
                l.value_end_col.to_native(),
            ),
            color_prefix: l.color_prefix.as_ref().map(archived_color_prefix),
        });
    }
    for lv in cached.leaf_values.iter() {
        arena.push_leaf_value(LeafValue {
            value: archived_value_to_value(&lv.value, &pool),
            pos: cached_to_range(
                lv.start_line.to_native(),
                lv.start_col.to_native(),
                lv.end_line.to_native(),
                lv.end_col.to_native(),
            ),
            color_prefix: lv.color_prefix.as_ref().map(archived_color_prefix),
        });
    }
    for p in cached.conditional_params.iter() {
        arena.push_conditional_param(ConditionalParam {
            name: p.name.as_ref().map(|name| pooled(&pool, name)),
            negated: p.negated,
            pos: cached_to_range(
                p.start_line.to_native(),
                p.start_col.to_native(),
                p.end_line.to_native(),
                p.end_col.to_native(),
            ),
        });
    }
    for c in cached.comments.iter() {
        arena.push_comment(Comment {
            text: CommentRange {
                start: c.text_start.to_native(),
                end: c.text_end.to_native(),
            },
            pos: cached_to_range(
                c.start_line.to_native(),
                c.start_col.to_native(),
                c.end_line.to_native(),
                c.end_col.to_native(),
            ),
        });
    }

    let root = children_from_archived(&cached.root_children);
    Ok((arena, root))
}

/// Comment byte ranges must tile the comment text pool in order, each non-empty
/// and on UTF-8 boundaries, or directive/comment text would be silently lost
/// downstream. The parser's comment text always starts with `#`, so an empty
/// range is never genuine.
fn validate_archived_comment_pool(cached: &ArchivedCachedFile) -> Result<(), CacheError> {
    let pool = cached.comment_text_pool.as_str();
    let pool_len = pool.len() as u32;
    let mut carried = 0u32;
    for c in cached.comments.iter() {
        let start = c.text_start.to_native();
        let end = c.text_end.to_native();
        if end < start || start != carried || end > pool_len {
            return Err(cache_rejected(
                "cache comment text range is out of order or past the comment text pool",
            ));
        }
        if end == start {
            return Err(cache_rejected("cache comment text range is empty"));
        }
        if !pool.is_char_boundary(start as usize) || !pool.is_char_boundary(end as usize) {
            return Err(cache_rejected(
                "cache comment text range is not on a UTF-8 boundary",
            ));
        }
        carried = end;
    }
    if carried != pool_len {
        return Err(cache_rejected(
            "cache comment text pool is not fully covered by comment ranges",
        ));
    }
    Ok(())
}

/// Every string index must name a pool entry. The rebuild indexes the interned
/// pool without a check of its own, and this runs before anything is interned, so
/// a rejected entry leaves the string table untouched. An unused entry is fine.
fn validate_archived_string_bounds(cached: &ArchivedCachedFile) -> Result<(), CacheError> {
    let count = cached.strings.len();
    for leaf in cached.leaves.iter() {
        check_archived_string_index(&leaf.key, count)?;
        check_archived_value_string(&leaf.value, count)?;
    }
    for leaf_value in cached.leaf_values.iter() {
        check_archived_value_string(&leaf_value.value, count)?;
    }
    for name in cached
        .conditional_params
        .iter()
        .filter_map(|p| p.name.as_ref())
    {
        check_archived_string_index(name, count)?;
    }
    Ok(())
}

fn check_archived_value_string(
    value: &ArchivedCachedValue,
    count: usize,
) -> Result<(), CacheError> {
    match value {
        ArchivedCachedValue::String(index) | ArchivedCachedValue::QString(index) => {
            check_archived_string_index(index, count)
        }
        ArchivedCachedValue::Float(_)
        | ArchivedCachedValue::Int(_)
        | ArchivedCachedValue::Bool(_)
        | ArchivedCachedValue::Clause(_) => Ok(()),
    }
}

fn check_archived_string_index(index: &ArchivedU32, count: usize) -> Result<(), CacheError> {
    if index.to_native() as usize >= count {
        return Err(cache_rejected("cache string index out of bounds"));
    }
    Ok(())
}

fn validate_archived_child_bounds(cached: &ArchivedCachedFile) -> Result<(), CacheError> {
    let leaf_count = cached.leaves.len();
    let leaf_value_count = cached.leaf_values.len();
    let comment_count = cached.comments.len();
    let conditional_param_count = cached.conditional_params.len();

    check_archived_child_list(
        &cached.root_children,
        leaf_count,
        leaf_value_count,
        comment_count,
        conditional_param_count,
        ClauseOwner::Root,
    )?;
    for (index, leaf) in cached.leaves.iter().enumerate() {
        if let ArchivedCachedValue::Clause(children) = &leaf.value {
            check_archived_child_list(
                children,
                leaf_count,
                leaf_value_count,
                comment_count,
                conditional_param_count,
                ClauseOwner::Leaf(index),
            )?;
        }
    }
    for (index, leaf_value) in cached.leaf_values.iter().enumerate() {
        if let ArchivedCachedValue::Clause(children) = &leaf_value.value {
            check_archived_child_list(
                children,
                leaf_count,
                leaf_value_count,
                comment_count,
                conditional_param_count,
                ClauseOwner::LeafValue(index),
            )?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ClauseOwner {
    Root,
    Leaf(usize),
    LeafValue(usize),
}

fn check_archived_child_list(
    children: &rkyv::vec::ArchivedVec<ArchivedCachedChild>,
    leaf_count: usize,
    leaf_value_count: usize,
    comment_count: usize,
    conditional_param_count: usize,
    owner: ClauseOwner,
) -> Result<(), CacheError> {
    for child in children.iter() {
        let (index, count, owner_index) = match child {
            ArchivedCachedChild::Leaf(i) => (
                i.to_native() as usize,
                leaf_count,
                match owner {
                    ClauseOwner::Leaf(index) => Some(index),
                    ClauseOwner::Root | ClauseOwner::LeafValue(_) => None,
                },
            ),
            ArchivedCachedChild::LeafValue(i) => (
                i.to_native() as usize,
                leaf_value_count,
                match owner {
                    ClauseOwner::LeafValue(index) => Some(index),
                    ClauseOwner::Root | ClauseOwner::Leaf(_) => None,
                },
            ),
            ArchivedCachedChild::Comment(i) => (i.to_native() as usize, comment_count, None),
            // Conditional parameters live in their own arena vector and hold no
            // children, so there is no ordering to enforce against an owner.
            ArchivedCachedChild::ConditionalParam(i) => {
                (i.to_native() as usize, conditional_param_count, None)
            }
        };
        if index >= count {
            return Err(cache_rejected("cache child index out of bounds"));
        }
        if owner_index.is_some_and(|slot| index >= slot) {
            return Err(cache_rejected("cache child index out of parse order"));
        }
    }
    Ok(())
}

fn validate_archived_clause_depth(cached: &ArchivedCachedFile) -> Result<(), CacheError> {
    let mut depths = ClauseDepths {
        leaves: vec![UNRESOLVED_DEPTH; cached.leaves.len()],
        leaf_values: vec![UNRESOLVED_DEPTH; cached.leaf_values.len()],
    };
    let mut stack: Vec<DepthFrame> = Vec::new();
    let nodes = (0..cached.leaves.len())
        .map(ArchivedNode::Leaf)
        .chain((0..cached.leaf_values.len()).map(ArchivedNode::LeafValue));

    for node in nodes {
        if depths.get(node) != UNRESOLVED_DEPTH {
            continue;
        }
        stack.push(DepthFrame::new(node));
        while let Some(mut frame) = stack.pop() {
            let children = archived_clause_children(cached, frame.node);
            let Some(child) = children.and_then(|list| list.get(frame.next_child)) else {
                let depth = match children {
                    Some(_) => frame.deepest_child + 1,
                    None => 0,
                };
                if depth > MAX_CACHED_CLAUSE_DEPTH {
                    return Err(cache_rejected("cache clause nesting too deep"));
                }
                depths.set(frame.node, depth);
                if let Some(owner) = stack.last_mut() {
                    owner.deepest_child = owner.deepest_child.max(depth);
                }
                continue;
            };
            frame.next_child += 1;
            let child_node = match child {
                ArchivedCachedChild::Leaf(i) => ArchivedNode::Leaf(i.to_native() as usize),
                ArchivedCachedChild::LeafValue(i) => {
                    ArchivedNode::LeafValue(i.to_native() as usize)
                }
                ArchivedCachedChild::Comment(_) | ArchivedCachedChild::ConditionalParam(_) => {
                    stack.push(frame);
                    continue;
                }
            };
            let settled = depths.get(child_node);
            let descend = settled == UNRESOLVED_DEPTH
                && archived_clause_children(cached, child_node).is_some();
            if settled != UNRESOLVED_DEPTH {
                frame.deepest_child = frame.deepest_child.max(settled);
            }
            stack.push(frame);
            if descend {
                stack.push(DepthFrame::new(child_node));
                if stack.len() > MAX_CACHED_CLAUSE_DEPTH as usize {
                    return Err(cache_rejected("cache clause nesting too deep"));
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ArchivedNode {
    Leaf(usize),
    LeafValue(usize),
}

struct ClauseDepths {
    leaves: Vec<u32>,
    leaf_values: Vec<u32>,
}

impl ClauseDepths {
    fn get(&self, node: ArchivedNode) -> u32 {
        match node {
            ArchivedNode::Leaf(i) => self.leaves[i],
            ArchivedNode::LeafValue(i) => self.leaf_values[i],
        }
    }

    fn set(&mut self, node: ArchivedNode, depth: u32) {
        match node {
            ArchivedNode::Leaf(i) => self.leaves[i] = depth,
            ArchivedNode::LeafValue(i) => self.leaf_values[i] = depth,
        }
    }
}

struct DepthFrame {
    node: ArchivedNode,
    next_child: usize,
    deepest_child: u32,
}

impl DepthFrame {
    fn new(node: ArchivedNode) -> Self {
        Self {
            node,
            next_child: 0,
            deepest_child: 0,
        }
    }
}

fn archived_clause_children(
    cached: &ArchivedCachedFile,
    node: ArchivedNode,
) -> Option<&rkyv::vec::ArchivedVec<ArchivedCachedChild>> {
    let value = match node {
        ArchivedNode::Leaf(i) => &cached.leaves[i].value,
        ArchivedNode::LeafValue(i) => &cached.leaf_values[i].value,
    };
    match value {
        ArchivedCachedValue::Clause(children) => Some(children),
        ArchivedCachedValue::String(_)
        | ArchivedCachedValue::QString(_)
        | ArchivedCachedValue::Float(_)
        | ArchivedCachedValue::Int(_)
        | ArchivedCachedValue::Bool(_) => None,
    }
}

fn cache_rejected(msg: &'static str) -> CacheError {
    CacheError::Deserialize { msg, source: None }
}

fn children_from_archived(children: &rkyv::vec::ArchivedVec<ArchivedCachedChild>) -> Vec<Child> {
    children
        .iter()
        .map(|c| match c {
            ArchivedCachedChild::Leaf(i) => Child::Leaf(i.to_native()),
            ArchivedCachedChild::LeafValue(i) => Child::LeafValue(i.to_native()),
            ArchivedCachedChild::Comment(i) => Child::Comment(i.to_native()),
            ArchivedCachedChild::ConditionalParam(i) => Child::ConditionalParam(i.to_native()),
        })
        .collect()
}

fn archived_value_to_value(v: &ArchivedCachedValue, pool: &[StringTokens]) -> Value {
    match v {
        ArchivedCachedValue::String(index) => Value::String(pooled(pool, index)),
        ArchivedCachedValue::QString(index) => Value::QString(pooled(pool, index)),
        ArchivedCachedValue::Float(f) => Value::Float(f.to_native()),
        ArchivedCachedValue::Int(i) => Value::Int(i.to_native()),
        ArchivedCachedValue::Bool(b) => Value::Bool(*b),
        ArchivedCachedValue::Clause(children) => Value::Clause(children_from_archived(children)),
    }
}

/// The interned token at `index`, which `validate_archived_string_bounds` has
/// already checked against the pool.
fn pooled(pool: &[StringTokens], index: &ArchivedU32) -> StringTokens {
    pool[index.to_native() as usize]
}

fn archived_op_to_op(op: &ArchivedCachedOperator) -> Operator {
    match op {
        ArchivedCachedOperator::Equals => Operator::Equals,
        ArchivedCachedOperator::GreaterThan => Operator::GreaterThan,
        ArchivedCachedOperator::LessThan => Operator::LessThan,
        ArchivedCachedOperator::GreaterThanOrEqual => Operator::GreaterThanOrEqual,
        ArchivedCachedOperator::LessThanOrEqual => Operator::LessThanOrEqual,
        ArchivedCachedOperator::NotEqual => Operator::NotEqual,
        ArchivedCachedOperator::EqualEqual => Operator::EqualEqual,
        ArchivedCachedOperator::QuestionEqual => Operator::QuestionEqual,
    }
}

fn range_to_cached(r: &SourceRange) -> (u32, u16, u32, u16) {
    (r.start.line, r.start.col, r.end.line, r.end.col)
}

fn cached_to_range(start_line: u32, start_col: u16, end_line: u32, end_col: u16) -> SourceRange {
    SourceRange {
        start: SourcePos {
            line: start_line,
            col: start_col,
        },
        end: SourcePos {
            line: end_line,
            col: end_col,
        },
    }
}

fn children_to_cached(children: &[Child]) -> Vec<CachedChild> {
    children
        .iter()
        .map(|c| match c {
            Child::Leaf(i) => CachedChild::Leaf(*i),
            Child::LeafValue(i) => CachedChild::LeafValue(*i),
            Child::Comment(i) => CachedChild::Comment(*i),
            Child::ConditionalParam(i) => CachedChild::ConditionalParam(*i),
        })
        .collect()
}

fn conditional_param_to_cached(
    p: &ConditionalParam,
    pool: &mut StringPool,
) -> CachedConditionalParam {
    let (sl, sc, el, ec) = range_to_cached(&p.pos);
    CachedConditionalParam {
        name: p.name.map(|name| pool.index(name)),
        negated: p.negated,
        start_line: sl,
        start_col: sc,
        end_line: el,
        end_col: ec,
    }
}

fn leaf_to_cached(l: &Leaf, pool: &mut StringPool) -> CachedLeaf {
    let (sl, sc, el, ec) = range_to_cached(&l.pos);
    let (vsl, vsc, vel, vec_) = range_to_cached(&l.value_pos);
    let key = pool.index(l.key);
    let value = value_to_cached(&l.value, pool);
    CachedLeaf {
        key,
        value,
        op: op_to_cached(&l.op),
        start_line: sl,
        start_col: sc,
        end_line: el,
        end_col: ec,
        value_start_line: vsl,
        value_start_col: vsc,
        value_end_line: vel,
        value_end_col: vec_,
        color_prefix: l.color_prefix.map(color_prefix_to_cached),
    }
}

fn leaf_value_to_cached(lv: &LeafValue, pool: &mut StringPool) -> CachedLeafValue {
    let (sl, sc, el, ec) = range_to_cached(&lv.pos);
    CachedLeafValue {
        value: value_to_cached(&lv.value, pool),
        start_line: sl,
        start_col: sc,
        end_line: el,
        end_col: ec,
        color_prefix: lv.color_prefix.map(color_prefix_to_cached),
    }
}

fn color_prefix_to_cached(prefix: ColorPrefix) -> CachedColorPrefix {
    match prefix {
        ColorPrefix::Rgb => CachedColorPrefix::Rgb,
        ColorPrefix::Hsv => CachedColorPrefix::Hsv,
        ColorPrefix::Hsv360 => CachedColorPrefix::Hsv360,
    }
}

fn archived_color_prefix(prefix: &ArchivedCachedColorPrefix) -> ColorPrefix {
    match prefix {
        ArchivedCachedColorPrefix::Rgb => ColorPrefix::Rgb,
        ArchivedCachedColorPrefix::Hsv => ColorPrefix::Hsv,
        ArchivedCachedColorPrefix::Hsv360 => ColorPrefix::Hsv360,
    }
}

fn value_to_cached(v: &Value, pool: &mut StringPool) -> CachedValue {
    match v {
        Value::String(token) => CachedValue::String(pool.index(*token)),
        Value::QString(token) => CachedValue::QString(pool.index(*token)),
        Value::Float(f) => CachedValue::Float(*f),
        Value::Int(i) => CachedValue::Int(*i),
        Value::Bool(b) => CachedValue::Bool(*b),
        Value::Clause(children) => CachedValue::Clause(children_to_cached(children)),
    }
}

fn op_to_cached(op: &Operator) -> CachedOperator {
    match op {
        Operator::Equals => CachedOperator::Equals,
        Operator::GreaterThan => CachedOperator::GreaterThan,
        Operator::LessThan => CachedOperator::LessThan,
        Operator::GreaterThanOrEqual => CachedOperator::GreaterThanOrEqual,
        Operator::LessThanOrEqual => CachedOperator::LessThanOrEqual,
        Operator::NotEqual => CachedOperator::NotEqual,
        Operator::EqualEqual => CachedOperator::EqualEqual,
        Operator::QuestionEqual => CachedOperator::QuestionEqual,
    }
}

#[cfg(test)]
mod tests {
    use super::{archived_to_arena, arena_to_cached};
    use crate::cache_format::CachedValue;
    use cwtools_parser::parser::parse_string;
    use cwtools_string_table::string_table::StringTable;

    #[test]
    fn arena_to_cached_preserves_spelling_with_overlay_strings() {
        let table = StringTable::new();
        let overlay = table.with_overlay();
        let parsed = parse_string(
            "MixedKey = MiXeDValue\nQuoted = \"Quoted Value\"\nouter = { ChildKey = ChildValue }\n",
            &overlay,
        );

        let cached = arena_to_cached(&parsed.arena, &parsed.root_children, &overlay);

        let text = |index: u32| cached.strings[index as usize].as_str();
        let leaf = |key: &str| {
            cached
                .leaves
                .iter()
                .find(|leaf| text(leaf.key) == key)
                .unwrap_or_else(|| panic!("missing cached leaf {key}"))
        };
        assert!(matches!(
            &leaf("MixedKey").value,
            CachedValue::String(value) if text(*value) == "MiXeDValue"
        ));
        assert!(matches!(
            &leaf("Quoted").value,
            CachedValue::QString(value) if text(*value) == "\"Quoted Value\""
        ));
        assert!(matches!(&leaf("outer").value, CachedValue::Clause(_)));
        assert!(matches!(
            &leaf("ChildKey").value,
            CachedValue::String(value) if text(*value) == "ChildValue"
        ));
    }

    #[test]
    fn conditional_param_boundaries_round_trip_through_the_cache() {
        let table = StringTable::new();
        let parsed = parse_string("blk = { [[OPEN] a = 1 ][[!NEG] b = 2 ] }\n", &table);
        let cached = arena_to_cached(&parsed.arena, &parsed.root_children, &table);
        assert_eq!(cached.conditional_params.len(), 4);
        let open = cached.conditional_params[0].name.expect("a named header");
        assert_eq!(cached.strings[open as usize], "OPEN");
        assert_eq!(cached.conditional_params[1].name, None);
        assert!(cached.conditional_params[2].negated);

        let bytes = rkyv::to_bytes::<rkyv::rancor::Error>(&cached).unwrap();
        let archived =
            rkyv::access::<crate::cache_format::ArchivedCachedFile, rkyv::rancor::Error>(&bytes)
                .unwrap();
        let (arena, root) = archived_to_arena(archived, &table).unwrap();
        assert_eq!(arena.conditional_params, parsed.arena.conditional_params);
        assert_eq!(root, parsed.root_children);
    }
}
