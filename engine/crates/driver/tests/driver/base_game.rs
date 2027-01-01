//! Which names of the base game a mod can still use, and what a base game folder without the
//! game in it does.

use std::path::Path;

use cwtools_driver::{Session, SessionConfig, SessionWithFiles, VanillaCacheAuto};
use cwtools_index::vanilla_cache;
use cwtools_test_support::write_zip;

use crate::common::{THING_RULES, workspace_config, write_tree};

const RULES: &str = r#"
types = { type[thing] = { path = "game/common/things" } }
enums = { complex_enum[stat] = { path = "game/common/stats" name = { enum_name = scalar } } }
alias[effect:set_flag] = value_set[flag]
alias[effect:set_variable] = { value_set[variable] = scalar }
"#;

/// A definition of `<name>_thing` that also sets a flag and a variable.
fn thing(name: &str) -> String {
    format!("{name}_thing = {{ set_flag = {name}_flag set_variable = {{ {name}_var = 1 }} }}\n")
}

fn loc(name: &str) -> String {
    format!("\u{feff}l_english:\n {name}_key:0 \"Text\"\n")
}

/// Which kinds of name that start with `name` the session knows.
fn known(session: &Session, name: &str) -> Vec<&'static str> {
    let index = session.type_index();
    let is = |kind: &str| format!("{name}_{kind}");
    let mut known = Vec::new();
    for (kind, found) in [
        ("thing", index.contains("thing", &is("thing"))),
        ("flag", index.value_set_values.contains("flag", &is("flag"))),
        ("var", index.var_index.contains(&is("var"))),
        (
            "stat",
            index.complex_enum_values.contains("stat", &is("stat")),
        ),
        ("key", session.loc_index().exists_any(&is("key"))),
    ] {
        if found {
            known.push(kind);
        }
    }
    known
}

/// Load the workspace in every way there is to get at the base game: from the install, from the
/// install while writing the managed cache, from that cache, and from the cache without an install.
fn load_every_way<'a>(
    workspace: &Path,
    config: impl Fn() -> SessionConfig<'a>,
) -> Vec<(&'static str, SessionWithFiles)> {
    let cache_dir = workspace.join("cache");
    let mut sessions = Vec::new();
    for way in ["install", "first run", "cached run"] {
        let mut config = config();
        config.vanilla = Some(workspace.join("vanilla"));
        config.vanilla_cache_auto = (way != "install").then(|| VanillaCacheAuto {
            dir: cache_dir.clone(),
            refresh: false,
        });
        sessions.push((way, Session::load(config)));
    }
    let caches: Vec<_> = std::fs::read_dir(&cache_dir).unwrap().flatten().collect();
    assert_eq!(caches.len(), 1, "the runs share one cache");
    let mut config = config();
    config.vanilla_cache = Some(vanilla_cache::load(&caches[0].path()).unwrap().2);
    sessions.push(("cache alone", Session::load(config)));
    sessions
}

