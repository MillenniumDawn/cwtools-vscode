use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::common::{
    GOTO_RULES, TestServer, client_spelling, editor_server, editor_server_with_rules,
    feature_builder, feature_request, feature_request_once, feature_start, locations, path_uri,
    poll_until, storm_builder, storm_start,
};

#[test]
fn test_document_symbols_nested() {
    // A focus tree with two focuses: the outline is a nested tree, each block
    // named by its `id` child so repeated `focus` keys stay distinct.
    let doc = "focus_tree = {\n    id = my_tree\n    focus = {\n        id = focus_a\n        x = 1\n    }\n    focus = {\n        id = focus_b\n    }\n}\n";
    let files = &[("common/national_focus/f.txt", doc)];
    let caps = serde_json::json!({
        "textDocument": { "documentSymbol": { "hierarchicalDocumentSymbolSupport": true } }
    });
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/national_focus/f.txt"],
        caps,
        "common/national_focus/f.txt",
        "textDocument/documentSymbol",
        serde_json::json!({}),
    );
    let syms = result.as_array().expect("nested symbols array");
    let tree = &syms[0];
    assert_eq!(
        tree["name"], "my_tree",
        "top symbol named by id, got: {}",
        result
    );
    // selection_range ⊆ range: they share a start, selection ends within range.
    assert_eq!(tree["selectionRange"]["start"], tree["range"]["start"]);
    let children = tree["children"].as_array().expect("nested children");
    assert!(
        children.iter().any(|c| c["name"] == "focus_a"),
        "expected nested focus_a, got: {}",
        result
    );
    assert!(
        children.iter().any(|c| c["name"] == "focus_b"),
        "expected nested focus_b, got: {}",
        result
    );
}

#[test]
fn test_folding_ranges_nested_blocks() {
    let doc = "outer = {\n    inner = {\n        x = 1\n    }\n}\n";
    let files = &[("common/national_focus/f.txt", doc)];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/national_focus/f.txt"],
        serde_json::json!({}),
        "common/national_focus/f.txt",
        "textDocument/foldingRange",
        serde_json::json!({}),
    );
    let ranges = result.as_array().expect("folding ranges");
    let has = |s: u64, e: u64| {
        ranges
            .iter()
            .any(|r| r["startLine"] == s && r["endLine"] == e)
    };
    assert!(has(0, 4), "expected outer fold 0..4, got: {}", result);
    assert!(has(1, 3), "expected inner fold 1..3, got: {}", result);
}

#[test]
fn test_folding_ranges_comments_and_regions() {
    // A comment block folds as kind "comment"; #region/#endregion pairs fold
    // as kind "region"; brace folds are unchanged.
    let doc = "# header one\n# header two\n# header three\n#region Alpha\na = {\n    x = 1\n}\n#endregion\n";
    let files = &[("common/national_focus/f.txt", doc)];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/national_focus/f.txt"],
        serde_json::json!({}),
        "common/national_focus/f.txt",
        "textDocument/foldingRange",
        serde_json::json!({}),
    );
    let ranges = result.as_array().expect("folding ranges");
    let has = |s: u64, e: u64, k: &str| {
        ranges
            .iter()
            .any(|r| r["startLine"] == s && r["endLine"] == e && r["kind"] == k)
    };
    assert!(has(0, 2, "comment"), "comment block fold, got: {}", result);
    assert!(has(3, 7, "region"), "#region marker fold, got: {}", result);
    assert!(has(4, 6, "region"), "brace fold, got: {}", result);
}

#[test]
fn test_selection_range_expands_token_to_blocks() {
    // Expanding from `bar`: token, then block content, then the full block.
    let doc = "a = {\n    foo = bar\n}\n";
    let files = &[("common/national_focus/f.txt", doc)];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/national_focus/f.txt"],
        serde_json::json!({}),
        "common/national_focus/f.txt",
        "textDocument/selectionRange",
        serde_json::json!({ "positions": [{ "line": 1, "character": 10 }] }),
    );
    let chain = &result.as_array().expect("one entry per position")[0];
    assert_eq!(
        chain["range"]["start"]["character"], 10,
        "token start: {}",
        result
    );
    assert_eq!(
        chain["range"]["end"]["character"], 13,
        "token end: {}",
        result
    );
    let parent = &chain["parent"];
    assert_eq!(
        parent["range"]["start"]["line"], 0,
        "content parent: {}",
        result
    );
    let grandparent = &parent["parent"];
    assert_eq!(
        grandparent["range"]["start"]["character"], 4,
        "full-pair grandparent starts at the open brace: {}",
        result
    );
}

#[test]
fn test_document_highlight_occurrences() {
    // `MY_FOCUS` appears three times; highlighting one returns all three.
    let doc = "a = {\n    has_focus = MY_FOCUS\n}\nb = {\n    has_focus = MY_FOCUS\n}\nc = {\n    load_oob = MY_FOCUS\n}\n";
    let files = &[("common/decisions/d.txt", doc)];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/decisions/d.txt"],
        serde_json::json!({}),
        "common/decisions/d.txt",
        "textDocument/documentHighlight",
        serde_json::json!({ "position": { "line": 1, "character": 16 } }),
    );
    let hl = result.as_array().expect("highlights array");
    assert_eq!(
        hl.len(),
        3,
        "expected 3 occurrences of MY_FOCUS, got: {}",
        result
    );
}

#[test]
fn test_document_highlight_skips_comments_and_reports_kinds() {
    // MY_FOCUS appears twice in code and once in a comment: the comment
    // occurrence must not be highlighted, and value occurrences report
    // kind Read (2) instead of Text (1).
    let doc = "a = {\n    has_focus = MY_FOCUS\n}\n# note MY_FOCUS legacy\nb = {\n    has_focus = MY_FOCUS\n}\n";
    let files = &[("common/decisions/d.txt", doc)];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/decisions/d.txt"],
        serde_json::json!({}),
        "common/decisions/d.txt",
        "textDocument/documentHighlight",
        serde_json::json!({ "position": { "line": 1, "character": 16 } }),
    );
    let hl = result.as_array().expect("highlights array");
    assert_eq!(
        hl.len(),
        2,
        "comment occurrence must be skipped, got: {}",
        result
    );
    assert!(
        hl.iter().all(|h| h["kind"] == 2),
        "value occurrences must report Read (2), got: {}",
        result
    );
}

const LINK_RULES: &str = r#"
types = {
    type[decision] = { path = "game/common/decisions" }
}
decision = {
    ## cardinality = 0..1
    picture = filepath[gfx/,.dds]
    ## cardinality = 0..1
    icon = icon[gfx/interface]
}
"#;

#[test]
fn test_document_links_resolve_filepath_and_icon_leaves() {
    // `picture` is filepath[gfx/,.dds] and `icon` is icon[gfx/interface]:
    // both leaves become links to the files they reference. A value whose
    // target doesn't exist gets no link.
    let files = &[
        ("gfx/pic.dds", "dds"),
        ("gfx/interface/myicon.dds", "dds"),
        (
            "common/decisions/d.txt",
            "adec = {\n    picture = pic\n    icon = myicon\n}\n",
        ),
    ];
    let result = feature_request(
        LINK_RULES,
        files,
        &["common/decisions/d.txt"],
        serde_json::json!({}),
        "common/decisions/d.txt",
        "textDocument/documentLink",
        serde_json::json!({}),
    );
    let links = result.as_array().expect("document links");
    let link_at = |line: u64, ch: u64| {
        links
            .iter()
            .find(|l| l["range"]["start"]["line"] == line && l["range"]["start"]["character"] == ch)
            .unwrap_or_else(|| panic!("no link at {}:{}, got: {}", line, ch, result))
    };
    assert!(
        link_at(1, 14)["target"]
            .as_str()
            .unwrap_or("")
            .ends_with("gfx/pic.dds"),
        "picture link target, got: {}",
        result
    );
    assert!(
        link_at(2, 11)["target"]
            .as_str()
            .unwrap_or("")
            .ends_with("gfx/interface/myicon.dds"),
        "icon link target, got: {}",
        result
    );
}

#[test]
fn test_document_links_count_missing_targets_against_the_candidate_limit() {
    let doc = format!(
        "first = {{\n{}picture = missing\n}}\nsecond = {{ picture = pic }}\n",
        "picture = pic\n".repeat(199),
    );
    let result = feature_request(
        LINK_RULES,
        &[("gfx/pic.dds", "dds"), ("common/decisions/d.txt", &doc)],
        &["common/decisions/d.txt"],
        serde_json::json!({}),
        "common/decisions/d.txt",
        "textDocument/documentLink",
        serde_json::json!({}),
    );
    let links = result.as_array().expect("document links");
    assert_eq!(links.len(), 199);
    for (i, link) in links.iter().enumerate() {
        assert_eq!(
            link["range"],
            serde_json::json!({
                "start": { "line": i + 1, "character": 10 },
                "end": { "line": i + 1, "character": 13 },
            })
        );
        assert!(link["target"].as_str().unwrap().ends_with("gfx/pic.dds"));
    }
}

#[test]
fn test_workspace_symbols_rank_and_cover_all_sources() {
    // Three symbol sources match "my": a focus instance (exact-prefix rank on
    // "my_focus"), a loc key (prefix), and an @-constant (substring). The
    // result must cover all three with distinct kinds and be ordered
    // rank-then-name, not hash order.
    let files = &[
        ("common/national_focus/f.txt", "MY_FOCUS = { x = yes }\n"),
        (
            "common/decisions/d.txt",
            "@my_const = 5\nadec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
        (
            "localisation/english/x_l_english.yml",
            "l_english:\n my_focus_tooltip:0 \"Text\"\n",
        ),
    ];
    let result = feature_request(
        GOTO_RULES,
        files,
        &[],
        serde_json::json!({}),
        "common/national_focus/f.txt",
        "workspace/symbol",
        serde_json::json!({ "query": "my" }),
    );
    let syms = result.as_array().expect("symbols array");
    let names: Vec<&str> = syms.iter().filter_map(|s| s["name"].as_str()).collect();
    assert_eq!(
        names,
        vec!["MY_FOCUS", "my_focus_tooltip", "@my_const"],
        "expected rank-then-name order, got: {}",
        result
    );
    let kind_of = |n: &str| {
        syms.iter()
            .find(|s| s["name"] == n)
            .map(|s| s["kind"].as_u64().unwrap())
    };
    assert_eq!(kind_of("MY_FOCUS"), Some(23), "focus instance is STRUCT");
    assert_eq!(kind_of("@my_const"), Some(14), "@-constant is CONSTANT");
    assert_eq!(kind_of("my_focus_tooltip"), Some(20), "loc key is KEY");
}

#[test]
fn test_workspace_symbols_empty_query_caps_at_limit_best_by_name() {
    // The picker's initial request carries an empty query, which admits every
    // symbol at substring rank. With 511 symbols in the workspace the answer
    // must be exactly the 500 lexicographically-first names, not an arbitrary
    // subset and not the whole universe.
    let mut loc = String::from("l_english:\n");
    for i in 0..510 {
        loc.push_str(&format!(" key_{i:03}:0 \"T\"\n"));
    }
    let files = &[
        ("common/national_focus/f.txt", "MY_FOCUS = { x = yes }\n"),
        ("localisation/english/big_l_english.yml", loc.as_str()),
    ];
    let result = feature_request(
        GOTO_RULES,
        files,
        &[],
        serde_json::json!({}),
        "common/national_focus/f.txt",
        "workspace/symbol",
        serde_json::json!({ "query": "" }),
    );
    let syms = result.as_array().expect("symbols array");
    let names: Vec<&str> = syms.iter().filter_map(|s| s["name"].as_str()).collect();
    assert_eq!(names.len(), 500, "capped at 500, got {}", names.len());
    // All ranks tie for the empty query, so order is by name: "MY_FOCUS"
    // (uppercase sorts before lowercase) then key_000..key_498; the last
    // eleven keys fall past the cap.
    assert_eq!(names[0], "MY_FOCUS");
    assert_eq!(names[1], "key_000");
    assert_eq!(names[499], "key_498");
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "response is name-ordered");
}

