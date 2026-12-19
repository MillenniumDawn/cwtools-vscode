use cwtools_file_manager::file_manager::ScanBudget;
use cwtools_game::constants::Game;
use cwtools_rules::ruleset_loader::load_ruleset_from_dir;
use cwtools_string_table::string_table::StringTable;

use super::common::{Opts, error_codes, validate_with};

// Port of cwtools/cwtools b377453d, CWToolsTests/testfiles/configtests/rulestests/STL/aliases/rules.cwt.
const RULES: &str = r#"
types = {
    type[event] = {
        path = "game/events"
        ## type_key_filter = ship_event
        ## push_scope = ship
        subtype[ship] = { }
        ## type_key_filter = country_event
        ## push_scope = country
        subtype[country] = { }
    }
}
event = {
    is_triggered_only = bool
    ## cardinality = 0..inf
    single_alias_int = single_alias_right[single_alias_int]
    ## cardinality = 0..inf
    single_alias_clause = single_alias_right[single_alias_clause]
    ## cardinality = 0..inf
    clause_single_alias[clauseblock] = single_alias_right[single_alias_clause]
}
"#;

#[test]
fn stellaris_events_validate_bare_and_keyed_clauses_from_another_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rules.cwt"), RULES).unwrap();
    std::fs::write(
        dir.path().join("single_aliases.cwt"),
        "single_alias[single_alias_clause] = { count = single_alias_right[single_alias_int] }\n\
         single_alias[single_alias_int] = int",
    )
    .unwrap();
    let table = StringTable::new();
    let (ruleset, errors) = load_ruleset_from_dir(dir.path(), &table, ScanBudget::default());
    assert!(errors.is_empty(), "{errors:?}");
    let opts = Opts {
        path: "events/aliases.txt",
        game: Some(Game::Stellaris),
        ..Opts::DEFAULT
    };
    let validate = |script: &str| validate_with(&table, &ruleset, script, &opts);
    let valid = validate(
        "country_event = { is_triggered_only = yes { count = 1 } { count = 2 } \
         single_alias_int = 3 single_alias_clause = { count = 4 } }",
    );
    assert!(valid.is_empty(), "{valid:?}");

    for (body, code) in [
        ("{ }", "CW242"),
        ("{ count = invalid }", "CW240"),
        ("single_alias_int = invalid", "CW240"),
        ("single_alias_clause = { count = invalid }", "CW240"),
        ("clauseblock = { count = 1 }", "CW262"),
    ] {
        let errors = validate(&format!(
            "ship_event = {{ is_triggered_only = yes {body} }}"
        ));
        assert_eq!(error_codes(&errors), [code], "{body}: {errors:?}");
    }
}

#[test]
fn missing_and_cyclic_clause_aliases_report_config_errors() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("rules.cwt"),
        r#"
single_alias[recursive] = { clause_single_alias[inner] = single_alias_right[recursive] }
event = {
    clause_single_alias[first] = single_alias_right[missing]
    clause_single_alias[second] = single_alias_right[recursive]
}
"#,
    )
    .unwrap();
    let (_, errors) = load_ruleset_from_dir(dir.path(), &StringTable::new(), ScanBudget::default());
    assert_eq!(errors.len(), 2, "{errors:?}");
    for (code, name) in [("CW601", "missing"), ("CW602", "recursive")] {
        assert!(
            errors
                .iter()
                .any(|e| e.code == code && e.message.contains(name)),
            "{errors:?}"
        );
    }
}
