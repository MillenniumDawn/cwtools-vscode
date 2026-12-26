//! HOI4 provinces left out of, or listed twice by, strategic regions and states, and those a
//! script names in the block of another state, in the editor.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use cwtools_driver::{RulesInput, Session, SessionConfig};
use cwtools_game::constants::Game;
use serde_json::{Value, json};

use crate::common::{
    ServerBuilder, TestServer, diagnostics_of, path_uri, poll_until, wait_for_scan_release,
    watched_changes, watched_created, watched_deleted,
};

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

const MAP: &str = "map/definition.csv";
const REGION: &str = "map/strategicregions/r.txt";
const STATE_A: &str = "history/states/a.txt";
const STATE_B: &str = "history/states/b.txt";
const SCRIPT: &str = "common/x.txt";
const UNITS: &str = "common/y.txt";

/// Rows 1 to 6 hold provinces 0 to 5: 3 is sea, 4 a lake, the rest land.
const DEFINITION: &str = "0;0;0;0;sea\n1;0;0;0;land\n2;0;0;0;land\n\
                          3;0;0;0;sea\n4;0;0;0;lake\n5;0;0;0;land\n";
const REPLACES: &str =
    "replace_path = \"history/states\"\nreplace_path = \"map/strategicregions\"\n";

fn region(ids: &str) -> String {
    format!("strategic_region = {{\n    provinces = {{\n        {ids}\n    }}\n}}\n")
}

fn state(ids: &str) -> String {
    format!("state = {{\n    provinces = {{\n        {ids}\n    }}\n}}\n")
}

fn state_with_id(id: u32, ids: &str) -> String {
    format!("state = {{ id = {id} provinces = {{ {ids} }} }}\n")
}

fn builder() -> ServerBuilder {
    TestServer::builder()
        .rules(RULES)
        .rules_file("folders.cwt", "common\nmap\nhistory\n")
}

/// A mod that maps every province and needs no base game.
fn mapped() -> ServerBuilder {
    builder()
        .file("descriptor.mod", REPLACES)
        .file(MAP, DEFINITION)
        .file(REGION, region("1 2 3 4 5"))
        .file(STATE_A, state("1 2"))
        .file(STATE_B, state("5"))
}

/// Read until the last publish of each file has exactly its codes, in any order.
fn wait_for(server: &mut TestServer, wanted: &[(&str, &[&str])]) -> Vec<Vec<Value>> {
    let mut found: Vec<Option<Vec<Value>>> = vec![None; wanted.len()];
    server.read_until(&format!("publishes of {wanted:?}"), |frame| {
        if frame["method"] != "textDocument/publishDiagnostics" {
            return false;
        }
        let uri = frame["params"]["uri"].as_str().unwrap_or_default();
        for ((rel, codes), found) in wanted.iter().zip(&mut found) {
            if uri.ends_with(rel) {
                let diagnostics = diagnostics_of(frame);
                *found = diagnostics
                    .iter()
                    .filter_map(|diagnostic| diagnostic["code"].as_str())
                    .eq(codes.iter().copied())
                    .then(|| diagnostics.to_vec());
            }
        }
        found.iter().all(Option::is_some)
    });
    found.into_iter().flatten().collect()
}

/// Run the initial scan and return `(uri, code, line, message)` of every province report.
fn scan_reports(server: &mut TestServer) -> Vec<(String, String, u64, String)> {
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
            let code = diagnostic["code"].as_str().unwrap_or_default();
            if matches!(code, "CW288" | "CW289" | "CW290" | "CW291" | "CW305") {
                reports.push((
                    uri.clone(),
                    code.to_string(),
                    diagnostic["range"]["start"]["line"].as_u64().unwrap(),
                    diagnostic["message"].as_str().unwrap().to_string(),
                ));
            }
        }
    }
    reports.sort();
    reports
}

#[test]
fn test_editing_an_open_file_adds_and_clears_the_report_on_the_map() {
    let mut server = mapped().spawn_scanned();

    server.open(REGION, &region("1 2 3 4 5"));
    server.change(REGION, 2, &region("1 3 4 5"));
    let found = wait_for(&mut server, &[(MAP, &["CW288"])]);
    assert_eq!(
        found[0][0]["message"],
        "Provinces in no strategic region (1): 2"
    );
    assert_eq!(found[0][0]["range"]["start"]["line"], 2);
    server.change(REGION, 3, &region("1 2 3 4 5"));
    wait_for(&mut server, &[(MAP, &[])]);

    server.open(STATE_B, &state("5"));
    server.change(STATE_B, 2, &state(""));
    wait_for(&mut server, &[(MAP, &["CW289"])]);
    // Closing drops the edit, and the file on disk lists the province.
    server.close(STATE_B);
    wait_for(&mut server, &[(MAP, &[])]);
    server.stop();
}

