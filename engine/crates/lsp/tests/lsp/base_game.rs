//! The base game: a file of it, or of a parent mod, counts only while no layer above has a file
//! of the same path, and a folder that does not hold the game is told to the user.

use std::path::{Path, PathBuf};

use cwtools_test_support::write_tree;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::common::{
    ServerBuilder, TestServer, definition_locations, diagnostics_of, watched_created,
    watched_deleted,
};
use crate::parent_mods::PARENT_MOD_RULES;

const DECISION: &str = "common/decisions/d.txt";
const DECISION_TEXT: &str = "my_decision = {
    complete_effect = {
        shared_effect = yes
        kept_effect = yes
        lost_effect = yes
    }
    desc = LOST_KEY
}
";
const SCRIPT: &str = "common/scripted_effects/shared.txt";
const TEXTS: &str = "localisation/english/shared_l_english.yml";
/// The copies that replace the two files of `write_lower_layer`. They lack `lost_effect` and
/// `LOST_KEY`.
const OUR_SCRIPT: &str = "shared_effect = { }\n";
const OUR_TEXTS: &str = "\u{feff}l_english:\n SHARED_KEY:0 \"Ours\"\n";

/// A mod with its own copy of two of the three files that `write_lower_layer` writes.
fn replacing_mod() -> ServerBuilder {
    TestServer::builder()
        .rules(PARENT_MOD_RULES)
        .file(SCRIPT, OUR_SCRIPT)
        .file(TEXTS, OUR_TEXTS)
        .file(DECISION, DECISION_TEXT)
}

fn write_lower_layer(root: &Path) {
    for (rel, text) in [
        (SCRIPT, "lost_effect = { }\nshared_effect = { }\n"),
        (
            TEXTS,
            "\u{feff}l_english:\n SHARED_KEY:0 \"Theirs\"\n LOST_KEY:0 \"Lost\"\n",
        ),
        ("common/scripted_effects/other.txt", "kept_effect = { }\n"),
    ] {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

fn base_game_caches(dir: &TempDir) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir.path()).unwrap().flatten();
    let files = entries.map(|entry| entry.path());
    files
        .filter(|path| path.extension().is_some_and(|ext| ext == "cwv"))
        .collect()
}

/// Read the diagnostics of the decision until just `names` are reported as unknown.
fn wait_for_unknown(server: &mut TestServer, names: &[&str]) {
    let all = ["shared_effect", "kept_effect", "lost_effect", "LOST_KEY"];
    server.read_until(&format!("just {names:?} to be unknown"), |frame| {
        if frame["method"] != "textDocument/publishDiagnostics"
            || !frame["params"]["uri"].as_str().unwrap().ends_with(DECISION)
        {
            return false;
        }
        let messages: Vec<&str> = diagnostics_of(frame)
            .iter()
            .filter_map(|diagnostic| diagnostic["message"].as_str())
            .collect();
        let unknown = all.into_iter().filter(|name| {
            let named = |message: &&str| message.contains(name);
            messages.iter().any(named)
        });
        unknown.eq(names.iter().copied())
    });
}

/// The lines, counted from 0, where `shared_effect` is defined. It is on line 1 of the lower
/// layer's file and on line 0 of the mod's.
fn shared_effect_lines(server: &mut TestServer) -> Vec<u32> {
    let found = definition_locations(server, DECISION, 2, 10, 50);
    found.into_iter().map(|(_, line)| line).collect()
}

fn names_come_and_go_with_the_file_of_the_mod(layer: &str) {
    let lower = tempfile::tempdir().unwrap();
    write_lower_layer(lower.path());
    let root = lower.path().to_string_lossy();
    let mut server = replacing_mod()
        .vanilla()
        .init_opts(match layer {
            "vanilla" => json!({ "vanilla": root }),
            _ => json!({ "parentMods": [root] }),
        })
        .spawn();
    server.initialized();
    wait_for_unknown(&mut server, &["lost_effect", "LOST_KEY"]);
    server.open(DECISION, DECISION_TEXT);
    assert_eq!(shared_effect_lines(&mut server), [0]);

    for (rel, still_unknown, lines) in [(SCRIPT, "LOST_KEY", [1]), (TEXTS, "lost_effect", [0])] {
        let ours = std::fs::read(server.path(rel)).unwrap();
        let uri = [server.uri(rel)];
        std::fs::remove_file(server.path(rel)).unwrap();
        server.send(&watched_deleted(&uri));
        wait_for_unknown(&mut server, &[still_unknown]);
        assert_eq!(shared_effect_lines(&mut server), lines, "without {rel}");

        server.write_file(rel, ours);
        server.send(&watched_created(&uri));
        wait_for_unknown(&mut server, &["lost_effect", "LOST_KEY"]);
        assert_eq!(shared_effect_lines(&mut server), [0], "with {rel} again");
    }
    server.stop();
}

#[test]
fn names_of_a_base_game_file_count_only_without_the_mods_copy() {
    names_come_and_go_with_the_file_of_the_mod("vanilla");
}

#[test]
fn names_of_a_parent_mods_file_count_only_without_the_mods_copy() {
    names_come_and_go_with_the_file_of_the_mod("parentMods");
}

#[test]
fn a_parent_mods_copy_replaces_the_file_of_the_base_game() {
    let game = tempfile::tempdir().unwrap();
    write_lower_layer(game.path());
    let parent = write_tree(&[(SCRIPT, OUR_SCRIPT), (TEXTS, OUR_TEXTS)]);
    let mut server = TestServer::builder()
        .rules(PARENT_MOD_RULES)
        .file(DECISION, DECISION_TEXT)
        .init_opts(json!({
            "vanilla": game.path().to_string_lossy(),
            "parentMods": [parent.path().to_string_lossy()],
        }))
        .spawn();
    server.initialized();
    wait_for_unknown(&mut server, &["lost_effect", "LOST_KEY"]);
    server.stop();
}

