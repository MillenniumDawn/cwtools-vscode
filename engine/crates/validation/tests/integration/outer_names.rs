//! HOI4 files whose outermost blocks are named after a decision category or a country.

use std::collections::HashMap;

use cwtools_index::{SourceLocation, TypeIndex, TypeInstance};
use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, validate};

const RULES: &str = r#"
types = {
    type[decision_category] = { path = "game/common/decisions/categories" }
    type[decision] = { path = "game/common/decisions" path_strict = yes skip_root_key = any }
}
decision_category = { }
decision = { }
"#;

fn index() -> TypeIndex {
    let category = TypeInstance {
        name: "GER_economy_category".to_string(),
        location: SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    };
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://categories.txt",
        HashMap::from([("decision_category".to_string(), vec![category])]),
    );
    let tags = ["GER", "FRA"].map(String::from).to_vec();
    idx.complex_enum_values.merge_file(
        "file://tags.txt",
        HashMap::from([("country_tags".to_string(), tags)]),
    );
    idx.complete = true;
    idx
}

fn errors(path: &str, source: &str, game: Game, idx: &TypeIndex) -> Vec<ValidationError> {
    let opts = Opts {
        path,
        game: Some(game),
        type_index: Some(idx),
        ..Opts::DEFAULT
    };
    validate(RULES, source, &opts)
}

fn messages(path: &str, source: &str) -> Vec<String> {
    let found = errors(path, source, Game::Hoi4, &index());
    found.into_iter().map(|e| e.message).collect()
}

const DECISIONS: &str = "ger_economy_category = { }\nGER_econmy_category = { }\n";
const COUNTRIES: &str = "default = { }\nGER = { }\n\"FRA\" = { }\nGRE = { }\n\"FRN\" = { }\n";

#[test]
fn a_decision_category_that_nothing_defines_is_reported() {
    let found = errors("common/decisions/a.txt", DECISIONS, Game::Hoi4, &index());
    let [error] = found.as_slice() else {
        panic!("expected one error, got {found:?}");
    };
    assert_eq!(error.code, Some("CW500"));
    assert_eq!(
        error.message,
        "Decision category 'GER_econmy_category' is not defined in common/decisions/categories"
    );
    assert_eq!((error.line, error.col, error.end), (2, 0, Some((2, 19))));
    let edit = &error.fix.as_ref().expect("a similar category exists").edits[0];
    assert_eq!(edit.replacement, "GER_economy_category");

    let elsewhere = messages("common/decisions/categories/a.txt", DECISIONS);
    assert_eq!(
        elsewhere,
        Vec::<String>::new(),
        "the names are defined here"
    );
}

#[test]
fn a_country_that_nothing_defines_is_reported_in_lists_of_countries() {
    let unknown = [
        "Country tag GRE is not defined",
        "Country tag FRN is not defined",
    ];
    for path in [
        "common/names/00_names.txt",
        "common/units/names/00_names.txt",
        "common/countries/colors.txt",
        "gfx/interface/equipmentdesigner/graphic_db/00_plane_icons.txt",
        "portraits/00_portraits.txt",
    ] {
        assert_eq!(messages(path, COUNTRIES), unknown, "{path}");
    }
    for path in ["common/countries/Greece.txt", "common/ideas/GRE.txt"] {
        assert_eq!(messages(path, COUNTRIES), Vec::<String>::new(), "{path}");
    }
}

#[test]
fn nothing_is_reported_when_the_definitions_are_not_known() {
    let files = [
        ("common/decisions/a.txt", DECISIONS),
        ("common/names/00_names.txt", COUNTRIES),
    ];
    let mut without_base_game = index();
    without_base_game.complete = false;
    let mut empty = TypeIndex::new();
    empty.complete = true;
    for (path, source) in files {
        for (game, idx) in [
            (Game::Hoi4, &without_base_game),
            (Game::Hoi4, &empty),
            (Game::Stellaris, &index()),
        ] {
            let found = errors(path, source, game, idx);
            assert!(found.is_empty(), "{path}: {found:?}");
        }
    }
}
