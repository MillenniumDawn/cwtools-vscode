//! The diagnostics of an open file follow the names that other files define.

use crate::common::{TestServer, diagnostics_of, watched_changes};

const RULES: &str = r#"
types = {
    type[idea] = { path = "game/common/ideas" }
    type[decision] = { path = "game/common/decisions" }
}
idea = { }
decision = {
    ## cardinality = 0..1
    idea = <idea>
    ## cardinality = 0..1
    available = {
        alias_name[trigger] = alias_match_left[trigger]
    }
    ## cardinality = 0..1
    complete_effect = {
        alias_name[effect] = alias_match_left[effect]
    }
}
alias[trigger:has_country_flag] = value[country_flag]
alias[effect:set_country_flag] = value_set[country_flag]
"#;

const READER: &str = "common/decisions/reader.txt";
const READER_TEXT: &str =
    "reads = { idea = \"new_idea\" available = { has_country_flag = new_flag@ROOT } }\n";

/// A file, its text before and after it defines a name the reader uses, and the codes the
/// reader keeps then.
type Definition = (
    &'static str,
    &'static str,
    &'static str,
    &'static [&'static str],
);
const DEFINITIONS: [Definition; 2] = [
    (
        "common/ideas/ideas.txt",
        "old_idea = { }\n",
        "new_idea = { }\n",
        &["CW296"],
    ),
    (
        "common/decisions/setter.txt",
        "sets = { complete_effect = { set_country_flag = old_flag } }\n",
        "sets = { complete_effect = { set_country_flag = new_flag } }\n",
        &[],
    ),
];

/// A server with only the reader open, which has nothing yet that defines its names.
fn reader_server() -> TestServer {
    let mut builder = TestServer::builder()
        .rules(RULES)
        .vanilla() // empty dir -> index marked complete
        .file(READER, READER_TEXT);
    for (rel, before, ..) in DEFINITIONS {
        builder = builder.file(rel, before);
    }
    let mut server = builder.spawn();
    server.initialized();
    server.wait_for_scan_done();
    server.open(READER, READER_TEXT);
    wait_for_reader(&mut server, &["CW500", "CW296"]);
    server
}

/// Read until the reader is published with exactly `codes`.
fn wait_for_reader(server: &mut TestServer, codes: &[&str]) {
    server.read_until(&format!("the reader published with {codes:?}"), |frame| {
        frame["method"] == "textDocument/publishDiagnostics"
            && frame["params"]["uri"]
                .as_str()
                .is_some_and(|uri| uri.ends_with(READER))
            && diagnostics_of(frame)
                .iter()
                .filter_map(|diagnostic| diagnostic["code"].as_str())
                .eq(codes.iter().copied())
    });
}

#[test]
fn test_an_edit_refreshes_the_open_files_that_use_its_names() {
    let mut server = reader_server();
    for (rel, before, after, codes) in DEFINITIONS {
        server.open_and_wait(rel, before);
        server.change(rel, 2, after);
        wait_for_reader(&mut server, codes);
    }
    server.stop();
}

#[test]
fn test_a_change_on_disk_refreshes_the_open_files_that_use_its_names() {
    let mut server = reader_server();
    for (rel, _, after, codes) in DEFINITIONS {
        let uri = server.write_file_uri(rel, after);
        server.send(&watched_changes(&[uri]));
        wait_for_reader(&mut server, codes);
    }
    server.stop();
}
