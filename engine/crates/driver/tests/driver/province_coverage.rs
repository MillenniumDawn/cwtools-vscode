//! HOI4 provinces left out of, or listed twice by, strategic regions and states, and those a
//! script names in the block of another state.

use std::path::Path;

use cwtools_driver::{Session, SessionWithFiles};
use cwtools_file_manager::file_manager::ScanBudget;
use cwtools_index::ProvinceGroup;
use cwtools_test_support::write_tree;
use tempfile::TempDir;

use crate::common::workspace_config;

const RULES: &str = r#"
types = {
    type[strategic_region] = {
        path = "game/map/strategicregions"
    }
    type[state] = {
        path = "game/history/states"
    }
}
strategic_region = {
    provinces = {
        ## cardinality = 0..inf
        enum[provinces]
    }
}
state = {
    provinces = {
        ## cardinality = 0..inf
        enum[provinces]
    }
}
enums = {
    complex_enum[provinces] = {
        path = "game/map/strategicregions"
        name = {
            provinces = {
                enum_name
            }
        }
    }
}
"#;

const MAP: &str = "mod/map/definition.csv";
const REGION: &str = "mod/map/strategicregions/r.txt";
const STATE: &str = "mod/history/states/a.txt";

/// Rows 1 to 6 hold provinces 0 to 5: 3 is sea, 4 a lake, the rest land.
const DEFINITION: &str = "0;0;0;0;sea\n1;0;0;0;land\n2;0;0;0;land\n\
                          3;0;0;0;sea\n4;0;0;0;lake\n5;0;0;0;land\n";

fn region(ids: &str) -> String {
    format!("strategic_region = {{\n    provinces = {{\n        {ids}\n    }}\n}}\n")
}

fn state(ids: &str) -> String {
    format!("state = {{\n    provinces = {{\n        {ids}\n    }}\n}}\n")
}

/// `rules/` and the `files`.
fn tree(files: &[(&str, &str)]) -> TempDir {
    let mut all = vec![
        ("rules/provinces.cwt", RULES),
        ("rules/folders.cwt", "common\nmap\nhistory\n"),
    ];
    all.extend_from_slice(files);
    write_tree(&all)
}

/// A mod whose region lacks provinces 2 and 5 and whose state lacks them too, then `extra`.
fn lacking(extra: &[(&str, &str)]) -> TempDir {
    let region = region("1 3 4");
    let state = state("1");
    let mut files = vec![
        (MAP, DEFINITION),
        ("mod/descriptor.mod", REPLACES),
        (REGION, region.as_str()),
        (STATE, state.as_str()),
    ];
    files.retain(|(path, _)| !extra.iter().any(|(other, _)| other == path));
    files.extend_from_slice(extra);
    tree(&files)
}

const REPLACES: &str =
    "replace_path = \"history/states\"\nreplace_path = \"map/strategicregions\"\n";

fn load(root: &Path, vanilla: bool, parents: &[&str]) -> SessionWithFiles {
    let mut config = workspace_config(root);
    config.vanilla = vanilla.then(|| root.join("vanilla"));
    config.parent_roots = parents.iter().map(|parent| root.join(parent)).collect();
    Session::load(config)
}

/// `file:line CODE message` of every province diagnostic, sources and map.
fn found(root: &Path, session: &SessionWithFiles) -> Vec<String> {
    let mut found: Vec<String> = session
        .validate_all()
        .into_iter()
        .chain(session.province_diagnostics())
        .flat_map(|(path, errors)| {
            assert!(session.checked_files().any(|file| file == path));
            let file = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            errors
                .into_iter()
                .filter(|error| {
                    matches!(
                        error.code,
                        Some("CW288" | "CW289" | "CW290" | "CW291" | "CW305")
                    )
                })
                .map(move |error| {
                    format!(
                        "{file}:{} {} {}",
                        error.line,
                        error.code.unwrap_or_default(),
                        error.message
                    )
                })
        })
        .collect();
    found.sort();
    found
}

fn found_in(tmp: &TempDir) -> Vec<String> {
    found(tmp.path(), &load(tmp.path(), false, &[]))
}

/// Whether missing provinces are judged for regions and for states.
fn judged(tmp: &TempDir) -> [bool; 2] {
    let session = load(tmp.path(), false, &[]);
    let coverage = session.type_index().province_lists.coverage();
    ProvinceGroup::ALL.map(|group| coverage.known(group))
}

