use super::*;

#[test]
fn simple_key_value() {
    let table = StringTable::new();
    let result = parse_string("foo = bar", &table);
    assert_eq!(result.root_children.len(), 1);
}

#[test]
fn color_prefixes_are_retained_on_clause_values() {
    let table = StringTable::new();
    for (source, expected) in [
        ("color = rgb { 1 2 3 }", ColorPrefix::Rgb),
        ("color = HSV { 0.5 1 1 }", ColorPrefix::Hsv),
        ("color = hsv360 { 340 60 55 }", ColorPrefix::Hsv360),
        ("color = hsv 360 { 340 60 55 }", ColorPrefix::Hsv360),
    ] {
        let parsed = parse_string(source, &table);
        let Child::Leaf(idx) = &parsed.root_children[0] else {
            panic!("expected keyed color clause")
        };
        let leaf = &parsed.arena.leaves[*idx as usize];
        assert_eq!(leaf.color_prefix, Some(expected), "{source}");
        assert!(matches!(leaf.value, Value::Clause(_)), "{source}");
        assert_eq!(
            leaf.value_pos.start.col, 8,
            "range includes the prefix: {source}"
        );
    }
}

fn comment_heavy_source(comment_count: usize) -> String {
    use std::fmt::Write;
    let mut input = String::new();
    for i in 0..comment_count {
        let _ = writeln!(input, "# comment {i}");
    }
    input.push_str("last = 1\n");
    input
}

#[test]
fn retained_comments_resolve_from_one_shared_pool() {
    let table = StringTable::new();
    let parsed = parse_string("# first\nnext = 1\n# second\nlast = 2\n", &table);
    let comments = &parsed.arena.comments;
    assert_eq!(comments.len(), 2);
    assert_eq!(parsed.arena.comment_text(&comments[0]), Some("# first"));
    assert_eq!(parsed.arena.comment_text(&comments[1]), Some("# second"));
    assert!(parsed.arena.comment_pool.is_some());
    // A comment-free or discard-mode parse retains no pool buffer at all.
    let no_comments = parse_string_without_comments("# dropped\na = 1\n", &table);
    assert!(no_comments.arena.comments.is_empty());
    assert!(no_comments.arena.comment_pool.is_none());
}

#[test]
fn retained_comments_do_not_intern_into_the_overlay() {
    let base = StringTable::new();
    let overlay = base.with_overlay();
    let guard = overlay
        .overlay_guard()
        .expect("overlay handle has a region");
    let entries_before_comments_only = guard.entries();
    let parsed = parse_string("# uno\ntwo = 2\n# tres\nfour = 4\n", &overlay);
    // Exactly the two leaf keys are interned; the two comments add nothing.
    assert_eq!(
        guard.entries(),
        entries_before_comments_only + 2,
        "comment text must be pooled, not interned"
    );
    assert_eq!(
        parsed.arena.comment_text(&parsed.arena.comments[0]),
        Some("# uno")
    );
}

/// Counts allocations made on the calling thread between setup and read,
/// so concurrent test threads cannot pollute the measurement.
fn allocations_on_this_thread<T>(work: impl FnOnce() -> T) -> (T, usize) {
    TEST_ALLOC_ON.with(|on| on.set(true));
    TEST_ALLOC_COUNT.with(|count| count.set(0));
    let result = work();
    TEST_ALLOC_ON.with(|on| on.set(false));
    let allocations = TEST_ALLOC_COUNT.with(|count| count.get());
    (result, allocations)
}

/// Gate for #575: the identical file except for the comment count may only
/// grow logarithmically (vec and pool doubling); a per-comment `String`
/// would add one allocation per extra comment.
#[test]
fn retaining_many_comments_does_not_allocate_text_per_comment() {
    let table = StringTable::new();
    let one_source = comment_heavy_source(1);
    let many_source = comment_heavy_source(128);
    // Warm the interner so "last" costs the same in both measured parses.
    let _ = parse_string(&one_source, &table);

    let (_, one) = allocations_on_this_thread(|| parse_string(&one_source, &table));
    let (_, many) = allocations_on_this_thread(|| parse_string(&many_source, &table));

    assert!(
        many.saturating_sub(one) < 64,
        "127 extra comments cost {} allocations; the pool must absorb them without \
             allocating per comment",
        many.saturating_sub(one)
    );
}

#[test]
fn bom_positions_address_the_original_input_for_both_entry_points() {
    let input = "\u{FEFF}first = 1\n  second = 2";
    for parsed in [
        parse_string(input, &StringTable::new()),
        parse_string_without_comments(input, &StringTable::new()),
    ] {
        let Child::Leaf(first) = &parsed.root_children[0] else {
            panic!("expected first leaf");
        };
        let Child::Leaf(second) = &parsed.root_children[1] else {
            panic!("expected second leaf");
        };
        assert_eq!(parsed.arena.leaves[*first as usize].pos.start.col, 1);
        assert_eq!(
            parsed.arena.leaves[*second as usize].pos.start,
            SourcePos { line: 2, col: 2 }
        );
    }
}

#[test]
fn discarding_comments_preserves_statements() {
    let table = StringTable::new();
    let parsed =
        parse_string_without_comments("# ignored\nfirst = 1\n# also ignored\nsecond = 2", &table);
    assert!(parsed.arena.comments.is_empty());
    assert_eq!(parsed.root_children.len(), 2);
}

#[test]
fn nested_clause() {
    let table = StringTable::new();
    let result = parse_string("root = { a = 1 }", &table);
    assert_eq!(result.root_children.len(), 1);
}