#[test]
fn test_a_closed_file_that_changes_comes_or_goes_rechecks_the_map() {
    let mut server = mapped().spawn_scanned();
    let region_uri = server.uri(REGION);
    let state_uri = server.uri(STATE_B);

    server.write_file(REGION, region("1 3 4 5"));
    server.send(&watched_changes(std::slice::from_ref(&region_uri)));
    wait_for(&mut server, &[(MAP, &["CW288"])]);
    server.write_file(REGION, region("1 2 3 4 5"));
    server.send(&watched_changes(std::slice::from_ref(&region_uri)));
    wait_for(&mut server, &[(MAP, &[])]);

    std::fs::remove_file(server.path(STATE_B)).unwrap();
    server.send(&watched_deleted(std::slice::from_ref(&state_uri)));
    wait_for(&mut server, &[(MAP, &["CW289"])]);
    server.write_file(STATE_B, state("5"));
    server.send(&watched_created(std::slice::from_ref(&state_uri)));
    wait_for(&mut server, &[(MAP, &[])]);
    server.stop();
}

#[test]
fn test_a_duplicate_shows_and_clears_in_both_open_files() {
    let mut server = mapped().spawn_scanned();

    server.open(STATE_A, &state("1 2"));
    server.open(STATE_B, &state("5"));
    wait_for(&mut server, &[(STATE_A, &[]), (STATE_B, &[])]);
    server.change(STATE_B, 2, &state("5 1"));
    let found = wait_for(&mut server, &[(STATE_A, &["CW290"]), (STATE_B, &["CW290"])]);
    assert_eq!(
        found[0][0]["message"],
        "Province 1 is listed more than once, also in history/states/b.txt"
    );
    server.change(STATE_B, 3, &state("5"));
    wait_for(&mut server, &[(STATE_A, &[]), (STATE_B, &[])]);
    server.stop();
}

#[test]
fn test_an_open_script_follows_the_provinces_of_the_states() {
    let mut server = mapped()
        .file(STATE_A, state_with_id(1, "1 2"))
        .file(STATE_B, state_with_id(2, "5"))
        .spawn_scanned();

    server.open(
        SCRIPT,
        "a = { 1 = { add_building_construction = { province = 5 } } }\n",
    );
    server.open(
        UNITS,
        "a = { 1 = { create_unit = { prioritize_location = 5 } } }\n",
    );
    let wrong: [(&str, &[&str]); 2] = [(SCRIPT, &["CW305"]), (UNITS, &["CW305"])];
    let right: [(&str, &[&str]); 2] = [(SCRIPT, &[]), (UNITS, &[])];
    let found = wait_for(&mut server, &wrong);
    assert_eq!(
        found[0][0]["message"],
        "Province 5 is in state 2, not in state 1"
    );

    server.open(STATE_B, &state_with_id(2, "5"));
    server.change(STATE_B, 2, &state_with_id(1, "5"));
    wait_for(&mut server, &right);
    server.change(STATE_B, 3, &state_with_id(2, "5"));
    wait_for(&mut server, &wrong);

    server.close(STATE_B);
    let uri = server.uri(STATE_B);
    server.write_file(STATE_B, state_with_id(1, "5"));
    server.send(&watched_changes(std::slice::from_ref(&uri)));
    wait_for(&mut server, &right);
    server.stop();
}

#[test]
fn test_removing_an_override_brings_the_base_game_file_back() {
    let mut server = builder()
        .vanilla_file("history/states/base.txt", state("1 2 5"))
        .vanilla_file("map/strategicregions/base.txt", region("1 2 3 4 5"))
        .file(MAP, DEFINITION)
        .file("history/states/base.txt", state("1 5"))
        .spawn();
    let reports = scan_reports(&mut server);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].1, "CW289");

    let uri = server.uri("history/states/base.txt");
    std::fs::remove_file(server.path("history/states/base.txt")).unwrap();
    server.send(&watched_deleted(std::slice::from_ref(&uri)));
    wait_for(&mut server, &[(MAP, &[])]);
    server.stop();
}

#[test]
fn test_an_override_that_drops_a_province_of_the_base_games_map() {
    let override_of = "history/states/base.txt";
    let mut server = builder()
        .vanilla_file(MAP, DEFINITION)
        .vanilla_file(override_of, state("1 2 5"))
        .vanilla_file("map/strategicregions/base.txt", region("1 2 3 4 5"))
        .file(override_of, state("1 5"))
        .spawn_scanned();

    server.open(override_of, &state("1 5"));
    let found = wait_for(&mut server, &[(override_of, &["CW289"])]);
    assert_eq!(found[0][0]["message"], "Land provinces in no state (1): 2");
    server.change(override_of, 2, &state("1 2 5"));
    wait_for(&mut server, &[(override_of, &[])]);
    server.stop();
}

#[test]
fn test_an_ignored_state_file_reports_no_missing_province() {
    let mut server = mapped()
        .init_opts(json!({ "ignoreFilePatterns": ["**/b.txt"] }))
        .spawn();

    assert_eq!(scan_reports(&mut server), []);
    server.stop();
}