/// The codes alone.
fn codes(found: &[String]) -> Vec<&str> {
    found
        .iter()
        .map(|report| report.split(' ').nth(1).unwrap())
        .collect()
}

#[test]
fn a_fully_mapped_mod_reports_nothing() {
    // Province 0 is in neither, the lake and the sea province are in no state.
    let tmp = tree(&[
        (MAP, DEFINITION),
        ("mod/descriptor.mod", REPLACES),
        (REGION, &region("1 2 3")),
        ("mod/map/strategicregions/s.txt", &region("4 5")),
        (STATE, &state("1 2")),
        ("mod/history/states/b.txt", &state("5")),
        ("mod/history/states/README.txt", "not a state\n"),
        ("mod/history/states/notes.md", "# notes\n"),
    ]);
    assert_eq!(found_in(&tmp), [""; 0]);
    assert_eq!(judged(&tmp), [true; 2]);

    let lake = tree(&[
        (MAP, DEFINITION),
        ("mod/descriptor.mod", REPLACES),
        (REGION, &region("1 2 3 4 5")),
        (STATE, &state("0 1 2 4 5")),
    ]);
    assert_eq!(found_in(&lake), [""; 0]);
    assert_eq!(judged(&lake), [true; 2]);
}

#[test]
fn missing_provinces_are_grouped_on_the_map_row_of_the_first() {
    let many: String = (1..=12).map(|id| format!("{id};0;0;0;land\n")).collect();
    let tmp = lacking(&[
        (MAP, &many),
        (REGION, &region("1 3 4")),
        (STATE, &state("1 2")),
    ]);

    assert_eq!(
        found_in(&tmp),
        [
            "mod/map/definition.csv:2 CW288 Provinces in no strategic region (9): 2, 5, 6, 7, 8, ...",
            "mod/map/definition.csv:3 CW289 Land provinces in no state (10): 3, 4, 5, 6, 7, ...",
        ]
    );
}

#[test]
fn a_province_listed_twice_is_reported_at_each_entry() {
    let tmp = tree(&[
        (MAP, DEFINITION),
        ("mod/descriptor.mod", REPLACES),
        (REGION, &region("1 2 3 4 5 0 99")),
        ("mod/map/strategicregions/S-Sea.txt", &region("1 0 99")),
        (
            STATE,
            "state = {\n    provinces = {\n        1 2\n        2 5\n    }\n}\n",
        ),
        ("mod/history/states/B-Town.txt", &state("5")),
    ]);

    // The other file is named as it is spelled on disk.
    assert_eq!(
        found_in(&tmp),
        [
            "mod/history/states/B-Town.txt:3 CW290 Province 5 is listed more than once, also in history/states/a.txt",
            "mod/history/states/a.txt:3 CW290 Province 2 is listed more than once, also on line 4",
            "mod/history/states/a.txt:4 CW290 Province 2 is listed more than once, also on line 3",
            "mod/history/states/a.txt:4 CW290 Province 5 is listed more than once, also in history/states/B-Town.txt",
            "mod/map/strategicregions/S-Sea.txt:3 CW290 Province 1 is listed more than once, also in map/strategicregions/r.txt",
            "mod/map/strategicregions/r.txt:3 CW290 Province 1 is listed more than once, also in map/strategicregions/S-Sea.txt",
        ]
    );
}

#[test]
fn a_sea_province_in_a_state_is_reported_at_the_entry() {
    let tmp = tree(&[
        (MAP, DEFINITION),
        ("mod/descriptor.mod", REPLACES),
        (REGION, &region("1 2 3 4 5")),
        (STATE, &state("1 2 3 5")),
    ]);

    assert_eq!(
        found_in(&tmp),
        ["mod/history/states/a.txt:3 CW291 Sea province 3 cannot be part of a state"]
    );
}

