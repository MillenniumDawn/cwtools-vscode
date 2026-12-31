use super::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use cwtools_info::vanilla_cache::{VanillaCacheAux, VanillaCacheData};
use cwtools_info::{BaseGameFile, SourceLocation, TypeInstance};

use crate::paths::path_to_uri;
use crate::testing::test_backend;

fn vanilla_data(var_names: Vec<&str>) -> VanillaCacheData {
    VanillaCacheData {
        per_type: HashMap::new(),
        aux: VanillaCacheAux {
            loc_keys: Vec::new(),
            file_paths: Vec::new(),
            var_names: var_names.into_iter().map(|s| s.to_string()).collect(),
            complex_enum_values: Vec::new(),
            value_set_values: Vec::new(),
            scripted_loc_names: Vec::new(),
            scripted_gui_names: Vec::new(),
        },
    }
}

fn reset_pending_vanilla(backend: &Backend) {
    let mut vanilla = backend.state.vanilla_state.lock();
    vanilla.index = None;
    vanilla.file_paths = None;
    vanilla.loc_keys = None;
    drop(vanilla);
    backend.state.vanilla_merged.store(false, Ordering::SeqCst);
}

#[tokio::test(flavor = "multi_thread")]
async fn replacement_view_vanilla_cache_is_written_reused_and_scoped() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("primary");
    let vanilla_root = tmp.path().join("vanilla");
    let cache_dir = tmp.path().join("cache");
    std::fs::create_dir_all(&primary).unwrap();
    for relative in [
        "common/things/replaced.dds",
        "common/things/nested/kept.dds",
        "common/outside/unrelated.dds",
    ] {
        let path = vanilla_root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }
    std::fs::write(
        primary.join("descriptor.mod"),
        r#"replace_path = "common/things""#,
    )
    .unwrap();
    {
        let mut config = backend.state.config.write();
        config.language = "hoi4".into();
        config.workspace_roots = vec![primary.clone()];
        config.vanilla_dir = Some(vanilla_root.clone());
        config.cache_dir = Some(cache_dir.clone());
        config.refresh_roots();
    }
    backend.set_ruleset(RuleSet::new());

    backend
        .ensure_vanilla_index(None, false, true)
        .await
        .unwrap();

    let shadow = cwtools_driver::vanilla_replacement_shadow(&primary, &[]);
    let fingerprint = cwtools_driver::replacement_aware_vanilla_fingerprint(
        &vanilla_root,
        &RuleSet::new(),
        &shadow,
    );
    let cache_path = backend
        .vanilla_cache_path("hoi4", &fingerprint)
        .expect("configured cache directory");
    assert!(cache_path.exists(), "replacement view cache is written");
    let (_, _, cached) = cwtools_info::vanilla_cache::load(&cache_path).unwrap();
    assert!(
        !cached
            .file_paths
            .iter()
            .any(|path| path.ends_with("common/things/replaced.dds"))
    );
    let nested_path = "common/things/nested/kept.dds";
    assert!(
        cached
            .file_paths
            .iter()
            .any(|path| path.ends_with(nested_path))
    );

    std::fs::remove_file(vanilla_root.join(nested_path)).unwrap();
    reset_pending_vanilla(&backend);
    backend
        .ensure_vanilla_index(None, false, true)
        .await
        .unwrap();
    assert!(
        backend
            .state
            .vanilla_state
            .lock()
            .file_paths
            .as_ref()
            .is_some_and(|paths| paths.iter().any(|path| path.ends_with(nested_path))),
        "a same-view cache hit retains its indexed source paths"
    );

    std::fs::write(
        primary.join("descriptor.mod"),
        r#"replace_path = "common/outside""#,
    )
    .unwrap();
    reset_pending_vanilla(&backend);
    backend
        .ensure_vanilla_index(None, false, true)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_dir(&cache_dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "cwv"))
            .count(),
        2,
        "a different replacement view gets its own aggregate cache"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn changing_a_value_set_alias_recollects_vanilla_members() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace");
    let vanilla = tmp.path().join("vanilla");
    let scripts = vanilla.join("common/ideas");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("base.txt"), "set_flag = ready_flag\n").unwrap();
    {
        let mut config = backend.state.config.write();
        config.language = "hoi4".into();
        config.workspace_roots = vec![workspace];
        config.vanilla_dir = Some(vanilla);
        config.cache_dir = Some(tmp.path().join("cache"));
        config.refresh_roots();
    }
    let table = cwtools_string_table::string_table::StringTable::new();
    let rules = |ns: &str| {
        let src = format!("alias[effect:set_flag] = value_set[{ns}]");
        let parsed = cwtools_parser::parser::parse_string(&src, &table);
        cwtools_rules::rules_converter::ast_to_ruleset(&parsed, &table)
    };
    backend.set_ruleset(rules("country_flag"));
    scan_base_game(&backend).await;
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .value_set_values
            .contains("country_flag", "ready_flag")
    );

    backend.set_ruleset(rules("state_flag"));
    scan_base_game(&backend).await;
    let info = backend.state.info_service.read();
    assert!(
        !info
            .type_index
            .value_set_values
            .contains("country_flag", "ready_flag")
    );
    assert!(
        info.type_index
            .value_set_values
            .contains("state_flag", "ready_flag")
    );
}

#[test]
fn stage_does_not_install_before_merge() {
    let backend = test_backend();
    backend.stage_vanilla_payload(vanilla_data(vec!["vanilla_var"]));
    assert!(
        !backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .contains("vanilla_var")
    );
}

#[test]
fn merge_installs_after_stage() {
    let backend = test_backend();
    backend.stage_vanilla_payload(vanilla_data(vec!["vanilla_var"]));
    backend.merge_pending_vanilla_index().unwrap();
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .contains("vanilla_var")
    );
}

