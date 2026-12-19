use cwtools_file_manager::file_manager::ScanBudget;
use cwtools_game::constants::Game;
use cwtools_rules::ruleset_loader::load_ruleset_from_dir;
use cwtools_string_table::string_table::StringTable;

use super::common::{Opts, codes, pos_of, validate, validate_with};

const FILE: Opts<'static> = Opts {
    path: "game/common/foo/test.txt",
    game: Some(Game::Hoi4),
    ..Opts::DEFAULT
};

const RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    description = "scalar"
    ## cardinality = 0..1
    allowed = scalar
    ## cardinality = 0..1
    overloaded = "scalar"
    ## cardinality = 0..1
    overloaded = scalar
    items = {
        ## cardinality = 0..1
        "scalar"
    }
    ## cardinality = 0..1
    mixed_items = {
        ## cardinality = 0..inf
        "scalar"
        ## cardinality = 0..inf
        scalar
    }
}
"#;

#[test]
fn explicitly_quoted_rules_accept_the_same_text_only_when_quoted() {
    let source = "foo = { description = bare items = { name } }";
    let errors = validate(RULES, source, &FILE);
    let expected = [("bare", 4), ("name", 4)];
    assert_eq!(errors.len(), expected.len(), "{errors:?}");
    for (error, (token, len)) in errors.iter().zip(expected) {
        let (line, col) = pos_of(source, token);
        assert_eq!((error.line, error.col), (line, col));
        assert_eq!(error.end, Some((line, col + len)));
        assert_eq!(error.code, Some("CW272"));
        assert_eq!(error.message, "This value is expected to be quoted");
    }
    let quoted = r#"foo = { description = "bare" items = { "name" } }"#;
    assert!(codes(RULES, quoted, &FILE).is_empty());
}

#[test]
fn unquoted_field_and_list_overloads_remain_usable() {
    for value in ["value", "\"value\""] {
        let source = format!(
            "foo = {{ description = \"required\" items = {{ \"required\" }} \
             allowed = {value} overloaded = {value} mixed_items = {{ {value} }} }}"
        );
        let errors = validate(RULES, &source, &FILE);
        assert!(errors.is_empty(), "{errors:?}");
    }
}

#[test]
fn bare_list_cardinality_counts_only_quote_eligible_matches() {
    let strict = "## cardinality = 1..1\n\"scalar\"";
    let permissive = "## cardinality = 0..inf\nint";
    for (first, second) in [(strict, permissive), (permissive, strict)] {
        let rules = format!(
            "types = {{ type[foo] = {{ path = \"game/common/foo\" }} }}\n\
             foo = {{ items = {{\n{first}\n{second}\n}} }}"
        );
        for source in [
            r#"foo = { items = { 1 2 "label" } }"#,
            r#"foo = { items = { 1 2 "3" } }"#,
        ] {
            let errors = validate(&rules, source, &FILE);
            assert!(errors.is_empty(), "{source}: {errors:?}");
        }
        for (source, count) in [
            ("foo = { items = { 1 2 } }", "expected at least 1"),
            (
                r#"foo = { items = { 1 2 "label" "extra" } }"#,
                "expected at most 1",
            ),
        ] {
            let errors = validate(&rules, source, &FILE);
            assert_eq!(errors.len(), 1, "{source}: {errors:?}");
            assert_eq!(errors[0].code, Some("CW242"));
            assert!(errors[0].message.contains(count), "{source}: {errors:?}");
        }
    }
}

#[test]
fn aliases_carry_quote_requirements_but_a_permissive_match_can_win() {
    let rules = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:strict] = "scalar"
alias[effect:loose] = "scalar"
alias[effect:loose] = scalar
"#;
    let errors = codes(rules, "foo = { strict = val loose = val }", &FILE);
    assert_eq!(errors, ["CW272"]);
    assert!(codes(rules, r#"foo = { strict = "val" loose = val }"#, &FILE).is_empty());
}

#[test]
fn reusable_value_schema_preserves_its_quote_requirement() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("rules.cwt"),
        r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { title = single_alias_right[display_name] }
single_alias[display_name] = "scalar"
"#,
    )
    .unwrap();
    let table = StringTable::new();
    let (ruleset, errors) = load_ruleset_from_dir(dir.path(), &table, ScanBudget::default());
    assert!(errors.is_empty(), "{errors:?}");
    let bad = validate_with(&table, &ruleset, "foo = { title = bare }", &FILE);
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert_eq!(bad[0].code, Some("CW272"));
    let good = validate_with(&table, &ruleset, r#"foo = { title = "bare" }"#, &FILE);
    assert!(good.is_empty(), "{good:?}");
}