#[test]
fn a_file_that_may_list_more_than_it_shows_keeps_its_group_quiet() {
    assert_eq!(codes(&found_in(&lacking(&[]))), ["CW288", "CW289"]);

    for (name, text) in [
        (
            "a syntax error",
            "state = {\n    provinces = {\n        1\n",
        ),
        (
            "inline_script in the list",
            &state("1 inline_script = more"),
        ),
        (
            "inline_script in the state",
            "state = {\n    inline_script = more\n    provinces = { 1 }\n}\n",
        ),
        (
            "inline_script beside the state",
            "state = { provinces = { 1 } }\ninline_script = more\n",
        ),
        ("a parameter", &state("1 $EXTRA$")),
        ("a conditional", &state("1 [[X] 2 ]")),
        ("a variable", &state("1 @two")),
        ("a nested block", &state("1 { 2 }")),
        ("an assignment", &state("1 2 = 3")),
        (
            "two lists",
            "state = {\n    provinces = { 1 }\n    provinces = { 2 }\n}\n",
        ),
    ] {
        let found = found_in(&lacking(&[(STATE, text)]));
        assert_eq!(codes(&found), ["CW288"], "{name}: {found:?}");
    }

    let oversized = lacking(&[]);
    std::fs::File::options()
        .write(true)
        .open(oversized.path().join(STATE))
        .unwrap()
        .set_len(ScanBudget::default().max_file_size + 1)
        .unwrap();
    assert_eq!(codes(&found_in(&oversized)), ["CW288"]);
}

#[test]
fn a_file_that_is_not_loaded_keeps_its_group_quiet() {
    let tmp = lacking(&[("mod/history/states/b.txt", &state("2"))]);
    let mut config = workspace_config(tmp.path());
    let ignored = ["**/b.txt".to_string()];
    config.ignore_files = &ignored;
    let session = Session::load(config);
    assert_eq!(codes(&found(tmp.path(), &session)), ["CW288"]);

    let nested = lacking(&[("mod/history/states/more/b.txt", &state("2"))]);
    assert_eq!(codes(&found_in(&nested)), ["CW288"]);
}

#[cfg(unix)]
#[test]
fn a_linked_file_keeps_its_group_quiet() {
    // Discovery skips links, so what the link holds is unknown.
    let tmp = lacking(&[("elsewhere/b.txt", &state("2 5"))]);
    std::os::unix::fs::symlink(
        tmp.path().join("elsewhere/b.txt"),
        tmp.path().join("mod/history/states/b.txt"),
    )
    .unwrap();

    assert_eq!(codes(&found_in(&tmp)), ["CW288"]);
}

#[test]
fn a_group_with_no_file_in_effect_is_not_judged() {
    let tmp = tree(&[
        (MAP, DEFINITION),
        ("mod/descriptor.mod", REPLACES),
        (REGION, &region("1 3 4")),
    ]);

    assert_eq!(codes(&found_in(&tmp)), ["CW288"]);
}

#[test]
fn a_mod_that_keeps_base_game_files_needs_the_base_game() {
    let tmp = tree(&[
        (MAP, DEFINITION),
        ("vanilla/map/strategicregions/base.txt", &region("1 3 4")),
        ("vanilla/history/states/base.txt", &state("1")),
        ("mod/map/strategicregions/r.txt", &region("5")),
        ("mod/history/states/a.txt", &state("5")),
    ]);

    assert_eq!(found_in(&tmp), [""; 0]);
    assert_eq!(
        found(tmp.path(), &load(tmp.path(), true, &[])),
        [
            "mod/map/definition.csv:3 CW288 Provinces in no strategic region (1): 2",
            "mod/map/definition.csv:3 CW289 Land provinces in no state (1): 2",
        ]
    );
}

#[test]
fn replace_path_and_a_same_path_override_hide_base_game_files() {
    let mapped = [
        (MAP, DEFINITION),
        (
            "vanilla/map/strategicregions/base.txt",
            &region("1 2 3 4 5"),
        ),
        ("vanilla/history/states/base.txt", &state("1 2 5")),
    ];
    let load = |extra: &[(&str, &str)]| {
        let mut files = mapped.to_vec();
        files.extend_from_slice(extra);
        let tmp = tree(&files);
        found(tmp.path(), &load(tmp.path(), true, &[]))
    };

    assert_eq!(load(&[]), [""; 0]);
    // The override takes the base file's place, so nothing is listed twice.
    assert_eq!(
        load(&[("mod/history/states/BASE.txt", &state("1 5"))]),
        ["mod/map/definition.csv:3 CW289 Land provinces in no state (1): 2"]
    );
    // Replacing the folder hides the base file under any name.
    assert_eq!(
        load(&[
            ("mod/descriptor.mod", "replace_path = \"history/states\"\n"),
            ("mod/history/states/a.txt", &state("1 5")),
        ]),
        ["mod/map/definition.csv:3 CW289 Land provinces in no state (1): 2"]
    );
    // A file under another name adds to the base game's, so it lists them twice.
    assert_eq!(
        load(&[("mod/history/states/a.txt", &state("1"))]),
        [
            "mod/history/states/a.txt:3 CW290 Province 1 is listed more than once, also in history/states/base.txt"
        ]
    );
}