#[test]
fn test_references_finds_closed_file() {
    // A (open) and B (never opened) both reference focus MY_FOCUS. Find-refs from
    // A must reach B via the workspace reverse index.
    let files = &[
        ("common/national_focus/f.txt", "MY_FOCUS = { x = yes }\n"),
        (
            "common/decisions/a.txt",
            "adec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
        (
            "common/decisions/b.txt",
            "bdec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
    ];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/decisions/a.txt"],
        serde_json::json!({}),
        "common/decisions/a.txt",
        "textDocument/references",
        serde_json::json!({
            "position": { "line": 1, "character": 16 },
            "context": { "includeDeclaration": true }
        }),
    );
    let locs = result.as_array().expect("references array");
    assert!(
        locs.iter()
            .any(|l| l["uri"].as_str().unwrap_or("").ends_with("decisions/b.txt")),
        "references must include the closed file b.txt, got: {}",
        result
    );
}

#[test]
fn test_references_exclude_declaration_omits_definition() {
    // Same layout, but the client asks for includeDeclaration = false: the
    // definition site in national_focus/f.txt must be omitted while the use
    // sites in the decision files are still returned.
    let files = &[
        ("common/national_focus/f.txt", "MY_FOCUS = { x = yes }\n"),
        (
            "common/decisions/a.txt",
            "adec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
        (
            "common/decisions/b.txt",
            "bdec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
    ];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/decisions/a.txt"],
        serde_json::json!({}),
        "common/decisions/a.txt",
        "textDocument/references",
        serde_json::json!({
            "position": { "line": 1, "character": 16 },
            "context": { "includeDeclaration": false }
        }),
    );
    let locs = result.as_array().expect("references array");
    assert!(
        locs.iter()
            .any(|l| l["uri"].as_str().unwrap_or("").ends_with("decisions/b.txt")),
        "use sites must still be returned, got: {}",
        result
    );
    assert!(
        !locs.iter().any(|l| l["uri"]
            .as_str()
            .unwrap_or("")
            .ends_with("national_focus/f.txt")),
        "definition must be omitted when includeDeclaration is false, got: {}",
        result
    );
}

/// `id` is a plain field of the event and of its `metadata`, and a `<event>`
/// reference only inside the parsed `country_event` alias. Line 7 is the one
/// real use of `alpha.1`; lines 1 and 2 spell it under `id` without using it.
const ALIAS_EVENT_RULES: &str = r#"
types = { type[event] = { path = "game/events" name_field = id } }
event = {
    id = scalar
    metadata = { id = scalar }
    immediate = { alias_name[effect] = alias_match_left[effect] }
}
alias[effect:country_event] = { id = <event> }
"#;

const ALIAS_EVENT_FILE: (&str, &str) = (
    "events/e.txt",
    "country_event = {\n    id = alpha.1\n    metadata = { id = alpha.1 }\n}\n\
     country_event = {\n    id = alpha.2\n    immediate = {\n        country_event = { id = alpha.1 }\n    }\n}\n",
);

#[test]
fn test_references_in_open_file_follow_parsed_alias_context() {
    let files = [ALIAS_EVENT_FILE];
    let result = feature_request_once(
        ALIAS_EVENT_RULES,
        &files,
        &[files[0].0],
        serde_json::json!({}),
        files[0].0,
        "textDocument/references",
        serde_json::json!({
            "position": { "line": 7, "character": 33 },
            "context": { "includeDeclaration": false }
        }),
    );
    let lines: Vec<u32> = locations(&result)
        .into_iter()
        .map(|(_, line)| line)
        .collect();
    assert_eq!(
        lines,
        [7],
        "only the alias use counts, not the definition or metadata `id`: {result}"
    );
}

#[test]
fn test_rename_in_open_file_follows_parsed_alias_context() {
    let files = [ALIAS_EVENT_FILE];
    let result = feature_request_once(
        ALIAS_EVENT_RULES,
        &files,
        &[files[0].0],
        serde_json::json!({}),
        files[0].0,
        "textDocument/rename",
        serde_json::json!({ "position": { "line": 7, "character": 33 }, "newName": "beta.1" }),
    );
    let rewritten = apply_rename_changes(&result, &files);
    assert_eq!(
        rewritten[files[0].0],
        "country_event = {\n    id = beta.1\n    metadata = { id = alpha.1 }\n}\n\
         country_event = {\n    id = alpha.2\n    immediate = {\n        country_event = { id = beta.1 }\n    }\n}\n",
        "{result}"
    );
}

#[test]
fn test_rename_edits_closed_file() {
    // Renaming MY_FOCUS from the open file A must also edit the closed file B, at
    // the value column (16), not the key.
    let files = &[
        ("common/national_focus/f.txt", "MY_FOCUS = { x = yes }\n"),
        (
            "common/decisions/a.txt",
            "adec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
        (
            "common/decisions/b.txt",
            "bdec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
    ];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/decisions/a.txt"],
        serde_json::json!({}),
        "common/decisions/a.txt",
        "textDocument/rename",
        serde_json::json!({ "position": { "line": 1, "character": 16 }, "newName": "NEW_FOCUS" }),
    );
    let changes = result["changes"]
        .as_object()
        .expect("WorkspaceEdit changes");
    let b_key = changes
        .keys()
        .find(|u| u.ends_with("decisions/b.txt"))
        .unwrap_or_else(|| panic!("rename must edit closed file b.txt, got: {}", result));
    let edits = changes[b_key].as_array().expect("edits for b.txt");
    assert_eq!(
        edits[0]["range"]["start"]["character"], 16,
        "edit must target the value column, got: {}",
        result
    );
    assert_eq!(edits[0]["newText"], "NEW_FOCUS");
}

#[test]
fn test_rename_emits_versioned_document_changes_when_supported() {
    // A client that advertises workspace.workspaceEdit.documentChanges gets
    // TextDocumentEdits with versions: the open doc carries its version, the
    // closed file null.
    let files = &[
        ("common/national_focus/f.txt", "MY_FOCUS = { x = yes }\n"),
        (
            "common/decisions/a.txt",
            "adec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
        (
            "common/decisions/b.txt",
            "bdec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
    ];
    let caps = serde_json::json!({
        "workspace": { "workspaceEdit": { "documentChanges": true } }
    });
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/decisions/a.txt"],
        caps,
        "common/decisions/a.txt",
        "textDocument/rename",
        serde_json::json!({ "position": { "line": 1, "character": 16 }, "newName": "NEW_FOCUS" }),
    );
    assert!(
        result["changes"].is_null(),
        "legacy changes must be absent, got: {}",
        result
    );
    let doc_changes = result["documentChanges"]
        .as_array()
        .unwrap_or_else(|| panic!("documentChanges must be present, got: {}", result));
    let entry_for = |suffix: &str| {
        doc_changes
            .iter()
            .find(|e| {
                e["textDocument"]["uri"]
                    .as_str()
                    .unwrap_or("")
                    .ends_with(suffix)
            })
            .unwrap_or_else(|| panic!("no documentChanges entry for {}, got: {}", suffix, result))
    };
    assert_eq!(
        entry_for("decisions/a.txt")["textDocument"]["version"],
        1,
        "open doc carries its version, got: {}",
        result
    );
    assert!(
        entry_for("decisions/b.txt")["textDocument"]["version"].is_null(),
        "closed file version is null, got: {}",
        result
    );
}

#[derive(Clone, Copy, Debug)]
enum RenameInterleave {
    Change,
    Close,
    Open,
    CloseReopen,
}

#[test]
fn test_rename_refuses_changes_after_snapshot_capture() {
    for localisation in [false, true] {
        for document_changes in [true, false] {
            let response = rename_during_document_transition(
                localisation,
                document_changes,
                RenameInterleave::Change,
            );
            assert_eq!(
                response["error"]["code"], -32801,
                "localisation={localisation}, documentChanges={document_changes}: {response}"
            );
            assert!(response["result"].is_null(), "got: {response}");
        }
    }
}

#[test]
fn test_rename_refuses_open_close_transitions_after_snapshot_capture() {
    for localisation in [false, true] {
        for transition in [
            RenameInterleave::Close,
            RenameInterleave::Open,
            RenameInterleave::CloseReopen,
        ] {
            let response = rename_during_document_transition(localisation, true, transition);
            assert_eq!(
                response["error"]["code"], -32801,
                "localisation={localisation}, {transition:?}: {response}"
            );
            assert!(response["result"].is_null(), "got: {response}");
        }
    }
}

fn rename_during_document_transition(
    localisation: bool,
    document_changes: bool,
    transition: RenameInterleave,
) -> Value {
    let markers = tempfile::tempdir().unwrap();
    let gate = markers.path().join("snapshot-hold");
    let ready = markers.path().join("snapshot-ready");
    let files = [
        ("common/national_focus/f.txt", "MY_FOCUS = { x = yes }\n"),
        (
            "common/decisions/a.txt",
            "adec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
        (
            "common/decisions/b.txt",
            "bdec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
        (
            "localisation/test_l_english.yml",
            "l_english:\n my_key:0 \"Hello\"\n",
        ),
        (
            "localisation/test_l_french.yml",
            "l_french:\n my_key:0 \"Bonjour\"\n",
        ),
    ];
    let mut builder = TestServer::builder()
        .rules_file("r.cwt", GOTO_RULES)
        .vanilla()
        .capabilities(
            json!({ "workspace": { "workspaceEdit": { "documentChanges": document_changes } } }),
        )
        .env("CWTOOLS_NAV_SNAPSHOT_HOLD_FILE", &gate)
        .env("CWTOOLS_NAV_SNAPSHOT_HOLD_READY_FILE", &ready);
    for (rel, text) in files {
        builder = builder.file(rel, text);
    }
    let source = if localisation { files[3] } else { files[1] };
    let closed = if localisation { files[4] } else { files[2] };
    let mut server = builder.spawn();
    server.initialized();
    server.wait_for_scan_done();
    server.open(source.0, source.1);
    server.wait_for_diagnostics(source.0);

    std::fs::write(&gate, b"hold").unwrap();
    server.send_request(
        700,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": server.uri(source.0) },
            "position": { "line": 1, "character": if localisation { 2 } else { 18 } },
            "newName": if localisation { "renamed_key" } else { "RENAMED_FOCUS" }
        }),
    );
    assert!(
        poll_until(
            Instant::now() + Duration::from_secs(20),
            Duration::from_millis(10),
            || ready.exists().then_some(())
        )
        .is_some(),
        "rename did not capture its open-buffer snapshot"
    );
    let shifted_source = if localisation {
        "l_english:\n\n my_key:0 \"Hello\"\n"
    } else {
        "# inserted line\nadec = {\n    has_focus = MY_FOCUS\n}\n"
    };
    match transition {
        RenameInterleave::Change => server.change(source.0, 2, shifted_source),
        RenameInterleave::Close | RenameInterleave::CloseReopen => {
            server.close(source.0);
            if matches!(transition, RenameInterleave::CloseReopen) {
                rename_notification_barrier(&mut server);
                server.open(source.0, shifted_source);
            }
        }
        RenameInterleave::Open => {
            let text = if localisation {
                "l_french:\n\n my_key:0 \"Bonjour\"\n"
            } else {
                "# inserted line\nbdec = {\n    has_focus = MY_FOCUS\n}\n"
            };
            server.open(closed.0, text);
        }
    }
    // This command waits for the notification handlers, so the transition
    // is observed while the snapshot gate is still held.
    rename_notification_barrier(&mut server);
    assert!(
        gate.exists(),
        "snapshot hold released before the transition"
    );
    std::fs::remove_file(&gate).unwrap();
    let response = server.read_response_for_id(700);
    server.stop();
    response
}

fn rename_notification_barrier(server: &mut TestServer) {
    let response = server.call(
        "workspace/executeCommand",
        json!({ "command": "getFileTypes", "arguments": [] }),
    );
    assert!(
        response["error"].is_null(),
        "notification barrier failed: {response}"
    );
}

/// One `@const` rename in a session with NO workspace folder, driven straight
/// through the wire so a refusal (`error`) is visible instead of being
/// flattened into a null `result` the way [`feature_request`] does. Nothing is
/// scanned and no folder is reported, so `editable_roots` is empty and the edit
/// boundary would refuse every path — the own-document exemption is the only
/// reason these renames still work.
fn at_const_rename_without_workspace(doc_uri: &str, text: &str) -> Value {
    let mut server = TestServer::builder()
        .rules_file("r.cwt", GOTO_RULES)
        .no_root()
        .spawn();
    server.initialized();
    server.open_uri(doc_uri, text);
    let resp = server.call(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": doc_uri },
            "position": { "line": 0, "character": 2 },
            "newName": "@renamed",
        }),
    );
    server.stop();
    resp
}

#[test]
fn test_rename_at_constant_refuses_an_untitled_document() {
    let doc = "@my_const = 5\nadec = {\n    x = @my_const\n}\n";
    let resp = at_const_rename_without_workspace("untitled:Untitled-1", doc);
    assert!(
        resp["error"].is_null(),
        "rename must answer cleanly: {resp}"
    );
    assert!(
        resp["result"].is_null(),
        "an untitled buffer must not enter open-document state: {resp}"
    );
}

#[test]
fn test_rename_at_constant_refuses_a_file_without_a_workspace_folder() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("loose.txt");
    let doc = "@my_const = 5\nadec = {\n    x = @my_const\n}\n";
    std::fs::write(&path, doc).unwrap();
    let doc_uri = path_uri(&path);
    let resp = at_const_rename_without_workspace(&doc_uri, doc);
    assert!(
        resp["error"].is_null(),
        "rename must answer cleanly: {resp}"
    );
    assert!(
        resp["result"].is_null(),
        "a buffer without a workspace root must not enter open-document state: {resp}"
    );
}

/// A rename whose edit set reaches a second document the edit boundary refuses
/// is cancelled outright. Here the definition lives in the base-game install
/// and the workspace only links to it, so the scan indexes it (the link is a
/// workspace path) but writing it would write through the link into the
/// install. Applying only the in-workspace half would leave the reference
/// pointing at a name that no longer matches its definition, so it is the whole
/// edit set or nothing (#160).
///
/// The in-workspace counterpart (a cross-file rename where every target is
/// inside the workspace, which now runs through the same choke point) is
/// `test_rename_edits_closed_file`.
#[cfg(unix)]
#[test]
fn test_rename_does_not_edit_through_a_symlink() {
    let rel = "common/decisions/a.txt";
    let text = "adec = {\n    has_focus = MY_FOCUS\n}\n";
    // The focus is defined in the base-game install; the workspace reaches it
    // only through a link. The scan rejects the symlink (#161), so the
    // definition is never indexed and rename only edits the in-workspace
    // reference, never the base-game file.
    let mut server = TestServer::builder()
        .rules_file("r.cwt", GOTO_RULES)
        .vanilla_file("f_source.txt", "MY_FOCUS = { x = yes }\n")
        .file(rel, text)
        .spawn();
    let source = server.vanilla_dir().join("f_source.txt");
    let linked_def = server.path("common/national_focus/f.txt");
    std::fs::create_dir_all(linked_def.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&source, &linked_def).unwrap();
    server.initialized();
    server.wait_for_scan_done();
    server.open_and_wait(rel, text);

    let resp = server.call(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": server.uri(rel) },
            "position": { "line": 1, "character": 16 },
            "newName": "NEW_FOCUS",
        }),
    );
    server.stop();

    // The symlinked definition is rejected by the scan, so rename only edits
    // the in-workspace reference and never touches the base-game file.
    let changes = resp["result"]["changes"]
        .as_object()
        .unwrap_or_else(|| panic!("rename must carry edits, got: {resp}"));
    assert!(
        changes
            .keys()
            .all(|u| u.ends_with("common/decisions/a.txt")),
        "rename must only edit the in-workspace file, got: {resp}"
    );
    assert_eq!(
        std::fs::read_to_string(&source).unwrap(),
        "MY_FOCUS = { x = yes }\n",
        "the base-game file is untouched"
    );
}

