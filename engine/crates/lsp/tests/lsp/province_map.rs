//! `map/definition.csv` as the source of `enum[provinces]` in the editor.

use crate::common::{
    ServerBuilder, TestServer, diagnostics_of, watched_changes, watched_created, watched_deleted,
};

const RULES: &str = r#"
types = {
    type[thing] = {
        path = "game/common/things"
    }
}
thing = {
    ## cardinality = 0..inf
    province = enum[provinces]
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
const THING: &str = "common/things/a.txt";
const ONE: &str = "1;0;0;0;land\n";
const ONE_AND_TWO: &str = "1;0;0;0;land\n2;0;0;0;sea\n";

fn builder() -> ServerBuilder {
    TestServer::builder()
        .rules(RULES)
        .rules_file("folders.cwt", "common\nmap\n")
        .file(THING, "t = {\n    province = 2\n}\n")
}

/// Read on until the thing file is published with exactly `codes`.
fn wait_for_codes(server: &mut TestServer, codes: &[&str]) {
    server.read_until(&format!("{THING} published with {codes:?}"), |frame| {
        frame["method"] == "textDocument/publishDiagnostics"
            && frame["params"]["uri"]
                .as_str()
                .is_some_and(|uri| uri.ends_with(THING))
            && diagnostics_of(frame)
                .iter()
                .filter_map(|diagnostic| diagnostic["code"].as_str())
                .eq(codes.iter().copied())
    });
}

#[test]
fn test_editing_the_province_map_rechecks_a_closed_file() {
    let mut server = builder().file(MAP, ONE).spawn();
    server.initialized();
    wait_for_codes(&mut server, &["CW240"]);
    server.wait_for_scan_done();
    let map = server.uri(MAP);

    server.write_file(MAP, ONE_AND_TWO);
    server.send(&watched_changes(std::slice::from_ref(&map)));
    wait_for_codes(&mut server, &[]);

    server.write_file(MAP, ONE);
    server.send(&watched_changes(std::slice::from_ref(&map)));
    wait_for_codes(&mut server, &["CW240"]);

    // Without a map nothing is checked, until it is back.
    std::fs::remove_file(server.path(MAP)).unwrap();
    server.send(&watched_deleted(std::slice::from_ref(&map)));
    wait_for_codes(&mut server, &[]);

    server.write_file(MAP, ONE);
    server.send(&watched_created(std::slice::from_ref(&map)));
    wait_for_codes(&mut server, &["CW240"]);

    // A removed folder is reported as one event, for the folder.
    let folder = server.uri("map");
    std::fs::remove_dir_all(server.path("map")).unwrap();
    server.send(&watched_deleted(std::slice::from_ref(&folder)));
    wait_for_codes(&mut server, &[]);
    server.stop();
}

#[test]
fn test_the_initial_scan_takes_the_base_games_province_map() {
    let mut server = builder().vanilla_file(MAP, ONE).spawn();
    server.initialized();

    wait_for_codes(&mut server, &["CW240"]);
    server.stop();
}

#[test]
fn test_the_workspace_province_map_replaces_the_base_games() {
    let mut server = builder()
        .vanilla_file(MAP, ONE)
        .file(MAP, ONE_AND_TWO)
        .file("common/things/b.txt", "t = {\n    province = 3\n}\n")
        .spawn();
    server.initialized();

    let diagnostics = server.wait_for_diags("common/things/b.txt");
    assert_eq!(diagnostics[0]["code"], "CW240", "{diagnostics:?}");
    server.stop();
}