#[test]
fn a_replaced_base_game_file_defines_nothing() {
    let ws = write_tree(&[
        ("rules/rules.cwt", RULES),
        ("vanilla/common/things/gone.txt", &thing("gone")),
        ("vanilla/common/things/kept.txt", &thing("kept")),
        ("vanilla/common/things/parent.txt", &thing("parent_gone")),
        ("vanilla/common/stats/gone.txt", "stats = { gone_stat = 1 }"),
        ("vanilla/common/stats/kept.txt", "stats = { kept_stat = 1 }"),
        (
            "vanilla/localisation/english/gone_l_english.yml",
            &loc("gone"),
        ),
        (
            "vanilla/localisation/english/kept_l_english.yml",
            &loc("kept"),
        ),
        // The game mounts this pack as a folder, and the one below as an archive.
        ("vanilla/dlc/dlc002/dlc002.dlc", "path = dlc/dlc002/"),
        (
            "vanilla/dlc/dlc002/common/things/folder.txt",
            &thing("folder"),
        ),
        (
            "vanilla/dlc/dlc002/localisation/english/folder_l_english.yml",
            &loc("folder"),
        ),
        ("mod/common/things/Gone.txt", "own_thing = { }"),
        ("mod/common/things/packed.txt", "# replaced by nothing"),
        ("mod/common/things/folder.txt", "# replaced by nothing"),
        ("mod/common/stats/gone.txt", "stats = { own_stat = 1 }"),
        ("mod/localisation/english/gone_l_english.yml", &loc("own")),
        ("mod/localisation/english/packed_l_english.yml", &loc("own")),
        ("mod/localisation/english/folder_l_english.yml", &loc("own")),
        // The same name in another folder is another file.
        ("mod/localisation/kept_l_english.yml", &loc("own")),
        ("parent/common/things/parent.txt", "from_parent_thing = { }"),
        (
            "vanilla/localisation/english/parent_l_english.yml",
            &loc("parent_gone"),
        ),
        (
            "parent/localisation/english/parent_l_english.yml",
            &loc("from_parent"),
        ),
    ]);
    write_zip(
        &ws.path().join("vanilla/dlc/dlc001/dlc001.zip"),
        &[
            ("common/things/packed.txt", &thing("packed")),
            ("localisation/english/packed_l_english.yml", &loc("packed")),
        ],
    );

    let sessions = load_every_way(ws.path(), || {
        let mut config = workspace_config(ws.path());
        config.parent_roots = vec![ws.path().join("parent")];
        config
    });
    for (way, session) in sessions {
        for gone in ["gone", "packed", "folder", "parent_gone"] {
            assert_eq!(known(&session, gone), [""; 0], "{way}: {gone}");
        }
        let all = ["thing", "flag", "var", "stat", "key"];
        assert_eq!(known(&session, "kept"), all, "{way}");
        assert_eq!(known(&session, "own"), ["thing", "stat", "key"], "{way}");
        assert_eq!(known(&session, "from_parent"), ["thing", "key"], "{way}");
        assert!(!session.is_incomplete(), "{way}");
        for file in ["gone.txt", "packed.txt", "folder.txt"] {
            let file = format!("common/things/{file}");
            assert!(
                session.type_index().file_index.contains(&file),
                "{way}: {file} is still a file of the game"
            );
        }
    }
}

#[test]
fn a_file_the_mod_ignores_replaces_nothing() {
    let ws = write_tree(&[
        ("rules/rules.cwt", RULES),
        ("vanilla/common/things/both.txt", &thing("vanilla")),
        ("mod/common/things/both.txt", &thing("own")),
        (
            "vanilla/localisation/english/b_l_english.yml",
            &loc("vanilla"),
        ),
        ("mod/localisation/english/b_l_english.yml", &loc("own")),
    ]);
    let ignored = ["both.txt".to_string(), "b_l_english.yml".to_string()];
    let sessions = load_every_way(ws.path(), || {
        let mut config = workspace_config(ws.path());
        config.ignore_files = &ignored;
        config
    });
    for (way, session) in sessions {
        assert_eq!(
            known(&session, "vanilla"),
            ["thing", "flag", "var", "key"],
            "{way}"
        );
        assert_eq!(known(&session, "own"), [""; 0], "{way}");
    }
}

#[test]
fn the_mods_of_a_folder_with_several_replace_nothing() {
    let ws = write_tree(&[
        ("rules/rules.cwt", RULES),
        ("vanilla/common/things/both.txt", &thing("vanilla")),
        ("mod/mod/one.mod", "path = \"mod/one\""),
        ("mod/mod/one/common/things/both.txt", &thing("own")),
    ]);
    for (way, session) in load_every_way(ws.path(), || workspace_config(ws.path())) {
        for name in ["vanilla", "own"] {
            assert_eq!(known(&session, name), ["thing", "flag", "var"], "{way}");
        }
    }
}

/// #2052: any folder was taken for the base game, and an empty one hid nothing and said nothing.
#[test]
fn a_folder_without_the_game_is_no_base_game() {
    for vanilla in ["vanilla", "vanilla/common", "missing"] {
        let ws = write_tree(&[
            ("rules/rules.cwt", THING_RULES),
            ("vanilla/common/things/x.txt", "vanilla_thing = { }"),
            ("vanilla/common/readme.txt", "thing = { }"),
            ("mod/common/things/m.txt", "my_thing = { }"),
        ]);
        let cache_dir = ws.path().join("cache");
        let mut config = workspace_config(ws.path());
        config.vanilla = Some(ws.path().join(vanilla));
        config.vanilla_cache_auto = Some(VanillaCacheAuto {
            dir: cache_dir.clone(),
            refresh: false,
        });
        let session = Session::load(config);
        let is_the_game = vanilla == "vanilla";
        assert_eq!(session.discovery_failed, !is_the_game, "{vanilla}");
        assert_eq!(cache_dir.exists(), is_the_game, "{vanilla}");
        let index = session.type_index();
        assert_eq!(index.contains("thing", "vanilla_thing"), is_the_game);
        assert!(index.contains("thing", "my_thing"), "{vanilla}");
    }
}