#[test]
fn names_file_has_no_false_unclosed_clause() {
    let src = "\
GER = {
    male = {
        names = { \"Hans\" \"Jürgen\" \"O'Brien\" \"José\" }
    }
    female = {
        names = { \"Anna\" \"María\" }
    }
    surnames = { \"Müller\" \"D'Angelo\" \"Schröder\" }
    callsigns = { \"Falke\" \"Adler\" Demon }
}
ENG = {
    male = { names = { \"John\" \"Jack\" } }
    female = { names = { \"Mary\" } }
    surnames = { \"Smith\" }
}
";
    let table = StringTable::new();
    let result = parse_string(src, &table);
    assert!(
        result.errors.is_empty(),
        "expected no parse errors, got: {:?}",
        result.errors
    );
    assert_eq!(result.root_children.len(), 2, "two country blocks");
}

#[test]
fn parse_real_file() {
    let path = cwtools_test_support::testfiles()
        .join("performancetest2/common/static_modifiers/cc_colony_events_static_modifiers.txt");
    let input = std::fs::read_to_string(path).unwrap();
    let table = StringTable::new();
    let result = parse_string(&input, &table);
    assert!(!result.root_children.is_empty());
    assert!(!table.is_empty());
}

#[test]
fn parse_angle_bracket_value() {
    let table = StringTable::new();
    let result = parse_string("ethos = <ethos>", &table);
    assert_eq!(result.root_children.len(), 1);
    if let Child::Leaf(idx) = &result.root_children[0] {
        let leaf = &result.arena.leaves[*idx as usize];
        let key = table.get_string(leaf.key.normal).unwrap_or_default();
        assert_eq!(key, "ethos");
        let val = match &leaf.value {
            Value::String(t) | Value::QString(t) => table.get_string(t.normal).unwrap_or_default(),
            _ => panic!("expected string value, got {:?}", leaf.value),
        };
        assert_eq!(val, "<ethos>");
    } else {
        panic!("expected leaf child");
    }
}

fn value_of(result: &ParsedFile, _table: &StringTable, idx: usize) -> Value {
    match &result.root_children[idx] {
        Child::Leaf(i) => result.arena.leaves[*i as usize].value.clone(),
        Child::LeafValue(i) => result.arena.leaf_values[*i as usize].value.clone(),
        _ => panic!("unexpected child kind"),
    }
}

#[test]
fn date_token_is_string() {
    let table = StringTable::new();
    let result = parse_string("start = 1444.11.11", &table);
    match value_of(&result, &table, 0) {
        Value::String(t) => {
            assert_eq!(table.get_string(t.normal).unwrap_or_default(), "1444.11.11");
        }
        v => panic!("expected String, got {:?}", v),
    }
}

#[test]
fn normal_float_parses() {
    let table = StringTable::new();
    let result = parse_string("x = 2.75", &table);
    match value_of(&result, &table, 0) {
        Value::Float(f) => assert!((f - 2.75).abs() < 1e-9),
        v => panic!("expected Float, got {:?}", v),
    }
}

#[test]
fn hex_like_token_is_string() {
    let table = StringTable::new();
    let result = parse_string("x = 0x1A", &table);
    match value_of(&result, &table, 0) {
        Value::String(t) => {
            assert_eq!(table.get_string(t.normal).unwrap_or_default(), "0x1A");
        }
        v => panic!("expected String, got {:?}", v),
    }
}

#[test]
fn scientific_like_token_is_string() {
    let table = StringTable::new();
    let result = parse_string("x = 1e5", &table);
    match value_of(&result, &table, 0) {
        Value::String(t) => {
            assert_eq!(table.get_string(t.normal).unwrap_or_default(), "1e5");
        }
        v => panic!("expected String, got {:?}", v),
    }
}

#[test]
fn leading_plus_parses_as_int() {
    let table = StringTable::new();
    let result = parse_string("x = +5", &table);
    match value_of(&result, &table, 0) {
        Value::Int(5) => {}
        v => panic!("expected Int(5), got {:?}", v),
    }
}

#[test]
fn leading_plus_float() {
    let table = StringTable::new();
    let result = parse_string("x = +2.75", &table);
    match value_of(&result, &table, 0) {
        Value::Float(f) => assert!((f - 2.75).abs() < 1e-9),
        v => panic!("expected Float, got {:?}", v),
    }
}

#[test]
fn qstr_backslash_n_stays_literal() {
    let table = StringTable::new();
    let result = parse_string(r#"x = "hello\nworld""#, &table);
    match value_of(&result, &table, 0) {
        Value::QString(t) => {
            let raw = table.get_string(t.normal).unwrap_or_default();
            let inner = raw.trim_matches('"');
            assert!(
                !inner.contains('\n'),
                "\\n should stay as two chars, not a newline; got: {:?}",
                inner
            );
            assert!(inner.contains('\\'), "backslash should be preserved");
        }
        v => panic!("expected QString, got {:?}", v),
    }
}

#[test]
fn qstr_escaped_quote_is_unescaped() {
    let table = StringTable::new();
    let result = parse_string(r#"x = "say \"hi\"""#, &table);
    match value_of(&result, &table, 0) {
        Value::QString(t) => {
            let raw = table.get_string(t.normal).unwrap_or_default();
            let inner = raw
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(&raw);
            assert_eq!(inner, r#"say "hi""#);
        }
        v => panic!("expected QString, got {:?}", v),
    }
}

#[test]
fn parsed_ast_keeps_no_growth_slack() {
    let table = StringTable::new();
    let source =
        "outer = { a = 1 b = 2 c = 3 inner = { d = 4 e = 5 f = 6 } g = 7 }\nx = 1\ny = 2\n";
    let result = parse_string(source, &table);
    assert_eq!(result.root_children.capacity(), result.root_children.len());
    let arena = &result.arena;
    assert_eq!(arena.leaves.capacity(), arena.leaves.len());
    assert_eq!(arena.leaf_values.capacity(), arena.leaf_values.len());
    assert_eq!(arena.comments.capacity(), arena.comments.len());
    assert_eq!(
        arena.conditional_params.capacity(),
        arena.conditional_params.len()
    );
    let mut clauses = 0;
    for leaf in &arena.leaves {
        if let Value::Clause(children) = &leaf.value {
            clauses += 1;
            assert_eq!(children.capacity(), children.len());
        }
    }
    assert_eq!(clauses, 2);
}

#[test]
fn qstr_double_backslash_collapses() {
    let table = StringTable::new();
    let result = parse_string(r#"x = "a\\b""#, &table);
    match value_of(&result, &table, 0) {
        Value::QString(t) => {
            let raw = table.get_string(t.normal).unwrap_or_default();
            let inner = raw.trim_matches('"');
            assert_eq!(inner, r"a\b");
        }
        v => panic!("expected QString, got {:?}", v),
    }
}

fn clause_leafvalues(result: &ParsedFile, table: &StringTable) -> Vec<String> {
    let leaf = match &result.root_children[0] {
        Child::Leaf(i) => &result.arena.leaves[*i as usize],
        _ => panic!("expected leaf"),
    };
    let children = match &leaf.value {
        Value::Clause(c) => c,
        v => panic!("expected clause, got {:?}", v),
    };
    children
        .iter()
        .filter_map(|c| match c {
            Child::LeafValue(i) => {
                let raw = match &result.arena.leaf_values[*i as usize].value {
                    Value::QString(t) | Value::String(t) => {
                        table.get_string(t.normal).unwrap_or_default()
                    }
                    other => panic!("expected string leafvalue, got {:?}", other),
                };
                Some(
                    raw.strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                        .unwrap_or(&raw)
                        .to_string(),
                )
            }
            _ => None,
        })
        .collect()
}

#[test]
fn qstr_interior_quotes_split_and_never_swallow_brace() {
    let table = StringTable::new();
    let result = parse_string(r#"callsigns = { "Sunshine" Demon }"#, &table);
    assert!(
        result.errors.is_empty(),
        "quoted-then-bare must not error: {:?}",
        result.errors
    );
    assert_eq!(
        clause_leafvalues(&result, &table),
        vec!["Sunshine", "Demon"],
        "quoted value then bare value are two separate entries"
    );
    let result = parse_string(r#"n = { "Division "Castillejos"" }"#, &table);
    assert!(
        result.errors.is_empty(),
        "interior-quote name must not error: {:?}",
        result.errors
    );
    assert!(
        clause_leafvalues(&result, &table).len() > 1,
        "interior-quote name splits into multiple values"
    );
}

#[test]
fn qstr_space_separated_strings_still_split() {
    let table = StringTable::new();
    let result = parse_string(
        r#"n = { "light_armor" "medium_armor" "heavy_armor" }"#,
        &table,
    );
    let lvs = clause_leafvalues(&result, &table);
    assert_eq!(
        lvs,
        vec!["light_armor", "medium_armor", "heavy_armor"],
        "space-separated quoted strings must remain separate"
    );
}

#[test]
fn numeric_leafvalues_are_not_interned_as_keys() {
    let table = StringTable::new();
    let result = parse_string("n = { 1 2 3 }", &table);
    let Child::Leaf(root_idx) = &result.root_children[0] else {
        panic!("expected root leaf");
    };
    let Value::Clause(children) = &result.arena.leaves[*root_idx as usize].value else {
        panic!("expected clause");
    };
    let values: Vec<Value> = children
        .iter()
        .map(|c| match c {
            Child::LeafValue(i) => result.arena.leaf_values[*i as usize].value.clone(),
            other => panic!("expected bare leaf values, got {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        vec![Value::Int(1), Value::Int(2), Value::Int(3)],
        "bare numbers must parse as ints, not strings"
    );
    assert_eq!(table.len(), 1, "only the key `n` is interned");
}

#[test]
fn reparsed_leafvalues_do_not_grow_the_table() {
    let table = StringTable::new();
    let input = "n = { 1 2 3 }";
    for _ in 0..2 {
        assert_eq!(parse_string(input, &table).root_children.len(), 1);
    }
    assert_eq!(table.len(), 1, "no numeric entries across repeats");
}

#[test]
fn boolean_leafvalues_are_not_interned_as_keys() {
    let table = StringTable::new();
    let result = parse_string("n = { yes no }", &table);
    let Child::Leaf(root_idx) = &result.root_children[0] else {
        panic!("expected root leaf");
    };
    let Value::Clause(children) = &result.arena.leaves[*root_idx as usize].value else {
        panic!("expected clause");
    };
    let values: Vec<Value> = children
        .iter()
        .map(|c| match c {
            Child::LeafValue(i) => result.arena.leaf_values[*i as usize].value.clone(),
            other => panic!("expected bare leaf values, got {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        vec![Value::Bool(true), Value::Bool(false)],
        "bare bools must parse as bools, not strings"
    );
    assert_eq!(table.len(), 1, "only the key `n` is interned");
}

#[test]
fn numeric_key_still_interns_and_binds_its_value() {
    let table = StringTable::new();
    let result = parse_string("123 = 456", &table);
    match &result.root_children[0] {
        Child::Leaf(i) => {
            let leaf = &result.arena.leaves[*i as usize];
            assert_eq!(table.get_string(leaf.key.normal).as_deref(), Some("123"));
            assert_eq!(leaf.value, Value::Int(456));
        }
        other => panic!("expected a keyed leaf, got {other:?}"),
    }
}

#[test]
fn quoted_keys_and_values_still_intern_after_commit() {
    let table = StringTable::new();
    let result = parse_string(r#""first" = "second""#, &table);
    match &result.root_children[0] {
        Child::Leaf(i) => {
            let leaf = &result.arena.leaves[*i as usize];
            let key = table.get_string(leaf.key.normal).unwrap_or_default();
            let Value::QString(value) = &leaf.value else {
                panic!("expected a quoted value, got {:?}", leaf.value);
            };
            let value = table.get_string(value.normal).unwrap_or_default();
            assert_eq!(key, r#""first""#);
            assert_eq!(value, r#""second""#);
            assert_eq!(table.len(), 2, "both quoted tokens interned once");
        }
        other => panic!("expected a keyed leaf, got {other:?}"),
    }
}

#[test]
fn quoted_key_escape_rules_match_value() {
    let table = StringTable::new();
    let result = parse_string(r#""my\"key" = 1"#, &table);
    if let Child::Leaf(i) = &result.root_children[0] {
        let leaf = &result.arena.leaves[*i as usize];
        let key_raw = table.get_string(leaf.key.normal).unwrap_or_default();
        assert!(key_raw.contains('"'), "key should contain unescaped quote");
    } else {
        panic!("expected leaf");
    }
}

#[test]
fn well_formed_quoted_key_position_unchanged() {
    let table = StringTable::new();
    let result = parse_string("  \"k\" = 5", &table);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    match &result.root_children[0] {
        Child::Leaf(i) => {
            let leaf = &result.arena.leaves[*i as usize];
            assert_eq!(leaf.pos.start.col, 2, "quoted key starts after 2 spaces");
            assert_eq!(leaf.value, Value::Int(5));
        }
        other => panic!("expected a leaf, got {:?}", other),
    }
}

#[test]
fn leaf_value_position_excludes_trailing_whitespace() {
    let table = StringTable::new();
    let result = parse_string("a = # comment\n  \"value\"  # tail\nb = yes", &table);
    let Child::Leaf(i) = &result.root_children[0] else {
        panic!("expected a leaf");
    };
    let leaf = &result.arena.leaves[*i as usize];
    assert_eq!(
        leaf.value_pos,
        SourceRange {
            start: SourcePos { line: 2, col: 2 },
            end: SourcePos { line: 2, col: 9 },
        }
    );
}

#[test]
fn leaf_value_position_stops_before_an_own_line_comment() {
    let table = StringTable::new();
    let result = parse_string("root = {\n    1\n    # comment\n    2\n}\n", &table);
    let Child::Leaf(root_idx) = &result.root_children[0] else {
        panic!("expected root leaf");
    };
    let Value::Clause(children) = &result.arena.leaves[*root_idx as usize].value else {
        panic!("expected root clause");
    };
    let Child::LeafValue(value_idx) = &children[0] else {
        panic!("expected bare leaf value");
    };
    assert_eq!(
        result.arena.leaf_values[*value_idx as usize].pos,
        SourceRange {
            start: SourcePos { line: 2, col: 4 },
            end: SourcePos { line: 2, col: 5 },
        }
    );
}

#[test]
fn leaf_value_position_preserves_a_blank_line_before_the_next_bare_value() {
    let table = StringTable::new();
    let result = parse_string("root = {\n    1\n\n    2\n}\n", &table);
    let Child::Leaf(root_idx) = &result.root_children[0] else {
        panic!("expected root leaf");
    };
    let Value::Clause(children) = &result.arena.leaves[*root_idx as usize].value else {
        panic!("expected root clause");
    };
    let Child::LeafValue(value_idx) = &children[0] else {
        panic!("expected bare leaf value");
    };
    assert_eq!(
        result.arena.leaf_values[*value_idx as usize].pos.end,
        SourcePos { line: 2, col: 5 }
    );
}

#[test]
fn leaf_value_positions_cover_every_rhs_shape() {
    use crate::fix::{SpanEdit, apply_edits};

    let input = r#"plain=bare # trailing
quoted = "a😀\"b" # trailing
integer = +42
boolean= no
block = { nested = value }
shorthand { nested = value }
"#;
    let table = StringTable::new();
    let result = parse_string(input, &table);
    let edits = result
        .root_children
        .iter()
        .filter_map(|child| match child {
            Child::Leaf(idx) => Some(&result.arena.leaves[*idx as usize]),
            Child::Comment(_) => None,
            other => panic!("expected keyed leaf, got {other:?}"),
        })
        .map(|leaf| {
            let key = table.get_string(leaf.key.normal).unwrap();
            SpanEdit {
                range: leaf.value_pos,
                replacement: format!("<{key}>"),
            }
        })
        .collect::<Vec<_>>();

    assert_eq!(
        apply_edits(input, &edits),
        "plain=<plain> # trailing\nquoted = <quoted> # trailing\ninteger = <integer>\nboolean= <boolean>\nblock = <block>\nshorthand <shorthand>\n"
    );
}

#[test]
fn missing_leaf_value_has_an_empty_value_span() {
    let table = StringTable::new();
    let result = parse_string("missing = ", &table);
    let Child::Leaf(idx) = result.root_children[0] else {
        panic!("expected a leaf");
    };
    let leaf = &result.arena.leaves[idx as usize];
    assert_eq!(
        leaf.value_pos,
        SourceRange {
            start: SourcePos { line: 1, col: 10 },
            end: SourcePos { line: 1, col: 10 },
        }
    );
}

#[test]
fn bare_string_value_excludes_non_string_forms() {
    assert!(is_bare_string_value("my_key"));
    assert!(is_bare_string_value("YES"));
    assert!(!is_bare_string_value("yes"));
    assert!(!is_bare_string_value("123"));
    assert!(!is_bare_string_value("+token"));
    assert!(!is_bare_string_value("-token"));
    assert!(!is_bare_string_value("foo=bar"));
}

// Issue 4: CRLF column tracking — '\r' must not advance col.

#[test]
fn crlf_does_not_double_count_column() {
    // Two identical assignments, one with CRLF line ending, one with LF.
    let table = StringTable::new();
    let crlf = parse_string("a = 1\r\nb = 2", &table);
    let lf = parse_string("a = 1\nb = 2", &table);
    let col_crlf = match &crlf.root_children[1] {
        Child::Leaf(i) => crlf.arena.leaves[*i as usize].pos.start.col,
        _ => panic!(),
    };
    let col_lf = match &lf.root_children[1] {
        Child::Leaf(i) => lf.arena.leaves[*i as usize].pos.start.col,
        _ => panic!(),
    };
    assert_eq!(
        col_crlf, col_lf,
        "CRLF should not skew column (crlf={}, lf={})",
        col_crlf, col_lf
    );
}

#[test]
fn columns_count_chars_through_multibyte_keys_values_and_comments() {
    let table = StringTable::new();
    let src = "clé = vàlue # ünï\nnext = \"日本語\" # 😀\r\nlast = 1";
    let result = parse_string(src, &table);
    let range = |start: (u32, u16), end: (u32, u16)| SourceRange {
        start: SourcePos {
            line: start.0,
            col: start.1,
        },
        end: SourcePos {
            line: end.0,
            col: end.1,
        },
    };
    let leaves = &result.arena.leaves;
    assert_eq!(leaves.len(), 3);
    assert_eq!(leaves[0].value_pos, range((1, 6), (1, 11)));
    assert_eq!(leaves[1].pos.start, SourcePos { line: 2, col: 0 });
    assert_eq!(leaves[1].value_pos, range((2, 7), (2, 12)));
    assert_eq!(leaves[2].pos.start, SourcePos { line: 3, col: 0 });
    let comments = &result.arena.comments;
    assert_eq!(comments.len(), 2);
    assert_eq!(result.arena.comment_text(&comments[0]), Some("# ünï"));
    assert_eq!(comments[0].pos, range((1, 12), (1, 17)));
    assert_eq!(result.arena.comment_text(&comments[1]), Some("# 😀\r"));
    assert_eq!(comments[1].pos, range((2, 13), (2, 16)));
}

#[test]
fn crlf_inside_quoted_string_and_comment_is_not_a_column() {
    let table = StringTable::new();
    let result = parse_string("a = \"x\r y\" # c\r\nb = 1", &table);
    let leaf = &result.arena.leaves[0];
    assert_eq!(
        leaf.value_pos,
        SourceRange {
            start: SourcePos { line: 1, col: 4 },
            end: SourcePos { line: 1, col: 9 },
        }
    );
    assert_eq!(
        result.arena.comments[0].pos.end,
        SourcePos { line: 1, col: 13 }
    );
    assert_eq!(
        result.arena.leaves[1].pos.start,
        SourcePos { line: 2, col: 0 }
    );
}

#[test]
fn metaprogramming_prefix() {
    let table = StringTable::new();
    let input = r"x = @\[expr]";
    let result = parse_string(input, &table);
    match value_of(&result, &table, 0) {
        Value::String(t) => {
            let s = table.get_string(t.normal).unwrap_or_default();
            assert_eq!(s, r"@\[expr]");
        }
        v => panic!("expected String, got {:?}", v),
    }
}

#[test]
fn unclosed_metaprogramming_bracket_keeps_the_rest_of_the_file() {
    let table = StringTable::new();
    let input = "a = {\n\tb = @\\[ 1 + 2\n\tc = yes\n}\nd = yes\n";
    let result = parse_string(input, &table);
    assert!(
        result
            .errors
            .iter()
            .any(|e| format!("{e:?}").contains("unclosed metaprogramming bracket")),
        "expected the unclosed-bracket error, got {:?}",
        result.errors
    );
    assert_eq!(
        result.root_children.len(),
        2,
        "the statement after the clause must survive an unclosed bracket"
    );
}

#[test]
fn a_line_of_unclosed_metaprogramming_brackets_is_scanned_once() {
    let table = StringTable::new();
    // 200,000 brackets on one line: rescanning the rest of the line for each
    // is 2 * 10^10 steps and does not finish; one scan is immediate.
    let count = 200_000;
    let mut input = "@\\[ ".repeat(count);
    input.push_str("\nafter = yes\n");
    let started = std::time::Instant::now();
    let result = parse_string(&input, &table);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "took {:?}",
        started.elapsed()
    );
    let unclosed = result
        .errors
        .iter()
        .filter(|e| format!("{e:?}").contains("unclosed metaprogramming bracket"))
        .count();
    assert_eq!(unclosed, count);
    let last = result.root_children.last().expect("the statement after");
    assert!(matches!(last, Child::Leaf(_)), "{last:?}");
}

#[test]
fn a_closed_bracket_after_an_unclosed_line_still_parses() {
    let table = StringTable::new();
    let result = parse_string("a = @\\[ 1\nb = @\\[ 2 ]\n", &table);
    // The unclosed line leaves its fragments as extra statements before `b`.
    match value_of(&result, &table, result.root_children.len() - 1) {
        Value::String(t) => {
            assert_eq!(table.get_string(t.normal).unwrap_or_default(), r"@\[ 2 ]");
        }
        v => panic!("expected String, got {v:?}"),
    }
}

#[test]
fn unclosed_metaprogramming_bracket_does_not_reach_a_later_closing_bracket() {
    let table = StringTable::new();
    let input = "a = {\n\tx = @\\[ 1 + 2\n\ty = 2\n}\nb = { c = yes }\nz = @\\[ 3 ]\nw = 1\n";
    let result = parse_string(input, &table);
    assert_eq!(result.root_children.len(), 4, "a, b, z and w");
    assert_eq!(
        result
            .errors
            .iter()
            .filter(|e| format!("{e:?}").contains("unclosed metaprogramming bracket"))
            .count(),
        1
    );
}

#[test]
fn unclosed_key_rhs_quote_produces_error() {
    let table = StringTable::new();
    let result = parse_string("a = \"oops\nb = 1", &table);
    assert!(
        !result.errors.is_empty(),
        "expected a parse error for the unclosed quoted string"
    );
    assert_eq!(
        result.root_children.len(),
        2,
        "both statements must be present even after an unclosed quote"
    );
}

#[test]
fn a_quoted_value_may_span_lines() {
    let table = StringTable::new();
    for (input, text) in [
        ("a = \"\n\tadd = 1\n\"\nb = 1", "\"\n\tadd = 1\n\""),
        (
            "a = \"owner? = {\n\tx = 1\n}\"\nb = 1",
            "\"owner? = {\n\tx = 1\n}\"",
        ),
        (
            "a = \"\r\n\tname = \\\"X\\\"\r\n}\"\r\nb = 1",
            "\"\r\n\tname = \"X\"\r\n}\"",
        ),
    ] {
        let result = parse_string(input, &table);
        assert!(result.errors.is_empty(), "{input:?}: {:?}", result.errors);
        assert_eq!(result.root_children.len(), 2, "{input:?}");
        let Value::QString(value) = &result.arena.leaves[0].value else {
            panic!("expected a quoted value in {input:?}");
        };
        assert_eq!(table.get_string(value.normal).unwrap_or_default(), text);
        let last_line = input.matches('\n').count() as u32 + 1;
        assert_eq!(result.arena.leaves[1].pos.start.line, last_line);
    }
}

#[test]
fn a_bare_quoted_value_may_span_lines() {
    let table = StringTable::new();
    let result = parse_string("a = {\n\"\n\tx = 1\n\"\n\"\n\ty = 2\n\"\n}", &table);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.unclosed_leaf_value_quote_line, None);
    assert_eq!(result.arena.leaf_values.len(), 2);
}

/// The next quote opens another string, so the first one lost its closing quote.
#[test]
fn a_missing_closing_quote_does_not_reach_the_next_string() {
    let table = StringTable::new();
    for input in [
        "a = \"oops\nb = \"fine\"\n",
        "a = \"oops\nb = \" fine\"\n",
        "a = \"oops\nb = \"\"\n",
        "a = \"oops\nc = { \"x\" }\nb = 1\n",
    ] {
        let result = parse_string(input, &table);
        let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
        assert_eq!(
            messages,
            ["1:4: unclosed quoted string starting at line 1"],
            "{input:?}"
        );
    }
    let names = parse_string("n = {\n\"Falke\n\"Adler\"\n}", &table);
    assert_eq!(names.unclosed_leaf_value_quote_line, Some(2));
    assert_eq!(names.arena.leaf_values.len(), 2);
}

#[test]
fn unclosed_key_rhs_quote_at_eof_produces_error() {
    let table = StringTable::new();
    let result = parse_string("a = \"unterminated", &table);
    assert!(
        !result.errors.is_empty(),
        "expected a parse error for an unclosed string at EOF"
    );
}

#[test]
fn unclosed_quoted_key_terminates_at_newline_with_error() {
    let table = StringTable::new();
    let result = parse_string("\"foo\n= 5\nbar = 1\n", &table);
    assert!(
        !result.errors.is_empty(),
        "the committed quoted key should report its unclosed string"
    );
    let bar = result
        .root_children
        .iter()
        .find_map(|c| match c {
            Child::Leaf(i) => {
                let leaf = &result.arena.leaves[*i as usize];
                (table.get_string(leaf.key.normal).unwrap_or_default() == "bar")
                    .then(|| leaf.value.clone())
            }
            _ => None,
        })
        .expect("`bar = 1` must parse as its own leaf, not be swallowed by the quoted key");
    assert_eq!(bar, Value::Int(1));
}

#[test]
fn unclosed_quoted_key_followed_by_operator_produces_error() {
    let table = StringTable::new();
    let result = parse_string("\"unterminated\n= 5", &table);
    assert!(
        !result.errors.is_empty(),
        "the committed quoted key should report its unclosed string"
    );
}

#[test]
fn unclosed_quoted_key_with_same_line_operator_produces_error() {
    let table = StringTable::new();
    let result = parse_string("\"unterminated = 5", &table);
    assert!(
        !result.errors.is_empty(),
        "an unclosed quoted key before a same-line operator must report an error"
    );
}

#[test]
fn unclosed_quoted_key_swallowing_less_than_produces_error() {
    let table = StringTable::new();
    let result = parse_string("\"foo < 5", &table);
    let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
    assert_eq!(
        messages,
        ["1:0: unclosed quoted string starting at line 1"],
        "an unclosed quoted key swallowing `<` must keep its diagnostic"
    );
}

#[test]
fn unclosed_quoted_key_swallowing_greater_than_produces_error() {
    let table = StringTable::new();
    let result = parse_string("\"foo > 5", &table);
    let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
    assert_eq!(
        messages,
        ["1:0: unclosed quoted string starting at line 1"],
        "an unclosed quoted key swallowing `>` must keep its diagnostic"
    );
}

#[test]
fn unclosed_quoted_key_swallowing_shorthand_brace_produces_error() {
    let table = StringTable::new();
    let result = parse_string("a = {\n  \"foo {\n    x = 1\n  }\n}\n", &table);
    let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
    assert_eq!(
        messages,
        [
            "2:2: unclosed quoted string starting at line 2",
            "5:0: unexpected '}': no open clause to close",
        ],
        "the unclosed quoted key swallowing a `{{` shorthand must keep its \
             diagnostic at the quote"
    );
}

#[test]
fn unclosed_quote_swallowing_closing_brace_produces_error() {
    let table = StringTable::new();
    for (input, expected) in [
        (
            "a = { \"foo }\nb = 1\n",
            [
                "1:6: unclosed quoted string starting at line 1",
                "3:0: unclosed clause: expected '}' before end of file",
            ],
        ),
        (
            "a = {\n  b = { \"foo }\n  c = 1\n}\nd = 1\n",
            [
                "2:8: unclosed quoted string starting at line 2",
                "6:0: unclosed clause: expected '}' before end of file",
            ],
        ),
    ] {
        let result = parse_string(input, &table);
        let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
        assert_eq!(
            messages, expected,
            "the unclosed quote swallowing a closing `}}` must keep its \
                 diagnostic at the quote in {input:?}"
        );
    }
}

#[test]
fn extra_closing_brace_is_reported_and_the_rest_still_parses() {
    let table = StringTable::new();
    for (input, expected, roots) in [
        ("a = { x = 1 }\n}\nb = 2\n", vec!["2:0"], 2),
        ("a = { x = 1 } }\nb = 2\n", vec!["1:14"], 2),
        ("}\n}\na = 1", vec!["1:0", "2:0"], 1),
        ("a = { # }\n x = \"}\" }\n# }\n", vec![], 1),
        ("a = { b = { } } b = { }", vec![], 2),
    ] {
        let result = parse_string(input, &table);
        let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
        let expected: Vec<String> = expected
            .iter()
            .map(|at| format!("{at}: unexpected '}}': no open clause to close"))
            .collect();
        assert_eq!(messages, expected, "{input:?}");
        let kept = result
            .root_children
            .iter()
            .filter(|c| matches!(c, Child::Leaf(_)))
            .count();
        assert_eq!(kept, roots, "{input:?}");
    }
}

#[test]
fn unclosed_quote_leafvalue_does_not_leak_speculative_key_error() {
    let table = StringTable::new();
    let result = parse_string("n = { \"Falke\n Adler }", &table);
    assert!(
        result.errors.is_empty(),
        "leaf-value quote recovery should discard speculative key errors: {:?}",
        result.errors
    );
    assert_eq!(
        result.unclosed_leaf_value_quote_line,
        Some(1),
        "the parser must record the suppressed unclosed leaf-value quote for the formatter"
    );
}

#[test]
fn unclosed_leaf_value_quote_is_only_recorded_when_a_string_stays_open() {
    let table = StringTable::new();
    // Closed quotes never set the flag, whatever their text contains.
    for input in ["foo = \"bar\"", "foo = \"a< >?\"", "foo\"bar = x"] {
        let result = parse_string(input, &table);
        assert_eq!(
            result.unclosed_leaf_value_quote_line, None,
            "{input:?} must not record an unclosed leaf-value quote"
        );
    }
}

fn keyed_clause_key(result: &ParsedFile, table: &StringTable, idx: usize) -> String {
    match &result.root_children[idx] {
        Child::Leaf(i) => {
            let leaf = &result.arena.leaves[*i as usize];
            assert!(
                matches!(leaf.value, Value::Clause(_)),
                "expected a keyed clause, got {:?}",
                leaf.value
            );
            table.get_string(leaf.key.normal).unwrap_or_default()
        }
        other => panic!("expected a keyed-clause Leaf, got {:?}", other),
    }
}

#[test]
fn question_selector_key_is_one_keyed_clause() {
    let table = StringTable::new();
    let result = parse_string("war_propaganda_decision_cost?150 = { value = 150 }", &table);
    assert_eq!(
        result.root_children.len(),
        1,
        "the `?150` selector must not split the key from its clause: {:?}",
        result.root_children
    );
    assert_eq!(
        keyed_clause_key(&result, &table, 0),
        "war_propaganda_decision_cost?150"
    );
}

#[test]
fn question_selector_key_pretaog_leaf_form() {
    let table = StringTable::new();
    let result = parse_string("war_propaganda_decision_cost?150 = 100", &table);
    assert_eq!(result.root_children.len(), 1, "{:?}", result.root_children);
    match &result.root_children[0] {
        Child::Leaf(i) => {
            let leaf = &result.arena.leaves[*i as usize];
            assert_eq!(
                table.get_string(leaf.key.normal).unwrap_or_default(),
                "war_propaganda_decision_cost?150"
            );
        }
        other => panic!("expected a single key=value Leaf, got {:?}", other),
    }
}

#[test]
fn caret_selector_key_is_one_keyed_clause() {
    let table = StringTable::new();
    let result = parse_string("war_propaganda_decision_cost^foo = { value = 150 }", &table);
    assert_eq!(result.root_children.len(), 1, "{:?}", result.root_children);
    assert_eq!(
        keyed_clause_key(&result, &table, 0),
        "war_propaganda_decision_cost^foo"
    );
}

#[test]
fn question_equal_operator_still_parses() {
    for src in ["foo ?= bar", "foo?= bar"] {
        let table = StringTable::new();
        let result = parse_string(src, &table);
        assert_eq!(
            result.root_children.len(),
            1,
            "`{}` must be one statement: {:?}",
            src,
            result.root_children
        );
        match &result.root_children[0] {
            Child::Leaf(i) => {
                let leaf = &result.arena.leaves[*i as usize];
                assert_eq!(
                    table.get_string(leaf.key.normal).unwrap_or_default(),
                    "foo",
                    "`{}` key must be `foo`, not carry the `?`",
                    src
                );
                assert_eq!(
                    leaf.op,
                    Operator::QuestionEqual,
                    "`{}` must keep the `?=` operator",
                    src
                );
            }
            other => panic!("`{}`: expected a Leaf, got {:?}", src, other),
        }
    }
}

#[test]
fn question_marks_inside_keys_stop_only_at_question_equal() {
    for (src, key, value_col) in [
        ("ключ?= 1", "ключ", 7),
        ("a?b?= 1", "a?b", 6),
        ("a??= 1", "a?", 5),
    ] {
        let table = StringTable::new();
        let result = parse_string(src, &table);
        assert_eq!(result.root_children.len(), 1, "{src}");
        let leaf = &result.arena.leaves[0];
        assert_eq!(
            table.get_string(leaf.key.normal).unwrap_or_default(),
            key,
            "{src}"
        );
        assert_eq!(leaf.op, Operator::QuestionEqual, "{src}");
        assert_eq!(leaf.value_pos.start.col, value_col, "{src}");
    }
}

// Clause nesting is bounded. A stack overflow aborts the process instead of
// unwinding, so an unbounded parser lets a 48 KB file kill the language server
// on every scan, and the file stays on disk, so it kills it again on every restart.

/// `root = { a = { a = ... 1 ... } }` nested exactly `depth` clauses deep.
fn nested_clauses(depth: usize) -> String {
    let mut s = String::with_capacity(depth * 8 + 16);
    s.push_str("root = ");
    for _ in 0..depth {
        s.push_str("{ a = ");
    }
    s.push('1');
    for _ in 0..depth {
        s.push_str(" }");
    }
    s
}

fn depth_errors(result: &ParsedFile) -> Vec<String> {
    result
        .errors
        .iter()
        .map(|e| e.to_string())
        .filter(|m| m.contains("nesting"))
        .collect()
}

#[test]
fn nesting_past_the_depth_cap_errors_instead_of_overflowing() {
    // 30,000 levels is the reproducer that aborted with "fatal runtime
    // error: stack overflow" on the default 8 MB main stack.
    let table = StringTable::new();
    let result = parse_string(&nested_clauses(30_000), &table);
    let errs = depth_errors(&result);
    assert_eq!(errs.len(), 1, "one depth error, got: {:?}", result.errors);
    assert!(
        errs[0].contains(&MAX_CLAUSE_DEPTH.to_string()),
        "the error must name the limit, got: {}",
        errs[0]
    );
    assert_eq!(result.root_children.len(), 1, "the root statement survives");
}

#[test]
fn conditional_parameter_blocks_are_statement_level_boundaries() {
    let table = StringTable::new();
    let source = "my_effect = {\n\t[[ONLY_COND] set_country_flag = yes ]\n\t[[!NEGATED]\n\t\tx = 1\n\t]\n}\n";
    let result = parse_string(source, &table);
    let Child::Leaf(root_idx) = result.root_children[0] else {
        panic!("expected a keyed my_effect clause");
    };
    let Value::Clause(children) = &result.arena.leaves[root_idx as usize].value else {
        panic!("expected a my_effect clause");
    };
    let param = |idx: &ConditionalParamIdx| &result.arena.conditional_params[*idx as usize];
    match children.as_slice() {
        [
            Child::ConditionalParam(a),
            Child::Leaf(_),
            Child::ConditionalParam(b),
            Child::ConditionalParam(c),
            Child::Leaf(_),
            Child::ConditionalParam(d),
        ] => {
            let open = param(a);
            assert_eq!(
                table.get_string(open.name.expect("an opening header").normal),
                Some("ONLY_COND".to_string())
            );
            assert!(!open.negated);
            assert_eq!(param(b).name, None);
            let open = param(c);
            assert_eq!(
                table.get_string(open.name.expect("an opening header").normal),
                Some("NEGATED".to_string())
            );
            assert!(open.negated);
            assert_eq!(param(d).name, None);
        }
        other => panic!("unexpected children: {other:?}"),
    }
    assert!(
        children.iter().all(|c| !matches!(c, Child::LeafValue(_))),
        "block boundaries must not parse as bare values"
    );
}

#[test]
fn nested_and_adjacent_conditional_blocks_pair_by_statement() {
    let table = StringTable::new();
    let source =
        "my_effect = {\n\t[[A] [[B] x = 1 ][[C] y = 2 ] ]\n\t[[D] z = 3 ][[E] w = 4 ]\n}\n";
    let result = parse_string(source, &table);
    let Child::Leaf(root_idx) = result.root_children[0] else {
        panic!("expected a keyed my_effect clause");
    };
    let Value::Clause(children) = &result.arena.leaves[root_idx as usize].value else {
        panic!("expected a my_effect clause");
    };
    let shapes: Vec<String> = children
        .iter()
        .map(|child| match child {
            Child::ConditionalParam(i) => match result.arena.conditional_params[*i as usize].name {
                Some(name) => {
                    format!("open:{}", table.get_string(name.normal).unwrap_or_default())
                }
                None => "close".to_string(),
            },
            Child::Leaf(_) => "leaf".to_string(),
            Child::LeafValue(_) => "bare value".to_string(),
            Child::Comment(_) => "comment".to_string(),
        })
        .collect();
    assert_eq!(
        shapes,
        [
            "open:A", "open:B", "leaf", "close", "open:C", "leaf", "close", "close", "open:D",
            "leaf", "close", "open:E", "leaf", "close",
        ]
    );
}

#[test]
fn conditional_blocks_close_glued_to_values_and_to_each_other() {
    let table = StringTable::new();
    let source = "my_effect = {\n\t[[A] count = 3]\n\t[[B] [[C] flag = yes]]\n\t[[D] plain = a]b bracketed = GFX[1]]\n\t[[E] x = 1][[F] y = 2]\n}\n";
    let result = parse_string(source, &table);
    let Child::Leaf(root_idx) = result.root_children[0] else {
        panic!("expected a keyed my_effect clause");
    };
    let Value::Clause(children) = &result.arena.leaves[root_idx as usize].value else {
        panic!("expected a my_effect clause");
    };
    let shapes: Vec<&str> = children
        .iter()
        .map(|child| match child {
            Child::ConditionalParam(_) => "boundary",
            Child::Leaf(_) => "leaf",
            Child::LeafValue(_) => "bare value",
            Child::Comment(_) => "comment",
        })
        .collect();
    assert_eq!(
        shapes,
        [
            "boundary", "leaf", "boundary", "boundary", "boundary", "leaf", "boundary", "boundary",
            "boundary", "leaf", "leaf", "boundary", "boundary", "leaf", "boundary", "boundary",
            "leaf", "boundary",
        ]
    );
    // The glued `]` ends the assignment's value; the bracketed tokens keep
    // their brackets.
    let values: Vec<Value> = children
        .iter()
        .filter_map(|child| match child {
            Child::Leaf(i) => Some(result.arena.leaves[*i as usize].value.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        values,
        [
            Value::Int(3),
            Value::Bool(true),
            Value::String(table.intern("a]b")),
            Value::String(table.intern("GFX[1]")),
            Value::Int(1),
            Value::Int(2),
        ]
    );
}

#[test]
fn an_unclosed_conditional_block_does_not_eat_the_structure_around_it() {
    let table = StringTable::new();
    let result = parse_string("my_effect = {\n\t[[A]\n\tx = 1\n}\nlast = 2\n", &table);
    assert_eq!(result.root_children.len(), 2, "{:?}", result.root_children);
    let Child::Leaf(root_idx) = result.root_children[0] else {
        panic!("expected a keyed my_effect clause");
    };
    let Value::Clause(children) = &result.arena.leaves[root_idx as usize].value else {
        panic!("expected a my_effect clause");
    };
    assert!(
        matches!(
            children.as_slice(),
            [Child::ConditionalParam(_), Child::Leaf(_)]
        ),
        "the block's leaf must stay in the clause: {children:?}"
    );
    let last = value_of(&result, &table, 1);
    assert_eq!(last, Value::Int(2));
}

#[test]
fn ordinary_brackets_and_quoted_text_are_not_conditional_blocks() {
    let table = StringTable::new();
    for source in [
        "foo = [[X]",
        "foo = \"[[X]\"",
        "foo = a[[X]b",
        "list = { [1] [2] }",
        "foo = { ] }",
    ] {
        let result = parse_string(source, &table);
        assert!(
            result.arena.conditional_params.is_empty(),
            "{source} must not open a conditional block"
        );
    }
    for (source, expected) in [
        ("foo = [[X]", Value::String(table.intern("[[X]"))),
        ("foo = \"[[X]\"", Value::QString(table.intern("\"[[X]\""))),
        ("foo = a[[X]b", Value::String(table.intern("a[[X]b"))),
    ] {
        let result = parse_string(source, &table);
        let Child::Leaf(i) = result.root_children[0] else {
            panic!("{source}: expected a keyed leaf");
        };
        assert_eq!(result.arena.leaves[i as usize].value, expected, "{source}");
    }
    for (source, expected) in [("list = { [1] [2] }", 2), ("foo = { ] }", 1)] {
        let result = parse_string(source, &table);
        let Child::Leaf(i) = result.root_children[0] else {
            panic!("{source}: expected a keyed leaf");
        };
        let Value::Clause(children) = &result.arena.leaves[i as usize].value else {
            panic!("{source}: expected a clause");
        };
        assert_eq!(children.len(), expected, "{source}");
        assert!(
            children.iter().all(|c| matches!(c, Child::LeafValue(_))),
            "{source}: bare values must stay bare values"
        );
    }
}

#[test]
fn nesting_at_the_depth_cap_is_unaffected() {
    let table = StringTable::new();
    for depth in [1, 24, MAX_CLAUSE_DEPTH as usize] {
        let result = parse_string(&nested_clauses(depth), &table);
        assert!(
            result.errors.is_empty(),
            "depth {} must parse clean, got: {:?}",
            depth,
            result.errors
        );
        let mut value = value_of(&result, &table, 0);
        for _ in 0..depth {
            let Value::Clause(children) = value else {
                panic!("depth {}: expected a clause, got {:?}", depth, value);
            };
            match children.as_slice() {
                [Child::Leaf(i)] => value = result.arena.leaves[*i as usize].value.clone(),
                other => panic!("depth {}: expected one child, got {:?}", depth, other),
            }
        }
        assert_eq!(value, Value::Int(1), "depth {} bottomed out wrong", depth);
    }
}

#[test]
fn depth_cap_skips_only_the_over_deep_clause() {
    let table = StringTable::new();
    let deep = nested_clauses(MAX_CLAUSE_DEPTH as usize + 1);
    let src = format!("{deep}\n# trailing }} brace\nafter = \"}}{{\"\nlast = 2\n");
    let result = parse_string(&src, &table);
    assert_eq!(depth_errors(&result).len(), 1, "{:?}", result.errors);
    let last = result
        .root_children
        .iter()
        .find_map(|c| match c {
            Child::Leaf(i) => {
                let leaf = &result.arena.leaves[*i as usize];
                (table.get_string(leaf.key.normal).unwrap_or_default() == "last")
                    .then(|| leaf.value.clone())
            }
            _ => None,
        })
        .expect("`last = 2` must survive the skipped subtree");
    assert_eq!(last, Value::Int(2));
}

#[test]
fn depth_cap_skips_comments_and_quotes_inside_the_clause() {
    let table = StringTable::new();
    let mut src = String::from("root = ");
    for _ in 0..MAX_CLAUSE_DEPTH {
        src.push_str("{ a = ");
    }
    src.push_str("{ # }}} \"\n \"}\\\"é}\" x }");
    for _ in 0..MAX_CLAUSE_DEPTH {
        src.push_str(" }");
    }
    src.push_str("\nlast = 2");
    let result = parse_string(&src, &table);
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert_eq!(depth_errors(&result).len(), 1, "{:?}", result.errors);
    assert_eq!(result.root_children.len(), 2);
    let last = result.arena.leaves.last().expect("`last` leaf");
    assert_eq!(last.value, Value::Int(2));
    assert_eq!(last.pos.start, SourcePos { line: 3, col: 0 });
}

#[test]
fn backslash_before_newline_leaves_the_quote_unclosed() {
    let table = StringTable::new();
    let result = parse_string("a = \"abc\\\nb = 1", &table);
    let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
    assert_eq!(messages, ["1:4: unclosed quoted string starting at line 1"]);
    assert_eq!(result.root_children.len(), 2);
    let Value::QString(value) = &result.arena.leaves[0].value else {
        panic!("expected a quoted value");
    };
    assert_eq!(
        table.get_string(value.normal).unwrap_or_default(),
        "\"abc\\\""
    );
}

#[test]
fn single_line_over_u16_max_chars_does_not_panic() {
    let table = StringTable::new();
    let src = format!("foo = {}", "a".repeat(70_000));
    let result = parse_string(&src, &table);
    assert_eq!(
        result.root_children.len(),
        1,
        "parse must complete without panicking"
    );
}
