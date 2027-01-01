use super::test_support::*;
use super::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures_util::FutureExt;
use futures_util::stream::StreamExt;
use parking_lot::Mutex;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_reconciles_loc_after_open_watched_batch_is_consumed() {
    for saved in [true, false] {
        let workspace = tempfile::tempdir().unwrap();
        let loc_dir = workspace.path().join("localisation");
        std::fs::create_dir_all(&loc_dir).unwrap();
        let path = loc_dir.join("definition_l_english.yml");
        let source = crate::paths::path_to_uri(&path);
        let dependent = crate::paths::path_to_uri(&loc_dir.join("reference_l_english.yml"));
        let initial = "\u{feff}l_english:\n DEF_KEY:0 \"definition\"\n";
        let edited = "\u{feff}l_english:\n DEF_KEY:0 \"definition\"\n NEW_KEY:0 \"new\"\n";
        let reference = "\u{feff}l_english:\n REF_KEY:0 \"see $new_key$\"\n";
        std::fs::write(&path, if saved { edited } else { initial }).unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        let publications = Arc::new(Mutex::new(Vec::<PublishDiagnosticsParams>::new()));
        let results = Arc::clone(&publications);
        let drain = tokio::spawn(async move {
            while let Some(message) = socket.next().await {
                if message.method() == "textDocument/publishDiagnostics" {
                    results
                        .lock()
                        .push(serde_json::from_value(message.params().cloned().unwrap()).unwrap());
                }
            }
        });
        open_stale_publication_doc(&backend, &source, edited);
        open_stale_publication_doc(&backend, &dependent, reference);
        backend
            .parse_and_validate(&source, edited, crate::ValidateTrigger::DidOpen, Some(1))
            .await;
        let (before, _) = backend
            .parse_and_validate(
                &dependent,
                reference,
                crate::ValidateTrigger::DidOpen,
                Some(1),
            )
            .await;
        assert!(!before.iter().any(|d| matches!(
            &d.code,
            Some(NumberOrString::String(code)) if code == "CW225"
        )));

        // Await the actual watched worker, not just the notification or
        // socket quiet: this event must be skipped while the URI is open.
        backend
            .process_watched_batch(HashSet::from([source.clone()]), Vec::new())
            .await;
        assert!(
            !backend
                .state
                .loc_watched_overlay
                .read()
                .contains_key(&source)
        );
        publications.lock().clear();
        backend
            .did_close_impl(DidCloseTextDocumentParams {
                text_document: TextDocumentIdentifier {
                    uri: Url::parse(&source).unwrap(),
                },
            })
            .await;
        assert_eq!(backend.loc_overlay_keys().contains("new_key"), saved);
        if !saved {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if publications.lock().iter().any(|p| {
                        p.uri.as_str() == dependent
                            && p.diagnostics.iter().any(|d| {
                                matches!(
                                    &d.code,
                                    Some(NumberOrString::String(code)) if code == "CW225"
                                )
                            })
                    }) {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("discarded key must revalidate the dependent");
        }
        let (after, _) = backend
            .parse_and_validate(
                &dependent,
                reference,
                crate::ValidateTrigger::DidChange,
                Some(1),
            )
            .await;
        assert_eq!(
            after.iter().any(|d| matches!(
                &d.code,
                Some(NumberOrString::String(code)) if code == "CW225"
            )),
            !saved
        );
        drain.abort();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn clean_loc_rebuild_clears_diagnostics_without_a_suppression_reread() {
    let workspace = tempfile::tempdir().unwrap();
    let loc_dir = workspace.path().join("localisation");
    std::fs::create_dir(&loc_dir).unwrap();
    let path = loc_dir.join("test_l_english.yml");
    let (backend, mut socket) =
        handshaken_backend_with_workspace(&crate::paths::path_to_uri(workspace.path())).await;

    for bom in ["", "\u{feff}"] {
        std::fs::write(&path, format!("{bom}l_english:\n key:0 \"Hello\"\n")).unwrap();
        assert!(backend.rebuild_and_publish_loc(workspace.path()).await);
        let message = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(message.method(), "textDocument/publishDiagnostics");
        let published: PublishDiagnosticsParams =
            serde_json::from_value(message.params().cloned().unwrap()).unwrap();
        assert_eq!(published.uri.as_str(), crate::paths::path_to_uri(&path));
        if bom.is_empty() {
            assert!(published.diagnostics.iter().any(|d| matches!(
                &d.code, Some(NumberOrString::String(code)) if code == "CW254"
            )));
        } else {
            assert!(published.diagnostics.is_empty());
        }
        assert_eq!(backend.state.scan_source_reads.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn loc_rebuild_uses_parsed_source_for_suppression_and_fix_hash() {
    let workspace = tempfile::tempdir().unwrap();
    let loc_dir = workspace.path().join("localisation");
    std::fs::create_dir(&loc_dir).unwrap();
    let path = loc_dir.join("test_l_english.yml");
    // CW254 on line 1 is suppressed; CW268 on line 3 remains fixable.
    let original = "# cwtools-ignore CW254\nl_english:\n key:0 \"unclosed\n";
    std::fs::write(&path, original).unwrap();
    let uri = crate::paths::path_to_uri(&path);
    let (backend, mut socket) =
        handshaken_backend_with_workspace(&crate::paths::path_to_uri(workspace.path())).await;
    assert!(backend.rebuild_and_publish_loc(workspace.path()).await);
    let message = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap();
    let published: PublishDiagnosticsParams =
        serde_json::from_value(message.params().cloned().unwrap()).unwrap();
    assert_eq!(published.uri.as_str(), uri);
    assert!(!published.diagnostics.iter().any(|d| matches!(
        &d.code, Some(NumberOrString::String(code)) if code == "CW254"
    )));
    assert!(
        published
            .diagnostics
            .iter()
            .any(|d| matches!(
                &d.code, Some(NumberOrString::String(code)) if code == "CW268"
            ) && !crate::code_action::fixable_span_edits(d).is_empty())
    );
    {
        let fixes = backend.state.fixable_edits.lock();
        let snapshot = fixes.get(&uri).expect("fixable diagnostic retained");
        assert_eq!(
            snapshot.content_hash,
            Some(cwtools_cache::workspace::content_hash(original))
        );
        assert_eq!(backend.state.scan_source_reads.load(Ordering::Relaxed), 0);
    }
    // The existing edit-time hash guard must reject this different disk text.
    std::fs::write(&path, "changed after scan").unwrap();
    let summary = backend.fix_all_workspace_impl(None).await;
    assert!(summary.contains("stale"), "{summary}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "changed after scan"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn loc_rebuild_skips_a_file_opened_while_it_publishes() {
    let workspace = tempfile::tempdir().unwrap();
    let loc_dir = workspace.path().join("localisation");
    std::fs::create_dir_all(&loc_dir).unwrap();
    for name in ["a", "b"] {
        std::fs::write(
            loc_dir.join(format!("{name}_l_english.yml")),
            format!("l_english:\n {name}_key:0 \"text\"\n"),
        )
        .unwrap();
    }
    let (backend, mut socket) =
        handshaken_backend_with_workspace(&crate::paths::path_to_uri(workspace.path())).await;

    // A first rebuild publishes both closed files, which gives their URIs
    // as the server spells them. The socket holds one message, so each
    // rebuild runs as a task while the test reads.
    let rebuilding = backend.clone();
    let root = workspace.path().to_path_buf();
    let rebuild = tokio::spawn(async move { rebuilding.rebuild_and_publish_loc(&root).await });
    let mut uris = Vec::new();
    for _ in 0..2 {
        let message = socket.next().await.expect("closed loc file publishes");
        let published: PublishDiagnosticsParams =
            serde_json::from_value(message.params().cloned().unwrap_or_default())
                .expect("publishDiagnostics params");
        uris.push(published.uri.to_string());
    }
    rebuild.await.unwrap();

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    super::diagnostic_publish_test_hook::set(&backend, Arc::clone(&entered), Arc::clone(&release));
    let rebuilding = backend.clone();
    let root = workspace.path().to_path_buf();
    let rebuild = tokio::spawn(async move { rebuilding.rebuild_and_publish_loc(&root).await });
    entered.notified().await;

    // The rebuild has taken its open-file snapshot and is sending the first
    // file, so opening both leaves the second one open before its turn.
    for uri in &uris {
        open_stale_publication_doc(&backend, uri, "l_english:\n edited:0 \"text\"\n");
    }
    release.notify_one();

    let in_flight = socket.next().await.expect("the in-flight file publishes");
    assert_eq!(in_flight.method(), "textDocument/publishDiagnostics");
    rebuild.await.unwrap();
    assert!(
        socket.next().now_or_never().is_none(),
        "disk diagnostics must not publish for a file opened during the rebuild"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rules_reload_skips_an_open_rules_file() {
    let temp = tempfile::tempdir().unwrap();
    let rules = temp.path().join("rules");
    std::fs::create_dir_all(&rules).unwrap();
    let broken = "types = {\n    type[thing] = { path = \"game/thing }\n}\n";
    for name in ["open.cwt", "closed.cwt"] {
        std::fs::write(rules.join(name), broken).unwrap();
    }
    let (backend, mut socket) =
        handshaken_backend_with_workspace(&crate::paths::path_to_uri(temp.path())).await;
    {
        let mut config = backend.state.config.write();
        config.language = "hoi4".to_string();
        config.rules_dir = Some(rules.clone());
        config.refresh_roots();
    }
    backend
        .state
        .handshake_complete
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let open_uri = crate::paths::path_to_uri(&rules.join("open.cwt"));
    open_stale_publication_doc(&backend, &open_uri, broken);

    // The socket holds one message, so the reload runs as a task while the
    // test reads, and a marker says when it is done.
    let loading = backend.clone();
    let dir = rules.clone();
    let load = tokio::spawn(async move {
        loading.load_rules_config(&dir).await;
        loading
            .client
            .log_message(tower_lsp::lsp_types::MessageType::LOG, "reload done")
            .await;
    });
    let mut published = Vec::new();
    loop {
        let message = socket
            .next()
            .await
            .expect("the reload reports to the client");
        let params = message.params().cloned().unwrap_or_default();
        if message.method() == "textDocument/publishDiagnostics" {
            let params: PublishDiagnosticsParams =
                serde_json::from_value(params).expect("publishDiagnostics params");
            published.push(params.uri);
        } else if params["message"] == "reload done" {
            break;
        }
    }
    load.await.unwrap();

    let closed_uri = crate::paths::path_to_uri(&rules.join("closed.cwt"));
    assert_eq!(
        published,
        [closed_uri.parse().unwrap()],
        "rule diagnostics must not publish over an open rules file"
    );
}
