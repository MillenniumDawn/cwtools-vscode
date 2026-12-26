use cwtools_error_codes::ErrorSeverity;
use cwtools_rules::rules_types::RootRule;
use cwtools_rules::ruleset_loader::load_ruleset_from_dir;
use cwtools_string_table::string_table::StringTable;
use std::path::{Path, PathBuf};

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ruleset")
}

/// The directory walk itself: every `.cwt` under the root, subdirectories
/// included, merged into one RuleSet, with `folders.cwt` taking its own path and
/// non-`.cwt` files left alone.
///
/// This is the exact half of the pair below. It runs on a committed fixture, so
/// it can assert the whole merged result, which the real game config is too
/// large and too changeable for.
#[test]
fn load_ruleset_dir_merges_every_cwt_file() {
    let table = StringTable::new();
    let (ruleset, errors) = load_ruleset_from_dir(
        &fixture_dir(),
        &table,
        cwtools_file_manager::file_manager::ScanBudget::default(),
    );

    assert!(
        errors.is_empty(),
        "fixture should parse clean, got {errors:?}"
    );

    // Types from the top level and from `nested/` both land in one RuleSet.
    let type_names: Vec<&str> = ruleset.types.iter().map(|t| t.name.as_str()).collect();
    assert!(
        type_names.contains(&"guard_idea"),
        "top-level types.cwt missing from {type_names:?}"
    );
    assert!(
        type_names.contains(&"guard_decision"),
        "nested/effects.cwt missing from {type_names:?}, the walk is not recursive"
    );
    assert!(
        !type_names.contains(&"should_never_load"),
        "loader parsed a non-.cwt file: {type_names:?}"
    );

    // A type's own fields survive the merge, not just its name.
    let idea = ruleset
        .types
        .iter()
        .find(|t| t.name == "guard_idea")
        .expect("guard_idea");
    assert_eq!(idea.name_field.as_deref(), Some("id"));
    // The loader strips the config's `game/` prefix off type paths.
    assert_eq!(idea.path_options.paths, vec!["common/ideas".to_string()]);

    let gender = ruleset
        .enums
        .iter()
        .find(|e| e.key == "guard_gender")
        .expect("enums.cwt did not contribute enum[guard_gender]");
    assert_eq!(
        gender.values,
        vec!["male".to_string(), "female".to_string()]
    );

    let alias_names: Vec<&str> = ruleset.aliases.iter().map(|(k, _)| k.as_str()).collect();
    assert!(
        alias_names.contains(&"effect:guard_set_flag") && alias_names.contains(&"effect:guard_if"),
        "aliases from nested/effects.cwt missing from {alias_names:?}"
    );
    assert!(
        ruleset
            .single_aliases
            .iter()
            .any(|(k, _)| k == "guard_limit"),
        "single_alias[guard_limit] missing"
    );

    // Root rules are keyed by type name, one per `<type> = { ... }` block.
    let root_types: Vec<&str> = ruleset
        .root_rules
        .iter()
        .filter_map(|r| match r {
            RootRule::TypeRule(name, _) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        root_types.contains(&"guard_idea") && root_types.contains(&"guard_decision"),
        "root rules missing from {root_types:?}"
    );

    // folders.cwt is a plain line list, not .cwt syntax, and has its own branch.
    assert_eq!(
        ruleset.folders,
        vec![
            "common".to_string(),
            "events".to_string(),
            "localisation".to_string()
        ]
    );
}

/// A directory walk failure must remain non-fatal but reach callers through
/// the structured rules-error channel. A regular file is a portable way to
/// make `read_dir` fail without relying on permissions or a race.
#[test]
fn load_ruleset_dir_reports_directory_read_error() {
    let path = fixture_dir().join("nested/notes.txt");
    let table = StringTable::new();
    let (ruleset, errors) = load_ruleset_from_dir(
        &path,
        &table,
        cwtools_file_manager::file_manager::ScanBudget::default(),
    );

    assert!(ruleset.types.is_empty());
    assert_eq!(errors.len(), 1, "errors: {errors:?}");
    let error = &errors[0];
    assert_eq!(error.file, path);
    assert_eq!((error.line, error.col), (1, 0));
    assert_eq!(
        (error.code, error.severity),
        ("CW600", ErrorSeverity::Error)
    );
    assert!(
        error.message.starts_with("read directory error:"),
        "error: {error}"
    );
}

/// Every rules problem carries a catalog code and a severity, so the CLI can
/// report it like any other diagnostic and fail CI on the errors alone. A
/// malformed `## cardinality` degrades one rule rather than breaking the
/// ruleset, so it stays a warning; an undefined reference does not.
#[test]
fn load_ruleset_dir_codes_and_grades_every_problem() {
    let tmp = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        tmp.path().join("broken.cwt"),
        "types = { type[foo] = { path = \"common/foo\" } }\n\
         ## cardinality = 0..x\n\
         r = { a = <undefined_type> }\n",
    )
    .expect("write broken.cwt");

    let table = StringTable::new();
    let (_, errors) = load_ruleset_from_dir(
        tmp.path(),
        &table,
        cwtools_file_manager::file_manager::ScanBudget::default(),
    );

    let find = |code: &str| {
        errors
            .iter()
            .find(|e| e.code == code)
            .unwrap_or_else(|| panic!("no {code} in {errors:?}"))
    };
    assert_eq!(find("CW601").severity, ErrorSeverity::Error);
    assert!(find("CW601").message.contains("undefined_type"));
    assert_eq!(find("CW603").severity, ErrorSeverity::Warning);
}

