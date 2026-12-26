//! HOI4 scripted GUI names that no button, icon or other interface element has (CW279).

use std::collections::HashMap;

use cwtools_index::{SourceLocation, TypeIndex, TypeInstance};
use cwtools_parser::fix::apply_edits;
use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, validate};

const RULES: &str = r#"
types = {
    type[scripted_gui] = { path = "game/common/scripted_guis" skip_root_key = any }
}
"#;

const SCRIPT: &str = r#"scripted_gui = {
    my_gui = {
        window_name = "my_window"
        visible = { has_war = yes }
        effects = {
            my_button_click = { add_stability = 0.1 }
            MY_BUTTON_right_click = { add_stability = 0.1 }
            my_buton_shift_click = { add_stability = 0.1 }
        }
        triggers = {
            inner_box_visible = { always = yes }
            my_buttn_click_enabled = { always = yes }
        }
        properties = { some_icon = { frame = 1 } }
        ai_weights = { my_button_click = { ai_will_do = { base = 1 } } }
    }
}
"#;

fn index() -> TypeIndex {
    let window = TypeInstance {
        name: "my_window".to_string(),
        location: SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    };
    let mut index = TypeIndex::new();
    index.merge(
        "file://interface/my.gui",
        HashMap::from([("containerWindowType".to_string(), vec![window])]),
    );
    index.value_set_values.merge_file(
        "file://interface/my.gui",
        HashMap::from([
            (
                "gui_element_name".to_string(),
                ["my_button", "arrow_right", "arrows"]
                    .map(String::from)
                    .to_vec(),
            ),
            (
                "containerWindowTypeChild".to_string(),
                vec!["inner_box".to_string()],
            ),
        ]),
    );
    index
}

fn findings(script: &str, path: &str, game: Game) -> Vec<ValidationError> {
    let index = index();
    let opts = Opts {
        path,
        game: Some(game),
        type_index: Some(&index),
        ..Opts::DEFAULT
    };
    let mut errors = validate(RULES, script, &opts);
    errors.retain(|error| error.code == Some("CW279"));
    errors
}

#[test]
fn names_of_no_element_are_reported() {
    let found: Vec<_> = findings(SCRIPT, "common/scripted_guis/a.txt", Game::Hoi4)
        .into_iter()
        .map(|error| (error.line, error.col, error.end.unwrap().1, error.message))
        .collect();
    let message = |name| format!("No interface element is named '{name}'");
    assert_eq!(
        found,
        [
            (8, 12, 32, message("my_buton")),
            (12, 12, 34, message("my_buttn")),
            (14, 23, 32, message("some_icon")),
        ]
    );
}

#[test]
fn the_fix_puts_in_the_closest_element() {
    let edits: Vec<_> = findings(SCRIPT, "common/scripted_guis/a.txt", Game::Hoi4)
        .into_iter()
        .filter_map(|error| error.fix)
        .flat_map(|fix| fix.edits)
        .collect();
    let fixed = SCRIPT
        .replace("my_buton_shift", "my_button_shift")
        .replace("my_buttn_click", "my_button_click");
    assert_eq!(apply_edits(SCRIPT, &edits), fixed);
}

/// `_right` can be a part of the name or say which click it is.
#[test]
fn the_fix_prefers_an_element_whose_name_has_the_modifier() {
    let script = SCRIPT.replace("my_buton_shift_click", "arow_right_click");
    let error = findings(&script, "common/scripted_guis/a.txt", Game::Hoi4).remove(0);
    assert_eq!(error.message, "No interface element is named 'arow_right'");
    assert_eq!(error.fix.unwrap().edits[0].replacement, "arrow_right_click");
}

#[test]
fn a_window_that_is_not_loaded_and_other_files_are_left_alone() {
    for entry_container in ["my_window", "base_game_entry"] {
        let list =
            format!("dynamic_lists = {{ inner_box = {{ entry_container = {entry_container} }} }}");
        let script = SCRIPT.replace("visible = { has_war = yes }", &list);
        let found = findings(&script, "common/scripted_guis/a.txt", Game::Hoi4);
        assert_eq!(found.is_empty(), entry_container != "my_window", "{list}");
    }
    let unknown_window = SCRIPT.replace("my_window", "base_game_window");
    let path = "common/scripted_guis/a.txt";
    assert!(findings(&unknown_window, path, Game::Hoi4).is_empty());
    assert!(findings(SCRIPT, "common/ideas/a.txt", Game::Hoi4).is_empty());
    assert!(findings(SCRIPT, path, Game::Stellaris).is_empty());
}