#[test]
fn repeated_merge_without_newly_staged_index_retains_payload() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    {
        let mut config = backend.state.config.write();
        config.workspace_roots = vec![tmp.path().to_path_buf()];
        config.refresh_roots();
    }
    let mut data = vanilla_data(vec!["vanilla_var"]);
    data.aux.file_paths = vec!["common/things/kept.dds".to_string()];
    backend.stage_vanilla_payload(data);
    backend.merge_pending_vanilla_index().unwrap();
    let retained_file_paths = || backend.state.vanilla_state.lock().file_paths.clone();
    let before = retained_file_paths().expect("payload retained after the first merge");

    // Nothing is staged this time: the merge must still re-install the retained
    // payload (replacing, not accumulating) and rebuild the file index from it,
    // and the payload must survive for yet another merge (#1154).
    backend.merge_pending_vanilla_index().unwrap();
    {
        let idx = backend.state.info_service.read();
        assert!(idx.type_index.var_index.contains("vanilla_var"));
        assert!(idx.type_index.file_index.contains("common/things/kept.dds"));
    }
    let after = retained_file_paths().expect("payload retained after the second merge");
    assert!(
        Arc::ptr_eq(&before, &after),
        "a merge must share the retained payload, not replace it with a copy"
    );
}

/// Completion offers the mod's own files without a base game, but none counts as missing.
#[test]
fn without_a_base_game_the_file_index_lists_the_mod() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("gfx")).unwrap();
    std::fs::write(tmp.path().join("gfx/Own.dds"), "").unwrap();
    backend.state.config.write().workspace_roots = vec![tmp.path().to_path_buf()];
    backend.merge_pending_vanilla_index().unwrap();
    {
        let info = backend.state.info_service.read();
        let files = &info.type_index.file_index;
        assert_eq!(files.paths().collect::<Vec<_>>(), ["gfx/Own.dds"]);
        assert!(!files.is_exhaustive());
        assert!(!info.type_index.complete);
    }
    assert!(!backend.state.vanilla_merged.load(Ordering::SeqCst));

    backend.stage_vanilla_payload(vanilla_data(Vec::new()));
    backend.merge_pending_vanilla_index().unwrap();
    let info = backend.state.info_service.read();
    assert!(info.type_index.file_index.is_exhaustive());
    assert!(info.type_index.complete);
}

#[test]
fn without_a_base_game_a_failed_walk_is_no_failure() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    backend.state.config.write().workspace_roots = vec![tmp.path().to_path_buf()];
    let result = backend.merge_pending_vanilla_index_with(|_, _, _, _, _, _| {
        Err(FileError::FileCountBudget(tmp.path().to_path_buf()))
    });
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn failed_old_merge_does_not_restore_a_cleared_payload() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    backend.state.config.write().workspace_roots = vec![tmp.path().to_path_buf()];
    backend.stage_vanilla_payload(vanilla_data(vec!["old_var"]));
    Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
    let result = backend.merge_pending_vanilla_index_with(|_, _, _, _, _, _| {
        // Match clear_vanilla_state's payload and completion changes while the
        // older merge is inside its file-index walk.
        let mut vanilla = backend.state.vanilla_state.lock();
        vanilla.index = None;
        vanilla.file_paths = None;
        vanilla.var_names = None;
        vanilla.scripted_loc_names = None;
        vanilla.scripted_gui_names = None;
        backend.state.vanilla_merged.store(false, Ordering::SeqCst);
        drop(vanilla);
        Err(FileError::FileCountBudget(tmp.path().to_path_buf()))
    });
    assert!(result.is_err());
    let vanilla = backend.state.vanilla_state.lock();
    assert!(vanilla.index.is_none());
    assert!(vanilla.file_paths.is_none());
    drop(vanilla);
    assert!(backend.state.info_service.read().type_index.complete);
    assert!(!backend.state.vanilla_merged.load(Ordering::SeqCst));
}

#[test]
fn failed_old_merge_does_not_clobber_a_new_successful_merge() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    backend.state.config.write().workspace_roots = vec![tmp.path().to_path_buf()];
    backend.stage_vanilla_payload(vanilla_data(vec!["old_var"]));
    let result = backend.merge_pending_vanilla_index_with(|_, _, _, _, _, _| {
        let mut newer = vanilla_data(vec!["new_var"]);
        newer.aux.file_paths = vec!["gfx/new.dds".into()];
        backend.stage_vanilla_payload(newer);
        backend.merge_pending_vanilla_index().unwrap();
        Err(FileError::FileCountBudget(tmp.path().to_path_buf()))
    });
    assert!(result.is_err());
    assert!(backend.state.vanilla_state.lock().index.is_none());
    assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
    let info = backend.state.info_service.read();
    assert!(info.type_index.complete);
    assert!(info.type_index.var_index.contains("new_var"));
    assert!(!info.type_index.var_index.contains("old_var"));
    assert!(info.type_index.file_index.contains("gfx/new.dds"));
}

#[test]
fn older_failure_does_not_invalidate_a_newer_same_payload_success() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    backend.state.config.write().workspace_roots = vec![tmp.path().to_path_buf()];
    let mut data = vanilla_data(vec!["retained_var"]);
    data.aux.file_paths = vec!["gfx/retained.dds".into()];
    backend.stage_vanilla_payload(data);
    backend.merge_pending_vanilla_index().unwrap();
    let paths = backend
        .state
        .vanilla_state
        .lock()
        .file_paths
        .clone()
        .unwrap();
    let result = backend.merge_pending_vanilla_index_with(|_, _, _, _, _, _| {
        // Publish the same retained payload without staging a fresh Arc.
        backend.merge_pending_vanilla_index().unwrap();
        Err(FileError::FileCountBudget(tmp.path().to_path_buf()))
    });
    assert!(matches!(result, Err(FileError::FileCountBudget(_))));
    assert!(Arc::ptr_eq(
        &paths,
        backend
            .state
            .vanilla_state
            .lock()
            .file_paths
            .as_ref()
            .unwrap()
    ));
    assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
    let info = backend.state.info_service.read();
    assert!(info.type_index.complete);
    assert!(info.type_index.var_index.contains("retained_var"));
    assert!(info.type_index.file_index.contains("gfx/retained.dds"));
}