/// The game makes `flame_chassis_1` from `tank_chassis_1`. A rename of either would leave the
/// uses of `flame_chassis_1` without a definition, so the requests refuse and say why.
#[test]
fn test_rename_refuses_names_that_duplicate_archetypes_makes_or_copies() {
    const RULES: &str = r#"
types = {
    type[equipment] = {
        skip_root_key = equipments
        skip_root_key = duplicate_archetypes
        path = "game/common/units/equipment"
    }
    type[dec] = { path = "game/common/decisions" }
}
dec = { equipment = <equipment> }
"#;
    let rel = "common/decisions/a.txt";
    let text = "d = {\n    equipment = flame_chassis_1\n    equipment = tank_chassis_1\n    \
                equipment = tank_chassis_2\n}\n";
    let mut server = TestServer::builder()
        .rules_file("r.cwt", RULES)
        .file(
            "common/units/equipment/a.txt",
            "equipments = {\n\
             tank_chassis = { }\n\
             tank_chassis_1 = { archetype = tank_chassis }\n\
             tank_chassis_2 = { archetype = tank_chassis }\n\
             }\n\
             duplicate_archetypes = { flame_chassis = { archetype = tank_chassis } }\n",
        )
        .file(rel, text)
        .spawn();
    server.initialized();
    server.wait_for_scan_done();
    server.open_and_wait(rel, text);
    let mut answers = Vec::new();
    for line in 1..=3 {
        let params = json!({
            "textDocument": { "uri": server.uri(rel) },
            "position": { "line": line, "character": 20 },
            "newName": "new_chassis_1",
        });
        for method in ["textDocument/prepareRename", "textDocument/rename"] {
            answers.push(server.call(method, params.clone()));
        }
    }
    server.stop();

    let refusals = [
        "'flame_chassis_1' for the duplicate_archetypes entry 'flame_chassis'",
        "'flame_chassis_1' out of 'tank_chassis_1', and 1 reference(s)",
    ];
    for (refusal, responses) in refusals.iter().zip(answers.chunks(2)) {
        for response in responses {
            let message = response["error"]["message"].as_str().unwrap_or_default();
            assert!(message.contains(refusal), "{response}");
        }
    }
    let [prepared, renamed] = &answers[4..] else {
        unreachable!("two answers a line")
    };
    assert_eq!(prepared["result"]["start"]["character"], 16, "{prepared}");
    let changes = renamed["result"]["changes"].as_object();
    assert_eq!(changes.map(|files| files.len()), Some(2), "{renamed}");
}

#[test]
fn test_rename_at_constant_renames_file_locally() {
    // `@` script constants are file-local: renaming from the definition
    // rewrites the definition and the read, but never the occurrence in a
    // trailing comment.
    let doc = "@my_const = 5\nadec = {\n    x = @my_const # @my_const stays\n}\n";
    let files = &[("common/decisions/d.txt", doc)];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/decisions/d.txt"],
        serde_json::json!({}),
        "common/decisions/d.txt",
        "textDocument/rename",
        serde_json::json!({ "position": { "line": 0, "character": 2 }, "newName": "@renamed" }),
    );
    let changes = result["changes"]
        .as_object()
        .expect("WorkspaceEdit changes");
    let key = changes
        .keys()
        .find(|u| u.ends_with("decisions/d.txt"))
        .unwrap_or_else(|| panic!("rename must edit d.txt, got: {}", result));
    let edits = changes[key].as_array().expect("edits for d.txt");
    let mut spans: Vec<(u64, u64)> = edits
        .iter()
        .map(|e| {
            (
                e["range"]["start"]["line"].as_u64().unwrap(),
                e["range"]["start"]["character"].as_u64().unwrap(),
            )
        })
        .collect();
    spans.sort_unstable();
    assert_eq!(
        spans,
        vec![(0, 0), (2, 8)],
        "definition and read, never the comment, got: {}",
        result
    );
    assert!(edits.iter().all(|e| e["newText"] == "@renamed"));
}

#[test]
fn test_rename_rejects_invalid_replacement_names_over_the_wire() {
    let files = [
        ("common/national_focus/f.txt", "MY_FOCUS = { x = yes }\n"),
        (
            "common/decisions/a.txt",
            "@cost = 1\nadec = {\n    has_focus = MY_FOCUS\n    x = @cost\n}\n",
        ),
        (
            "localisation/test_l_english.yml",
            "l_english:\n my_key:0 \"Hello\"\n",
        ),
    ];
    let mut builder = storm_builder();
    for (rel, text) in files {
        builder = builder.file(rel, text);
    }
    let mut server = storm_start(builder);
    for (rel, text) in &files[1..] {
        server.open(rel, text);
        server.wait_for_diagnostics(rel);
    }
    let cases = [
        (files[1].0, 0, 2, "@new name"),
        (files[1].0, 0, 2, "@new\n}"),
        (files[1].0, 0, 2, "plain_name"),
        (files[1].0, 0, 2, "@"),
        (files[1].0, 0, 2, "@@new"),
        (files[1].0, 2, 18, "@foo"),
        (files[1].0, 2, 18, "$p$"),
        (files[1].0, 2, 18, "foo$x$"),
        (files[1].0, 2, 18, "[foo]"),
        (files[1].0, 2, 18, "\"@foo\""),
        (files[1].0, 2, 18, "\"[foo]\""),
        (files[1].0, 2, 18, "new}name"),
        (files[1].0, 2, 18, "new#comment"),
        (files[1].0, 2, 18, "new name"),
        (files[1].0, 2, 18, "\"unclosed"),
        (files[1].0, 2, 18, ""),
        (files[2].0, 1, 2, "new:key"),
        (files[2].0, 1, 2, "new\nkey"),
        (files[2].0, 1, 2, "new$ref"),
        (files[2].0, 1, 2, "\"new\""),
        (files[2].0, 1, 2, ""),
    ];
    let mut responses = Vec::new();
    for (rel, line, character, new_name) in &cases {
        let uri = server.uri(rel);
        responses.push(server.call(
            "textDocument/rename",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }, "newName": new_name
            }),
        ));
    }
    server.stop();
    for ((_, _, _, new_name), response) in cases.iter().zip(responses) {
        assert_eq!(
            response["error"]["code"], -32803,
            "{new_name:?}: {response}"
        );
        assert!(response["result"].is_null(), "{new_name:?}: {response}");
        assert!(
            response["error"]["message"]
                .as_str()
                .unwrap()
                .contains("replacement name"),
            "{response}"
        );
    }
}