#[test]
fn a_name_the_mod_took_over_with_the_file_can_be_renamed() {
    let game = tempfile::tempdir().unwrap();
    write_lower_layer(game.path());
    let mut server = replacing_mod()
        .init_opts(json!({ "vanilla": game.path().to_string_lossy() }))
        .spawn_scanned();
    server.open_and_wait(DECISION, DECISION_TEXT);
    let mut rename = |line: u32| {
        server.call(
            "textDocument/rename",
            json!({
                "textDocument": { "uri": server.uri(DECISION) },
                "position": { "line": line, "character": 10 },
                "newName": "new_effect",
            }),
        )
    };
    let taken_over = rename(2);
    let of_the_game = rename(3);
    server.stop();

    let changes = taken_over["result"]["changes"].as_object();
    let mut files: Vec<&str> = changes
        .unwrap_or_else(|| panic!("the rename must go through: {taken_over}"))
        .keys()
        .map(|uri| if uri.ends_with(SCRIPT) { SCRIPT } else { uri })
        .collect();
    files.sort_unstable();
    assert_eq!(files.len(), 2, "{taken_over}");
    assert_eq!(files[0], SCRIPT, "{taken_over}");
    assert!(files[1].ends_with(DECISION), "{taken_over}");
    assert!(
        of_the_game["error"].is_object(),
        "a name that only the base game defines stays: {of_the_game}"
    );
}

#[test]
fn a_supplied_cache_counts_without_the_files_the_mod_replaces() {
    let game = tempfile::tempdir().unwrap();
    write_lower_layer(game.path());
    let options = |caches: &TempDir| {
        json!({
            "vanilla": game.path().to_string_lossy(),
            "cacheDir": caches.path().to_string_lossy(),
        })
    };

    // Another mod, which replaces nothing, makes the cache.
    let made = tempfile::tempdir().unwrap();
    let another_mod = TestServer::builder()
        .rules(PARENT_MOD_RULES)
        .init_opts(options(&made));
    another_mod.spawn_scanned().stop();
    let [cache] = &base_game_caches(&made)[..] else {
        panic!("one base-game cache expected");
    };

    let unused = tempfile::tempdir().unwrap();
    let mut server = replacing_mod()
        .init_opts(options(&unused))
        .init_opts(json!({ "vanillaCache": cache.to_string_lossy() }))
        .spawn();
    server.initialized();
    wait_for_unknown(&mut server, &["lost_effect", "LOST_KEY"]);
    server.stop();
    let written = base_game_caches(&unused);
    assert!(written.is_empty(), "the supplied one was not used");
}

/// Run the startup scan to its end. The messages it showed, each with its type.
fn shown_by_the_startup_scan(server: &mut TestServer) -> Vec<Value> {
    let mut shown = Vec::new();
    server.initialized();
    server.read_until("the scan to finish", |frame| {
        if frame["method"] == "window/showMessage" {
            shown.push(frame["params"].clone());
        }
        frame["method"] == "loadingBar" && frame["params"]["enable"] == Value::Bool(false)
    });
    shown
}

#[test]
fn a_folder_without_the_game_is_told_once_and_not_used() {
    let tmp = tempfile::tempdir().unwrap();
    let wrong = tmp.path().join("Hearts of Iron IV").join("history");
    std::fs::create_dir_all(wrong.join("states")).unwrap();
    for folder in [wrong, tmp.path().join("no such folder")] {
        let caches = tempfile::tempdir().unwrap();
        let mut server = replacing_mod()
            .init_opts(json!({
                "vanilla": folder.to_string_lossy(),
                "cacheDir": caches.path().to_string_lossy(),
            }))
            .spawn();

        let shown = shown_by_the_startup_scan(&mut server);
        let [warning] = &shown[..] else {
            panic!("one message expected: {shown:?}");
        };
        assert_eq!(warning["type"], 2, "{warning}");
        let text = warning["message"].as_str().unwrap();
        assert!(text.contains(&*folder.to_string_lossy()), "{text}");
        assert!(text.contains("cwtools.cache.hoi4"), "{text}");

        let mut command = |name: &str| {
            server.request(
                "workspace/executeCommand",
                json!({ "command": name, "arguments": [] }),
            )
        };
        let rebuilt = command("cacheVanilla");
        let report = command("getSetupReport");
        server.stop();
        let rebuilt = rebuilt.as_str().unwrap();
        assert!(
            rebuilt.contains("nothing was rebuilt"),
            "no cache can be made of nothing: {rebuilt}"
        );
        assert_eq!(report["vanilla"]["dir"], Value::Null, "{report}");
        assert_eq!(report["vanilla"]["merged"], Value::Bool(false), "{report}");
        assert!(base_game_caches(&caches).is_empty());
    }
}

#[test]
fn a_wrong_folder_leaves_the_game_to_be_found() {
    let home = tempfile::tempdir().unwrap();
    let steam_library = home.path().join(".steam/steam/steamapps/common");
    let game = steam_library.join("Hearts of Iron IV");
    write_lower_layer(&game);
    let mut server = replacing_mod()
        .env("HOME", home.path())
        .init_opts(json!({ "vanilla": game.join("localisation").to_string_lossy() }))
        .spawn();
    server.initialized();
    server.read_until("a warning about the folder", |frame| {
        frame["method"] == "window/showMessage"
    });
    // Without a base game nothing is reported as unknown.
    wait_for_unknown(&mut server, &["lost_effect", "LOST_KEY"]);
    server.stop();
}
