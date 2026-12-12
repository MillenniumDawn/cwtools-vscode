//! The per-file string pool of a `.cwb` entry: each distinct string is stored
//! once, in first-use order, and every key, value and conditional param name
//! refers to it by index (#1601).

use cwtools_cache::cache_format::CachedFile;
use cwtools_cache::{convert, io};
use cwtools_parser::ast::{
    Arena, Child, ConditionalParam, Leaf, LeafValue, Operator, SourcePos, SourceRange, Value,
};
use cwtools_parser::parser::parse_string;
use cwtools_string_table::string_table::{StringId, StringTable, StringTokens};
use std::collections::HashSet;

/// Repeated keys, a key equal to a value, quoted and unquoted spellings of one
/// word, mixed case, and a conditional param name used twice.
const SOURCE: &str = r#"Alpha = beta
alpha = Beta
beta = alpha
alpha = "alpha"
blk = { [[GATE] x = 1 ][[!GATE] y = beta ] }
"#;

/// The pool `SOURCE` must produce. Leaves are numbered in the order the parser
/// finishes them, so a clause's children come before the clause's own key.
const SOURCE_POOL: [&str; 9] = [
    "Alpha",
    "beta",
    "alpha",
    "Beta",
    "\"alpha\"",
    "x",
    "y",
    "blk",
    "GATE",
];

fn round_trip(cached: &CachedFile, table: &StringTable) -> (Arena, Vec<Child>) {
    let tmp = tempfile::NamedTempFile::with_suffix(".cwb").unwrap();
    io::serialize_to_file(cached, tmp.path()).unwrap();
    io::with_archived_file(tmp.path(), |archived| {
        convert::archived_to_arena(archived, table).unwrap()
    })
    .unwrap()
}

/// Every string site of `arena` as the spelling it resolves to, kind included.
fn spelled(arena: &Arena, table: &StringTable) -> Vec<String> {
    let text = |tokens: StringTokens| table.get_string(tokens.normal).unwrap_or_default();
    let value = |value: &Value| match value {
        Value::String(tokens) => format!("String({:?})", text(*tokens)),
        Value::QString(tokens) => format!("QString({:?})", text(*tokens)),
        other => format!("{other:?}"),
    };
    let mut out = Vec::new();
    for leaf in &arena.leaves {
        out.push(format!("{:?} = {}", text(leaf.key), value(&leaf.value)));
    }
    for leaf_value in &arena.leaf_values {
        out.push(value(&leaf_value.value));
    }
    for param in &arena.conditional_params {
        out.push(format!(
            "param {:?} negated={}",
            param.name.map(text),
            param.negated
        ));
    }
    out
}

/// The `normal` ids of every string site, with repeats.
fn string_sites(arena: &Arena) -> Vec<StringId> {
    let value_id = |value: &Value| match value {
        Value::String(tokens) | Value::QString(tokens) => Some(tokens.normal),
        Value::Float(_) | Value::Int(_) | Value::Bool(_) | Value::Clause(_) => None,
    };
    arena
        .leaves
        .iter()
        .flat_map(|leaf| [Some(leaf.key.normal), value_id(&leaf.value)])
        .chain(arena.leaf_values.iter().map(|lv| value_id(&lv.value)))
        .chain(
            arena
                .conditional_params
                .iter()
                .map(|param| param.name.map(|name| name.normal)),
        )
        .flatten()
        .collect()
}

#[test]
fn each_distinct_string_is_pooled_once_in_first_use_order() {
    let table = StringTable::new();
    let parsed = parse_string(SOURCE, &table);
    let cached = convert::arena_to_cached(&parsed.arena, &parsed.root_children, &table);

    assert_eq!(cached.strings, SOURCE_POOL);

    let sites = string_sites(&parsed.arena);
    let distinct: HashSet<_> = sites.iter().copied().collect();
    assert_eq!(sites.len(), 14, "the fixture should repeat strings");
    assert_eq!(cached.strings.len(), distinct.len());
}

