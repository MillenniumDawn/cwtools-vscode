use super::test_support::*;
use super::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures_util::stream::StreamExt;

/// Sends `didSave` for `uri`, waits out the validation it started, if any,
/// and returns how many validations the save started.
async fn save_and_settle(backend: &Backend, uri: &str) -> u64 {
    let started_before = backend.state.next_debounce_id.load(Ordering::Relaxed);
    backend
        .did_save_impl(DidSaveTextDocumentParams {
            text_document: TextDocumentIdentifier {
                uri: Url::parse(uri).unwrap(),
            },
            text: None,
        })
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !backend.state.debounce_handles.lock().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the save's validation must finish");
    backend.state.next_debounce_id.load(Ordering::Relaxed) - started_before
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn did_save_skips_a_version_that_was_already_validated() {
    for (path, text, has_ast) in [
        ("common/ideas/edit.txt", "current = { cost = 1 }", true),
        (
            "localisation/edit_l_english.yml",
            "l_english:\n key:0 \"Text\"",
            false,
        ),
        ("rules/edit.cwt", "types = {", false),
    ] {
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join(path));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        open_stale_publication_doc(&backend, &uri, text);
        backend
            .debounced_validate(
                uri.clone(),
                1,
                0,
                crate::ValidateTrigger::DidOpen,
                &CancelFlag::default(),
            )
            .await;
        assert_eq!(drain_publication_versions(&mut socket), [Some(1)], "{path}");
        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .unwrap()
                .ast
                .is_some(),
            has_ast
        );
        backend.state.semantic_tokens_cache.lock().insert(
            uri.clone(),
            crate::SemanticCacheEntry {
                result_id: "saved".into(),
                data: Vec::new(),
                hash: 1,
            },
        );

        assert_eq!(save_and_settle(&backend, &uri).await, 0, "{path}");
        assert!(drain_publication_versions(&mut socket).is_empty(), "{path}");
        assert!(
            !backend
                .state
                .semantic_tokens_cache
                .lock()
                .contains_key(&uri)
        );

        backend
            .state
            .documents
            .lock()
            .change(&uri, 2, Arc::from(format!("{text}\n")))
            .unwrap();
        assert_eq!(save_and_settle(&backend, &uri).await, 1, "changed {path}");
        assert_eq!(drain_publication_versions(&mut socket), [Some(2)], "{path}");
        assert_eq!(save_and_settle(&backend, &uri).await, 0, "settled {path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn did_save_validates_a_version_that_was_not_validated_yet() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/ideas/edit.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    open_stale_publication_doc(&backend, &uri, "current = { cost = 1 }");

    let started = save_and_settle(&backend, &uri).await;

    assert_eq!(started, 1, "a save before any validation must validate");
    assert_eq!(drain_publication_versions(&mut socket), [Some(1)]);

    // The version-1 AST must not stand in for version 2.
    backend
        .state
        .documents
        .lock()
        .change(&uri, 2, Arc::from("current = { cost = 2 }"))
        .unwrap();

    let started = save_and_settle(&backend, &uri).await;

    assert_eq!(started, 1, "a save after an unvalidated edit must validate");
    assert_eq!(drain_publication_versions(&mut socket), [Some(2)]);
    assert_eq!(
        backend
            .state
            .documents
            .lock()
            .get(&uri)
            .unwrap()
            .ast_version,
        Some(2)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn presentation_and_reindex_settings_do_not_schedule_validation() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("events/test.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    open_stale_publication_doc(&backend, &uri, "root = {");
    backend
        .debounced_validate(
            uri,
            1,
            0,
            crate::ValidateTrigger::DidOpen,
            &CancelFlag::default(),
        )
        .await;
    assert_eq!(drain_publication_versions(&mut socket), [Some(1)]);
    let generation = backend.state.settings_generation.load(Ordering::SeqCst);
    let permits = backend
        .state
        .validation_permits
        .acquire_many(2)
        .await
        .unwrap();
    for settings in [
        serde_json::json!({"hoverDebug": true}),
        serde_json::json!({"hoverScopeDisplay": "resolved"}),
        serde_json::json!({"backgroundReindexIntervalMinutes": 45}),
        serde_json::json!({"backgroundReindexIdleSeconds": 30}),
    ] {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            backend.did_change_configuration_impl(DidChangeConfigurationParams { settings }),
        )
        .await
        .expect("presentation and scheduling must not wait for validation permits");
        assert_eq!(
            backend.state.settings_generation.load(Ordering::SeqCst),
            generation
        );
        assert!(drain_publication_versions(&mut socket).is_empty());
    }
    drop(permits);
    assert!(backend.state.hover_debug.load(Ordering::Relaxed));
    assert!(backend.state.hover_resolved_scope.load(Ordering::Relaxed));
    assert_eq!(
        backend
            .state
            .config
            .read()
            .background_reindex_interval_minutes,
        45
    );
    assert_eq!(
        backend.state.config.read().background_reindex_idle_seconds,
        30
    );
    // A code change now triggers a workspace scan, which can send
    // multiple notifications before returning. Drain the bounded client
    // socket concurrently so the test cannot stall the scan.
    let change = backend.did_change_configuration_impl(DidChangeConfigurationParams {
        settings: serde_json::json!({"ignoredErrorCodes": ["CW100"]}),
    });
    tokio::pin!(change);
    let mut versions = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            tokio::select! {
                _ = &mut change => break,
                Some(message) = socket.next() => {
                    if message.method() == "textDocument/publishDiagnostics" {
                        let params: PublishDiagnosticsParams =
                            serde_json::from_value(message.params().cloned().unwrap()).unwrap();
                        versions.push(params.version);
                    }
                }
            }
        }
    })
    .await
    .expect("the config-triggered scan must finish");
    versions.extend(drain_publication_versions(&mut socket));
    assert_eq!(
        backend.state.settings_generation.load(Ordering::SeqCst),
        generation + 1
    );
    assert_eq!(versions, [Some(1)]);
}
