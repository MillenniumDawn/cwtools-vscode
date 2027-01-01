use std::collections::HashMap;
use std::sync::Arc;

use super::*;
use cwtools_info::vanilla_cache::{VanillaCacheAux, VanillaCacheData};
use cwtools_info::{SourceLocation, TypeInstance};
use cwtools_localization::Lang;
use serde_json::json;

use crate::testing::test_backend;

#[tokio::test(flavor = "multi_thread")]
async fn final_root_cleanup_removes_every_shadowing_loc_file_but_keeps_fallbacks() {
    let backend = test_backend();
    let workspace = tempfile::tempdir().unwrap();
    let fallback = tempfile::tempdir().unwrap();
    let first = Url::from_file_path(workspace.path().join("localisation/first.yml")).unwrap();
    let second = Url::from_file_path(workspace.path().join("localisation/second.yml")).unwrap();
    let base = Url::from_file_path(fallback.path().join("base.yml")).unwrap();
    let first_uri: Arc<str> = Arc::from(first.as_str());
    let second_uri: Arc<str> = Arc::from(second.as_str());
    let base_uri: Arc<str> = Arc::from(base.as_str());
    let key: Arc<str> = Arc::from("shared_key");
    {
        let mut text = backend.state.loc_text.write();
        text.insert(Arc::clone(&key), &first_uri, Lang::English, "first".into());
        text.insert(
            Arc::clone(&key),
            &second_uri,
            Lang::English,
            "second".into(),
        );
        text.insert_fallback(&key, Lang::English, "base".into());
    }
    {
        let mut locations = backend.state.loc_locations.write();
        locations.insert(Arc::clone(&key), &first_uri, 1, true);
        locations.insert(Arc::clone(&key), &second_uri, 2, true);
        locations.insert_fallback(&key, &base_uri, 3);
    }

    backend
        .clear_workspace_index(&[workspace.path().to_path_buf()])
        .await;

    let texts: Vec<_> = backend
        .state
        .loc_text
        .read()
        .get("shared_key")
        .expect("independent fallback text remains")
        .map(|(_, text)| text.to_string())
        .collect();
    assert_eq!(texts, ["base"]);
    let locations = backend.state.loc_locations.read();
    let (uri, line) = locations
        .get("shared_key")
        .expect("independent fallback location remains");
    assert_eq!(uri.as_ref(), base_uri.as_ref());
    assert_eq!(line, 3);
}

type LoadedPayload = std::result::Result<
    (
        HashMap<String, Vec<(Arc<str>, TypeInstance)>>,
        VanillaCacheAux,
    ),
    cwtools_file_manager::file_manager::FileError,
>;

fn loader_staging_one_file_path(
    _: &std::path::Path,
    _: &RuleSet,
    _: &cwtools_string_table::string_table::StringTable,
    _: Option<&std::path::Path>,
    _: &str,
    _: Option<&cwtools_file_manager::file_manager::LayerShadow>,
) -> LoadedPayload {
    Ok((
        HashMap::new(),
        VanillaCacheAux {
            loc_keys: Vec::new(),
            file_paths: vec!["gfx/staged.dds".into()],
            var_names: Vec::new(),
            complex_enum_values: Vec::new(),
            value_set_values: Vec::new(),
            scripted_loc_names: Vec::new(),
            scripted_gui_names: Vec::new(),
        },
    ))
}

fn file_index_over_budget(
    _: &std::path::Path,
    _: &[std::path::PathBuf],
    _: &[String],
    _: &[String],
    _: Option<&[String]>,
    _: Option<&cwtools_file_manager::file_manager::LayerShadow>,
) -> std::result::Result<cwtools_info::FileIndex, cwtools_file_manager::file_manager::FileError> {
    Err(cwtools_file_manager::file_manager::FileError::FileCountBudget("budget-exceeded".into()))
}

