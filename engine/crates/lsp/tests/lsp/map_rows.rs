//! HOI4 `map/railways.txt` and `map/supply_nodes.txt` in the editor.

use std::collections::BTreeMap;

use cwtools_driver::{RulesInput, Session, SessionConfig};
use cwtools_game::constants::Game;
use serde_json::Value;

use crate::common::{
    ServerBuilder, TestServer, diagnostics_of, path_uri, watched_changes, watched_deleted,
};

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

const MAP: &str = "map/definition.csv";
const RAILWAYS: &str = "map/railways.txt";
const NODES: &str = "map/supply_nodes.txt";
const ONE: &str = "1;0;0;0;land\n";
const ONE_AND_TWO: &str = "1;0;0;0;land\n2;0;0;0;land\n";

/// `(uri, code, line, start column, message)`, lines from 0.
type Report = (String, String, u64, u64, String);

fn builder() -> ServerBuilder {
    TestServer::builder()
        .rules(RULES)
        .rules_file("folders.cwt", "common\nmap\n")
}

/// Read until `rel` is published with exactly `codes`.
fn wait_for(server: &mut TestServer, rel: &str, codes: &[&str]) -> Vec<Value> {
    let publish = server.read_until(&format!("{rel} published with {codes:?}"), |frame| {
        frame["method"] == "textDocument/publishDiagnostics"
            && frame["params"]["uri"]
                .as_str()
                .is_some_and(|uri| uri.ends_with(rel))
            && diagnostics_of(frame)
                .iter()
                .filter_map(|diagnostic| diagnostic["code"].as_str())
                .eq(codes.iter().copied())
    });
    diagnostics_of(&publish).to_vec()
}

/// Run the initial scan and return every report it leaves published.
fn scan_reports(server: &mut TestServer) -> Vec<Report> {
    server.initialized();
    let mut published = BTreeMap::new();
    server.read_until("the scan to finish", |frame| {
        if frame["method"] == "textDocument/publishDiagnostics" {
            let uri = frame["params"]["uri"].as_str().unwrap().to_string();
            published.insert(uri, diagnostics_of(frame).to_vec());
        }
        frame["method"] == "loadingBar" && frame["params"]["enable"] == false
    });
    let mut reports = Vec::new();
    for (uri, diagnostics) in published {
        for diagnostic in diagnostics {
            let start = &diagnostic["range"]["start"];
            reports.push((
                uri.clone(),
                diagnostic["code"].as_str().unwrap_or_default().to_string(),
                start["line"].as_u64().unwrap(),
                start["character"].as_u64().unwrap(),
                diagnostic["message"].as_str().unwrap().to_string(),
            ));
        }
    }
    reports.sort();
    reports
}

#[test]
fn test_the_editor_reports_what_a_batch_run_does() {
    let mut server = builder()
        .file(MAP, ONE_AND_TWO)
        .file(
            RAILWAYS,
            "# rows\r\n1 2 1 2\r\n\r\n1 3 1 9 # short\r\n1 x\r\n1 1 2 9 x\r\n",
        )
        .file(NODES, "1 1\r\n1 7\r\n1\r\n")
        .spawn();
    let editor = scan_reports(&mut server);

    let session = Session::load(SessionConfig {
        game: Game::Hoi4,
        rules: RulesInput::Dir(server.rules_dir().to_path_buf()),
        directory: server.workspace().to_path_buf(),
        parent_roots: Vec::new(),
        vanilla: None,
        vanilla_cache: None,
        vanilla_cache_auto: None,
        ignore_files: &[],
        ignore_dirs: &[],
        loc_languages: None,
        case_sensitive_files: false,
        on_rules_diagnostic: None,
    });
    let mut batch: Vec<Report> = session
        .validate_all()
        .into_iter()
        .flat_map(|(path, errors)| {
            let uri = path_uri(path);
            errors.into_iter().map(move |error| {
                (
                    uri.clone(),
                    error.code.unwrap_or_default().to_string(),
                    u64::from(error.line) - 1,
                    u64::from(error.col),
                    error.message,
                )
            })
        })
        .collect();
    batch.sort();

    let codes: Vec<&str> = batch.iter().map(|report| report.1.as_str()).collect();
    // Sorted by file, then code: the railways, then the supply nodes.
    assert_eq!(codes, ["CW293", "CW294", "CW295", "CW293", "CW295"]);
    assert_eq!(editor, batch);
    server.stop();
}