#[test]
fn test_rename_valid_constant_name_preserves_parseability() {
    let files = [("common/decisions/a.txt", "@cost = 1\nx = @cost\n")];
    let result = feature_request(
        GOTO_RULES,
        &files,
        &[files[0].0],
        serde_json::json!({}),
        files[0].0,
        "textDocument/rename",
        serde_json::json!({ "position": { "line": 0, "character": 2 }, "newName": "@new.cost_1" }),
    );
    let rewritten = apply_rename_changes(&result, &files);
    assert_eq!(rewritten[files[0].0], "@new.cost_1 = 1\nx = @new.cost_1\n");
}

#[test]
fn test_rename_valid_type_names_preserve_parseability() {
    for new_name in ["NEW_FOCUS", "NEW.focus_1", "\"New focus_1\""] {
        let files = [
            ("common/national_focus/f.txt", "MY_FOCUS = { x = yes }\n"),
            (
                "common/decisions/a.txt",
                "adec = {\n    has_focus = MY_FOCUS\n}\n",
            ),
        ];
        let result = feature_request(
            GOTO_RULES,
            &files,
            &[files[1].0],
            serde_json::json!({}),
            files[1].0,
            "textDocument/rename",
            serde_json::json!({ "position": { "line": 1, "character": 18 }, "newName": new_name }),
        );
        let rewritten = apply_rename_changes(&result, &files);
        assert_eq!(
            rewritten[files[0].0],
            format!("{new_name} = {{ x = yes }}\n")
        );
        assert_eq!(
            rewritten[files[1].0],
            format!("adec = {{\n    has_focus = {new_name}\n}}\n")
        );
    }
}

#[test]
fn test_rename_quoted_type_targets_preserve_parseability() {
    let files = [
        (
            "common/national_focus/f.txt",
            "\"MY_FOCUS\" = { x = yes }\n",
        ),
        (
            "common/decisions/a.txt",
            "adec = {\n    has_focus = \"MY_FOCUS\"\n}\n",
        ),
    ];
    let result = feature_request(
        GOTO_RULES,
        &files,
        &[files[1].0],
        serde_json::json!({}),
        files[1].0,
        "textDocument/rename",
        serde_json::json!({ "position": { "line": 1, "character": 18 }, "newName": "\"New focus_1\"" }),
    );
    let rewritten = apply_rename_changes(&result, &files);
    assert_eq!(rewritten[files[0].0], "\"New focus_1\" = { x = yes }\n");
    assert_eq!(
        rewritten[files[1].0],
        "adec = {\n    has_focus = \"New focus_1\"\n}\n"
    );
}

#[test]
fn test_rename_valid_localisation_name_preserves_parseability() {
    let files = [
        (
            "localisation/test_l_english.yml",
            "l_english:\n my_key:0 \"Hello\"\n my_key_desc:0 \"$my_key$\"\n",
        ),
        (
            "common/decisions/a.txt",
            "adec = { localization_key = my_key }\n",
        ),
    ];
    let result = feature_request(
        GOTO_RULES,
        &files,
        &[files[0].0],
        serde_json::json!({}),
        files[0].0,
        "textDocument/rename",
        serde_json::json!({ "position": { "line": 1, "character": 2 }, "newName": "new.key_1" }),
    );
    let rewritten = apply_rename_changes(&result, &files);
    assert_eq!(
        rewritten[files[0].0],
        "l_english:\n new.key_1:0 \"Hello\"\n new.key_1_desc:0 \"$new.key_1$\"\n"
    );
    assert_eq!(
        rewritten[files[1].0],
        "adec = { localization_key = new.key_1 }\n"
    );
}

/// Apply the wire edits to ASCII fixtures, then parse every changed document.
pub(super) fn apply_rename_changes(
    result: &serde_json::Value,
    files: &[(&str, &str)],
) -> HashMap<String, String> {
    let changes = result["changes"].as_object().expect("rename changes");
    let mut rewritten = HashMap::new();
    for (uri, edits) in changes {
        let (rel, original) = files.iter().find(|(rel, _)| uri.ends_with(rel)).unwrap();
        assert!(original.is_ascii());
        let offset = |position: &serde_json::Value| {
            original
                .split_inclusive('\n')
                .take(position["line"].as_u64().unwrap() as usize)
                .map(str::len)
                .sum::<usize>()
                + position["character"].as_u64().unwrap() as usize
        };
        let mut edits: Vec<_> = edits.as_array().unwrap().iter().collect();
        edits.sort_by_key(|edit| std::cmp::Reverse(offset(&edit["range"]["start"])));
        let mut text = original.to_string();
        for edit in edits {
            text.replace_range(
                offset(&edit["range"]["start"])..offset(&edit["range"]["end"]),
                edit["newText"].as_str().unwrap(),
            );
        }
        if rel.ends_with(".yml") {
            let parsed = cwtools_localization::parse_loc_text(&text, rel).unwrap();
            assert!(parsed.parse_errors.is_empty(), "{text}");
        } else {
            let table = cwtools_string_table::string_table::StringTable::new();
            let parsed = cwtools_parser::parser::parse_string(&text, &table);
            assert!(parsed.errors.is_empty(), "{text}: {:?}", parsed.errors);
        }
        rewritten.insert(rel.to_string(), text);
    }
    rewritten
}

#[test]
fn test_prepare_rename_covers_at_constant_token() {
    let doc = "@my_const = 5\nadec = {\n    x = @my_const\n}\n";
    let files = &[("common/decisions/d.txt", doc)];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/decisions/d.txt"],
        serde_json::json!({}),
        "common/decisions/d.txt",
        "textDocument/prepareRename",
        serde_json::json!({ "position": { "line": 2, "character": 10 } }),
    );
    assert_eq!(result["start"]["character"], 8, "token start: {}", result);
    assert_eq!(result["end"]["character"], 17, "token end: {}", result);
}

#[test]
fn test_rename_targets_value_not_trailing_comment() {
    // Regression: a use site whose line repeats the instance name in a trailing
    // comment must rename the VALUE (col 16), never the comment occurrence. The
    // old value-column scan took the LAST match on the raw line, so it wrote the
    // new text into the comment and left the real value dangling (silent
    // corruption). The value is resolved as the first token after the `=`.
    let files = &[
        ("common/national_focus/f.txt", "MY_FOCUS = { x = yes }\n"),
        (
            "common/decisions/a.txt",
            "adec = {\n    has_focus = MY_FOCUS\n}\n",
        ),
        (
            "common/decisions/b.txt",
            "bdec = {\n    has_focus = MY_FOCUS   # keep MY_FOCUS until 1939\n}\n",
        ),
    ];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["common/decisions/a.txt"],
        serde_json::json!({}),
        "common/decisions/a.txt",
        "textDocument/rename",
        serde_json::json!({ "position": { "line": 1, "character": 16 }, "newName": "NEW_FOCUS" }),
    );
    let changes = result["changes"]
        .as_object()
        .expect("WorkspaceEdit changes");
    let b_key = changes
        .keys()
        .find(|u| u.ends_with("decisions/b.txt"))
        .unwrap_or_else(|| panic!("rename must edit closed file b.txt, got: {}", result));
    let edits = changes[b_key].as_array().expect("edits for b.txt");
    assert_eq!(
        edits[0]["range"]["start"]["character"], 16,
        "edit must target the value column, not the trailing comment, got: {}",
        result
    );
    assert_eq!(edits[0]["newText"], "NEW_FOCUS");
}

#[test]
fn test_code_lens_resolves_reference_locations() {
    let definition = "FOCUS_A = { cost = 1 }\n";
    let use_site = "FOCUS_B = { prerequisite = FOCUS_A }\n";
    let definition_rel = "game/common/national_focus/definition.txt";
    let mut server = editor_server(&[
        (definition_rel, definition),
        ("game/common/national_focus/use.txt", use_site),
    ]);
    let uri = server.uri(definition_rel);

    let response = server.call(
        "textDocument/codeLens",
        json!({ "textDocument": { "uri": uri } }),
    );
    let lens = response["result"]
        .as_array()
        .and_then(|lenses| {
            lenses
                .iter()
                .find(|lens| lens["data"]["instanceName"] == "FOCUS_A")
        })
        .expect("FOCUS_A code lens")
        .clone();

    let response = server.call("codeLens/resolve", lens);
    server.stop();
    assert_eq!(response["result"]["command"]["title"], "1 reference");
    assert_eq!(
        response["result"]["command"]["command"],
        "cwtools.showReferences"
    );
    assert_eq!(response["result"]["command"]["arguments"][0], uri);
    assert_eq!(
        response["result"]["command"]["arguments"][2]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
}

#[test]
fn test_code_lens_counts_scripted_effect_calls() {
    let definition = "my_se = { log = \"hi\" }\n";
    let use_site = "my_dec = {\n    complete_effect = {\n        my_se = yes\n    }\n}\n";
    let definition_rel = "game/common/scripted_effects/e.txt";
    let mut server = editor_server_with_rules(
        GOTO_RULES,
        &[
            (definition_rel, definition),
            ("game/common/decisions/d.txt", use_site),
        ],
    );
    let uri = server.uri(definition_rel);

    let response = server.call(
        "textDocument/codeLens",
        json!({ "textDocument": { "uri": uri } }),
    );
    let lens = response["result"]
        .as_array()
        .and_then(|lenses| {
            lenses
                .iter()
                .find(|lens| lens["data"]["instanceName"] == "my_se")
        })
        .expect("my_se code lens")
        .clone();

    let response = server.call("codeLens/resolve", lens);
    server.stop();
    assert_eq!(
        response["result"]["command"]["title"], "1 reference",
        "scripted effect calls are keys, not values: {response}"
    );
    assert_eq!(
        response["result"]["command"]["arguments"][2]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
}

fn prepare_call_hierarchy(server: &mut TestServer, uri: &str, line: u32, character: u32) -> Value {
    server.call(
        "textDocument/prepareCallHierarchy",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character }
        }),
    )
}