#[tokio::test(flavor = "multi_thread")]
async fn vanilla_rebuild_reports_auxiliary_index_failure() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    {
        let mut config = backend.state.config.write();
        config.workspace_roots = vec![tmp.path().join("workspace")];
        config.vanilla_dir = Some(tmp.path().to_path_buf());
        config.cache_dir = Some(tmp.path().join("cache"));
    }
    backend.set_ruleset(RuleSet::new());
    *backend.state.vanilla_loader_override.lock() = Some(loader_staging_one_file_path);
    *backend.state.file_index_builder_override.lock() = Some(file_index_over_budget);
    *backend.state.last_scan_fingerprint.lock() = Some((123, 456));
    backend
        .state
        .loading_bar_active
        .store(true, Ordering::SeqCst);
    let outcome = backend.cache_vanilla_command(None).await.unwrap();
    let Some(Value::String(message)) = outcome else {
        panic!("rebuild must return a status message");
    };
    assert!(
        message.starts_with("Vanilla cache rebuild failed:"),
        "{message}"
    );
    assert!(backend.state.last_scan_fingerprint.lock().is_none());
    assert!(!backend.state.loading_bar_active.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread")]
async fn vanilla_rebuild_reports_cold_loader_failure() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    let vanilla = tmp.path().join("vanilla");
    let resources = vanilla.join("gfx");
    std::fs::create_dir_all(&resources).unwrap();
    for name in ["one.dds", "two.dds"] {
        std::fs::write(resources.join(name), b"").unwrap();
    }
    {
        let mut config = backend.state.config.write();
        config.vanilla_dir = Some(vanilla);
        config.cache_dir = Some(tmp.path().join("cache"));
    }
    backend.set_ruleset(RuleSet::new());
    *backend.state.vanilla_loader_override.lock() = Some(crate::scan::test_capped_vanilla_loader);
    *backend.state.last_scan_fingerprint.lock() = Some((123, 456));
    let failed = backend.cache_vanilla_command(None).await.unwrap();
    assert!(matches!(failed, Some(Value::String(message))
            if message.starts_with("Vanilla cache rebuild failed:")));
    assert!(backend.state.last_scan_fingerprint.lock().is_none());
    assert!(backend.state.vanilla_state.lock().index.is_none());
    assert!(!backend.state.vanilla_merged.load(Ordering::SeqCst));
    assert!(!backend.state.info_service.read().type_index.complete);
    assert!(!backend.state.loading_bar_active.load(Ordering::SeqCst));
    std::fs::remove_file(resources.join("two.dds")).unwrap();
    let recovered = backend.cache_vanilla_command(None).await.unwrap();
    assert_eq!(
        recovered,
        Some(Value::String("Vanilla cache rebuilt.".into()))
    );
    assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread")]
async fn workspace_folder_change_does_not_retry_discovery_failure() {
    let backend = test_backend();
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("missing-workspace");
    let uri = Url::from_file_path(&missing).unwrap();
    let change = DidChangeWorkspaceFoldersParams {
        event: WorkspaceFoldersChangeEvent {
            added: vec![WorkspaceFolder {
                uri,
                name: "missing".to_string(),
            }],
            removed: Vec::new(),
        },
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        backend.did_change_workspace_folders_impl(change),
    )
    .await
    .expect("failed discovery must not retry as though a scan were busy");
    assert!(!backend.state.scan_in_progress.load(Ordering::SeqCst));
    assert!(backend.state.last_scan_summary.lock().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn did_change_configuration_reloads_rules_and_changes_rule_diagnostics() {
    let backend = test_backend();
    let temp = tempfile::tempdir().unwrap();
    let initial_rules = temp.path().join("initial");
    let changed_rules = temp.path().join("changed");
    std::fs::create_dir_all(&initial_rules).unwrap();
    std::fs::create_dir_all(&changed_rules).unwrap();
    std::fs::write(
        initial_rules.join("types.cwt"),
        "types = { type[custom] = { path = \"common/custom\" } }\n",
    )
    .unwrap();
    std::fs::write(
        changed_rules.join("types.cwt"),
        "types = { type[other] = { path = \"common/other\" } }\n",
    )
    .unwrap();
    {
        let mut config = backend.state.config.write();
        config.language = "hoi4".to_string();
        config.rules_dir = Some(initial_rules.clone());
        config.refresh_roots();
    }
    assert!(backend.load_rules_config(&initial_rules).await);

    let probe = temp.path().join("probe.cwt");
    let probe_uri = crate::paths::path_to_uri(&probe);
    let probe_text = "some_rule = { value = <custom> }\n";
    let before = backend
        .parse_and_validate(
            &probe_uri,
            probe_text,
            crate::ValidateTrigger::DidChange,
            None,
        )
        .await
        .0;
    assert!(
        before.is_empty(),
        "initial rules should define custom: {before:?}"
    );

    let missing = temp.path().join("missing-rules");
    backend
        .did_change_configuration_impl(DidChangeConfigurationParams {
            settings: json!({ "rulesCache": missing }),
        })
        .await;
    assert_eq!(
        backend.state.config.read().rules_dir.as_ref(),
        Some(&initial_rules)
    );

    backend
        .did_change_configuration_impl(DidChangeConfigurationParams {
            settings: json!({ "rulesCache": changed_rules }),
        })
        .await;
    assert_eq!(
        backend.state.config.read().rules_dir.as_ref(),
        Some(&changed_rules)
    );
    let canonical_changed = std::fs::canonicalize(&changed_rules).unwrap();
    assert!(
        backend
            .state
            .config
            .read()
            .authorized_roots
            .contains(&canonical_changed)
    );
    let after = backend
        .parse_and_validate(
            &probe_uri,
            probe_text,
            crate::ValidateTrigger::DidChange,
            None,
        )
        .await
        .0;
    assert!(
        after
            .iter()
            .any(|diagnostic| diagnostic.message.contains("custom")),
        "new rules should make the now-undefined custom type diagnostic appear: {after:?}"
    );
    assert!(!backend.load_rules_config(&initial_rules).await);
    let after_stale_load = backend
        .parse_and_validate(
            &probe_uri,
            probe_text,
            crate::ValidateTrigger::DidChange,
            None,
        )
        .await
        .0;
    assert!(
        after_stale_load
            .iter()
            .any(|diagnostic| diagnostic.message.contains("custom")),
        "stale rules must not replace the selected folder's rules: {after_stale_load:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn did_change_configuration_reloads_rules_only_for_new_rules_cache_or_baseline() {
    let (backend, workspace) = crate::testing::workspace_backend();
    let rules = workspace.path().join("rules");
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(
        rules.join("types.cwt"),
        "types = { type[custom] = { path = \"common/custom\" } }\n",
    )
    .unwrap();
    std::fs::write(workspace.path().join("baseline.txt"), "0123456789abcdef\n").unwrap();
    {
        let mut config = backend.state.config.write();
        config.rules_dir = Some(rules.clone());
        config.refresh_roots();
    }
    assert!(backend.load_rules_config(&rules).await);
    let loaded = || backend.state.rules.read().ruleset.clone().unwrap();
    let generation = || backend.state.settings_generation.load(Ordering::SeqCst);
    let change =
        |settings| backend.did_change_configuration_impl(DidChangeConfigurationParams { settings });
    let (before, before_generation) = (loaded(), generation());

    // Repeating the current rules dir is a no-op, and a formatting-only
    // payload applies in place without a reload or a rescan.
    change(json!({ "rulesCache": rules })).await;
    change(json!({ "formattingIndentSize": 2 })).await;
    assert_eq!(backend.state.config.read().formatting.indent_size, 2);
    assert!(Arc::ptr_eq(&before, &loaded()));
    assert_eq!(generation(), before_generation);

    // A new baseline reloads the rules and rescans once; repeating it does neither.
    change(json!({ "diagnosticsBaseline": "baseline.txt" })).await;
    assert_eq!(backend.state.baseline.lock().setting, "baseline.txt");
    let after = loaded();
    let after_generation = generation();
    assert!(!Arc::ptr_eq(&before, &after));
    assert!(after_generation > before_generation);
    change(json!({ "diagnosticsBaseline": "baseline.txt" })).await;
    assert!(Arc::ptr_eq(&after, &loaded()));
    assert_eq!(generation(), after_generation);
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_rules_replace_previous_rules_but_io_failure_retains_them() {
    let backend = test_backend();
    let temp = tempfile::tempdir().unwrap();
    let initial = temp.path().join("initial");
    let empty = temp.path().join("empty");
    std::fs::create_dir_all(&initial).unwrap();
    std::fs::create_dir_all(&empty).unwrap();
    let rule = initial.join("types.cwt");
    std::fs::write(
        &rule,
        "types = { type[custom] = { path = \"common/custom\" } }\ncustom = { value = scalar }\n",
    )
    .unwrap();
    backend.state.config.write().rules_dir = Some(initial.clone());
    assert!(backend.load_rules_config(&initial).await);
    {
        let rules = backend.state.rules.read();
        let rules = rules.ruleset.as_ref().unwrap();
        assert!(!rules.types.is_empty());
        assert!(!rules.root_rules.is_empty());
    }

    backend.state.config.write().rules_dir = Some(empty.clone());
    assert!(backend.load_rules_config(&empty).await);
    {
        let rules = backend.state.rules.read();
        let rules = rules.ruleset.as_ref().unwrap();
        assert!(rules.types.is_empty());
        assert!(rules.root_rules.is_empty());
    }

    backend.state.config.write().rules_dir = Some(initial.clone());
    assert!(backend.load_rules_config(&initial).await);
    std::fs::remove_file(&rule).unwrap();
    assert!(backend.load_rules_config(&initial).await);
    {
        let rules = backend.state.rules.read();
        let rules = rules.ruleset.as_ref().unwrap();
        assert!(rules.types.is_empty());
        assert!(rules.root_rules.is_empty());
    }

    // Per-file and aggregate scan caps are acquisition failures too,
    // even though the loader classifies them as non-retryable.
    std::fs::write(
        &rule,
        "types = { type[custom] = { path = \"common/custom\" } }\n",
    )
    .unwrap();
    assert!(backend.load_rules_config(&initial).await);
    let previous = Arc::clone(backend.state.rules.read().ruleset.as_ref().unwrap());
    for budget in [
        cwtools_file_manager::file_manager::ScanBudget {
            max_file_size: 1,
            ..Default::default()
        },
        cwtools_file_manager::file_manager::ScanBudget {
            max_bytes: 1,
            ..Default::default()
        },
    ] {
        assert!(
            !backend
                .load_rules_config_with_budget(&initial, budget)
                .await
        );
        assert!(Arc::ptr_eq(
            &previous,
            backend.state.rules.read().ruleset.as_ref().unwrap()
        ));
    }

    // Missing input reports a retryable I/O failure and preserves the
    // previously loaded nonempty rules instead of installing partial data.
    std::fs::write(
        &rule,
        "types = { type[custom] = { path = common/custom } }\n",
    )
    .unwrap();
    assert!(backend.load_rules_config(&initial).await);
    let missing = temp.path().join("missing");
    backend.state.config.write().rules_dir = Some(missing.clone());
    assert!(!backend.load_rules_config(&missing).await);
    assert!(
        !backend
            .state
            .rules
            .read()
            .ruleset
            .as_ref()
            .unwrap()
            .types
            .is_empty(),
        "an acquisition failure must retain the last good rules"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_downloaded_rules_file_that_cannot_be_read_is_shown() {
    let backend = test_backend();
    let rules = tempfile::tempdir().unwrap();
    std::fs::write(rules.path().join("types.cwt"), "types = { }\n").unwrap();
    {
        let mut config = backend.state.config.write();
        config.rules_dir = Some(rules.path().to_path_buf());
        config.rules_managed = true;
    }
    let budget = cwtools_file_manager::file_manager::ScanBudget {
        max_file_size: 1,
        ..Default::default()
    };
    assert!(
        !backend
            .load_rules_config_with_budget(rules.path(), budget)
            .await
    );
    assert_eq!(backend.state.deferred_rule_diagnostics.lock().len(), 1);
    let messages = backend.state.deferred_rules_messages.lock();
    assert!(
        messages
            .iter()
            .any(|message| matches!(message, crate::DeferredRulesMessage::Toast(_)))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rules_syntax_error_published_at_startup_matches_the_live_cwt_lint() {
    let backend = test_backend();
    let temp = tempfile::tempdir().unwrap();
    let rules = temp.path().join("rules");
    std::fs::create_dir_all(&rules).unwrap();
    let broken = rules.join("broken.cwt");
    let text = "types = {\n    type[thing] = { path = \"game/thing }\n}\n";
    std::fs::write(&broken, text).unwrap();
    std::fs::write(
        rules.join("good.cwt"),
        "types = { type[ok] = { path = \"game/ok\" } }\n",
    )
    .unwrap();
    {
        let mut config = backend.state.config.write();
        config.language = "hoi4".to_string();
        config.rules_dir = Some(rules.clone());
        config.refresh_roots();
    }
    assert!(backend.load_rules_config(&rules).await);

    let published = backend.state.deferred_rule_diagnostics.lock().clone();
    let uri = crate::paths::path_to_uri(&broken);
    assert_eq!(
        published.iter().map(|(uri, _)| uri).collect::<Vec<_>>(),
        [&uri],
        "only the broken file gets startup diagnostics"
    );
    let startup = &published[0].1;
    let live = backend
        .parse_and_validate(&uri, text, crate::ValidateTrigger::DidChange, None)
        .await
        .0;

    let shape = |diagnostics: &[Diagnostic]| {
        diagnostics
            .iter()
            .map(|d| {
                (
                    d.code.clone(),
                    d.source.clone(),
                    d.severity,
                    d.message.clone(),
                    d.range.start,
                )
            })
            .collect::<Vec<_>>()
    };
    // The unclosed quote swallows the closing brace, so the clause is unclosed too.
    assert_eq!(startup.len(), 2, "startup: {startup:?}");
    assert_eq!(shape(startup), shape(&live), "live: {live:?}");
    assert_eq!(
        startup[0].code,
        Some(NumberOrString::String("CW604".to_string()))
    );
    assert_eq!(startup[0].range.start, Position::new(1, 27));
}

fn vanilla_data(
    file: &std::path::Path,
    instance_name: &str,
    var_name: &str,
    scripted_loc_name: &str,
    scripted_gui_name: &str,
) -> VanillaCacheData {
    VanillaCacheData {
        per_type: HashMap::from([(
            "test_type".to_string(),
            vec![(
                Arc::from(file.to_string_lossy().as_ref()),
                TypeInstance {
                    name: instance_name.to_string(),
                    location: SourceLocation {
                        line: 0,
                        col: 0,
                        end: (0, 1),
                    },
                    primary_loc_key: None,
                    required_loc_keys: Vec::new(),
                },
            )],
        )]),
        aux: VanillaCacheAux {
            loc_keys: Vec::new(),
            file_paths: Vec::new(),
            var_names: vec![var_name.to_string()],
            complex_enum_values: Vec::new(),
            value_set_values: Vec::new(),
            scripted_loc_names: vec![scripted_loc_name.to_string()],
            scripted_gui_names: vec![scripted_gui_name.to_string()],
        },
    }
}

#[test]
fn locale_tag_prefers_the_protocol_field_over_the_init_option() {
    let with_option = InitializeParams {
        initialization_options: Some(json!({ "locale": "fr" })),
        ..Default::default()
    };
    assert_eq!(locale_tag(&with_option), Some("fr"));

    let with_both = InitializeParams {
        locale: Some("de".to_string()),
        initialization_options: Some(json!({ "locale": "fr" })),
        ..Default::default()
    };
    assert_eq!(locale_tag(&with_both), Some("de"));

    assert_eq!(locale_tag(&InitializeParams::default()), None);
    let wrong_type = InitializeParams {
        initialization_options: Some(json!({ "locale": 5 })),
        ..Default::default()
    };
    assert_eq!(locale_tag(&wrong_type), None);
}

#[test]
fn extract_ignored_error_codes_lowercases_and_drops_empties() {
    let opts = json!({ "ignoredErrorCodes": ["CW100", "cw246", "", 5] });
    let codes = extract_ignored_error_codes(&opts);
    assert_eq!(codes, vec!["cw100".to_string(), "cw246".to_string()]);
}

#[test]
fn extract_ignore_patterns_bounds_count_per_list() {
    // #169: a hostile config must not be able to grow the per-scan matcher
    // work without bound. Only the first MAX_IGNORE_ENTRIES survive.
    let files: Vec<String> = (0..MAX_IGNORE_ENTRIES + 50)
        .map(|i| format!("file{i}.txt"))
        .collect();
    let dirs: Vec<String> = (0..MAX_IGNORE_ENTRIES + 50)
        .map(|i| format!("dir{i}"))
        .collect();
    let opts = json!({ "ignoreFilePatterns": files, "ignoreDirectories": dirs });
    let (files, dirs) = extract_ignore_patterns(&opts);
    assert_eq!(files.len(), MAX_IGNORE_ENTRIES);
    assert_eq!(dirs.len(), MAX_IGNORE_ENTRIES);
    assert_eq!(files[0], "file0.txt");
    assert_eq!(
        files[MAX_IGNORE_ENTRIES - 1],
        format!("file{}.txt", MAX_IGNORE_ENTRIES - 1)
    );
    assert_eq!(dirs[0], "dir0");
    assert_eq!(
        dirs[MAX_IGNORE_ENTRIES - 1],
        format!("dir{}", MAX_IGNORE_ENTRIES - 1)
    );
}

#[test]
fn extract_ignore_patterns_drops_overlength_globs() {
    // (#169). Over-limit entries are dropped; valid ones pass through.
    let opts = json!({
        "ignoreFilePatterns": ["*.tmp", "x".repeat(MAX_IGNORE_PATTERN_LEN + 1), "**/skip.txt"],
    });
    let (files, _) = extract_ignore_patterns(&opts);
    assert_eq!(files, vec!["*.tmp".to_string(), "**/skip.txt".to_string()]);
    let at_cap = "?".repeat(MAX_IGNORE_PATTERN_LEN);
    let (files, _) = extract_ignore_patterns(&json!({ "ignoreFilePatterns": [at_cap] }));
    assert_eq!(files.len(), 1);
}

#[test]
fn extract_ignored_error_codes_bounds_count() {
    let codes: Vec<String> = (0..MAX_IGNORED_ERROR_CODES + 50)
        .map(|i| format!("CW{i}"))
        .collect();
    let opts = json!({ "ignoredErrorCodes": codes });
    let codes = extract_ignored_error_codes(&opts);
    assert_eq!(codes.len(), MAX_IGNORED_ERROR_CODES);
    assert_eq!(codes[0], "cw0");
    assert_eq!(
        codes[MAX_IGNORED_ERROR_CODES - 1],
        format!("cw{}", MAX_IGNORED_ERROR_CODES - 1)
    );
}

#[test]
fn extract_ignored_error_codes_absent_is_empty() {
    assert!(extract_ignored_error_codes(&json!({})).is_empty());
}

#[test]
fn extract_u64_setting_reads_valid_values() {
    let opts = json!({ "backgroundReindexIdleSeconds": 30 });
    assert_eq!(
        extract_u64_setting(&opts, "backgroundReindexIdleSeconds"),
        Some(30)
    );
    assert_eq!(
        extract_u64_setting(&json!({ "k": 0 }), "k"),
        Some(0),
        "0 is a valid value (disables), not an error"
    );
}

#[test]
fn extract_u64_setting_absent_is_silently_none() {
    assert_eq!(extract_u64_setting(&json!({}), "k"), None);
}

#[test]
fn extract_u64_setting_invalid_types_are_none() {
    for v in [json!("30"), json!(1.5), json!(-5), json!(null), json!([30])] {
        assert_eq!(extract_u64_setting(&json!({ "k": v }), "k"), None);
    }
}

#[test]
fn reload_status_message_reports_every_state_combination() {
    // The client displays this string verbatim, so the exact wording is
    // the contract and each combination must stay honest.
    let dir = std::path::Path::new("my/rules/dir");
    assert_eq!(
        reload_status_message(true, ScanOutcome::Ran, dir),
        "Rules config reloaded; workspace re-validated."
    );
    assert_eq!(
        reload_status_message(true, ScanOutcome::Busy, dir),
        "Rules config reloaded; re-validation queued behind the running scan."
    );
    assert_eq!(
        reload_status_message(false, ScanOutcome::Ran, dir),
        "No rules loaded from my/rules/dir; workspace re-validated."
    );
    assert_eq!(
        reload_status_message(false, ScanOutcome::Busy, dir),
        "No rules loaded from my/rules/dir; re-validation still pending (a scan is running)."
    );
    assert_eq!(
        reload_status_message(true, ScanOutcome::Cancelled, dir),
        "Rules config reloaded; re-validation cancelled."
    );
    assert_eq!(
        reload_status_message(false, ScanOutcome::Cancelled, dir),
        "No rules loaded from my/rules/dir; re-validation cancelled."
    );
}

#[test]
fn render_loc_stub_uses_paradox_shape() {
    let mut missing = BTreeSet::new();
    missing.insert("my_focus".to_string());
    missing.insert("my_focus_desc".to_string());
    let stub = render_loc_stub(Lang::English, &missing);
    assert_eq!(stub["language"], "english");
    assert_eq!(stub["filename_suggestion"], "generated_l_english.yml");
    assert_eq!(
        stub["content"].as_str().unwrap(),
        "l_english:\n my_focus:0 \"TODO\"\n my_focus_desc:0 \"TODO\"\n"
    );
}

#[test]
fn extract_localisation_languages_handles_absent_and_empty() {
    assert_eq!(extract_localisation_languages(&json!({})), None);
    assert_eq!(
        extract_localisation_languages(&json!({ "localisationLanguages": "english" })),
        None
    );
    assert_eq!(
        extract_localisation_languages(&json!({ "localisationLanguages": [] })),
        Some(None)
    );
    assert_eq!(
        extract_localisation_languages(&json!({ "localisationLanguages": ["klingon"] })),
        Some(None)
    );
    assert_eq!(
        extract_localisation_languages(
            &json!({ "localisationLanguages": ["english", "klingon", "french"] })
        ),
        Some(Some(vec![Lang::English, Lang::French]))
    );
}

#[test]
fn extract_bool_setting_distinguishes_absent_from_wrong_type() {
    assert_eq!(extract_bool_setting(&json!({}), "k"), None);
    assert_eq!(extract_bool_setting(&json!({ "k": true }), "k"), Some(true));
    assert_eq!(
        extract_bool_setting(&json!({ "k": false }), "k"),
        Some(false)
    );
    for v in [json!("true"), json!(1), json!(null)] {
        assert_eq!(extract_bool_setting(&json!({ "k": v }), "k"), None);
    }
}

#[test]
fn extract_hover_scope_display_accepts_only_two_strings() {
    assert_eq!(extract_hover_scope_display(&json!({})), None);
    assert_eq!(
        extract_hover_scope_display(&json!({ "hoverScopeDisplay": "context" })),
        Some(false)
    );
    assert_eq!(
        extract_hover_scope_display(&json!({ "hoverScopeDisplay": "resolved" })),
        Some(true)
    );
    for v in [
        json!("Resolved"),
        json!("CONTEXT"),
        json!(true),
        json!(null),
    ] {
        assert_eq!(
            extract_hover_scope_display(&json!({ "hoverScopeDisplay": v })),
            None
        );
    }
}

#[test]
fn folders_to_paths_drops_non_file_uris_and_empty() {
    assert!(folders_to_paths(&[]).is_empty());
    assert!(folders_to_paths(&["http://localhost/".to_string()]).is_empty());
    assert!(folders_to_paths(&["not a uri".to_string()]).is_empty());
    // A file URI with a drive letter parses on all platforms via `Url`.
    let file_uri = if cfg!(windows) {
        "file:///C:/repo"
    } else {
        "file:///repo"
    };
    let paths = folders_to_paths(&[file_uri.to_string()]);
    assert_eq!(paths.len(), 1);
}

#[test]
fn inactive_roots_notice_names_every_unscanned_folder() {
    let uri = |name: &str| {
        if cfg!(windows) {
            format!("file:///C:/{name}")
        } else {
            format!("file:///{name}")
        }
    };
    let (a, b, c) = (uri("ws-a"), uri("ws-b"), uri("ws-c"));
    let roots = folders_to_paths(&[a.clone(), b, c]);
    let notice = inactive_roots_notice(Some(&a), &roots).expect("two folders are not scanned");
    assert!(
        notice.contains("one workspace folder per server"),
        "{notice}"
    );
    assert!(
        notice.contains("ws-b") && notice.contains("ws-c"),
        "{notice}"
    );
    assert!(notice.starts_with(&format!(
        "CWTools scans one workspace folder per server. Scanning {}",
        roots[0].display()
    )));

    assert_eq!(inactive_roots_notice(Some(&a), &roots[..1]), None);
    assert_eq!(inactive_roots_notice(None, &roots), None);
}

#[test]
fn replacement_primary_promotes_a_surviving_root_when_the_primary_is_removed() {
    // Fixtures use the same URI→path→URI round trip as production.
    let uri = |name: &str| {
        if cfg!(windows) {
            format!("file:///C:/{name}")
        } else {
            format!("file:///{name}")
        }
    };
    let (a, b, c) = (uri("ws-a"), uri("ws-b"), uri("ws-c"));
    let roots = folders_to_paths(&[a.clone(), b.clone()]);
    assert_eq!(roots.len(), 2);
    let only_b = roots[1..].to_vec();
    let only_a = roots[..1].to_vec();

    // Removal-only: the surviving root becomes the primary (#661).
    assert_eq!(
        replacement_primary(Some(&a), std::slice::from_ref(&a), &[], &only_b),
        Some(b.clone())
    );
    // An added folder in the same event still wins over the survivors.
    assert_eq!(
        replacement_primary(
            Some(&a),
            std::slice::from_ref(&a),
            std::slice::from_ref(&c),
            &only_b
        ),
        Some(c.clone())
    );
    // Removing a folder that is not the primary leaves the primary alone.
    assert_eq!(
        replacement_primary(Some(&a), std::slice::from_ref(&b), &[], &only_a),
        Some(a.clone())
    );
    // Removing every root leaves no primary, so the rescan is skipped.
    assert_eq!(
        replacement_primary(Some(&a), std::slice::from_ref(&a), &[], &[]),
        None
    );
    // No primary to begin with, nothing arrives, nothing survives.
    assert_eq!(replacement_primary(None, &[], &[], &[]), None);
    // No primary to begin with, a folder arrives: it becomes the primary.
    assert_eq!(
        replacement_primary(None, &[], std::slice::from_ref(&c), &[]),
        Some(c)
    );
}

#[test]
fn extract_ignore_patterns_filters_non_string_and_empty() {
    let opts = json!({
        "ignoreFilePatterns": ["*.tmp", "", 42, null, "keep.txt"],
        "ignoreDirectories": ["build", ""]
    });
    let (files, dirs) = extract_ignore_patterns(&opts);
    assert_eq!(files, vec!["*.tmp".to_string(), "keep.txt".to_string()]);
    assert_eq!(dirs, vec!["build".to_string()]);
}

#[test]
fn concurrent_clear_cannot_erase_newly_merged_auxiliary_names() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    let vanilla_dir = tmp.path().join("vanilla");
    std::fs::create_dir_all(&vanilla_dir).unwrap();
    let path = vanilla_dir.join("new.txt");
    std::fs::write(&path, "").unwrap();
    backend.state.config.write().vanilla_dir = Some(vanilla_dir);
    let gate = crate::state::HoldGate::new(crate::state::HoldPoint::VanillaClearBeforeInfo);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    std::thread::scope(|scope| {
        let clear = scope.spawn(|| backend.clear_vanilla_state());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !gate.has_arrived() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        let arrived = gate.has_arrived();
        // Parked inside the clear: the publication fence must still cover its cleanup.
        let fenced = arrived && backend.state.vanilla_state.try_lock().is_none();
        let restage = scope.spawn(|| {
            backend.stage_vanilla_payload(vanilla_data(
                &path,
                "new_instance",
                "new_var",
                "new_loc",
                "new_gui",
            ));
            backend.merge_pending_vanilla_index().unwrap();
        });
        // Always release the clear before joining, even on an assertion failure.
        gate.release();
        clear.join().unwrap();
        restage.join().unwrap();
        assert!(arrived, "the clear never reached its index cleanup");
        assert!(fenced, "the publication fence must cover auxiliary cleanup");
    });
    let index = backend.state.info_service.read();
    assert!(index.type_index.var_index.contains("new_var"));
    assert!(index.type_index.scripted_loc_index.contains("new_loc"));
    assert!(index.type_index.scripted_gui_index.contains("new_gui"));
    assert!(index.type_index.complete);
    assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
}

#[test]
fn clear_then_restage_removes_old_uris_and_replaces_auxiliary_names() {
    let backend = test_backend();
    let tmp = tempfile::tempdir().unwrap();
    let vanilla_dir = tmp.path().join("vanilla");
    std::fs::create_dir_all(&vanilla_dir).unwrap();
    let old_file = vanilla_dir.join("old.txt");
    let new_file = vanilla_dir.join("new.txt");
    std::fs::write(&old_file, "").unwrap();
    std::fs::write(&new_file, "").unwrap();
    {
        let mut config = backend.state.config.write();
        config.vanilla_dir = Some(vanilla_dir);
        config.refresh_roots();
    }

    backend.stage_vanilla_payload(vanilla_data(
        &old_file,
        "old_instance",
        "old_var",
        "old_scripted_loc",
        "old_scripted_gui",
    ));
    backend.merge_pending_vanilla_index().unwrap();
    let old_uri: Arc<str> =
        crate::paths::path_to_uri(&std::fs::canonicalize(&old_file).unwrap()).into();
    {
        let index = backend.state.info_service.read();
        assert!(index.type_index.var_index.contains("old_var"));
        assert!(
            index
                .type_index
                .scripted_loc_index
                .contains("old_scripted_loc")
        );
        assert!(
            index
                .type_index
                .scripted_gui_index
                .contains("old_scripted_gui")
        );
    }

    backend.clear_vanilla_state();
    assert!(
        backend
            .state
            .vanilla_state
            .lock()
            .merged_uris
            .contains(&old_uri),
        "the next merge needs the old URI to remove its provenance"
    );

    backend.stage_vanilla_payload(vanilla_data(
        &new_file,
        "new_instance",
        "new_var",
        "new_scripted_loc",
        "new_scripted_gui",
    ));
    backend.merge_pending_vanilla_index().unwrap();
    let new_uri: Arc<str> =
        crate::paths::path_to_uri(&std::fs::canonicalize(&new_file).unwrap()).into();
    let index = backend.state.info_service.read();
    let entries = index
        .type_index
        .map()
        .get("test_type")
        .expect("restaged base-game instance");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, new_uri);
    assert_eq!(entries[0].1.name, "new_instance");
    assert!(!index.type_index.var_index.contains("old_var"));
    assert!(index.type_index.var_index.contains("new_var"));
    assert!(
        !index
            .type_index
            .scripted_loc_index
            .contains("old_scripted_loc")
    );
    assert!(
        index
            .type_index
            .scripted_loc_index
            .contains("new_scripted_loc")
    );
    assert!(
        !index
            .type_index
            .scripted_gui_index
            .contains("old_scripted_gui")
    );
    assert!(
        index
            .type_index
            .scripted_gui_index
            .contains("new_scripted_gui")
    );
}

#[test]
fn apply_formatting_settings_overlays_present_keys() {
    let base = cwtools_parser::format::FormatOptions::default();
    let out = apply_formatting_settings(
        &json!({
            "formattingIndentStyle": "tab",
            "formattingIndentSize": 2,
            "formattingMaxLineWidth": 80,
            "formattingTrimTrailingWhitespace": false,
            "formattingInsertFinalNewline": false,
        }),
        base,
    );
    assert_eq!(out.indent_style, cwtools_parser::format::IndentStyle::Tab);
    assert_eq!(out.indent_size, 2);
    assert_eq!(out.max_line_width, 80);
    assert!(!out.trim_trailing_whitespace);
    assert!(!out.insert_final_newline);
    assert_eq!(apply_formatting_settings(&json!({}), base), base);
    let auto = apply_formatting_settings(&json!({ "formattingIndentStyle": "auto" }), out);
    assert_eq!(auto.indent_style, cwtools_parser::format::IndentStyle::Auto);
}