#[test]
fn older_success_does_not_overwrite_a_newer_same_payload_success() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    backend.state.config.write().workspace_roots = vec![tmp.path().to_path_buf()];
    let mut data = vanilla_data(vec!["retained_var"]);
    data.aux.file_paths = vec!["gfx/retained.dds".into()];
    backend.stage_vanilla_payload(data);
    backend.merge_pending_vanilla_index().unwrap();
    let result = backend.merge_pending_vanilla_index_with(|_, _, _, _, _, _| {
        backend.merge_pending_vanilla_index().unwrap();
        Ok(cwtools_info::FileIndex::new())
    });
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("merge attempt changed during file indexing; retry")
    );
    assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
    let info = backend.state.info_service.read();
    assert!(info.type_index.complete);
    assert!(info.type_index.var_index.contains("retained_var"));
    assert!(info.type_index.file_index.contains("gfx/retained.dds"));
}

#[test]
fn older_success_does_not_override_a_newer_same_payload_failure() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    backend.state.config.write().workspace_roots = vec![tmp.path().to_path_buf()];
    let mut data = vanilla_data(vec!["retained_var"]);
    data.aux.file_paths = vec!["gfx/retained.dds".into()];
    backend.stage_vanilla_payload(data);
    backend.merge_pending_vanilla_index().unwrap();
    let result = backend.merge_pending_vanilla_index_with(|_, _, _, _, _, _| {
        let newer = backend.merge_pending_vanilla_index_with(|_, _, _, _, _, _| {
            Err(FileError::FileCountBudget(tmp.path().to_path_buf()))
        });
        assert!(matches!(newer, Err(FileError::FileCountBudget(_))));
        Ok(cwtools_info::FileIndex::new())
    });
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("merge attempt changed during file indexing; retry")
    );
    assert!(!backend.state.vanilla_merged.load(Ordering::SeqCst));
    assert!(!backend.state.info_service.read().type_index.complete);
    backend.merge_pending_vanilla_index().unwrap();
    assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
    assert!(backend.state.info_service.read().type_index.complete);
}

#[test]
fn successful_old_walk_does_not_overwrite_a_newer_merged_payload() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    let vanilla_root = tmp.path().join("vanilla");
    std::fs::create_dir_all(&vanilla_root).unwrap();
    for name in ["old.txt", "new.txt"] {
        std::fs::write(vanilla_root.join(name), "").unwrap();
    }
    {
        let mut config = backend.state.config.write();
        config.workspace_roots = vec![tmp.path().to_path_buf()];
        config.vanilla_dir = Some(vanilla_root.clone());
    }
    let payload = |filename: &str, name: &str| {
        let mut data = vanilla_data(vec![name]);
        data.aux.file_paths = vec![format!("gfx/{name}.dds")];
        data.per_type.insert(
            "test_type".into(),
            vec![(
                Arc::from(vanilla_root.join(filename).to_string_lossy().as_ref()),
                TypeInstance {
                    name: name.to_string(),
                    location: SourceLocation {
                        line: 0,
                        col: 0,
                        end: (0, 1),
                    },
                    primary_loc_key: None,
                    required_loc_keys: Vec::new(),
                },
            )],
        );
        data
    };
    backend.stage_vanilla_payload(payload("old.txt", "old"));
    let result = backend.merge_pending_vanilla_index_with(|_, _, _, _, _, _| {
        backend.stage_vanilla_payload(payload("new.txt", "new"));
        backend.merge_pending_vanilla_index().unwrap();
        Ok(cwtools_info::FileIndex::new())
    });
    assert!(result.is_err(), "the stale walk must request a retry");
    assert!(backend.state.vanilla_state.lock().index.is_none());
    assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
    let info = backend.state.info_service.read();
    let instances = info.type_index.map().get("test_type").unwrap();
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0].1.name, "new");
    assert!(info.type_index.var_index.contains("new"));
    assert!(!info.type_index.var_index.contains("old"));
    assert!(info.type_index.file_index.contains("gfx/new.dds"));
    assert!(info.type_index.complete);
}

#[test]
fn successful_walk_with_changed_settings_leaves_payload_for_retry() {
    for increment_generation in [false, true] {
        let backend = test_backend();
        let tmp = tempfile::tempdir().unwrap();
        backend.state.config.write().workspace_roots = vec![tmp.path().to_path_buf()];
        backend.stage_vanilla_payload(vanilla_data(vec!["pending_var"]));
        let result = backend.merge_pending_vanilla_index_with(|_, _, _, _, _, _| {
            if increment_generation {
                backend
                    .state
                    .settings_generation
                    .fetch_add(1, Ordering::SeqCst);
            } else {
                // A config write can precede its generation bump.
                backend
                    .state
                    .config
                    .write()
                    .ignore_file_patterns
                    .push("*.tmp".into());
            }
            Ok(cwtools_info::FileIndex::new())
        });
        assert!(result.is_err(), "changed settings must request a retry");
        assert!(backend.state.vanilla_state.lock().index.is_some());
        assert!(
            !backend
                .state
                .info_service
                .read()
                .type_index
                .var_index
                .contains("pending_var")
        );
        backend.merge_pending_vanilla_index().unwrap();
        assert!(
            backend
                .state
                .info_service
                .read()
                .type_index
                .var_index
                .contains("pending_var")
        );
        assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
    }
}