#[test]
fn call_hierarchy_indexes_scripted_effect_edges_and_recursive_calls() {
    let first = "first_effect = {\n    second_effect = yes\n    third_effect = yes\n}\n";
    let second = "second_effect = {\n    first_effect = yes\n}\n";
    let third = "third_effect = {\n    log = \"done\"\n}\n";
    let caller_a = "caller_a = {\n    first_effect = yes\n}\n";
    let caller_b = "caller_b = {\n    first_effect = yes\n}\n";
    let decision =
        "my_decision = {\n    complete_effect = {\n        first_effect = yes\n    }\n}\n";
    let first_rel = "game/common/scripted_effects/first.txt";
    let mut server = editor_server_with_rules(
        GOTO_RULES,
        &[
            (first_rel, first),
            ("game/common/scripted_effects/second.txt", second),
            ("game/common/scripted_effects/third.txt", third),
            ("game/common/scripted_effects/callers_a.txt", caller_a),
            ("game/common/scripted_effects/callers_b.txt", caller_b),
            ("game/common/decisions/d.txt", decision),
        ],
    );
    let uri = server.uri(first_rel);
    let prepared = prepare_call_hierarchy(&mut server, &uri, 0, 2);
    let item = prepared["result"][0].clone();
    assert_eq!(
        item["name"], "first_effect",
        "prepared callable: {prepared}"
    );
    assert_eq!(item["range"]["start"]["line"], 0);
    assert_eq!(item["range"]["end"]["line"], 3);
    assert_eq!(item["selectionRange"]["start"]["line"], 0);
    assert_eq!(item["selectionRange"]["start"]["character"], 0);
    assert_eq!(item["selectionRange"]["end"]["character"], 12);

    let incoming = server.call("callHierarchy/incomingCalls", json!({ "item": item }));
    let incoming = incoming["result"].as_array().expect("incoming call array");
    let callers = incoming
        .iter()
        .map(|call| call["from"]["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        callers,
        ["my_decision", "caller_a", "caller_b", "second_effect"]
    );
    let decision_call = incoming
        .iter()
        .find(|call| call["from"]["name"] == "my_decision")
        .unwrap();
    assert_eq!(decision_call["fromRanges"][0]["start"]["line"], 2);
    assert_eq!(decision_call["fromRanges"][0]["start"]["character"], 8);
    assert_eq!(decision_call["fromRanges"][0]["end"]["character"], 20);

    let outgoing = server.call("callHierarchy/outgoingCalls", json!({ "item": item }));
    let outgoing = outgoing["result"].as_array().expect("outgoing call array");
    let targets = outgoing
        .iter()
        .map(|call| call["to"]["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(targets, ["second_effect", "third_effect"]);
    assert!(
        outgoing
            .iter()
            .all(|call| call["fromRanges"].as_array().unwrap().len() == 1)
    );
    assert_eq!(outgoing[0]["fromRanges"][0]["start"]["line"], 1);
    assert_eq!(outgoing[0]["fromRanges"][0]["start"]["character"], 4);
    assert_eq!(outgoing[0]["fromRanges"][0]["end"]["character"], 17);
    server.stop();
}

#[test]
fn call_hierarchy_prepare_returns_none_for_non_callable_entity() {
    let doc = "my_focus = {\n    id = my_focus\n}\n";
    let rel = "game/common/national_focus/f.txt";
    let mut server = editor_server_with_rules(GOTO_RULES, &[(rel, doc)]);
    let uri = server.uri(rel);
    let response = prepare_call_hierarchy(&mut server, &uri, 0, 2);
    server.stop();
    assert!(
        response["result"].is_null(),
        "non-callable result: {response}"
    );
}

#[test]
fn call_hierarchy_prepares_a_call_site_but_not_an_effect_body() {
    let definition = "first_effect = {\n    log = \"hi\"\n}\n";
    let decision =
        "my_decision = {\n    complete_effect = {\n        first_effect = yes\n    }\n}\n";
    let definition_rel = "game/common/scripted_effects/first.txt";
    let decision_rel = "game/common/decisions/d.txt";
    let mut server = editor_server_with_rules(
        GOTO_RULES,
        &[(definition_rel, definition), (decision_rel, decision)],
    );
    let decision_uri = server.uri(decision_rel);
    let call_site = prepare_call_hierarchy(&mut server, &decision_uri, 2, 10);
    assert_eq!(
        call_site["result"][0]["name"], "first_effect",
        "{call_site}"
    );
    assert!(
        call_site["result"][0]["uri"]
            .as_str()
            .is_some_and(|uri| uri.ends_with("scripted_effects/first.txt")),
        "the item names the definition, not the call site: {call_site}"
    );

    let definition_uri = server.uri(definition_rel);
    let body = prepare_call_hierarchy(&mut server, &definition_uri, 1, 6);
    server.stop();
    assert!(
        body["result"].is_null(),
        "a cursor inside the body is not the effect: {body}"
    );
}

#[test]
fn call_hierarchy_prepares_a_case_variant_call_site() {
    let definition = "first_effect = {\n}\n";
    let caller = "caller_effect = {\n    FIRST_EFFECT = yes\n}\n";
    let caller_rel = "game/common/scripted_effects/caller.txt";
    let mut server = editor_server_with_rules(
        GOTO_RULES,
        &[
            ("game/common/scripted_effects/first.txt", definition),
            (caller_rel, caller),
        ],
    );
    let uri = server.uri(caller_rel);
    let prepared = prepare_call_hierarchy(&mut server, &uri, 1, 6);
    server.stop();
    assert_eq!(prepared["result"][0]["name"], "first_effect", "{prepared}");
}

#[test]
fn call_hierarchy_incoming_reaches_a_caller_in_a_closed_file() {
    let definition = "first_effect = {\n    log = \"hi\"\n}\n";
    let caller = "closed_caller = {\n    first_effect = yes\n}\n";
    let definition_rel = "common/scripted_effects/first.txt";
    let files = [
        (definition_rel, definition),
        ("common/scripted_effects/caller.txt", caller),
    ];
    let mut server = feature_start(
        feature_builder(GOTO_RULES, &files, json!({})),
        &files,
        &[definition_rel],
    );
    let uri = server.uri(definition_rel);
    let prepared = prepare_call_hierarchy(&mut server, &uri, 0, 2);
    let incoming = server.call(
        "callHierarchy/incomingCalls",
        json!({ "item": prepared["result"][0] }),
    );
    let incoming = incoming["result"].as_array().expect("incoming calls");
    assert_eq!(incoming.len(), 1, "{incoming:?}");
    assert_eq!(incoming[0]["from"]["name"], "closed_caller");
    assert_eq!(incoming[0]["fromRanges"][0]["start"]["line"], 1);
    assert_eq!(incoming[0]["fromRanges"][0]["start"]["character"], 4);

    let outgoing = server.call(
        "callHierarchy/outgoingCalls",
        json!({ "item": incoming[0]["from"] }),
    );
    server.stop();
    assert_eq!(outgoing["result"][0]["to"]["name"], "first_effect");
}

#[test]
fn call_hierarchy_requests_survive_the_client_respelling_the_item_uri() {
    let doc = "outer_effect = {\n    inner_effect = yes\n}\ninner_effect = {\n    log = \"x\"\n}\n";
    let rel = "game/common/scripted_effects/spelled.txt";
    let mut server = editor_server_with_rules(GOTO_RULES, &[(rel, doc)]);
    let uri = server.uri(rel);
    let respelled = client_spelling(&uri).replace("spelled.txt", "%73pelled.txt");

    let mut outer = prepare_call_hierarchy(&mut server, &uri, 0, 2)["result"][0].clone();
    outer["uri"] = json!(respelled);
    let outgoing = server.call("callHierarchy/outgoingCalls", json!({ "item": outer }));
    assert_eq!(outgoing["result"][0]["to"]["name"], "inner_effect");

    let mut inner = prepare_call_hierarchy(&mut server, &uri, 3, 2)["result"][0].clone();
    inner["uri"] = json!(respelled);
    let incoming = server.call("callHierarchy/incomingCalls", json!({ "item": inner }));
    server.stop();
    assert_eq!(incoming["result"][0]["from"]["name"], "outer_effect");
}

#[test]
fn call_hierarchy_groups_repeated_calls_into_one_entry() {
    let target = "target_effect = {\n    log = \"t\"\n}\n";
    let caller = "caller_effect = {\n    target_effect = yes\n    target_effect = yes\n}\n";
    let target_rel = "game/common/scripted_effects/target.txt";
    let caller_rel = "game/common/scripted_effects/caller.txt";
    let mut server =
        editor_server_with_rules(GOTO_RULES, &[(target_rel, target), (caller_rel, caller)]);
    let target_uri = server.uri(target_rel);
    let target_item = prepare_call_hierarchy(&mut server, &target_uri, 0, 2)["result"][0].clone();
    let incoming = server.call(
        "callHierarchy/incomingCalls",
        json!({ "item": target_item }),
    );
    let incoming = incoming["result"].as_array().expect("incoming calls");
    assert_eq!(incoming.len(), 1, "{incoming:?}");
    assert_eq!(incoming[0]["from"]["name"], "caller_effect");
    assert_eq!(incoming[0]["fromRanges"].as_array().map(Vec::len), Some(2));

    let caller_uri = server.uri(caller_rel);
    let caller_item = prepare_call_hierarchy(&mut server, &caller_uri, 0, 2)["result"][0].clone();
    let outgoing = server.call(
        "callHierarchy/outgoingCalls",
        json!({ "item": caller_item }),
    );
    server.stop();
    let outgoing = outgoing["result"].as_array().expect("outgoing calls");
    assert_eq!(outgoing.len(), 1, "{outgoing:?}");
    assert_eq!(outgoing[0]["to"]["name"], "target_effect");
    let lines = outgoing[0]["fromRanges"]
        .as_array()
        .expect("outgoing ranges")
        .iter()
        .map(|range| range["start"]["line"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(lines, [1, 2]);
}

#[test]
fn call_hierarchy_supports_scripted_triggers() {
    const RULES: &str = r#"
types = { type[scripted_trigger] = { path = "game/common/scripted_triggers" } }
scripted_trigger = { alias_name[trigger] = alias_match_left[trigger] }
alias[trigger:<scripted_trigger>] = yes
"#;
    let outer = "outer_trigger = {\n    inner_trigger = yes\n}\n";
    let inner = "inner_trigger = {\n    always = yes\n}\n";
    let outer_rel = "game/common/scripted_triggers/outer.txt";
    let mut server = editor_server_with_rules(
        RULES,
        &[
            (outer_rel, outer),
            ("game/common/scripted_triggers/inner.txt", inner),
        ],
    );
    let uri = server.uri(outer_rel);
    let prepared = prepare_call_hierarchy(&mut server, &uri, 0, 2);
    let item = prepared["result"][0].clone();
    assert_eq!(
        item["name"], "outer_trigger",
        "prepared trigger: {prepared}"
    );
    let outgoing = server.call("callHierarchy/outgoingCalls", json!({ "item": item }));
    let outgoing = outgoing["result"]
        .as_array()
        .expect("outgoing trigger calls");
    assert_eq!(outgoing.len(), 1, "trigger call edge: {outgoing:?}");
    assert_eq!(outgoing[0]["to"]["name"], "inner_trigger");
    server.stop();
}

#[test]
fn call_hierarchy_incoming_names_the_innermost_and_whole_file_callers() {
    const RULES: &str = r#"
types = {
    type[scripted_effect] = { path = "game/common/scripted_effects" }
    ## type_key_filter = focus_tree
    type[focus_tree] = { path = "game/common/national_focus" name_field = "id" }
    ## type_key_filter = focus
    type[focus] = {
        path = "game/common/national_focus"
        skip_root_key = focus_tree
        name_field = "id"
    }
    type[country_history] = { path = "game/history/countries" type_per_file = yes }
}
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
focus_tree = {
    id = scalar
    ## cardinality = 0..inf
    focus = {
        id = scalar
        completion_reward = { alias_name[effect] = alias_match_left[effect] }
    }
}
focus = {
    id = scalar
    completion_reward = { alias_name[effect] = alias_match_left[effect] }
}
country_history = { alias_name[effect] = alias_match_left[effect] }
alias[effect:<scripted_effect>] = yes
"#;
    let definition = "my_effect = {\n}\n";
    let tree = "focus_tree = {\n    id = my_tree\n    focus = {\n        id = my_focus\n        completion_reward = {\n            my_effect = yes\n        }\n    }\n}\n";
    let history = "my_effect = yes\n";
    let definition_rel = "game/common/scripted_effects/e.txt";
    let mut server = editor_server_with_rules(
        RULES,
        &[
            (definition_rel, definition),
            ("game/common/national_focus/tree.txt", tree),
            ("game/history/countries/TAG.txt", history),
        ],
    );
    let uri = server.uri(definition_rel);
    let prepared = prepare_call_hierarchy(&mut server, &uri, 0, 2);
    let incoming = server.call(
        "callHierarchy/incomingCalls",
        json!({ "item": prepared["result"][0] }),
    );
    server.stop();
    let mut callers = incoming["result"]
        .as_array()
        .expect("incoming calls")
        .iter()
        .map(|call| call["from"]["detail"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    callers.sort();
    assert_eq!(callers, ["country_history", "focus"], "{incoming}");
}

#[test]
fn call_hierarchy_ranges_use_utf16_columns() {
    let first =
        "first_effect = { log = \"😀\" second_effect = yes } second_effect = { log = yes }\n";
    let first_rel = "game/common/scripted_effects/emoji.txt";
    let mut server = editor_server_with_rules(GOTO_RULES, &[(first_rel, first)]);
    let uri = server.uri(first_rel);
    let prepared = prepare_call_hierarchy(&mut server, &uri, 0, 2);
    let item = prepared["result"][0].clone();
    assert_eq!(item["name"], "first_effect", "{prepared}");
    let outgoing = server.call("callHierarchy/outgoingCalls", json!({ "item": item }));
    let outgoing = outgoing["result"].as_array().expect("outgoing calls");
    let range = &outgoing[0]["fromRanges"][0];
    assert_eq!(range["start"]["line"], 0);
    assert_eq!(range["start"]["character"], 28);
    assert_eq!(range["end"]["character"], 41);

    let second_definition_char = first[..first.rfind("second_effect = {").unwrap()]
        .encode_utf16()
        .count() as u32;
    // At the name's end, an unconverted UTF-16 column lands past the key.
    let name_end_char = second_definition_char + "second_effect".len() as u32;
    let prepared = prepare_call_hierarchy(&mut server, &uri, 0, name_end_char);
    server.stop();
    assert_eq!(prepared["result"][0]["name"], "second_effect", "{prepared}");
    assert_eq!(
        prepared["result"][0]["selectionRange"]["start"]["character"],
        second_definition_char
    );
}

const IDEA_PICTURE_RULES: &str = r#"
types = {
    type[idea] = { path = "game/common/ideas" }
    type[idea_picture] = {
        path = "game/interface"
        skip_root_key = spriteTypes
        name_field = "name"
        name_prefix = GFX_idea_
    }
}
idea = {
    picture = <idea_picture>
}
"#;

const IDEA_PICTURE_FILES: [(&str, &str); 2] = [
    (
        "interface/ideas.gfx",
        "spriteTypes = {\n    spriteType = { name = \"GFX_idea_army_reform\" }\n    spriteType = { name = \"GFX_focus_army_reform\" }\n}\n",
    ),
    ("common/ideas/i.txt", "my_idea = {\n    picture = army\n}\n"),
];

#[test]
fn test_completion_offers_a_prefixed_sprite_by_its_short_name() {
    let result = feature_request(
        IDEA_PICTURE_RULES,
        &IDEA_PICTURE_FILES,
        &[IDEA_PICTURE_FILES[1].0],
        json!({}),
        IDEA_PICTURE_FILES[1].0,
        "textDocument/completion",
        json!({ "position": { "line": 1, "character": 18 } }),
    );
    let labels: Vec<&str> = result["items"]
        .as_array()
        .expect("completion items")
        .iter()
        .filter_map(|item| item["label"].as_str())
        .collect();
    assert!(labels.contains(&"army_reform"), "{result}");
    assert!(
        !labels.iter().any(|label| label.starts_with("GFX_")),
        "only the part after the prefix is a name: {result}"
    );
}

#[test]
fn test_rename_of_a_prefixed_sprite_keeps_the_prefix() {
    let files = [
        IDEA_PICTURE_FILES[0],
        (
            "common/ideas/i.txt",
            "my_idea = {\n    picture = army_reform\n}\n",
        ),
    ];
    let result = feature_request_once(
        IDEA_PICTURE_RULES,
        &files,
        &[files[1].0],
        json!({}),
        files[1].0,
        "textDocument/rename",
        json!({ "position": { "line": 1, "character": 18 }, "newName": "army_reorganisation" }),
    );
    let rewritten = apply_rename_changes(&result, &files);
    assert_eq!(
        rewritten[files[0].0],
        "spriteTypes = {\n    spriteType = { name = \"GFX_idea_army_reorganisation\" }\n    spriteType = { name = \"GFX_focus_army_reform\" }\n}\n",
        "{result}"
    );
    assert_eq!(
        rewritten[files[1].0], "my_idea = {\n    picture = army_reorganisation\n}\n",
        "{result}"
    );
}

#[test]
fn test_references_and_rename_work_from_a_definition_key() {
    // The key of `my_effect = { }` is the instance itself. Its rule names the
    // type, so only the index can say the cursor is on a scripted effect.
    let rules = format!(
        "{GOTO_RULES}\nscripted_effect = {{\n    alias_name[effect] = alias_match_left[effect]\n}}\n"
    );
    let files = &[
        ("common/scripted_effects/e.txt", "my_effect = {\n}\n"),
        (
            "common/decisions/a.txt",
            "adec = {\n    complete_effect = { my_effect = yes }\n}\n",
        ),
    ];
    let at_definition = json!({ "position": { "line": 0, "character": 3 } });
    let request = |method: &str, params: Value| {
        feature_request(
            &rules,
            files,
            &["common/scripted_effects/e.txt"],
            json!({}),
            "common/scripted_effects/e.txt",
            method,
            params,
        )
    };
    let mut references = at_definition.clone();
    references["context"] = json!({ "includeDeclaration": true });
    let result = request("textDocument/references", references);
    let uris: Vec<&str> = result
        .as_array()
        .expect("references array")
        .iter()
        .filter_map(|l| l["uri"].as_str())
        .collect();
    assert!(
        uris.iter().any(|u| u.ends_with("decisions/a.txt"))
            && uris.iter().any(|u| u.ends_with("scripted_effects/e.txt")),
        "{result}"
    );
    let prepared = request("textDocument/prepareRename", at_definition.clone());
    assert_eq!(prepared["start"]["character"], 0, "{prepared}");
    assert_eq!(prepared["end"]["character"], 9, "{prepared}");
    let mut rename = at_definition;
    rename["newName"] = json!("renamed_effect");
    let edit = request("textDocument/rename", rename);
    let text = edit.to_string();
    assert!(
        text.contains("decisions/a.txt") && text.contains("scripted_effects/e.txt"),
        "{edit}"
    );
}

#[test]
fn test_rename_edits_a_reference_inside_a_block() {
    let rules = r#"
types = { type[technology] = { path = "game/common/technologies" } }
technology = {
    path = { leads_to_tech = <technology> }
}
"#;
    let files = [(
        "common/technologies/t.txt",
        "first_tech = {\n    path = { leads_to_tech = second_tech }\n}\nsecond_tech = {\n}\n",
    )];
    let result = feature_request_once(
        rules,
        &files,
        &[files[0].0],
        json!({}),
        files[0].0,
        "textDocument/rename",
        json!({ "position": { "line": 1, "character": 32 }, "newName": "better_tech" }),
    );
    let rewritten = apply_rename_changes(&result, &files);
    assert_eq!(
        rewritten[files[0].0],
        "first_tech = {\n    path = { leads_to_tech = better_tech }\n}\nbetter_tech = {\n}\n",
        "{result}"
    );
}

#[test]
fn test_a_prefixed_sprite_written_in_full_is_found_and_renamed() {
    let files = [
        IDEA_PICTURE_FILES[0],
        (
            "common/ideas/i.txt",
            "my_idea = {\n    picture = army_reform\n}\n",
        ),
        (
            "common/ideas/j.txt",
            "other_idea = {\n    picture = GFX_idea_army_reform\n}\n",
        ),
    ];
    // From the full name, Go to Definition opens the sprite.
    let goto = feature_request_once(
        IDEA_PICTURE_RULES,
        &files,
        &[files[2].0],
        json!({}),
        files[2].0,
        "textDocument/definition",
        json!({ "position": { "line": 1, "character": 24 } }),
    );
    assert!(goto.to_string().contains("ideas.gfx"), "{goto}");
    assert_eq!(goto[0]["range"]["start"]["line"], 1, "{goto}");
    // Renaming from it offers the part after the prefix.
    let prepared = feature_request_once(
        IDEA_PICTURE_RULES,
        &files,
        &[files[2].0],
        json!({}),
        files[2].0,
        "textDocument/prepareRename",
        json!({ "position": { "line": 1, "character": 24 } }),
    );
    assert_eq!(prepared["start"]["character"], 23, "{prepared}");
    assert_eq!(prepared["end"]["character"], 34, "{prepared}");
    // Find References lists both uses, each on its name.
    let refs = feature_request_once(
        IDEA_PICTURE_RULES,
        &files,
        &[files[2].0],
        json!({}),
        files[2].0,
        "textDocument/references",
        json!({ "position": { "line": 1, "character": 24 }, "context": { "includeDeclaration": false } }),
    );
    let mut starts: Vec<(String, u64)> = refs
        .as_array()
        .expect("references")
        .iter()
        .map(|loc| {
            let uri = loc["uri"].as_str().unwrap_or("");
            let file = uri.rsplit('/').next().unwrap_or("").to_string();
            (
                file,
                loc["range"]["start"]["character"].as_u64().unwrap_or(0),
            )
        })
        .collect();
    starts.sort();
    assert_eq!(
        starts,
        [("i.txt".to_string(), 14), ("j.txt".to_string(), 23)],
        "{refs}"
    );
    // A rename from the short name also rewrites the full one, keeping its prefix.
    let result = feature_request_once(
        IDEA_PICTURE_RULES,
        &files,
        &[files[1].0],
        json!({}),
        files[1].0,
        "textDocument/rename",
        json!({ "position": { "line": 1, "character": 18 }, "newName": "army_reorganisation" }),
    );
    let rewritten = apply_rename_changes(&result, &files);
    assert_eq!(
        rewritten[files[2].0], "other_idea = {\n    picture = GFX_idea_army_reorganisation\n}\n",
        "{result}"
    );
    assert_eq!(
        rewritten[files[1].0], "my_idea = {\n    picture = army_reorganisation\n}\n",
        "{result}"
    );
}

/// A sprite whose name starts with `GFX_idea_` is an idea picture under the rest of the name.
#[test]
fn a_sprite_that_is_an_idea_picture_too_is_renamed_as_both() {
    let rules = IDEA_PICTURE_RULES.replace(
        "types = {",
        "decision = { icon = <sprite> }\n\
         types = {\n\
         type[decision] = { path = \"game/common/decisions\" }\n\
         type[sprite] = {\n\
         path = \"game/interface\" skip_root_key = spriteTypes name_field = \"name\"\n\
         }",
    );
    let files = [
        (
            "interface/ideas.gfx",
            "spriteTypes = {\n\
             \tspriteType = { name = \"GFX_idea_gold\" }\n\
             \tspriteType = { name = GFX_idea_iron }\n\
             }\n",
        ),
        ("common/ideas/i.txt", "my_idea = {\n\tpicture = gold\n}\n"),
        (
            "common/decisions/d.txt",
            "first = {\n\ticon = GFX_idea_gold\n}\nsecond = {\n\ticon = GFX_idea_iron\n}\n",
        ),
    ];
    let builder = feature_builder(&rules, &files, json!({}));
    let mut server = feature_start(builder, &files, &[files[1].0, files[2].0]);
    let mut ask = |method: &str, file: usize, (line, character): (u32, u32), extra: Value| {
        let mut params = extra;
        params["textDocument"] = json!({ "uri": server.uri(files[file].0) });
        params["position"] = json!({ "line": line, "character": character });
        server.call(method, params)
    };
    let (gold, gold_icon, iron_icon) = ((1, 12), (1, 10), (4, 10));

    let from_idea = ask(
        "textDocument/rename",
        1,
        gold,
        json!({ "newName": "silver" }),
    );
    let from_icon = ask(
        "textDocument/rename",
        2,
        gold_icon,
        json!({ "newName": "GFX_idea_silver" }),
    );
    for renamed in [from_idea, from_icon] {
        let rewritten = apply_rename_changes(&renamed["result"], &files);
        // Where the whole name changes, its quotes go.
        let bare = |text: &str| text.replace('"', "");
        for (path, text) in &files {
            let expected = bare(&text.replace("gold", "silver"));
            assert_eq!(bare(&rewritten[*path]), expected, "{path}");
        }
    }

    let refused = ask(
        "textDocument/rename",
        2,
        gold_icon,
        json!({ "newName": "GFX_silver" }),
    );
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("the idea_picture 'gold' too") && message.contains("'GFX_idea_'"),
        "{refused}"
    );
    // No idea has this one as its picture.
    let renamed = ask(
        "textDocument/rename",
        2,
        iron_icon,
        json!({ "newName": "GFX_steel" }),
    );
    let rewritten = apply_rename_changes(&renamed["result"], &files);
    for path in [files[0].0, files[2].0] {
        assert!(rewritten[path].contains("= GFX_steel"), "{renamed}");
    }

    let context = json!({ "context": { "includeDeclaration": true } });
    let found = ask("textDocument/references", 1, gold, context);
    server.stop();
    let mut starts: Vec<(&str, u64)> = found["result"]
        .as_array()
        .expect("references")
        .iter()
        .map(|place| {
            let uri = place["uri"].as_str().unwrap();
            let (path, _) = files.iter().find(|(path, _)| uri.ends_with(path)).unwrap();
            let start = &place["range"]["start"]["character"];
            (*path, start.as_u64().unwrap())
        })
        .collect();
    starts.sort_unstable();
    assert_eq!(
        starts,
        [(files[2].0, 8), (files[1].0, 11), (files[0].0, 1)],
        "{found}"
    );
}

const LISTED_AND_LINKED_RULES: &str = r#"
types = {
    type[idea] = { path = "game/common/ideas" }
    type[technology] = { path = "game/common/technologies" }
    type[project] = { path = "game/common/projects" }
    type[scripted_effect] = { path = "game/common/scripted_effects" }
}
idea = { }
technology = { }
project = { }
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
links = {
    owner = { output_scope = country }
    project = { from_data = yes prefix = project: data_source = <project> }
    token = { from_data = yes prefix = token: data_source = <technology> data_source = <idea> }
}
scopes = { Country = { aliases = { country } } Project = { aliases = { project } } }
alias[effect:add_ideas] = <idea>
alias[effect:add_ideas] = { <idea> }
alias[effect:complete_project] = scope[project]
alias[effect:set_variable] = { scalar = variable_field }
alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
alias[effect:add_progress] = float
"#;

/// Two names, each used in every way the rules allow, in one open and one closed
/// file.
fn listed_and_linked_files() -> Vec<(&'static str, String)> {
    let uses = |effect: &str| {
        format!(
            "{effect} = {{\n\
             \tadd_ideas = {{ other_idea my_idea \"my_idea\" }} # my_idea\n\
             \tadd_ideas = my_idea\n\
             \tset_variable = {{ x = token:my_idea }}\n\
             \tcomplete_project = project:my_project\n\
             \tproject:my_project = {{ add_progress = 1 }}\n\
             \tcomplete_project = project:my_project_two\n\
             }}\n"
        )
    };
    vec![
        (
            "common/ideas/ideas.txt",
            "my_idea = { }\nother_idea = { }\n".to_string(),
        ),
        (
            "common/projects/projects.txt",
            "my_project = { }\nmy_project_two = { }\n".to_string(),
        ),
        ("common/scripted_effects/open.txt", uses("open_effect")),
        ("common/scripted_effects/closed.txt", uses("closed_effect")),
    ]
}

/// The answer to `method` at the first `needle` of `file`, two characters in.
fn at_listed_and_linked(file: &str, needle: &str, method: &str, mut params: Value) -> Value {
    let files = listed_and_linked_files();
    let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (*path, &**text)).collect();
    let text = files.iter().find(|(path, _)| *path == file).unwrap().1;
    let at = text.find(needle).expect("needle") + 2;
    let line = text[..at].matches('\n').count();
    let character = at - text[..at].rfind('\n').map_or(0, |newline| newline + 1);
    params["position"] = json!({ "line": line, "character": character });
    feature_request_once(
        LISTED_AND_LINKED_RULES,
        &files,
        &[file, "common/scripted_effects/open.txt"],
        json!({}),
        file,
        method,
        params,
    )
}

#[test]
fn a_name_in_a_list_or_behind_a_prefix_is_renamed_from_everywhere() {
    let files = listed_and_linked_files();
    let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (*path, &**text)).collect();
    let open = "common/scripted_effects/open.txt";
    for (file, needle, name) in [
        ("common/ideas/ideas.txt", "my_idea", "my_idea"),
        (open, "my_idea \"", "my_idea"),
        (open, "my_idea }\n", "my_idea"),
        ("common/projects/projects.txt", "my_project", "my_project"),
        (open, "my_project\n", "my_project"),
        (open, "my_project = ", "my_project"),
    ] {
        let result = at_listed_and_linked(
            file,
            needle,
            "textDocument/rename",
            json!({ "newName": "new" }),
        );
        let rewritten = apply_rename_changes(&result, &files);
        for (path, text) in &files {
            // Every whole word but the one in the comment. A quoted name loses its
            // quotes, because the replacement has none.
            let expected: String = text
                .split_inclusive('\n')
                .map(|line| {
                    let (code, comment) = line.split_at(line.find('#').unwrap_or(line.len()));
                    let code = code
                        .replace(&format!("\"{name}\""), "new")
                        .replace(name, "new")
                        .replace("new_two", &format!("{name}_two"));
                    code + comment
                })
                .collect();
            let actual = rewritten.get(*path).map_or(*text, |text| text);
            assert_eq!(actual, expected, "from {needle:?} in {file}");
        }
    }
}

/// `token:"new name"` is no reference, so a name used behind a prefix cannot get quotes.
#[test]
fn a_quoted_name_is_refused_where_a_use_is_part_of_a_longer_word() {
    let files = listed_and_linked_files();
    let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (*path, &**text)).collect();
    let ideas = files[0].0;
    let builder = feature_builder(LISTED_AND_LINKED_RULES, &files, json!({}));
    let mut server = feature_start(builder, &files, &[ideas]);
    let uri = server.uri(ideas);
    let [my_idea, other_idea] = [0, 1].map(|line| {
        server.call(
            "textDocument/rename",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": 2 },
                "newName": "\"new name\"",
            }),
        )
    });
    server.stop();
    assert_eq!(my_idea["error"]["code"], -32803, "{my_idea}");
    assert!(other_idea["result"]["changes"].is_object(), "{other_idea}");
}

#[test]
fn references_and_goto_cover_names_in_lists_and_behind_prefixes() {
    let open = "common/scripted_effects/open.txt";
    for (file, needle, uses) in [
        ("common/ideas/ideas.txt", "my_idea", 8),
        (open, "my_idea }\n", 8),
        ("common/projects/projects.txt", "my_project", 4),
        (open, "my_project = ", 4),
    ] {
        let params = json!({ "context": { "includeDeclaration": false } });
        let result = at_listed_and_linked(file, needle, "textDocument/references", params);
        assert_eq!(
            result.as_array().map(Vec::len),
            Some(uses),
            "from {needle:?} in {file}: {result}"
        );
        let result = at_listed_and_linked(file, needle, "textDocument/definition", json!({}));
        let definition = format!(
            "{}.txt",
            if needle.contains("idea") {
                "ideas"
            } else {
                "projects"
            }
        );
        assert!(
            result.as_array().is_some_and(|found| found.len() == 1)
                && result[0]["uri"]
                    .as_str()
                    .is_some_and(|uri| uri.ends_with(&definition))
                && result[0]["range"]["start"]["line"] == 0,
            "from {needle:?} in {file}: {result}"
        );
    }
}

const EVENT_AND_TRIGGER_RULES: &str = r#"
types = {
    type[event] = {
        path = "game/events"
        name_field = id
        ## type_key_filter = country_event
        subtype[country_event] = { }
        ## type_key_filter = news_event
        subtype[news_event] = { }
    }
    type[character] = { path = "game/common/characters" }
    type[trait] = { path = "game/common/traits" }
    type[building] = { path = "game/common/buildings" }
    type[scripted_trigger] = { path = "game/common/scripted_triggers" }
    type[decision_category] = { path = "game/common/decisions/categories" }
    type[decision] = { path = "game/common/decisions" path_strict = yes skip_root_key = any }
    type[technology] = { path = "game/common/technologies" skip_root_key = technologies }
    type[ideology] = { path = "game/common/ideologies" }
    type[dynamic_modifier] = { path = "game/common/dynamic_modifiers" }
    type[unit] = { path = "game/common/units" }
    type[subdoctrine] = { path = "game/common/doctrines" }
}
links = { character = { output_scope = character from_data = yes data_source = <character> } }
values = { value[variable] = { party_popularity@<ideology> modifier@enum[modifier_name] } }
enums = {
    enum[modifier_name] = { <ideology>_drift }
    complex_enum[unit_category] = { path = "game/common/unit_tags" name = { enum_name } }
}
event = {
    id = scalar
    trigger = { alias_name[trigger] = alias_match_left[trigger] }
    immediate = { alias_name[effect] = alias_match_left[effect] }
}
character = { name = scalar }
trait = { }
building = { }
scripted_trigger = { alias_name[trigger] = alias_match_left[trigger] }
decision_category = { }
decision = { available = { alias_name[trigger] = alias_match_left[trigger] } }
technology = {
    dependencies = { <technology> = int }
    <unit> = { attack = int }
}
ideology = { }
dynamic_modifier = { alias_keys_field[modifier] = variable_field }
unit = { need = { <unit> = int } }
subdoctrine = {
    enum[unit_category] = { attack = int }
    <unit> = { attack = int }
    rewards = { scalar = { <unit> = { attack = int } } }
}
alias[trigger:<scripted_trigger>] = bool
alias[trigger:<ideology>] = <ideology>
alias[trigger:<ideology>] = variable_field
alias[trigger:has_government] = <ideology>
alias[trigger:check_variable] = { variable_field = variable_field }
alias[trigger:always] = bool
alias[effect:country_event] = <event.country_event>
alias[effect:country_event] = { id = <event.country_event> days = int }
alias[effect:news_event] = { id = <event.news_event> }
alias[effect:any_event] = <event>
alias[effect:add_trait] = <trait>
alias[effect:unlock_category] = <decision_category>
alias[effect:add_modifier] = { alias_name[modifier] = alias_match_left[modifier] }
alias[effect:set_technology] = { <technology> = int popup = bool }
alias[effect:set_variable] = { scalar = variable_field }
alias[effect:swap_trait] = { remove = value[variable] remove = <trait> }
alias[modifier:<building>_max_level] = int
alias[modifier:repair_<building>_speed] = int
alias[modifier:<ideology>_drift] = int
alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
"#;

/// Each file with `|` before every place the name the test asks about stands,
/// and the same files without the marks.
fn assert_every_use_is_found(marked: &[(&str, &str)]) {
    let files: Vec<(&str, String)> = marked
        .iter()
        .map(|(path, text)| (*path, text.replace('|', "")))
        .collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (*path, &**text)).collect();
    let mut uses = Vec::new();
    for (path, text) in marked {
        for (line, text) in text.lines().enumerate() {
            for (nth, (at, _)) in text.match_indices('|').enumerate() {
                uses.push((*path, line, at - nth));
            }
        }
    }
    uses.sort_unstable();
    let positions = |found: &Value| {
        let mut found: Vec<_> = found
            .as_array()
            .into_iter()
            .flatten()
            .map(|place| {
                let uri = place["uri"].as_str().unwrap();
                let (path, _) = files.iter().find(|(path, _)| uri.ends_with(path)).unwrap();
                let start = &place["range"]["start"];
                (
                    *path,
                    start["line"].as_u64().unwrap() as usize,
                    start["character"].as_u64().unwrap() as usize,
                )
            })
            .collect();
        found.sort_unstable();
        found
    };
    // The cursor before the first letter, which on a line of several entries is
    // also where the entry before it ends.
    for &(path, line, character) in &uses {
        let ask = |method: &str, mut params: Value| {
            params["position"] = json!({ "line": line, "character": character });
            feature_request_once(
                EVENT_AND_TRIGGER_RULES,
                &files,
                &[path],
                json!({}),
                path,
                method,
                params,
            )
        };
        let at = format!("{path}:{}:{}", line + 1, character + 1);
        let offered =
            json!([{ "uri": path, "range": ask("textDocument/prepareRename", json!({})) }]);
        assert_eq!(
            positions(&offered),
            [(path, line, character)],
            "offered at {at}"
        );
        let renamed = ask("textDocument/rename", json!({ "newName": "new.9" }));
        let mut edits = Vec::new();
        let changes = renamed["changes"].as_object();
        for (uri, changes) in changes.unwrap_or_else(|| panic!("no edits at {at}: {renamed}")) {
            for change in changes.as_array().unwrap() {
                edits.push(json!({ "uri": uri, "range": change["range"] }));
            }
        }
        assert_eq!(positions(&Value::Array(edits)), uses, "rename at {at}");
        let found = ask(
            "textDocument/references",
            json!({ "context": { "includeDeclaration": false } }),
        );
        let found = positions(&found);
        let missing: Vec<_> = uses.iter().filter(|at| !found.contains(at)).collect();
        assert!(
            // Every place but the definition.
            found.len() + 1 == uses.len() && missing.len() == 1,
            "references at {at}: {found:?}"
        );
        let &(defined_in, defined_at, _) = missing[0];
        if *missing[0] != (path, line, character) {
            let leads_to = positions(&ask("textDocument/definition", json!({})));
            assert!(
                // An event starts above its `id`.
                matches!(leads_to[..], [(to, start, _)] if to == defined_in && start <= defined_at),
                "definition at {at}: {leads_to:?}"
            );
        }
    }
}

