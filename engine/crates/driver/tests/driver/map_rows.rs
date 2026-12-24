//! HOI4 `map/railways.txt` and `map/supply_nodes.txt`.

use std::path::Path;

use cwtools_driver::{Session, SessionWithFiles};
use cwtools_game::constants::Game;
use cwtools_test_support::write_tree;
use tempfile::TempDir;

use crate::common::{session_config, workspace_config};

const RULES: &str = r#"
types = {
    type[strategic_region] = {
        path = "game/map/strategicregions"
    }
}
strategic_region = {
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

const RAILWAYS: &str = "mod/map/railways.txt";
const NODES: &str = "mod/map/supply_nodes.txt";
const MAP: &str = "mod/map/definition.csv";

/// `(file name, line, start column, end column, code)`.
type Report = (String, u32, u16, u16, String);

fn definition(ids: &[u32]) -> String {
    ids.iter()
        .map(|id| format!("{id};0;0;0;land;false;plains;1\r\n"))
        .collect()
}

/// `rules/` and the `files`.
fn workspace(files: &[(&str, &str)]) -> TempDir {
    let mut all = vec![
        ("rules/provinces.cwt", RULES),
        ("rules/folders.cwt", "common\nmap\n"),
    ];
    all.extend_from_slice(files);
    write_tree(&all)
}

fn load(root: &Path, vanilla: bool) -> SessionWithFiles {
    let mut config = workspace_config(root);
    config.vanilla = vanilla.then(|| root.join("vanilla"));
    Session::load(config)
}

fn reports(session: &SessionWithFiles) -> Vec<Report> {
    let mut reports: Vec<_> = session
        .validate_all()
        .into_iter()
        .flat_map(|(path, errors)| {
            let file = path.file_name().unwrap().to_string_lossy().into_owned();
            errors.into_iter().map(move |error| {
                let (end_line, end_col) = error.end.expect("every row report marks a token");
                assert_eq!(end_line, error.line, "{}", error.message);
                let code = error.code.unwrap_or_default().to_string();
                (file.clone(), error.line, error.col, end_col, code)
            })
        })
        .collect();
    reports.sort();
    reports
}

fn expected(file: &str, rows: &[(u32, u16, u16, &str)]) -> Vec<Report> {
    rows.iter()
        .map(|&(line, start, end, code)| (file.to_string(), line, start, end, code.to_string()))
        .collect()
}

#[test]
fn each_bad_railway_row_is_reported_on_its_token() {
    let railways = [
        "# level count provinces",
        "1 4 1 2 3 4",
        "",
        "1 2 1 2 # inline",
        "\t2   2\t1 2   ",
        "1 2 1 2#tight",
        "x 1 1",
        "1 two 1 2",
        "1 2 1 abc",
        "1 3 1 2",
        "1 2 1 2 9 abc",
        "1 3 1 9 0",
        "1",
        "1 2 -3 1.5",
        "1 1 \"2\"",
        "1 1 4 = 5",
        "1 1 { 1 }",
        "1 1 {",
        "1 1 9",
        "}",
    ]
    .join("\r\n");
    let tmp = workspace(&[(MAP, &definition(&[1, 2, 3, 4])), (RAILWAYS, &railways)]);

    assert_eq!(
        reports(&load(tmp.path(), false)),
        expected(
            "railways.txt",
            &[
                (7, 0, 1, "CW293"),
                (8, 2, 5, "CW293"),
                (9, 6, 9, "CW293"),
                (10, 2, 3, "CW294"),
                (12, 6, 7, "CW295"),
                (13, 0, 1, "CW293"),
                (14, 4, 6, "CW293"),
                (14, 7, 10, "CW293"),
                (15, 4, 7, "CW293"),
                (16, 4, 9, "CW293"),
                // A block takes the word before it as its key, and one that runs on is
                // marked at its first character only.
                (17, 2, 9, "CW293"),
                (18, 2, 3, "CW293"),
            ]
        )
    );
}

#[test]
fn each_bad_supply_node_row_is_reported_on_its_token() {
    let nodes = [
        "\u{feff}1 1",
        "# whole line",
        "1 2 # inline",
        "1 9",
        "1",
        "1 x",
        "1 3 9 x",
        "abc 4",
        "1 0",
    ]
    .join("\r\n");
    let tmp = workspace(&[(MAP, &definition(&[1, 2, 3, 4])), (NODES, &nodes)]);

    assert_eq!(
        reports(&load(tmp.path(), false)),
        expected(
            "supply_nodes.txt",
            &[
                (4, 2, 3, "CW295"),
                (5, 0, 1, "CW293"),
                (6, 2, 3, "CW293"),
                (8, 0, 3, "CW293"),
            ]
        )
    );
}

#[test]
fn messages_name_what_is_wrong() {
    let tmp = workspace(&[(MAP, &definition(&[1])), (RAILWAYS, "1 3 1 9\r\n1 x\r\n")]);

    let mut messages: Vec<String> = load(tmp.path(), false)
        .validate_all()
        .into_iter()
        .flat_map(|(_, errors)| errors)
        .map(|error| error.message)
        .collect();
    messages.sort();

    assert_eq!(
        messages,
        [
            "Malformed row: expected a province count",
            "Province 9 is not in map/definition.csv",
            "Railway declares 3 provinces but lists 2",
        ]
    );
}

#[test]
fn without_a_map_only_the_rows_themselves_are_checked() {
    let tmp = workspace(&[(RAILWAYS, "1 3 9 8\r\n1 1 x\r\n"), (NODES, "1 9\r\n1\r\n")]);

    let session = load(tmp.path(), false);

    assert!(session.type_index().provinces.is_none());
    let found: Vec<_> = reports(&session)
        .into_iter()
        .map(|(file, line, _, _, code)| (file, line, code))
        .collect();
    let report = |file: &str, line, code: &str| (file.to_string(), line, code.to_string());
    assert_eq!(
        found,
        [
            report("railways.txt", 1, "CW294"),
            report("railways.txt", 2, "CW293"),
            report("supply_nodes.txt", 2, "CW293"),
        ]
    );
}

#[test]
fn the_mods_own_definition_replaces_the_base_games() {
    let base = definition(&[1, 2]);
    let nodes = "1 2\r\n1 3\r\n";
    let unknown_lines = |session: &SessionWithFiles| -> Vec<u32> {
        reports(session)
            .into_iter()
            .map(|(_, line, ..)| line)
            .collect()
    };

    let only_base = workspace(&[("vanilla/map/definition.csv", &base), (NODES, nodes)]);
    assert_eq!(unknown_lines(&load(only_base.path(), true)), [2]);

    let own = workspace(&[
        ("vanilla/map/definition.csv", &base),
        (MAP, &definition(&[1, 3])),
        (NODES, nodes),
    ]);
    assert_eq!(unknown_lines(&load(own.path(), true)), [1]);
}

#[test]
fn only_the_two_row_files_of_hoi4_are_read_as_rows() {
    let bad = "1 x\r\n";
    let elsewhere = workspace(&[
        ("mod/map/adjacency_rules.txt", bad),
        ("mod/common/railways.txt", bad),
        ("mod/map/strategicregions/railways.txt", bad),
    ]);
    assert_eq!(reports(&load(elsewhere.path(), false)), []);

    let cased = workspace(&[("mod/map/Railways.txt", bad)]);
    assert_eq!(reports(&load(cased.path(), false)).len(), 1);

    let other_game = workspace(&[(RAILWAYS, bad), (NODES, bad)]);
    let root = other_game.path();
    let session = Session::load(session_config(
        Game::Stellaris,
        root.join("rules"),
        root.join("mod"),
    ));
    assert_eq!(session.validate_all().len(), 2);
    assert!(
        session
            .validate_all()
            .iter()
            .all(|(_, errors)| errors.is_empty())
    );
}

#[test]
fn an_ignored_row_file_is_not_reported() {
    let tmp = workspace(&[(RAILWAYS, "1 x\r\n"), (NODES, "1 x\r\n")]);
    let ignored = ["**/railways.txt".to_string()];
    let mut config = workspace_config(tmp.path());
    config.ignore_files = &ignored;

    let found = reports(&Session::load(config));

    assert_eq!(found, expected("supply_nodes.txt", &[(1, 2, 3, "CW293")]));
}