#[test]
fn merge_does_its_filesystem_work_with_no_publication_lock_held() {
    use crate::state::{HoldGate, HoldPoint};

    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    let vanilla_root = tmp.path().join("vanilla");
    std::fs::create_dir_all(&vanilla_root).unwrap();
    for name in ["old.txt", "new.txt"] {
        std::fs::write(vanilla_root.join(name), "").unwrap();
    }
    {
        let mut config = backend.state.config.write();
        config.workspace_roots = vec![tmp.path().to_path_buf()];
        config.vanilla_dir = Some(vanilla_root.clone());
    }
    let payload = |filename: &str, name: &str| {
        let mut data = vanilla_data(vec![name]);
        data.per_type.insert(
            "test_type".into(),
            vec![(
                Arc::from(vanilla_root.join(filename).to_string_lossy().as_ref()),
                TypeInstance {
                    name: name.to_string(),
                    location: SourceLocation {
                        line: 0,
                        col: 0,
                        end: (0, 1),
                    },
                    primary_loc_key: None,
                    required_loc_keys: Vec::new(),
                },
            )],
        );
        data
    };
    backend.stage_vanilla_payload(payload("old.txt", "old"));
    let gate = HoldGate::new(HoldPoint::VanillaMergeIo);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    std::thread::scope(|scope| {
        let merge = scope.spawn(|| backend.merge_pending_vanilla_index());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !gate.has_arrived() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        let arrived = gate.has_arrived();
        // Parked in the filesystem section: every lock the merge publishes under is free.
        let unlocked = arrived
            && backend.state.vanilla_state.try_lock().is_some()
            && backend.state.info_service.try_write().is_some()
            && backend.state.config.try_write().is_some();
        // A merge that holds the lock would block this stage until the gate opens.
        if unlocked {
            backend.stage_vanilla_payload(payload("new.txt", "new"));
        }
        // Always release the merge before joining, even on an assertion failure.
        gate.release();
        let result = merge.join().unwrap();
        assert!(arrived, "the merge never reached its filesystem section");
        assert!(unlocked, "the merge held a publication lock during I/O");
        assert!(result.is_err(), "the stale merge must request a retry");
    });
    assert!(!backend.state.vanilla_merged.load(Ordering::SeqCst));

    backend.merge_pending_vanilla_index().unwrap();
    let info = backend.state.info_service.read();
    let instances = info.type_index.map().get("test_type").unwrap();
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0].1.name, "new", "the newer payload must survive");
    assert!(info.type_index.complete);
}