#[test]
fn pooled_strings_rebuild_every_spelling_and_kind() {
    let table = StringTable::new();
    let parsed = parse_string(SOURCE, &table);
    let cached = convert::arena_to_cached(&parsed.arena, &parsed.root_children, &table);

    let fresh = StringTable::new();
    let (arena, root) = round_trip(&cached, &fresh);

    assert_eq!(spelled(&arena, &fresh), spelled(&parsed.arena, &table));
    assert_eq!(root, parsed.root_children);

    let leaves = &arena.leaves;
    assert!(matches!(&leaves[2].value, Value::String(_)), "beta = alpha");
    assert!(
        matches!(&leaves[3].value, Value::QString(_)),
        "alpha = \"alpha\""
    );
    // `alpha` and `"alpha"` are different spellings, and so are `Beta` and `beta`.
    assert_ne!(leaves[2].value, leaves[3].value);
    assert_ne!(leaves[0].value, leaves[1].value);
    // A key equal to a value shares its token with it.
    assert_eq!(Value::String(leaves[2].key), leaves[0].value);
    assert_eq!(Value::String(leaves[1].key), leaves[2].value);
    // Names come back with and without `!`, and the closers stay nameless.
    let names: Vec<_> = arena
        .conditional_params
        .iter()
        .map(|p| (p.name.is_some(), p.negated))
        .collect();
    assert_eq!(
        names,
        [(true, false), (false, false), (true, true), (false, false)]
    );
    assert_eq!(
        arena.conditional_params[0].name,
        arena.conditional_params[2].name
    );
}

#[test]
fn the_pool_does_not_depend_on_string_table_ids() {
    // A table that already holds other words hands out different ids, and the
    // entry must come out the same bytes anyway.
    let plain = StringTable::new();
    let busy = StringTable::new();
    for word in ["zzz", "GATE", "beta", "unrelated"] {
        busy.intern(word);
    }

    let mut entries = Vec::new();
    for table in [&plain, &busy] {
        let parsed = parse_string(SOURCE, table);
        let cached = convert::arena_to_cached(&parsed.arena, &parsed.root_children, table);
        entries.push(rkyv::to_bytes::<rkyv::rancor::Error>(&cached).unwrap());
    }
    assert_eq!(entries[0].as_slice(), entries[1].as_slice());
}

#[test]
fn a_load_interns_exactly_the_distinct_strings() {
    // Lowercase ASCII words take one table slot each, so the table's growth is
    // the number of strings the load handed to it.
    let source: String = (0..40)
        .map(|i| format!("key_{} = val_{}\n", i % 5, i % 3))
        .collect();
    let table = StringTable::new();
    let parsed = parse_string(&source, &table);
    let cached = convert::arena_to_cached(&parsed.arena, &parsed.root_children, &table);
    let distinct = 5 + 3;
    assert_eq!(string_sites(&parsed.arena).len(), 80);
    assert_eq!(cached.strings.len(), distinct);

    let tmp = tempfile::NamedTempFile::with_suffix(".cwb").unwrap();
    io::serialize_to_file(&cached, tmp.path()).unwrap();
    let fresh = StringTable::new();
    let before = fresh.stats().entries;
    let pooled = io::with_archived_file(tmp.path(), |archived| {
        convert::archived_to_arena(archived, &fresh).unwrap();
        archived.strings.len()
    })
    .unwrap();

    assert_eq!(pooled, distinct);
    assert_eq!(fresh.stats().entries - before, distinct);
}

#[test]
fn an_empty_string_round_trips_through_the_pool() {
    let table = StringTable::new();
    let empty = table.intern("");
    let pos = SourceRange {
        start: SourcePos::default(),
        end: SourcePos::default(),
    };
    let mut arena = Arena::new();
    arena.push_leaf(Leaf {
        key: empty,
        value: Value::String(empty),
        op: Operator::Equals,
        pos,
        value_pos: pos,
        color_prefix: None,
    });
    arena.push_leaf_value(LeafValue {
        value: Value::QString(empty),
        pos,
        color_prefix: None,
    });
    arena.push_conditional_param(ConditionalParam {
        name: Some(empty),
        negated: false,
        pos,
    });
    let roots = vec![
        Child::Leaf(0),
        Child::LeafValue(0),
        Child::ConditionalParam(0),
    ];

    let cached = convert::arena_to_cached(&arena, &roots, &table);
    assert_eq!(cached.strings, [""]);

    let fresh = StringTable::new();
    let (loaded, loaded_roots) = round_trip(&cached, &fresh);
    assert_eq!(loaded_roots, roots);
    assert_eq!(loaded.leaves[0].key, fresh.intern(""));
    assert_eq!(loaded.leaves[0].value, Value::String(fresh.intern("")));
    assert_eq!(
        loaded.leaf_values[0].value,
        Value::QString(fresh.intern(""))
    );
    assert_eq!(loaded.conditional_params[0].name, Some(fresh.intern("")));
    assert_eq!(spelled(&loaded, &fresh), spelled(&arena, &table));
}
