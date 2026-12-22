//! HOI4 provinces left out of, or listed twice by, strategic regions and states.

use std::path::Path;

use cwtools_driver::{Session, SessionWithFiles};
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
            let file = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            errors
                .into_iter()
                .filter(|error| matches!(error.code, Some("CW288" | "CW289" | "CW290" | "CW291")))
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

    let oversized = format!("{}#{}\n", state("1"), "x".repeat(2 * 1024 * 1024));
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
        ("a file over the read cap", &oversized),
    ] {
        let found = found_in(&lacking(&[(STATE, text)]));
        assert_eq!(codes(&found), ["CW288"], "{name}: {found:?}");
    }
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