#[test]
fn overlapping_stages_keep_shape_and_dynamic_values_with_their_payload() {
    let backend = test_backend();
    let payload = |name: &str| {
        let mut data = vanilla_data(vec![name]);
        data.aux.file_paths = vec![format!("gfx/{name}.dds")];
        data.aux.complex_enum_values = vec![("stats".into(), vec![name.into()])];
        data.aux.value_set_values = vec![("flags".into(), vec![name.into()])];
        data
    };
    let first = payload("first");
    let second = payload("second");
    let shadow = LayerShadow::default();
    let gate = crate::state::HoldGate::new(crate::state::HoldPoint::VanillaStageAfterPayload);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    std::thread::scope(|scope| {
        let staging_first = scope.spawn(|| {
            backend.stage_vanilla_payload_transaction(first, Some("first_shape"), &shadow)
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !gate.has_arrived() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        let arrived = gate.has_arrived();
        // Parked after the payload is in place: the fence must still be held.
        let fenced = arrived && backend.state.vanilla_state.try_lock().is_none();
        let staging_second = scope.spawn(|| {
            backend.stage_vanilla_payload_transaction(second, Some("second_shape"), &shadow)
        });
        // Always release the first stage before joining, even on an assertion failure.
        gate.release();
        staging_first.join().unwrap();
        staging_second.join().unwrap();
        assert!(arrived, "the first stage never reached its payload point");
        assert!(
            fenced,
            "staging must retain its payload fence until shape and values are set"
        );
    });
    let vanilla = backend.state.vanilla_state.lock();
    assert_eq!(vanilla.rules_shape.as_deref(), Some("second_shape"));
    assert_eq!(
        vanilla.file_paths.as_ref().unwrap().as_slice(),
        &["gfx/second.dds"]
    );
    assert_eq!(vanilla.var_names.as_ref().unwrap().as_slice(), &["second"]);
    drop(vanilla);
    let info = backend.state.info_service.read();
    assert!(
        info.type_index
            .complex_enum_values
            .contains("stats", "second")
    );
    assert!(
        !info
            .type_index
            .complex_enum_values
            .contains("stats", "first")
    );
    assert!(info.type_index.value_set_values.contains("flags", "second"));
    assert!(!info.type_index.value_set_values.contains("flags", "first"));
}

#[test]
fn concurrent_stage_never_pairs_an_old_index_with_new_aux() {
    // The pending index and the auxiliary payload are read under ONE
    // vanilla_state acquisition (#283). A merge that split the read could pair
    // a stale index with a freshly staged auxiliary payload, so which vanilla
    // name set gets installed must always match which instance snapshot was
    // merged. The interleave window is scheduler-biased, so this detects the
    // defect probabilistically and can never fail against a single-read merge.
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    let vanilla_root = tmp.path().join("vanilla");
    std::fs::create_dir_all(vanilla_root.join("loop")).unwrap();
    std::fs::write(vanilla_root.join("loop/a.txt"), "").unwrap();
    std::fs::write(vanilla_root.join("loop/b.txt"), "").unwrap();
    {
        let mut config = backend.state.config.write();
        config.vanilla_dir = Some(vanilla_root.clone());
        config.refresh_roots();
    }
    let instance = |name: &str| TypeInstance {
        name: name.to_string(),
        location: SourceLocation {
            line: 0,
            col: 0,
            end: (0, 1),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    };
    let payload = |path: &str, name: &str| {
        let mut data = vanilla_data(vec![name]);
        let absolute = vanilla_root.join(path);
        data.per_type.insert(
            "scripted_effect".to_string(),
            vec![(
                Arc::from(absolute.to_string_lossy().as_ref()),
                instance(name),
            )],
        );
        data
    };
    for _ in 0..64 {
        backend.stage_vanilla_payload(payload("loop/a.txt", "alpha_var"));
        let outcome = std::thread::scope(|scope| {
            let merge = scope.spawn(|| backend.merge_pending_vanilla_index());
            std::thread::yield_now();
            backend.stage_vanilla_payload(payload("loop/b.txt", "beta_var"));
            merge.join().unwrap()
        });
        if let Err(error) = outcome {
            assert!(
                error
                    .to_string()
                    .contains("changed during file indexing; retry"),
                "{error}"
            );
        }
        std::thread::yield_now();

        let names_installed = {
            let idx = backend.state.info_service.read();
            idx.type_index.var_index.contains("alpha_var")
        };
        let index_merged = {
            let vanilla = backend.state.vanilla_state.lock();
            vanilla.merged_uris.iter().any(|uri| uri.contains("a.txt"))
        };
        assert_eq!(
            names_installed, index_merged,
            "the installed vanilla names and the merged instance provenance must come from the same staged snapshot"
        );
        backend.merge_pending_vanilla_index().unwrap();
        let info = backend.state.info_service.read();
        assert!(info.type_index.var_index.contains("beta_var"));
        drop(info);
        assert!(
            backend
                .state
                .vanilla_state
                .lock()
                .merged_uris
                .iter()
                .any(|uri| uri.contains("b.txt"))
        );
    }
}

#[test]
fn merge_drops_instances_outside_configured_vanilla_root() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    let vanilla_root = tmp.path().join("vanilla");
    let outside_root = tmp.path().join("outside");
    std::fs::create_dir_all(vanilla_root.join("nested")).unwrap();
    std::fs::create_dir_all(&outside_root).unwrap();
    let in_root = vanilla_root.join("nested").join("..").join("in.txt");
    let out_of_root = outside_root.join("out.txt");
    std::fs::write(&in_root, "").unwrap();
    std::fs::write(&out_of_root, "").unwrap();
    let canonical_in_root = std::fs::canonicalize(&in_root).unwrap();

    {
        let mut config = backend.state.config.write();
        config.vanilla_dir = Some(vanilla_root.clone());
        config.refresh_roots();
    }

    let instance = |name: &str| TypeInstance {
        name: name.to_string(),
        location: SourceLocation {
            line: 0,
            col: 0,
            end: (0, 1),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    };
    let mut data = vanilla_data(Vec::new());
    data.per_type.insert(
        "foo".to_string(),
        vec![
            (
                Arc::from(in_root.to_string_lossy().as_ref()),
                instance("in_root"),
            ),
            (
                Arc::from(out_of_root.to_string_lossy().as_ref()),
                instance("out_of_root"),
            ),
        ],
    );
    backend.stage_vanilla_payload(data);
    backend.merge_pending_vanilla_index().unwrap();

    let info = backend.state.info_service.read();
    let entries = info.type_index.map().get("foo").unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].1.name, "in_root");
    assert_eq!(entries[0].0.as_ref(), path_to_uri(&canonical_in_root));
}

struct SourceFixture {
    _tmp: tempfile::TempDir,
    root: std::path::PathBuf,
    cases: Vec<(Arc<str>, Option<Arc<str>>)>,
}

/// `count` distinct source paths, each with the URI the merge must give it. The kinds cycle:
/// in the root behind a `..` hop, outside the root, missing, and a link in the root whose
/// target is outside it (unix only: Windows symlinks need privileges). `root` is canonical.
fn source_fixture(count: usize) -> SourceFixture {
    let tmp = tempfile::tempdir().unwrap();
    let raw_root = tmp.path().join("vanilla");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(raw_root.join("sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let root = std::fs::canonicalize(&raw_root).unwrap();
    let kinds = if cfg!(unix) { 4 } else { 3 };
    let cases = (0..count)
        .map(|i| {
            let name = format!("f_{i:05}.txt");
            let (path, expected) = match i % kinds {
                0 => {
                    std::fs::write(raw_root.join(&name), "").unwrap();
                    let path = raw_root.join("sub").join("..").join(&name);
                    let uri = path_to_uri(&std::fs::canonicalize(&path).unwrap());
                    (path, Some(uri))
                }
                1 => {
                    let path = outside.join(&name);
                    std::fs::write(&path, "").unwrap();
                    (path, None)
                }
                2 => (raw_root.join(&name), None),
                _ => {
                    let target = outside.join(&name);
                    std::fs::write(&target, "").unwrap();
                    let link = raw_root.join(&name);
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(&target, &link).unwrap();
                    (link, None)
                }
            };
            (
                Arc::from(path.to_string_lossy().as_ref()),
                expected.map(|uri| Arc::from(uri.as_str())),
            )
        })
        .collect();
    SourceFixture {
        _tmp: tmp,
        root,
        cases,
    }
}

#[test]
fn source_uris_agree_on_both_sides_of_the_parallel_threshold() {
    for count in [
        PARALLEL_CANONICALIZE_MIN_PATHS - 1,
        PARALLEL_CANONICALIZE_MIN_PATHS,
    ] {
        let SourceFixture { _tmp, root, cases } = source_fixture(count);
        let expected: HashMap<Arc<str>, Option<Arc<str>>> = cases.into_iter().collect();
        let paths: HashSet<&Arc<str>> = expected.keys().collect();
        assert_eq!(paths.len(), count);

        let resolved = resolve_source_uris(&paths, Some(&root));
        let serial: HashMap<Arc<str>, Option<Arc<str>>> = paths
            .iter()
            .map(|&path| (Arc::clone(path), source_uri(path, Some(&root))))
            .collect();
        assert_eq!(resolved, expected, "{count} paths");
        assert_eq!(resolved, serial, "{count} paths");
    }
}

#[test]
fn source_uris_without_a_root_drop_every_path() {
    let SourceFixture { _tmp, cases, .. } = source_fixture(PARALLEL_CANONICALIZE_MIN_PATHS);
    let paths: HashSet<&Arc<str>> = cases.iter().map(|(path, _)| path).collect();
    let resolved = resolve_source_uris(&paths, None);
    assert_eq!(resolved.len(), PARALLEL_CANONICALIZE_MIN_PATHS);
    assert!(resolved.values().all(Option::is_none));
}

#[test]
fn merge_keeps_instance_order_above_the_parallel_threshold() {
    let backend = test_backend();
    let fixture = source_fixture(PARALLEL_CANONICALIZE_MIN_PATHS + 8);
    {
        let mut config = backend.state.config.write();
        config.vanilla_dir = Some(fixture.root.clone());
        config.refresh_roots();
    }
    let instance = |name: &str| TypeInstance {
        name: name.to_string(),
        location: SourceLocation {
            line: 0,
            col: 0,
            end: (0, 1),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    };
    let name = |i: usize| format!("inst_{i:05}");
    let mut instances: Vec<_> = fixture
        .cases
        .iter()
        .enumerate()
        .map(|(i, (path, _))| (Arc::clone(path), instance(&name(i))))
        .collect();
    let mut expected: Vec<(String, Arc<str>)> = fixture
        .cases
        .iter()
        .enumerate()
        .filter_map(|(i, (_, uri))| uri.as_ref().map(|uri| (name(i), Arc::clone(uri))))
        .collect();
    // A second instance in the first (in-root) file is kept, not collapsed with its path.
    let (first_path, first_uri) = &fixture.cases[0];
    instances.push((Arc::clone(first_path), instance("repeat")));
    expected.push((
        "repeat".to_string(),
        Arc::clone(first_uri.as_ref().expect("the first case is in the root")),
    ));
    let mut data = vanilla_data(Vec::new());
    data.per_type.insert("foo".to_string(), instances);
    backend.stage_vanilla_payload(data);
    backend.merge_pending_vanilla_index().unwrap();

    let info = backend.state.info_service.read();
    let merged: Vec<(String, Arc<str>)> = info
        .type_index
        .map()
        .get("foo")
        .unwrap()
        .iter()
        .map(|(uri, inst)| (inst.name.clone(), Arc::clone(uri)))
        .collect();
    assert_eq!(merged, expected);
    let uris: HashSet<Arc<str>> = expected.into_iter().map(|(_, uri)| uri).collect();
    assert_eq!(backend.state.vanilla_state.lock().merged_uris, uris);
}

#[test]
fn merge_suppresses_vanilla_replaced_by_primary_and_parent_mods() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("primary");
    let parent = tmp.path().join("parent");
    let vanilla_root = tmp.path().join("vanilla");
    std::fs::create_dir_all(&primary).unwrap();
    std::fs::create_dir_all(&parent).unwrap();
    std::fs::write(
        primary.join("descriptor.mod"),
        "name = \"Primary\"\nreplace_path = \"common/scripted_effects/primary\"\n",
    )
    .unwrap();
    std::fs::write(
        parent.join("descriptor.mod"),
        "name = \"Parent\"\nreplace_path = \"COMMON/scripted_effects/PARENT\"\n",
    )
    .unwrap();

    let entries = [
        (
            "common/scripted_effects/Primary/hidden.txt",
            "primary_hidden",
        ),
        (
            "common/scripted_effects/Primary/nested/kept.txt",
            "primary_nested",
        ),
        ("common/scripted_effects/parent/hidden.txt", "parent_hidden"),
        (
            "common/scripted_effects/parent_extra/kept.txt",
            "parent_sibling",
        ),
        ("common/scripted_effects/elsewhere/kept.txt", "unreplaced"),
    ];
    let instance = |name: &str| TypeInstance {
        name: name.to_string(),
        location: SourceLocation {
            line: 0,
            col: 0,
            end: (0, 1),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    };
    let mut base_game = BaseGameFiles {
        file_paths: vec![
            "common/scripted_effects/primary/replaced.dds".to_string(),
            "common/scripted_effects/primary/assets/kept.dds".to_string(),
            "common/scripted_effects/parent_extra/assets/kept.dds".to_string(),
        ],
        ..BaseGameFiles::default()
    };
    for (relative, name) in entries {
        let path = vanilla_root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
        base_game.files.push(BaseGameFile {
            source: path.to_string_lossy().into_owned(),
            game_path: relative.to_string(),
            instances: vec![("scripted_effect".to_string(), vec![instance(name)])],
            ..BaseGameFile::default()
        });
    }
    {
        let mut config = backend.state.config.write();
        config.workspace_roots = vec![primary.clone()];
        config.parent_roots = vec![parent.clone()];
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let alias = tmp.path().join("vanilla-alias");
            symlink(&vanilla_root, &alias).unwrap();
            config.vanilla_dir = Some(alias);
        }
        #[cfg(not(unix))]
        {
            config.vanilla_dir = Some(vanilla_root.clone());
        }
        config.refresh_roots();
    }

    let shadow = cwtools_driver::base_game_shadow(&primary, &[parent], []);
    backend.state.vanilla_state.lock().shadow = Arc::new(shadow);
    backend.stage_base_game(base_game, None);
    backend.merge_pending_vanilla_index().unwrap();

    let info = backend.state.info_service.read();
    let mut names: Vec<&str> = info
        .type_index
        .instances("scripted_effect")
        .iter()
        .map(|(_, instance)| instance.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec!["parent_sibling", "primary_nested", "unreplaced"]
    );
    let file_index = &info.type_index.file_index;
    assert!(!file_index.contains("common/scripted_effects/primary/replaced.dds"));
    assert!(file_index.contains("common/scripted_effects/primary/assets/kept.dds"));
    assert!(file_index.contains("common/scripted_effects/parent_extra/assets/kept.dds"));
}

#[test]
fn index_vanilla_dir_with_replace_path_filters_auxiliary_paths_and_localisation() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("primary");
    let vanilla_root = tmp.path().join("vanilla");
    std::fs::create_dir_all(&primary).unwrap();
    std::fs::write(
        primary.join("descriptor.mod"),
        r#"replace_path = "localisation/replaced"
replace_path = "gfx/replaced"
"#,
    )
    .unwrap();
    let hidden_loc = vanilla_root.join("localisation/replaced/hidden.yml");
    let kept_loc = vanilla_root.join("localisation/kept.yml");
    let hidden_asset = vanilla_root.join("gfx/replaced/hidden.dds");
    let kept_asset = vanilla_root.join("gfx/kept/visible.dds");
    for path in [&hidden_loc, &kept_loc, &hidden_asset, &kept_asset] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    std::fs::write(&hidden_loc, "l_english:\n hidden_key:0 \"Hidden\"\n").unwrap();
    std::fs::write(&kept_loc, "l_english:\n kept_key:0 \"Kept\"\n").unwrap();
    std::fs::write(hidden_asset, b"").unwrap();
    std::fs::write(kept_asset, b"").unwrap();
    std::fs::create_dir_all(vanilla_root.join("common")).unwrap();

    let shadow = cwtools_driver::vanilla_replacement_shadow(&primary, &[]);
    let table = cwtools_string_table::string_table::StringTable::new();
    let base_game = index_base_game(&vanilla_root, &RuleSet::new(), &table, None, &shadow).unwrap();
    let aux = base_game.visible(|_| false).aux;

    assert!(
        aux.file_paths
            .iter()
            .any(|path| path.ends_with("gfx/kept/visible.dds"))
    );
    assert!(
        !aux.file_paths
            .iter()
            .any(|path| path.ends_with("gfx/replaced/hidden.dds"))
    );
    let loc_keys: Vec<&str> = aux
        .loc_keys
        .iter()
        .flat_map(|(_, keys)| keys.iter().map(String::as_str))
        .collect();
    assert!(
        loc_keys
            .iter()
            .any(|key| key.eq_ignore_ascii_case("kept_key"))
    );
    assert!(
        !loc_keys
            .iter()
            .any(|key| key.eq_ignore_ascii_case("hidden_key"))
    );
}

#[test]
fn re_merge_replaces_auxiliary_names() {
    let backend = test_backend();
    let mut old = vanilla_data(vec!["old_var"]);
    old.aux.scripted_loc_names = vec!["old_scripted_loc".into()];
    old.aux.scripted_gui_names = vec!["old_scripted_gui".into()];
    backend.stage_vanilla_payload(old);
    backend.merge_pending_vanilla_index().unwrap();
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .contains("old_var")
    );

    let mut new = vanilla_data(vec!["new_var"]);
    new.aux.scripted_loc_names = vec!["new_scripted_loc".into()];
    new.aux.scripted_gui_names = vec!["new_scripted_gui".into()];
    backend.stage_vanilla_payload(new);
    backend.merge_pending_vanilla_index().unwrap();

    let idx = backend.state.info_service.read();
    assert!(
        !idx.type_index.var_index.contains("old_var"),
        "re-merge must replace"
    );
    assert!(idx.type_index.var_index.contains("new_var"));
    assert!(
        !idx.type_index
            .scripted_loc_index
            .contains("old_scripted_loc")
    );
    assert!(
        idx.type_index
            .scripted_loc_index
            .contains("new_scripted_loc")
    );
    assert!(
        !idx.type_index
            .scripted_gui_index
            .contains("old_scripted_gui")
    );
    assert!(
        idx.type_index
            .scripted_gui_index
            .contains("new_scripted_gui")
    );
}

#[test]
fn clear_file_on_shared_name_does_not_strip_vanilla() {
    let backend = test_backend();
    backend.stage_vanilla_payload(vanilla_data(vec!["shared_var"]));
    backend.merge_pending_vanilla_index().unwrap();
    {
        let mut info = backend.state.info_service.write();
        Arc::make_mut(&mut info.type_index)
            .var_index
            .add_name("shared_var");
    }
    {
        let mut info = backend.state.info_service.write();
        Arc::make_mut(&mut info.type_index)
            .var_index
            .remove_name("shared_var");
    }
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .contains("shared_var"),
        "vanilla must survive mod clear_file on same name"
    );
}