#[test]
fn test_an_edited_row_file_is_checked_and_its_token_marked() {
    let mut server = builder().file(MAP, ONE).spawn_scanned();

    server.open(RAILWAYS, "1 1 1\r\n");
    wait_for(&mut server, RAILWAYS, &[]);
    server.change(RAILWAYS, 2, "1 1 1\r\n1 1 4567 # new\r\n");
    let found = wait_for(&mut server, RAILWAYS, &["CW295"]);
    let range = &found[0]["range"];
    assert_eq!(range["start"]["line"], 1);
    assert_eq!(range["start"]["character"], 4);
    assert_eq!(range["end"]["line"], 1);
    assert_eq!(range["end"]["character"], 8);
    server.change(RAILWAYS, 3, "1 1 1\r\n1 1 1\r\n");
    wait_for(&mut server, RAILWAYS, &[]);
    server.stop();
}

#[test]
fn test_editing_the_province_map_rechecks_closed_and_open_row_files() {
    let mut server = builder()
        .file(MAP, ONE)
        .file(RAILWAYS, "1 1 2\n")
        .file(NODES, "1 2\n")
        .spawn();
    server.open(NODES, "1 2\n");
    server.initialized();
    let map = server.uri(MAP);

    // The open file reports the province too, and its publish may come on either side.
    let mut waiting = vec![RAILWAYS, NODES];
    server.read_until("both row files to report the province", |frame| {
        if frame["method"] == "textDocument/publishDiagnostics"
            && diagnostics_of(frame)
                .iter()
                .any(|diagnostic| diagnostic["code"] == "CW295")
        {
            let uri = frame["params"]["uri"].as_str().unwrap_or_default();
            waiting.retain(|rel| !uri.ends_with(rel));
        }
        waiting.is_empty()
    });
    server.wait_for_scan_done();

    server.write_file(MAP, ONE_AND_TWO);
    server.send(&watched_changes(std::slice::from_ref(&map)));
    let mut waiting = vec![RAILWAYS, NODES];
    server.read_until("both row files to clear", |frame| {
        if frame["method"] == "textDocument/publishDiagnostics" && diagnostics_of(frame).is_empty()
        {
            let uri = frame["params"]["uri"].as_str().unwrap_or_default();
            waiting.retain(|rel| !uri.ends_with(rel));
        }
        waiting.is_empty()
    });

    // Without a map no province is unknown.
    server.write_file(MAP, ONE);
    server.send(&watched_changes(std::slice::from_ref(&map)));
    wait_for(&mut server, NODES, &["CW295"]);
    std::fs::remove_file(server.path(MAP)).unwrap();
    server.send(&watched_deleted(std::slice::from_ref(&map)));
    wait_for(&mut server, NODES, &[]);
    server.stop();
}

#[test]
fn test_inline_directives_and_ignore_settings_hide_row_reports() {
    let mut server = builder()
        .init_opts(serde_json::json!({ "ignoreFilePatterns": ["**/supply_nodes.txt"] }))
        .file(MAP, ONE)
        .file(
            RAILWAYS,
            "1 1 9 # cwtools-ignore CW295\n1 1 1\n1 1 1\n1 x\n",
        )
        .file(NODES, "1 x\n")
        .spawn();

    let found: Vec<_> = scan_reports(&mut server)
        .into_iter()
        .map(|(uri, code, line, ..)| (uri.ends_with(RAILWAYS), code, line))
        .collect();

    assert_eq!(found, [(true, "CW293".to_string(), 3)]);
    server.stop();
}