#[test]
fn parent_mod_files_count() {
    let tmp = tree(&[
        (MAP, DEFINITION),
        ("parent/descriptor.mod", REPLACES),
        ("parent/map/strategicregions/p.txt", &region("1 3 4")),
        ("parent/history/states/p.txt", &state("1")),
        ("mod/map/strategicregions/r.txt", &region("2 5")),
        ("mod/history/states/a.txt", &state("5")),
    ]);

    assert_eq!(
        found(tmp.path(), &load(tmp.path(), false, &["parent"])),
        ["mod/map/definition.csv:3 CW289 Land provinces in no state (1): 2"]
    );
}

#[test]
fn without_its_own_map_a_mod_answers_for_what_its_override_dropped() {
    let base = [
        ("vanilla/map/definition.csv", DEFINITION),
        ("vanilla/map/strategicregions/base.txt", &region("1 2 3 4")),
        ("vanilla/history/states/base.txt", &state("1 2")),
        ("vanilla/history/states/other.txt", &state("3")),
    ];
    let load = |extra: &[(&str, &str)]| {
        let mut files = base.to_vec();
        files.extend_from_slice(extra);
        let tmp = tree(&files);
        found(tmp.path(), &load(tmp.path(), true, &[]))
    };

    // Province 5 is in nothing, but no workspace file put it there.
    assert_eq!(load(&[("mod/common/x.txt", "")]), [""; 0]);
    assert_eq!(load(&[("mod/history/states/a.txt", &state("5"))]), [""; 0]);
    assert_eq!(
        load(&[("mod/history/states/base.txt", &state("1"))]),
        ["mod/history/states/base.txt:2 CW289 Land provinces in no state (1): 2"]
    );
    assert_eq!(
        load(&[("mod/map/strategicregions/base.txt", &region("1 3"))]),
        ["mod/map/strategicregions/base.txt:2 CW288 Provinces in no strategic region (2): 2, 4"]
    );
    // Moved to another file, so not dropped.
    assert_eq!(
        load(&[
            ("mod/history/states/base.txt", &state("1")),
            ("mod/history/states/a.txt", &state("2")),
        ]),
        [""; 0]
    );
}

#[test]
fn the_base_game_as_the_workspace_is_complete_on_its_own() {
    let region = region("1 3 4 5");
    let state = state("1 2 5");
    let mut files = vec![
        (MAP, DEFINITION),
        (REGION, region.as_str()),
        (STATE, state.as_str()),
    ];
    // Without its marker the folder is a mod that keeps the base game's files.
    assert_eq!(found_in(&tree(&files)), [""; 0]);

    files.push(("mod/launcher-settings.json", "{}"));
    assert_eq!(
        found_in(&tree(&files)),
        ["mod/map/definition.csv:3 CW288 Provinces in no strategic region (1): 2"]
    );
}

#[test]
fn a_multi_mod_workspace_is_not_judged() {
    let tmp = tree(&[
        ("mod/mod/a.mod", "name = \"a\"\npath = \"mod/a\"\n"),
        ("mod/mod/a/map/definition.csv", DEFINITION),
        ("mod/mod/a/map/strategicregions/r.txt", &region("1 1")),
    ]);

    assert_eq!(found_in(&tmp), [""; 0]);
}

/// A mod in which state 1 has provinces 1 and 2, and state 2 has province 5.
fn two_states(extra: &[(&str, &str)]) -> TempDir {
    let region = region("1 2 3 4 5");
    let mut files = vec![
        (MAP, DEFINITION),
        ("mod/descriptor.mod", REPLACES),
        (REGION, region.as_str()),
        (
            STATE,
            "state = {\n    manpower = 2\n    id = 1\n    provinces = { 1 2 }\n}\n",
        ),
        (
            "mod/history/states/b.txt",
            "state = {\n    id = 2\n    provinces = { 5 }\n}\n",
        ),
    ];
    files.retain(|(path, _)| !extra.iter().any(|(other, _)| other == path));
    files.extend_from_slice(extra);
    tree(&files)
}

/// What is reported when `common/x.txt` of [`two_states`] holds `script`, without the file name.
fn found_in_script(script: &str) -> Vec<String> {
    let mut found = found_in(&two_states(&[("mod/common/x.txt", script)]));
    for report in &mut found {
        *report = report.replace("mod/common/x.txt:", "");
    }
    found
}