#[test]
fn clear_all_caches_drops_vanilla_vars() {
    let backend = test_backend();
    backend.stage_vanilla_payload(vanilla_data(vec!["vanilla_var"]));
    backend.merge_pending_vanilla_index().unwrap();
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .contains("vanilla_var")
    );
    backend.state.vanilla_state.lock().var_names = None;
    {
        let mut info = backend.state.info_service.write();
        Arc::make_mut(&mut info.type_index)
            .var_index
            .clear_vanilla_names();
    }
    assert!(
        !backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .contains("vanilla_var")
    );
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .is_empty()
    );
}

#[test]
fn staged_empty_vanilla_clears_previous() {
    let backend = test_backend();
    backend.stage_vanilla_payload(vanilla_data(vec!["a"]));
    backend.merge_pending_vanilla_index().unwrap();
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .contains("a")
    );
    backend.stage_vanilla_payload(vanilla_data(vec![]));
    backend.merge_pending_vanilla_index().unwrap();
    assert!(
        !backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .contains("a")
    );
}

#[test]
fn vanilla_scripted_gui_callbacks_are_merged_case_insensitively() {
    let backend = test_backend();
    let mut data = vanilla_data(Vec::new());
    data.aux.scripted_gui_names = vec!["Topbar_Icon_Click".into()];
    backend.stage_vanilla_payload(data);
    backend.merge_pending_vanilla_index().unwrap();

    let info = backend.state.info_service.read();
    assert!(
        info.type_index
            .scripted_gui_index
            .contains("TOPBAR_ICON_CLICK")
    );
}