#[test]
fn an_event_is_found_from_its_id_and_from_every_kind_of_call() {
    assert_every_use_is_found(&[
        (
            "events/a.txt",
            "country_event = {\n\
             \tid = |my.1\n\
             \timmediate = { country_event = my.10 country_event = |my.1 }\n\
             }\n\
             country_event = {\n\
             \tid = my.10\n\
             \timmediate = { country_event = { id = |my.1 days = 2 } any_event = |my.1 }\n\
             }\n",
        ),
        (
            "events/b.txt",
            "news_event = {\n\
             \tid = other.1\n\
             \timmediate = { my_general = { country_event = |my.1 } }\n\
             }\n",
        ),
        ("common/characters/a.txt", "my_general = { name = a }\n"),
    ]);
}

#[test]
fn names_next_to_each_other_on_a_line_are_all_found() {
    assert_every_use_is_found(&[
        (
            "common/scripted_triggers/a.txt",
            "one = { always = yes }\n|two = { one = yes }\nthree = { always = yes |two = yes }\n",
        ),
        (
            "events/a.txt",
            "country_event = { id = my.1 trigger = { one = yes |two = yes three = no |two = no } }\n",
        ),
    ]);
}

#[test]
fn names_inside_a_longer_key_are_found() {
    assert_every_use_is_found(&[
        (
            "common/buildings/a.txt",
            "|bunker = { }\nbunker_max_level_two = { }\n",
        ),
        (
            "events/a.txt",
            "country_event = {\n\
             \tid = my.1\n\
             \timmediate = {\n\
             \t\tadd_modifier = { |bunker_max_level = 1 repair_|bunker_speed = 2 }\n\
             \t\tadd_modifier = { bunker_max_level_two_max_level = 1 }\n\
             \t}\n\
             }\n",
        ),
    ]);
}

