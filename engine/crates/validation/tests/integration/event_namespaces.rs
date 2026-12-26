//! HOI4 events whose namespace no `add_namespace` declares (CW297).

use std::collections::HashMap;

use cwtools_index::TypeIndex;
use cwtools_validation::Game;

use super::common::{Opts, validate};

const RULES: &str = r#"
types = { type[event] = { path = "game/events" name_field = "id" } }
event = { id = scalar }
"#;

fn index(namespaces: &[&str]) -> TypeIndex {
    let names = namespaces.iter().map(ToString::to_string).collect();
    let mut idx = TypeIndex::new();
    idx.complex_enum_values.merge_file(
        "file://events/base.txt",
        HashMap::from([("event_namespace".to_string(), names)]),
    );
    idx.complete = true;
    idx
}

/// The line and namespace of every CW297 for the events `ids`, one per line.
fn undeclared(ids: &[&str], path: &str, game: Game, idx: &TypeIndex) -> Vec<String> {
    let script: String = ids
        .iter()
        .map(|id| format!("country_event = {{ id = {id} }}\n"))
        .collect();
    let opts = Opts {
        path,
        game: Some(game),
        type_index: Some(idx),
        ..Opts::DEFAULT
    };
    validate(RULES, &script, &opts)
        .iter()
        .filter(|e| e.code == Some("CW297"))
        .map(|e| format!("{} {}", e.line, e.message))
        .collect()
}

fn in_events(ids: &[&str], idx: &TypeIndex) -> Vec<String> {
    undeclared(ids, "events/a.txt", Game::Hoi4, idx)
}

const NONE: [&str; 0] = [];

#[test]
fn an_undeclared_namespace_is_reported_once_per_file() {
    let ids = ["mine.1", "mien.1", "mien.2", "\"MIEN.3\"", "other.1"];
    assert_eq!(
        in_events(&ids, &index(&["mine"])),
        [
            "2 Event namespace mien is not declared with add_namespace",
            "5 Event namespace other is not declared with add_namespace"
        ]
    );
}

#[test]
fn declared_namespaces_pass_in_any_case_and_with_dots() {
    let idx = index(&["mine", "talks.coalition"]);
    let ids = ["mine.1", "MINE.2", "\"mine.3\"", "talks.coalition.4"];
    assert_eq!(in_events(&ids, &idx), NONE);
}

#[test]
fn a_dotted_id_may_belong_to_a_shorter_namespace() {
    assert_eq!(in_events(&["mine.part.1"], &index(&["mine"])), NONE);
}

#[test]
fn ids_without_a_known_namespace_are_left_alone() {
    let ids = ["5", "plain", "$NS$.1", "@ns.1"];
    assert_eq!(in_events(&ids, &index(&["mine"])), NONE);
}

#[test]
fn nothing_is_reported_without_the_namespaces_or_the_base_game() {
    let mut idx = index(&["mine"]);
    idx.complete = false;
    assert_eq!(in_events(&["mien.1"], &idx), NONE);
    assert_eq!(in_events(&["mien.1"], &index(&[])), NONE);
}

#[test]
fn only_hoi4_event_files_are_checked() {
    let idx = index(&["mine"]);
    let ids = ["mien.1"];
    assert_eq!(
        undeclared(&ids, "events/a.txt", Game::Stellaris, &idx),
        NONE
    );
    assert_eq!(undeclared(&ids, "common/a.txt", Game::Hoi4, &idx), NONE);
}