#[test]
fn test_a_file_open_before_the_first_scan_counts_with_its_buffer() {
    let mut server = mapped().spawn();
    server.open(REGION, &region("1 3 4 5"));
    server.initialized();

    let found = wait_for(&mut server, &[(MAP, &["CW288"])]);
    assert_eq!(
        found[0][0]["message"],
        "Provinces in no strategic region (1): 2"
    );
    server.stop();
}

#[test]
fn test_a_cancelled_reindex_clears_the_report_until_a_scan_finishes() {
    let signals = tempfile::tempdir().unwrap();
    let gate = signals.path().join("parse-hold");
    let ready = signals.path().join("parse-hold-ready");
    let cancelled = signals.path().join("cancel-ack");
    let exists = |path: &Path| {
        let until = Instant::now() + Duration::from_secs(30);
        let found = poll_until(until, Duration::from_millis(5), || {
            path.exists().then_some(())
        });
        assert!(found.is_some(), "no {}", path.display());
    };
    // A quiet pass follows every second, and is the only thing that can restore the report.
    let mut server = mapped()
        .file(REGION, region("1 3 4 5"))
        .env("CWTOOLS_PARSE_BLOCKING_HOLD_FILE", &gate)
        .env("CWTOOLS_PARSE_BLOCKING_HOLD_READY_FILE", &ready)
        .env("CWTOOLS_CANCEL_ACK_FILE", &cancelled)
        .env("CWTOOLS_REINDEX_INTERVAL_SECS", "1")
        .env("CWTOOLS_REINDEX_IDLE_SECS", "0")
        .scan_release_marker()
        .spawn();
    server.initialized();
    wait_for(&mut server, &[(MAP, &["CW288"])]);
    wait_for_scan_release(&server.scan_release_path());

    std::fs::remove_file(&ready).unwrap();
    std::fs::write(&gate, b"hold").unwrap();
    server.send_request(
        100,
        "workspace/executeCommand",
        json!({ "command": "reindexWorkspace", "arguments": [], "workDoneToken": "cancel-me" }),
    );
    exists(&ready);
    server.notify(
        "window/workDoneProgress/cancel",
        json!({ "token": "cancel-me" }),
    );
    exists(&cancelled);
    std::fs::remove_file(&gate).unwrap();

    wait_for(&mut server, &[(MAP, &[])]);
    wait_for(&mut server, &[(MAP, &["CW288"])]);
    server.stop();
}

#[test]
fn test_a_folder_that_returns_is_listed_again() {
    let mut server = mapped()
        .init_opts(json!({ "ignoreFilePatterns": ["**/hidden.txt"] }))
        .spawn_scanned();
    let folder = server.uri("history/states");
    let region_uri = server.uri(REGION);

    std::fs::remove_dir_all(server.path("history/states")).unwrap();
    server.send(&watched_deleted(std::slice::from_ref(&folder)));
    // The ignored file is on disk again, so what it lists is unknown.
    server.write_file(STATE_A, state("1"));
    server.write_file("history/states/hidden.txt", state("2 5"));
    server.send(&watched_created(std::slice::from_ref(&folder)));
    server.write_file(REGION, region("1 3 4 5"));
    server.send(&watched_changes(std::slice::from_ref(&region_uri)));

    wait_for(&mut server, &[(MAP, &["CW288"])]);
    server.stop();
}

#[test]
fn test_the_editor_reports_what_a_batch_run_does() {
    let mut server = builder()
        .file("descriptor.mod", REPLACES)
        .file(MAP, DEFINITION)
        .file(REGION, region("1 3 4 5"))
        .file(STATE_A, state_with_id(1, "1 3"))
        .file(STATE_B, state_with_id(2, "1"))
        .file(
            SCRIPT,
            "a = { 2 = { create_unit = { prioritize_location = 3 } } }\n",
        )
        .spawn();
    let editor = scan_reports(&mut server);

    let root = server.workspace();
    let session = Session::load(SessionConfig {
        game: Game::Hoi4,
        rules: RulesInput::Dir(server.rules_dir().to_path_buf()),
        directory: root.to_path_buf(),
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
    let mut batch: Vec<_> = session
        .validate_all()
        .into_iter()
        .chain(session.province_diagnostics())
        .flat_map(|(path, errors)| {
            let uri = path_uri(path);
            errors.into_iter().filter_map(move |error| {
                let code = error.code.filter(|code| {
                    matches!(*code, "CW288" | "CW289" | "CW290" | "CW291" | "CW305")
                })?;
                Some((
                    uri.clone(),
                    code.to_string(),
                    u64::from(error.line) - 1,
                    error.message,
                ))
            })
        })
        .collect();
    batch.sort();

    let codes: Vec<&str> = batch.iter().map(|report| report.1.as_str()).collect();
    assert_eq!(
        codes,
        ["CW305", "CW290", "CW291", "CW290", "CW288", "CW289"]
    );
    assert_eq!(editor, batch);
    server.stop();
}