#[test]
fn names_inside_a_characters_block_are_found() {
    assert_every_use_is_found(&[
        ("common/traits/a.txt", "|brave = { }\ncalm = { }\n"),
        ("common/characters/a.txt", "my_general = { name = a }\n"),
        (
            "events/a.txt",
            "country_event = {\n\
             \tid = my.1\n\
             \timmediate = {\n\
             \t\tmy_general = { add_trait = calm add_trait = |brave }\n\
             \t\tmy_general = { add_trait = |brave }\n\
             \t}\n\
             }\n",
        ),
    ]);
}

#[test]
fn a_decision_category_is_found_around_its_decisions() {
    assert_every_use_is_found(&[
        (
            "common/decisions/categories/a.txt",
            "|economy = { }\neconomy_two = { }\n",
        ),
        (
            "common/decisions/a.txt",
            "|economy = {\n\
             \ta_decision = { available = { always = yes } }\n\
             }\n\
             economy_two = { economy = { available = { always = yes } } }\n\
             |economy = { another = { available = { always = yes } } }\n",
        ),
        (
            "events/a.txt",
            "country_event = { id = my.1 immediate = { unlock_category = |economy } }\n",
        ),
    ]);
}

#[test]
fn names_used_as_a_key_are_found() {
    assert_every_use_is_found(&[
        (
            "common/technologies/a.txt",
            "technologies = {\n\
             \t|radio = { tank = { attack = 1 } }\n\
             \tradar = { dependencies = { |radio = 1 } }\n\
             }\n",
        ),
        (
            "events/a.txt",
            "country_event = {\n\
             \tid = my.1\n\
             \timmediate = { set_technology = { radar = 1 |Radio = 1 popup = no } }\n\
             }\n",
        ),
        ("common/units/a.txt", "tank = { }\nradio = { }\n"),
    ]);
    assert_every_use_is_found(&[
        (
            "common/units/a.txt",
            "|tank = { }\ntank_two = { need = { |tank = 2 } }\n",
        ),
        ("common/unit_tags/a.txt", "armor = { }\n"),
        (
            "common/doctrines/a.txt",
            "my_doctrine = {\n\
             \tarmor = { attack = 1 }\n\
             \t|tank = { attack = 1 }\n\
             \trewards = { tank = { |tank = { attack = 1 } } }\n\
             }\n",
        ),
        (
            "common/technologies/a.txt",
            "technologies = { radio = { |tank = { attack = 1 } } }\n",
        ),
    ]);
}