#[test]
fn load_ruleset_dir_merges_cwt_files_in_sorted_order() {
    let tmp = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        tmp.path().join("zebra.cwt"),
        "types = { type[zebra_only] = { path = \"common/zebra\" } }\n",
    )
    .expect("write zebra.cwt");
    std::fs::write(
        tmp.path().join("alpha.cwt"),
        "types = { type[alpha_only] = { path = \"common/alpha\" } }\n",
    )
    .expect("write alpha.cwt");

    let table = StringTable::new();
    let (ruleset, errors) = load_ruleset_from_dir(
        tmp.path(),
        &table,
        cwtools_file_manager::file_manager::ScanBudget::default(),
    );
    assert!(errors.is_empty(), "errors: {errors:?}");
    let names: Vec<&str> = ruleset.types.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["alpha_only", "zebra_only"], "got {names:?}");
}

/// End-to-end load of every supported game's rules at the commit `rules-pins-v2.json`
/// pins, the one installed extensions fetch.
#[test]
fn load_pinned_config_dirs() {
    // The game, its rules, and the problems its pin already had.
    let pinned: [(&str, &Path, &[&str]); 3] = [
        (
            "eu4",
            cwtools_test_support::eu4_config(),
            &[
                "cwtools cannot read `ancestor_$enum[ancestor_key]$_personality`, so it only matches that exact text",
                "type `ancestor_personalities` has no subtype `ai`",
                "type `building` has no subtype `cost`",
                "`scopes` does not define the scope `owner`",
                "`scopes` does not define the scope `root`",
                "`scopes` does not define the scope `=`",
                "`scopes` does not define the scope `this`",
                "`scopes` does not define the scope `capital_scope`",
            ],
        ),
        ("hoi4", cwtools_test_support::hoi4_config(), &[]),
        (
            "stellaris",
            cwtools_test_support::stellaris_config(),
            &[
                "malformed `cardinality` bound `0.inf`",
                "missing `=` after `cardinality`, so the directive is ignored",
                "cwtools cannot read the range of `float[0.0...1.0]`, so numbers outside it can pass. Write it as `float[min..max]`",
                "cwtools cannot read the range of `int_value_field[1...99]`, so numbers outside it can pass. Write it as `int_value_field[min..max]`",
                "cwtools cannot read the range of `int_value_field[1...inf]`, so numbers outside it can pass. Write it as `int_value_field[min..max]`",
                "cwtools cannot read `scope[any].enum[exe_set_variable]`: `any].enum[exe_set_variable` is not a name",
                "no rule uses aliases of the category `triggered_planet_modifier_leader`",
                "no rule uses aliases of the category `triggered_modifier_system`",
                "type `civic_or_origin` has no subtype `localised`",
                "type `event` has no subtype `cosmicstorm`",
                "type `event` has no subtype `cosmicstorminfluence`",
                "no rule fills the value set `timed_flag`",
            ],
        ),
    ];
    for (game, config, known) in pinned {
        let table = StringTable::new();
        let (ruleset, errors) = load_ruleset_from_dir(
            config,
            &table,
            cwtools_file_manager::file_manager::ScanBudget::default(),
        );

        // Every install shows an error here as a toast at startup, so the pin has to be clean.
        let unexpected: Vec<_> = errors
            .iter()
            .filter(|error| !known.contains(&error.message.as_str()))
            .collect();
        assert!(
            unexpected.is_empty(),
            "pinned {game} rules: {unexpected:#?}"
        );

        assert!(
            ruleset.types.len() > 20,
            "{game}: expected > 20 types, got {}",
            ruleset.types.len()
        );
        assert!(
            !ruleset.enums.is_empty(),
            "{game}: expected at least one enum"
        );
    }
}
