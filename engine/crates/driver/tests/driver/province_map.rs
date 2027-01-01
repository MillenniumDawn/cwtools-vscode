//! `map/definition.csv` as the source of `enum[provinces]`.

use std::path::{Path, PathBuf};

use cwtools_driver::{
    Session, SessionWithFiles, VanillaCacheAuto, province_map_file, uses_province_map,
};
use cwtools_game::constants::Game;
use cwtools_index::ProvinceKind;
use cwtools_test_support::write_tree;
use tempfile::TempDir;

use crate::common::workspace_config;

const RULES: &str = r#"
types = {
    type[strategic_region] = {
        path = "game/map/strategicregions"
    }
    type[thing] = {
        path = "game/common/things"
    }
}
strategic_region = {
    provinces = {
        ## cardinality = 0..inf
        enum[provinces]
    }
}
thing = {
    ## cardinality = 0..inf
    province = enum[provinces]
    ## cardinality = 0..inf
    provinces = {
        ## cardinality = 0..inf
        enum[provinces]
    }
    ## cardinality = 0..inf
    buildings = {
        ## cardinality = 0..inf
        enum[provinces] = int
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

fn load(root: &Path, vanilla: bool, parents: &[&str]) -> SessionWithFiles {
    let mut config = workspace_config(root);
    config.vanilla = vanilla.then(|| root.join("vanilla"));
    config.parent_roots = parents.iter().map(|parent| root.join(parent)).collect();
    Session::load(config)
}

/// `(file name, line, code)` of every diagnostic.
fn reports(session: &SessionWithFiles) -> Vec<(String, u32, String)> {
    let mut reports: Vec<_> = session
        .validate_all()
        .into_iter()
        .flat_map(|(path, errors)| {
            let file = path.file_name().unwrap().to_string_lossy().into_owned();
            errors.into_iter().map(move |error| {
                let code = error.code.unwrap_or_default().to_string();
                (file.clone(), error.line, code)
            })
        })
        .collect();
    reports.sort();
    reports
}

/// The lines of the single thing file that are reported.
fn lines(session: &SessionWithFiles) -> Vec<u32> {
    let mut lines: Vec<u32> = reports(session)
        .into_iter()
        .map(|(_, line, _)| line)
        .collect();
    lines.dedup();
    lines
}

#[test]
fn an_id_off_the_map_is_reported_wherever_a_province_is_expected() {
    let tmp = workspace(&[
        ("mod/map/definition.csv", &definition(&[1, 2])),
        (
            "mod/common/things/a.txt",
            "t = {\n\
             province = 1\n\
             province = 9\n\
             province = \"8\"\n\
             province = \"2\"\n\
             province = 0\n\
             province = var:target\n\
             provinces = {\n\
             2\n\
             7\n\
             }\n\
             buildings = {\n\
             1 = 1\n\
             6 = 1\n\
             }\n\
             }\n",
        ),
    ]);

    let session = load(tmp.path(), false, &[]);

    assert_eq!(lines(&session), [3, 4, 10, 14], "{:?}", reports(&session));
    let provinces = session.type_index().provinces.as_deref().unwrap();
    assert_eq!(
        provinces.iter().collect::<Vec<_>>(),
        [(1, ProvinceKind::Land), (2, ProvinceKind::Land)]
    );
}

#[test]
fn an_unknown_id_in_a_strategic_region_is_reported_and_does_not_become_valid() {
    let tmp = workspace(&[
        ("mod/map/definition.csv", &definition(&[1])),
        (
            "mod/map/strategicregions/r.txt",
            "r = {\nprovinces = {\n1\n5\n}\n}\n",
        ),
        ("mod/common/things/a.txt", "t = {\nprovince = 5\n}\n"),
    ]);

    let session = load(tmp.path(), false, &[]);

    let found: Vec<_> = reports(&session)
        .into_iter()
        .map(|(file, line, _)| (file, line))
        .collect();
    assert_eq!(found, [("a.txt".to_string(), 2), ("r.txt".to_string(), 4)]);
}

#[test]
fn the_highest_layer_with_a_map_supplies_all_of_it() {
    let things = "t = {\nprovince = 1\nprovince = 2\nprovince = 3\n}\n";
    let base = definition(&[1]);
    let parent = definition(&[2]);
    let own = definition(&[3]);

    let only_base = workspace(&[
        ("vanilla/map/definition.csv", &base),
        ("mod/common/things/a.txt", things),
    ]);
    assert_eq!(lines(&load(only_base.path(), true, &[])), [3, 4]);

    let with_parent = workspace(&[
        ("vanilla/map/definition.csv", &base),
        ("parent/map/definition.csv", &parent),
        ("mod/common/things/a.txt", things),
    ]);
    assert_eq!(lines(&load(with_parent.path(), true, &["parent"])), [2, 4]);

    let with_own = workspace(&[
        ("vanilla/map/definition.csv", &base),
        ("parent/map/definition.csv", &parent),
        ("mod/map/definition.csv", &own),
        ("mod/common/things/a.txt", things),
    ]);
    assert_eq!(lines(&load(with_own.path(), true, &["parent"])), [2, 3]);
}

#[test]
fn nothing_is_checked_without_a_usable_map() {
    let things = "t = {\nprovince = 9\nprovinces = {\n8\n}\nbuildings = {\n7 = 1\n}\n}\n";
    let none = workspace(&[("mod/common/things/a.txt", things)]);
    let session = load(none.path(), false, &[]);
    assert!(reports(&session).is_empty(), "{:?}", reports(&session));
    assert!(session.type_index().provinces.is_none());

    // The mod's own map is the one in effect, so the base game's does not stand in for it.
    let broken = workspace(&[
        ("vanilla/map/definition.csv", &definition(&[1])),
        (
            "mod/map/definition.csv",
            "not;a;map\nat;all\n1;0;0;0;land\n",
        ),
        ("mod/common/things/a.txt", things),
    ]);
    let session = load(broken.path(), true, &[]);
    assert!(reports(&session).is_empty(), "{:?}", reports(&session));
    assert!(session.type_index().provinces.is_none());
}

#[test]
fn a_cold_and_a_warm_base_game_cache_check_the_same_provinces() {
    let tmp = workspace(&[
        ("vanilla/map/definition.csv", &definition(&[1])),
        (
            "vanilla/map/strategicregions/r.txt",
            "r = {\nprovinces = {\n1\n5\n}\n}\n",
        ),
        ("vanilla/common/things/b.txt", ""),
        ("mod/common/things/a.txt", "t = {\nprovince = 5\n}\n"),
    ]);
    let load = || {
        let mut config = workspace_config(tmp.path());
        config.vanilla = Some(tmp.path().join("vanilla"));
        config.vanilla_cache_auto = Some(VanillaCacheAuto {
            dir: tmp.path().join("cache"),
            refresh: false,
        });
        Session::load(config)
    };

    let cold = reports(&load());
    assert!(
        std::fs::read_dir(tmp.path().join("cache"))
            .unwrap()
            .next()
            .is_some(),
        "the first load should write the base-game cache"
    );
    let warm = reports(&load());

    assert_eq!(cold.len(), 1, "{cold:?}");
    assert_eq!(warm, cold);
}

#[test]
fn the_map_in_effect_follows_replace_paths_ignore_settings_and_name_case() {
    let tmp = write_tree(&[
        ("vanilla/map/definition.csv", ""),
        ("mod/common/x.txt", ""),
        ("cased/Map/Definition.CSV", ""),
        ("replacing/common/x.txt", ""),
        ("replacing/descriptor.mod", "replace_path = \"map\"\n"),
    ]);
    let root = tmp.path();
    let vanilla = root.join("vanilla");
    let resolve = |workspace: &str, parents: &[PathBuf], files: &[String], dirs: &[String]| {
        province_map_file(&root.join(workspace), parents, Some(&vanilla), files, dirs)
    };
    let base = vanilla.join("map").join("definition.csv");
    let cased = root.join("cased").join("Map").join("Definition.CSV");

    assert_eq!(resolve("mod", &[], &[], &[]), Some(base.clone()));
    assert_eq!(resolve("cased", &[], &[], &[]), Some(cased.clone()));
    assert_eq!(resolve("mod", &[root.join("cased")], &[], &[]), Some(cased));
    assert_eq!(resolve("replacing", &[], &[], &[]), None);
    assert_eq!(resolve("mod", &[root.join("replacing")], &[], &[]), None);
    for (files, dirs) in [
        (vec!["**/Definition.CSV".to_string()], Vec::new()),
        (Vec::new(), vec!["Map".to_string()]),
    ] {
        assert_eq!(resolve("cased", &[], &files, &dirs), None);
    }
}

#[test]
fn a_multi_mod_workspace_takes_the_map_of_its_last_mod_that_has_one() {
    let tmp = write_tree(&[
        ("ws/mod/a.mod", "name = \"a\"\npath = \"mod/a\"\n"),
        ("ws/mod/b.mod", "name = \"b\"\npath = \"mod/b\"\n"),
        ("ws/mod/c.mod", "name = \"c\"\npath = \"mod/c\"\n"),
        ("ws/mod/a/map/definition.csv", ""),
        ("ws/mod/b/map/definition.csv", ""),
        ("ws/mod/c/common/x.txt", ""),
    ]);
    let workspace = tmp.path().join("ws");

    assert_eq!(
        province_map_file(&workspace, &[], None, &[], &[]),
        Some(workspace.join("mod/b").join("map").join("definition.csv"))
    );
}

#[test]
fn only_a_hoi4_ruleset_that_collects_provinces_uses_the_map() {
    let tmp = workspace(&[("mod/common/things/a.txt", "")]);
    let session = load(tmp.path(), false, &[]);
    let ruleset = session.ruleset();

    assert!(uses_province_map(Game::Hoi4, ruleset));
    assert!(!uses_province_map(Game::Stellaris, ruleset));
    assert!(!uses_province_map(
        Game::Hoi4,
        &cwtools_rules::rules_types::RuleSet::new()
    ));
}