#[test]
fn a_province_in_the_block_of_another_state_is_reported() {
    let tmp = two_states(&[(
        "mod/common/x.txt",
        "a = {
    1 = {
        add_building_construction = { type = bunker level = 1 province = 5 }
        set_building_level = {
            type = bunker
            level = 1
            province = {
                id = 1
                id = 5
            }
        }
        add_province_modifier = { static_modifiers = { m } province = { id = 5 } }
        remove_province_modifier = { static_modifiers = { m } province = { id = 5 } }
        create_unit = { division = \"x\" prioritize_location = 5 owner = GER }
        any_province_building_level = { province = { id = 5 } building = bunker level > 0 }
        free_building_slots = { building = bunker size > 0 province = 5 }
    }
    2 = {
        add_building_construction = { type = bunker level = 1 province = 5 }
        add_building_construction = { type = bunker level = 1 province = 2 }
    }
}
",
    )]);

    assert_eq!(
        found_in(&tmp),
        [
            "mod/common/x.txt:12 CW305 Province 5 is in state 2, not in state 1",
            "mod/common/x.txt:13 CW305 Province 5 is in state 2, not in state 1",
            "mod/common/x.txt:14 CW305 Province 5 is in state 2, not in state 1",
            "mod/common/x.txt:15 CW305 Province 5 is in state 2, not in state 1",
            "mod/common/x.txt:16 CW305 Province 5 is in state 2, not in state 1",
            "mod/common/x.txt:20 CW305 Province 2 is in state 1, not in state 2",
            "mod/common/x.txt:3 CW305 Province 5 is in state 2, not in state 1",
            "mod/common/x.txt:9 CW305 Province 5 is in state 2, not in state 1",
        ]
    );
}

#[test]
fn the_state_stays_in_scope_through_conditions_and_random_effects() {
    let build = "add_building_construction = { type = bunker level = 1 province = 5 }";
    for around in [
        "if = { limit = { always = yes } @ }",
        "if = { limit = { OR = { NOT = { AND = { @ } } } } }",
        "else_if = { @ }",
        "else = { @ }",
        "random = { chance = 5 @ }",
        // The weight 2 is no state, and neither is one that is a variable or a fraction.
        "random_list = { 2 = { @ } }",
        "random_list = { 0.5 = { @ } }",
        "random_list = { var:chance = { @ } }",
        "hidden_effect = { effect_tooltip = { @ } }",
        "hidden_trigger = { custom_trigger_tooltip = { tooltip = x @ } }",
        "while_loop_effect = { for_loop_effect = { @ } }",
    ] {
        let script = format!("a = {{ 1 = {{ {} }} }}\n", around.replace('@', build));
        assert_eq!(
            found_in_script(&script),
            ["1 CW305 Province 5 is in state 2, not in state 1"],
            "{around}"
        );
    }
}

#[test]
fn an_unknown_state_or_province_is_not_judged() {
    let build = "add_building_construction = { type = bunker level = 1 province = 5 }";
    for script in [
        // Not in the block of a state, or behind another scope.
        "a = { @ }",
        "a = { 1 = { OWNER = { @ } } }",
        "a = { 1 = { PREV = { @ } } }",
        "a = { 1 = { every_neighbor_state = { @ } } }",
        "a = { 1 = { capital_scope = { if = { limit = { always = yes } @ } } } }",
        // No such state.
        "a = { 9 = { @ } }",
        "a = { 1 = { 9 = { @ } } }",
        // These take a province in place of the state.
        "a = { 1 = { damage_building = { type = bunker damage = 1 province = 5 } } }",
        "a = { 1 = { remove_building = { type = bunker level = 1 province = 5 } } }",
        // Other fields, and provinces that are not a number, not on the map or number 0.
        "a = { 1 = { add_building_construction = { type = bunker level = 5 } } }",
        "a = { 1 = { add_building_construction = { type = bunker province = var:x } } }",
        "a = { 1 = { add_building_construction = { type = bunker province > 5 } } }",
        "a = { 1 = { add_building_construction = { type = bunker province = 99 } } }",
        "a = { 1 = { add_building_construction = { type = bunker province = -5 } } }",
        "a = { 1 = { add_building_construction = { type = bunker province = 0 } } }",
        "a = { 1 = { set_building_level = { type = bunker province = { level = 5 } } } }",
    ] {
        let script = script.replace('@', build);
        assert_eq!(found_in_script(&script), [""; 0], "{script}");
    }
}

