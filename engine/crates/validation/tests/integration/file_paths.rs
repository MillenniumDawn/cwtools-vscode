//! Rules match on a file's logical path, never on the name diagnostics use for it (#1764).

use cwtools_parser::parser::parse_string;
use cwtools_validation::{FilePaths, ValidationError, validate_prepared};

use super::common::{Opts, error_codes, prepared, ruleset};

const RULES: &str = "types = {
    type[strict] = { path = \"game/common/strict\" path_strict = yes }
    type[loose] = { path = \"game/events\" }
}
strict = { count = int }
loose = { count = int }
";

fn validate_as(paths: FilePaths) -> Vec<ValidationError> {
    let (table, ruleset) = ruleset(RULES);
    let parsed = parse_string("x = { count = nope }\n", &table);
    let prepared = prepared(&ruleset, &table, None, &Opts::DEFAULT);
    validate_prepared(&parsed, paths, &prepared)
}

#[test]
fn a_strict_type_matches_whatever_the_identity_looks_like() {
    for identity in [
        "file:///home/me/mod/common/strict/a.txt",
        "mod/common/strict/a.txt",
        "common/strict/a.txt",
    ] {
        let errors = validate_as(FilePaths {
            identity,
            logical: "common/strict/a.txt",
        });
        assert_eq!(error_codes(&errors), ["CW240"], "{identity}");
        assert_eq!(&*errors[0].file, identity);
    }
}

#[test]
fn a_folder_above_the_mod_does_not_pick_the_type() {
    let errors = validate_as(FilePaths {
        identity: "/srv/events/mod/common/other/a.txt",
        logical: "common/other/a.txt",
    });
    assert!(errors.is_empty(), "{errors:?}");
}