#[test]
fn vanilla_vars_reach_loc_bindable_names() {
    let backend = test_backend();
    backend.stage_vanilla_payload(vanilla_data(vec!["vanilla_loc_var"]));
    backend.merge_pending_vanilla_index().unwrap();
    let idx = backend.state.info_service.read();
    let names: std::collections::HashSet<String> = idx.type_index.loc_bindable_names().collect();
    assert!(names.contains("vanilla_loc_var"));
}

#[test]
fn vanilla_makes_index_non_empty() {
    let backend = test_backend();
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .is_empty()
    );
    backend.stage_vanilla_payload(vanilla_data(vec!["vanilla_only"]));
    backend.merge_pending_vanilla_index().unwrap();
    assert!(
        !backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .is_empty()
    );
}

#[test]
fn merge_sets_vanilla_merged_flag() {
    let backend = test_backend();
    backend.stage_vanilla_payload(vanilla_data(vec!["vanilla_only"]));
    backend.merge_pending_vanilla_index().unwrap();
    assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
}

#[test]
fn vanilla_vars_case_insensitive_via_vanilla_provenance() {
    let backend = test_backend();
    backend.stage_vanilla_payload(vanilla_data(vec!["VANILLA_VAR"]));
    backend.merge_pending_vanilla_index().unwrap();
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .var_index
            .contains("vanilla_var")
    );
    let names: std::collections::HashSet<String> = backend
        .state
        .info_service
        .read()
        .type_index
        .loc_bindable_names()
        .collect();
    assert!(names.contains("vanilla_var"));
}