#[test]
fn names_behind_a_prefix_and_in_modifiers_are_found() {
    assert_every_use_is_found(&[
        ("common/ideologies/a.txt", "|left = { }\nright = { }\n"),
        (
            "common/dynamic_modifiers/a.txt",
            "my_modifier = { |left_drift = my_variable right_drift = 1 }\n",
        ),
        (
            "events/a.txt",
            "country_event = {\n\
             \tid = my.1\n\
             \ttrigger = {\n\
             \t\thas_government = |Left |left = right |left < 0.5\n\
             \t\tcheck_variable = { ROOT.party_popularity@|left > party_popularity@right }\n\
             \t}\n\
             \timmediate = {\n\
             \t\tset_variable = { my_variable = party_popularity@|left }\n\
             \t\tset_variable = { my_variable = modifier@|left_drift }\n\
             \t\tadd_modifier = { |left_drift = 1 }\n\
             \t}\n\
             }\n",
        ),
    ]);
}

/// The text of an ideology has its name. The text is used where the whole name stands, the
/// ideology also in a longer name.
#[test]
fn a_name_with_a_text_is_found_in_longer_names_too() {
    let event = "country_event = { id = my.1 trigger = { has_government = left } }\n";
    let files = [
        (
            "common/dynamic_modifiers/a.txt",
            "my_modifier = { left_drift = 1 }\n",
        ),
        ("common/ideologies/a.txt", "left = { }\n"),
        ("events/a.txt", event),
        (
            "localisation/a_l_english.yml",
            "l_english:\n left:0 \"Left\"\n",
        ),
    ];
    let found = feature_request_once(
        EVENT_AND_TRIGGER_RULES,
        &files,
        &["events/a.txt"],
        json!({}),
        "events/a.txt",
        "textDocument/references",
        json!({
            "position": { "line": 0, "character": event.find("left").unwrap() },
            "context": { "includeDeclaration": true },
        }),
    );
    let mut found = locations(&found);
    found.sort_unstable();
    assert_eq!(found.len(), files.len(), "{found:?}");
    for ((uri, _), (path, _)) in found.iter().zip(files) {
        assert!(uri.ends_with(path), "{path} in {found:?}");
    }
}

#[test]
fn a_name_that_could_also_be_a_variable_is_found() {
    assert_every_use_is_found(&[
        ("common/traits/a.txt", "|brave = { }\n"),
        (
            "events/a.txt",
            "country_event = { id = my.1 immediate = { swap_trait = { remove = |brave } } }\n",
        ),
    ]);
}