#[test]
fn a_province_that_two_states_list_is_only_reported_there() {
    // Province 4 is a lake, which may be in a state.
    let tmp = two_states(&[
        (STATE, "state = { id = 1 provinces = { 1 2 4 } }\n"),
        (
            "mod/history/states/b.txt",
            "state = { id = 2 provinces = { 5 4 } }\n",
        ),
        (
            "mod/common/x.txt",
            "a = { 1 = { create_unit = { prioritize_location = 4 } } }\n",
        ),
    ]);

    assert_eq!(codes(&found_in(&tmp)), ["CW290", "CW290"]);
}

#[test]
fn a_sea_province_or_lake_in_the_block_of_a_state_is_reported() {
    assert_eq!(
        found_in_script(
            "a = {
    1 = { create_unit = { division = \"x\" prioritize_location = 3 } }
    1 = { create_unit = { division = \"x\" prioritize_location = 4 } }
}
"
        ),
        [
            "2 CW305 Province 3 is a sea province, not in state 1",
            "3 CW305 Province 4 is a lake, not in state 1",
        ]
    );
}

#[test]
fn the_history_of_a_state_names_only_its_own_provinces() {
    let tmp = two_states(&[(
        STATE,
        "state = {
    id = 1
    history = {
        owner = GER
        victory_points = { 1 5 }
        victory_points = { 5 1 }
        buildings = {
            bunker = 5
            1 = { bunker = 5 }
            5 = { bunker = 1 }
            2 = {
                bunker = {
                    level = 1
                    allowed = { free_building_slots = { building = bunker size > 0 province = 5 } }
                }
            }
        }
        2003.3.20 = {
            add_building_construction = { type = bunker level = 1 province = 5 }
        }
    }
    provinces = { 1 2 }
}
",
    )]);

    assert_eq!(
        found_in(&tmp),
        [
            "mod/history/states/a.txt:10 CW305 Province 5 is in state 2, not in state 1",
            "mod/history/states/a.txt:19 CW305 Province 5 is in state 2, not in state 1",
            "mod/history/states/a.txt:6 CW305 Province 5 is in state 2, not in state 1",
        ]
    );
}

#[test]
fn the_number_of_the_province_is_underlined() {
    let script = "a = {
    1 = { create_unit = { prioritize_location = 12 } }
}
";
    let state = "state = {
    id = 1
    history = {
        victory_points = { 12 1 }
        buildings = { 12 = { bunker = 1 } }
    }
    provinces = { 1 }
}
";
    let tmp = two_states(&[
        ("mod/common/x.txt", script),
        (STATE, state),
        (
            "mod/history/states/b.txt",
            "state = { id = 2 provinces = { 12 } }\n",
        ),
        (MAP, "0;0;0;0;sea\n1;0;0;0;land\n12;0;0;0;land\n"),
        (REGION, &region("1 12")),
    ]);

    let mut underlined = Vec::new();
    for (path, errors) in load(tmp.path(), false, &[]).validate_all() {
        let text = std::fs::read_to_string(&path).unwrap();
        for error in errors.iter().filter(|error| error.code == Some("CW305")) {
            let line = text.lines().nth(error.line as usize - 1).unwrap();
            let (end_line, end) = error.end.unwrap();
            assert_eq!(end_line, error.line);
            underlined.push(line.split_at(usize::from(error.col)).1.to_string());
            assert_eq!(end - error.col, 2, "{line}");
        }
    }
    underlined.sort();
    assert_eq!(underlined, ["12 1 }", "12 = { bunker = 1 } }", "12 } }"]);
}

#[test]
fn a_script_is_not_judged_until_every_state_is_known() {
    let script = "a = { 1 = { create_unit = { prioritize_location = 5 } } }\n";
    let with = |extra: &[(&str, &str)]| {
        let mut files = vec![("mod/common/x.txt", script)];
        files.extend_from_slice(extra);
        codes(&found_in(&two_states(&files)))
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };

    assert_eq!(with(&[]), ["CW305"]);
    // The base game's states count here too, and it is not loaded.
    let regions = "replace_path = \"map/strategicregions\"\n";
    assert_eq!(with(&[("mod/descriptor.mod", regions)]), [""; 0]);
    let broken = ("mod/history/states/c.txt", "state = { id = 3\n");
    assert_eq!(with(&[broken]), [""; 0]);
    let two = "state = { id = 2 provinces = { 5 } }\nstate = { id = 3 provinces = { } }\n";
    assert_eq!(with(&[("mod/history/states/b.txt", two)]), [""; 0]);
}