#[test]
fn restaging_without_dynamic_values_removes_the_previous_ones() {
    let backend = test_backend();
    let mut old = vanilla_data(Vec::new());
    old.aux.complex_enum_values = vec![("stats".into(), vec!["OLD_STAT".into()])];
    old.aux.value_set_values = vec![("country_flag".into(), vec!["old_flag".into()])];
    backend.stage_vanilla_payload(old);
    {
        let info = backend.state.info_service.read();
        assert!(
            info.type_index
                .complex_enum_values
                .contains("stats", "OLD_STAT")
        );
        assert!(
            info.type_index
                .value_set_values
                .contains("country_flag", "old_flag")
        );
    }

    backend.stage_vanilla_payload(vanilla_data(Vec::new()));

    let info = backend.state.info_service.read();
    assert!(info.type_index.complex_enum_values.is_empty());
    assert!(info.type_index.value_set_values.is_empty());
}

fn ruleset_from(cwt: &str) -> RuleSet {
    let table = cwtools_string_table::string_table::StringTable::new();
    let parsed = cwtools_parser::parser::parse_string(cwt, &table);
    cwtools_rules::rules_converter::ast_to_ruleset(&parsed, &table)
}

/// Rules whose complex enum `stats` reads the member names under `common/<dir>`.
fn stats_rules(dir: &str) -> RuleSet {
    ruleset_from(&format!(
        "enums = {{ complex_enum[stats] = {{ path = \"game/common/{dir}\" \
             start_from_root = yes name = {{ enum_name = scalar }} }} }}"
    ))
}

/// A backend with an installed base game holding `VALUE_ALPHA` under `common/alpha`
/// and `VALUE_BETA` under `common/beta`, and a cache directory of its own.
fn base_game_backend(root: &std::path::Path) -> Backend {
    let backend = test_backend();
    let vanilla_root = root.join("vanilla");
    for (dir, member) in [("alpha", "VALUE_ALPHA"), ("beta", "VALUE_BETA")] {
        let file = vanilla_root.join("common").join(dir).join("x.txt");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, format!("{member} = 1\n")).unwrap();
    }
    {
        let mut config = backend.state.config.write();
        config.language = "hoi4".into();
        config.vanilla_dir = Some(vanilla_root);
        config.cache_dir = Some(root.join("cache"));
        config.refresh_roots();
    }
    backend
}

async fn scan_base_game(backend: &Backend) {
    backend
        .ensure_vanilla_index(None, false, true)
        .await
        .unwrap();
    backend.merge_pending_vanilla_index().unwrap();
}

fn stats_members(backend: &Backend) -> Vec<String> {
    let info = backend.state.info_service.read();
    let mut members: Vec<String> = info
        .type_index
        .complex_enum_values
        .values("stats")
        .map(str::to_string)
        .collect();
    members.sort_unstable();
    members
}

#[tokio::test(flavor = "multi_thread")]
async fn rules_reload_rebuilds_the_base_game_only_when_its_shape_changed() {
    let tmp = tempfile::tempdir().unwrap();
    let backend = base_game_backend(tmp.path());
    backend.set_ruleset(stats_rules("alpha"));
    scan_base_game(&backend).await;
    assert_eq!(stats_members(&backend), ["VALUE_ALPHA"]);

    backend.set_ruleset(stats_rules("alpha"));
    backend
        .ensure_vanilla_index(None, false, true)
        .await
        .unwrap();
    assert!(
        backend.state.vanilla_state.lock().index.is_none(),
        "a reload that keeps the shape must keep the merged base game"
    );
    assert_eq!(stats_members(&backend), ["VALUE_ALPHA"]);

    backend.set_ruleset(stats_rules("beta"));
    scan_base_game(&backend).await;
    assert_eq!(stats_members(&backend), ["VALUE_BETA"]);

    backend.set_ruleset(ruleset_from(""));
    scan_base_game(&backend).await;
    assert!(
        stats_members(&backend).is_empty(),
        "a removed complex enum must not leave the old build's members behind"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn base_game_of_unknown_origin_survives_a_rules_reload() {
    let tmp = tempfile::tempdir().unwrap();
    let backend = base_game_backend(tmp.path());
    backend.stage_vanilla_payload(vanilla_data(vec!["supplied_var"]));

    backend.set_ruleset(stats_rules("alpha"));
    backend
        .ensure_vanilla_index(None, false, true)
        .await
        .unwrap();

    assert!(
        stats_members(&backend).is_empty(),
        "a client-supplied cache has no known shape and must not be rebuilt"
    );
}
