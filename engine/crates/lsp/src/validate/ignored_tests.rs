use super::*;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::state::ParsedDoc;
use crate::testing::{test_backend, test_backend_with_socket};
use cwtools_parser::parser::parse_string;
use cwtools_string_table::string_table::StringTable;
use futures_util::FutureExt;
use futures_util::stream::StreamExt;
use parking_lot::Mutex;
use tower_lsp::{LanguageServer, LspService};

fn stale_publication_uri() -> String {
    if cfg!(windows) {
        "file:///C:/ws/common/ideas/00_ideas.txt".to_string()
    } else {
        "file:///ws/common/ideas/00_ideas.txt".to_string()
    }
}

fn open_stale_publication_doc(backend: &Backend, uri: &str, text: &str) {
    backend
        .state
        .documents
        .lock()
        .open(
            uri.to_string(),
            ParsedDoc {
                version: 1,
                text: Arc::from(text),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
}

fn backend_with_ignore(patterns: Vec<String>, workspace_uri: Option<&str>) -> Backend {
    let backend = test_backend();
    {
        let mut cfg = backend.state.config.write();
        cfg.ignore_file_patterns = patterns;
        if let Some(ws) = workspace_uri {
            cfg.workspace_prefix = Some(crate::paths::workspace_prefix_of(ws));
            if let Some(path) = crate::access::file_uri_to_path(ws) {
                if let Ok(canonical) = std::fs::canonicalize(&path) {
                    cfg.workspace_roots = vec![canonical.clone()];
                    cfg.refresh_roots();
                } else {
                    cfg.workspace_roots = vec![path];
                    cfg.refresh_roots();
                }
            }
        }
    }
    backend
}

/// Like `backend_with_ignore`, but the client has passed the `initialize`
/// handshake, so `publish_diagnostics` reaches the returned socket:
/// tower-lsp suppresses every server-to-client message before that. Only
/// the inbound half is stubbed, as in `lib.rs`; the `Backend` under test
/// never sees the handshake.
async fn handshaken_backend_with_workspace(
    workspace_uri: &str,
) -> (Backend, tower_lsp::ClientSocket) {
    use tower::Service;
    use tower_lsp::jsonrpc;
    use tower_lsp::lsp_types::{InitializeParams, InitializeResult};

    struct Handshake;
    #[tower_lsp::async_trait]
    impl LanguageServer for Handshake {
        async fn initialize(&self, _: InitializeParams) -> jsonrpc::Result<InitializeResult> {
            Ok(InitializeResult::default())
        }

        async fn shutdown(&self) -> jsonrpc::Result<()> {
            Ok(())
        }
    }

    let state = backend_with_ignore(Vec::new(), Some(workspace_uri)).state;
    let captured = Arc::new(Mutex::new(None));
    let slot = captured.clone();
    let (mut service, socket) = LspService::new(move |client| {
        *slot.lock() = Some(client);
        Handshake
    });
    std::future::poll_fn(|cx| service.poll_ready(cx))
        .await
        .expect("the service must accept the handshake");
    let handshake = service
        .call(
            jsonrpc::Request::build("initialize")
                .params(serde_json::json!({ "capabilities": {} }))
                .id(1_i64)
                .finish(),
        )
        .await
        .expect("initialize must route");
    assert!(
        handshake.is_some_and(|res| res.is_ok()),
        "tower-lsp suppresses server-to-client messages until the handshake succeeds"
    );
    let client = captured.lock().take().expect("client");
    (Backend { client, state }, socket)
}

fn backend_with_ignore_and_dirs(
    file_patterns: Vec<String>,
    dir_patterns: Vec<String>,
    workspace_uri: Option<&str>,
) -> Backend {
    let backend = backend_with_ignore(file_patterns, workspace_uri);
    {
        let mut cfg = backend.state.config.write();
        cfg.ignore_dir_patterns = dir_patterns;
    }
    backend
}

#[tokio::test]
async fn revalidate_other_open_loc_files_drops_stale_snapshot() {
    let (backend, mut socket) = test_backend_with_socket();
    let uri = if cfg!(windows) {
        "file:///C:/ws/localisation/target_l_english.yml".to_string()
    } else {
        "file:///ws/localisation/target_l_english.yml".to_string()
    };
    backend
        .state
        .documents
        .lock()
        .open(
            uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from("l_english:\n KEY:0 \"$changed_key$\"\n"),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    let changed_uri = uri.clone();
    super::loc_sweep_test_hook::set(
        &backend,
        Box::new(move |backend, _| {
            backend
                .state
                .documents
                .lock()
                .change(&changed_uri, 2, Arc::from("l_english:\n KEY:0 changed\n"))
                .expect("target remains open");
        }),
    );

    backend
        .revalidate_other_open_loc_files(
            "",
            &HashSet::from(["changed_key".to_string()]),
            &HashSet::new(),
            &HashSet::new(),
        )
        .await;

    assert_eq!(
        backend
            .state
            .documents
            .lock()
            .get(&uri)
            .map(|document| document.version),
        Some(2)
    );
    let published = tokio::time::timeout(std::time::Duration::from_millis(50), socket.next()).await;
    assert!(
        published.is_err(),
        "stale diagnostics must not publish after the target changes"
    );
}

#[tokio::test]
async fn stale_versioned_publication_preserves_current_diagnostics_and_fixes() {
    let uri = stale_publication_uri();
    let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;
    open_stale_publication_doc(&backend, &uri, "old text");
    backend
        .state
        .documents
        .lock()
        .change(&uri, 2, Arc::from("current text"))
        .unwrap();

    let diagnostic = |replacement: &str| Diagnostic {
        code: Some(NumberOrString::String("CW253".into())),
        data: Some(crate::code_action::fix_to_data(
            &cwtools_parser::fix::SuggestedFix::replace(
                "Replace value",
                cwtools_parser::ast::SourceRange {
                    start: cwtools_parser::ast::SourcePos { line: 1, col: 0 },
                    end: cwtools_parser::ast::SourcePos { line: 1, col: 1 },
                },
                replacement,
            ),
        )),
        ..Default::default()
    };

    backend
        .publish_filtered(
            uri.parse().unwrap(),
            vec![diagnostic("current")],
            Some(2),
            Some(cwtools_cache::workspace::content_hash("current text")),
        )
        .await;
    let current = socket.next().await.expect("current diagnostics publish");
    assert_eq!(current.method(), "textDocument/publishDiagnostics");

    // Interleave a result captured from version 1 after version 2 has been
    // published. It must not replace either the client diagnostics or its
    // fix-all snapshot.
    backend
        .publish_filtered(
            uri.parse().unwrap(),
            vec![diagnostic("stale")],
            Some(1),
            Some(cwtools_cache::workspace::content_hash("old text")),
        )
        .await;

    assert_eq!(
        backend
            .state
            .documents
            .lock()
            .get(&uri)
            .map(|doc| doc.version),
        Some(2)
    );
    let fixes = backend.state.fixable_edits.lock();
    let fixes = fixes.get(&uri).expect("current fix snapshot remains");
    assert_eq!(fixes.version, Some(2));
    assert_eq!(fixes.entries[0].1.replacement, "current");
    assert!(
        socket.next().now_or_never().is_none(),
        "stale diagnostics publish"
    );
}

#[tokio::test]
async fn no_diagnostics_publish_after_shutdown() {
    let uri = stale_publication_uri();
    let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;

    backend
        .publish_if_closed(uri.parse().unwrap(), Vec::new(), None)
        .await;
    let before = socket
        .next()
        .await
        .expect("diagnostics publish before shutdown");
    assert_eq!(before.method(), "textDocument/publishDiagnostics");

    backend.state.shutdown.send_replace(true);
    backend
        .publish_if_closed(uri.parse().unwrap(), Vec::new(), None)
        .await;
    backend
        .publish_gated(uri.parse().unwrap(), Vec::new(), None, None)
        .await;

    assert!(
        socket.next().now_or_never().is_none(),
        "diagnostics publish after shutdown"
    );
}

#[tokio::test]
async fn stale_same_version_publication_after_reopen_preserves_current_fixes() {
    let uri = stale_publication_uri();
    let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;
    open_stale_publication_doc(&backend, &uri, "old text");
    // Capture an old validation result, then close and reopen the document
    // with different text but the same LSP version.
    backend.state.documents.lock().remove(&uri);
    open_stale_publication_doc(&backend, &uri, "new text");

    let diagnostic = |replacement: &str| Diagnostic {
        code: Some(NumberOrString::String("CW253".into())),
        data: Some(crate::code_action::fix_to_data(
            &cwtools_parser::fix::SuggestedFix::replace(
                "Replace value",
                cwtools_parser::ast::SourceRange {
                    start: cwtools_parser::ast::SourcePos { line: 1, col: 0 },
                    end: cwtools_parser::ast::SourcePos { line: 1, col: 1 },
                },
                replacement,
            ),
        )),
        ..Default::default()
    };

    backend
        .publish_filtered(
            uri.parse().unwrap(),
            vec![diagnostic("new")],
            Some(1),
            Some(cwtools_cache::workspace::content_hash("new text")),
        )
        .await;
    let current = socket.next().await.expect("current diagnostics publish");
    assert_eq!(current.method(), "textDocument/publishDiagnostics");

    backend
        .publish_filtered(
            uri.parse().unwrap(),
            vec![diagnostic("old")],
            Some(1),
            Some(cwtools_cache::workspace::content_hash("old text")),
        )
        .await;

    let fixes = backend.state.fixable_edits.lock();
    let fixes = fixes.get(&uri).expect("current fix snapshot remains");
    assert_eq!(fixes.version, Some(1));
    assert_eq!(
        fixes.content_hash,
        Some(cwtools_cache::workspace::content_hash("new text"))
    );
    assert_eq!(fixes.entries[0].1.replacement, "new");
    assert!(
        socket.next().now_or_never().is_none(),
        "old diagnostics must not publish after same-version reopen"
    );
}

#[tokio::test]
async fn late_close_clear_does_not_publish_after_document_reopens() {
    let uri = stale_publication_uri();
    let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;
    open_stale_publication_doc(&backend, &uri, "current text");
    let current_diagnostic = Diagnostic {
        code: Some(NumberOrString::String("CW253".into())),
        data: Some(crate::code_action::fix_to_data(
            &cwtools_parser::fix::SuggestedFix::replace(
                "Replace value",
                cwtools_parser::ast::SourceRange {
                    start: cwtools_parser::ast::SourcePos { line: 1, col: 0 },
                    end: cwtools_parser::ast::SourcePos { line: 1, col: 1 },
                },
                "current",
            ),
        )),
        ..Default::default()
    };
    backend
        .publish_filtered(
            uri.parse().unwrap(),
            vec![current_diagnostic],
            Some(1),
            Some(cwtools_cache::workspace::content_hash("current text")),
        )
        .await;
    let current = socket.next().await.expect("current diagnostics publish");
    assert_eq!(current.method(), "textDocument/publishDiagnostics");

    // This empty result represents didClose work that completed after a
    // didOpen for the same URI had already installed the current document.
    backend
        .publish_if_closed(uri.parse().unwrap(), Vec::new(), None)
        .await;

    assert_eq!(
        backend
            .state
            .documents
            .lock()
            .get(&uri)
            .map(|doc| doc.version),
        Some(1)
    );
    let fixes = backend.state.fixable_edits.lock();
    let fixes = fixes.get(&uri).expect("reopened document fixes remain");
    assert_eq!(fixes.version, Some(1));
    assert_eq!(fixes.entries[0].1.replacement, "current");
    assert!(
        socket.next().now_or_never().is_none(),
        "late close clear must not publish"
    );
}

/// #1238: a real `didRenameFiles` on an open localisation file, then a key deletion at
/// the new URI, must make the deleted key's reference resolve to missing without a
/// rescan, clear the old path's published diagnostics, and leave the new path
/// validating. Hover/goto follow the buffer and the old URI stays retired.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn did_rename_then_delete_clears_old_diagnostics_and_reports_missing_ref() {
    let workspace = tempfile::tempdir().unwrap();
    let loc_dir = workspace.path().join("localisation");
    std::fs::create_dir_all(&loc_dir).unwrap();
    let source_path = loc_dir.join("definition_l_english.yml");
    let renamed_path = loc_dir.join("renamed_l_english.yml");
    let source = crate::paths::path_to_uri(&source_path);
    let renamed = crate::paths::path_to_uri(&renamed_path);
    let dependent = crate::paths::path_to_uri(&loc_dir.join("reference_l_english.yml"));
    let source_text = "\u{feff}l_english:\n def_key:0 \"definition\"\n";
    let deleted_text = "\u{feff}l_english:\n";
    let reference = "\u{feff}l_english:\n ref_key:0 \"see $def_key$\"\n";
    std::fs::write(&source_path, source_text).unwrap();
    std::fs::write(loc_dir.join("reference_l_english.yml"), reference).unwrap();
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
    let missing_ref = |d: &Diagnostic| {
        matches!(
            &d.code,
            Some(NumberOrString::String(code))
                if code == "CW100" || code == "CW122" || code == "CW225"
        )
    };

    open_stale_publication_doc(&backend, &source, source_text);
    open_stale_publication_doc(&backend, &dependent, reference);
    backend
        .parse_and_validate(
            &source,
            source_text,
            crate::ValidateTrigger::DidOpen,
            Some(1),
        )
        .await;
    let (before, _) = backend
        .parse_and_validate(
            &dependent,
            reference,
            crate::ValidateTrigger::DidOpen,
            Some(1),
        )
        .await;
    assert!(
        !before.iter().any(missing_ref),
        "the reference resolves while the source is open: {before:?}"
    );

    // A real `didRenameFiles` moves the open buffer to `renamed`.
    std::fs::rename(&source_path, &renamed_path).unwrap();
    publications.lock().clear();
    backend
        .did_rename_files(RenameFilesParams {
            files: vec![FileRename {
                old_uri: source.clone(),
                new_uri: renamed.clone(),
            }],
        })
        .await;
    // Hover/goto follow the buffer (no regression) ...
    assert!(backend.state.loc_text.read().get("def_key").is_some());
    // ... the old path's published diagnostics are cleared ...
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if publications
                .lock()
                .iter()
                .any(|p| p.uri.as_str() == source && p.diagnostics.is_empty())
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the old path's diagnostics must be cleared on rename");
    // ... and the new path validates its moved buffer.
    assert!(backend.loc_overlay_keys().contains("def_key"));

    // A real deletion at the new URI drops the key.
    backend
        .did_change_impl(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: Url::parse(&renamed).unwrap(),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: deleted_text.into(),
            }],
        })
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if publications
                .lock()
                .iter()
                .any(|p| p.uri.as_str() == dependent && p.diagnostics.iter().any(missing_ref))
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("deleting the renamed key must publish the dependent's missing reference");

    // Then close the new URI; the old URI stays retired so it cannot feed a sweep.
    backend
        .did_close_impl(DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier {
                uri: Url::parse(&renamed).unwrap(),
            },
        })
        .await;
    assert!(!backend.state.loc_live_overlay.read().contains_key(&source));
    assert!(
        !backend
            .state
            .loc_watched_overlay
            .read()
            .contains_key(&source)
    );
    assert!(!backend.state.doc_tokens.read().contains_key(&source));
    assert!(!backend.state.type_uses.read().contains_key(&source));

    drain.abort();
}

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
    let summary = backend.fix_all_workspace_impl().await;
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

#[tokio::test]
async fn file_rename_waits_for_in_flight_diagnostic_send() {
    let uri = stale_publication_uri();
    let new_uri = if cfg!(windows) {
        "file:///C:/ws/common/ideas/01_ideas.txt".to_string()
    } else {
        "file:///ws/common/ideas/01_ideas.txt".to_string()
    };
    let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;
    open_stale_publication_doc(&backend, &uri, "old text");

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    super::diagnostic_publish_test_hook::set(&backend, Arc::clone(&entered), Arc::clone(&release));
    let publishing_backend = backend.clone();
    let publishing_uri = uri.clone();
    let diagnostic = |replacement: &str| Diagnostic {
        code: Some(NumberOrString::String("CW253".into())),
        data: Some(crate::code_action::fix_to_data(
            &cwtools_parser::fix::SuggestedFix::replace(
                "Replace value",
                cwtools_parser::ast::SourceRange {
                    start: cwtools_parser::ast::SourcePos { line: 1, col: 0 },
                    end: cwtools_parser::ast::SourcePos { line: 1, col: 1 },
                },
                replacement,
            ),
        )),
        ..Default::default()
    };
    let publish = tokio::spawn(async move {
        publishing_backend
            .publish_filtered(
                publishing_uri.parse().unwrap(),
                vec![diagnostic("current")],
                Some(1),
                Some(cwtools_cache::workspace::content_hash("old text")),
            )
            .await;
    });
    entered.notified().await;

    let mut moving = Box::pin(backend.move_open_document(&uri, &new_uri));
    let first_poll =
        std::future::poll_fn(|cx| std::task::Poll::Ready(moving.as_mut().poll(cx))).await;
    assert!(
        first_poll.is_pending(),
        "rename must wait until the in-flight diagnostic send completes"
    );
    assert!(backend.state.documents.lock().contains_key(&uri));
    assert!(backend.state.fixable_edits.lock().contains_key(&uri));

    release.notify_one();
    publish.await.unwrap();
    assert!(moving.await);

    let message = socket.next().await.expect("version 1 diagnostics publish");
    assert_eq!(message.method(), "textDocument/publishDiagnostics");
    let published: PublishDiagnosticsParams =
        serde_json::from_value(message.params().cloned().unwrap_or_default())
            .expect("publishDiagnostics params");
    assert_eq!(published.uri.as_str(), uri.as_str());
    assert_eq!(published.version, Some(1));

    {
        let docs = backend.state.documents.lock();
        assert!(!docs.contains_key(&uri));
        assert!(docs.contains_key(&new_uri));
        assert_eq!(
            docs.content_hash(&new_uri),
            Some(cwtools_cache::workspace::content_hash("old text"))
        );
    }
    {
        let fixes = backend.state.fixable_edits.lock();
        assert!(!fixes.contains_key(&uri));
        let moved = fixes
            .get(&new_uri)
            .expect("fix-all snapshot moves with URI");
        assert_eq!(moved.version, Some(1));
        assert_eq!(moved.entries[0].1.replacement, "current");
    }

    let second_uri = if cfg!(windows) {
        "file:///C:/ws/common/ideas/02_ideas.txt".to_string()
    } else {
        "file:///ws/common/ideas/02_ideas.txt".to_string()
    };
    {
        backend
            .state
            .documents
            .lock()
            .change(&new_uri, 2, Arc::from("newer text"))
            .unwrap();
    }
    assert!(backend.move_open_document(&new_uri, &second_uri).await);
    let fixes = backend.state.fixable_edits.lock();
    assert!(!fixes.contains_key(&new_uri));
    assert!(!fixes.contains_key(&second_uri));
}

#[tokio::test]
async fn did_change_cannot_overtake_an_in_flight_diagnostic_send() {
    let uri = stale_publication_uri();
    let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;
    open_stale_publication_doc(&backend, &uri, "old text");

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    super::diagnostic_publish_test_hook::set(&backend, Arc::clone(&entered), Arc::clone(&release));
    let publishing_backend = backend.clone();
    let publishing_uri = uri.clone();
    let publish = tokio::spawn(async move {
        publishing_backend
            .publish_filtered(
                publishing_uri.parse().unwrap(),
                Vec::new(),
                Some(1),
                Some(cwtools_cache::workspace::content_hash("old text")),
            )
            .await;
    });
    entered.notified().await;

    let params = DidChangeTextDocumentParams {
        text_document: VersionedTextDocumentIdentifier {
            uri: uri.parse().unwrap(),
            version: 2,
        },
        content_changes: vec![TextDocumentContentChangeEvent {
            range: None,
            range_length: None,
            text: "current text".into(),
        }],
    };
    let mut change = Box::pin(backend.did_change_impl(params));
    let first_poll =
        std::future::poll_fn(|cx| std::task::Poll::Ready(change.as_mut().poll(cx))).await;
    assert!(
        first_poll.is_pending(),
        "didChange must wait until the in-flight diagnostic send completes"
    );
    assert_eq!(
        backend
            .state
            .documents
            .lock()
            .get(&uri)
            .map(|doc| doc.version),
        Some(1),
        "the edit must not be processed while the older publication is in flight"
    );

    release.notify_one();
    publish.await.unwrap();
    change.await;

    let message = socket.next().await.expect("version 1 diagnostics publish");
    assert_eq!(message.method(), "textDocument/publishDiagnostics");
    let published: PublishDiagnosticsParams =
        serde_json::from_value(message.params().cloned().unwrap_or_default())
            .expect("publishDiagnostics params");
    assert_eq!(published.version, Some(1));
    assert_eq!(
        backend
            .state
            .documents
            .lock()
            .get(&uri)
            .map(|doc| doc.version),
        Some(2)
    );
}

#[test]
fn is_ignored_uri_respects_engine_baseline() {
    let backend = backend_with_ignore(vec![], Some("file:///ws"));
    assert!(backend.is_ignored_uri("file:///ws/README.txt"));
    assert!(backend.is_ignored_uri("file:///ws/Changelog.txt"));
    assert!(backend.is_ignored_uri("file:///ws/docs/readme.md"));
    assert!(backend.is_ignored_uri("file:///ws/sub/notes.md"));
    assert!(!backend.is_ignored_uri("file:///ws/common/ideas/foo.txt"));
    assert!(!backend.is_ignored_uri("file:///ws/events/kept.txt"));
}

#[test]
fn is_ignored_uri_bare_name_matches_any_depth() {
    let backend = backend_with_ignore(vec!["ignored.txt".into()], Some("file:///ws"));
    assert!(backend.is_ignored_uri("file:///ws/ignored.txt"));
    assert!(backend.is_ignored_uri("file:///ws/common/ignored.txt"));
    assert!(backend.is_ignored_uri("file:///ws/a/b/c/ignored.txt"));
    assert!(!backend.is_ignored_uri("file:///ws/kept.txt"));
}

#[test]
fn is_ignored_uri_path_glob_matches_location() {
    let backend = backend_with_ignore(vec!["**/skip.txt".into()], Some("file:///ws"));
    assert!(backend.is_ignored_uri("file:///ws/skip.txt"));
    assert!(backend.is_ignored_uri("file:///ws/common/skip.txt"));
    assert!(!backend.is_ignored_uri("file:///ws/common/keep.txt"));

    let backend2 = backend_with_ignore(vec!["common/**/skip.txt".into()], Some("file:///ws"));
    assert!(!backend2.is_ignored_uri("file:///ws/skip.txt"));
    assert!(backend2.is_ignored_uri("file:///ws/common/units/skip.txt"));
}

#[test]
fn is_ignored_uri_handles_percent_encoding_and_no_workspace() {
    let backend = backend_with_ignore(vec!["ignored.txt".into()], None);
    assert!(backend.is_ignored_uri("file:///tmp/ignored.txt"));
    let backend2 = backend_with_ignore(vec![], Some("file:///tmp/My%20Mod"));
    assert!(backend2.is_ignored_uri("file:///tmp/My%20Mod/README.txt"));
    assert!(backend2.is_ignored_uri("file:///tmp/My%20Mod/sub/README.txt"));
}

#[test]
fn is_ignored_uri_respects_dir_globs() {
    let backend = backend_with_ignore_and_dirs(
        vec![],
        vec!["scratch".into(), "**/temp".into()],
        Some("file:///ws"),
    );
    assert!(backend.is_ignored_uri("file:///ws/scratch/foo.txt"));
    assert!(backend.is_ignored_uri("file:///ws/common/temp/foo.txt"));
    assert!(!backend.is_ignored_uri("file:///ws/common/keep/foo.txt"));

    let backend2 =
        backend_with_ignore_and_dirs(vec![], vec!["common/scratch/**".into()], Some("file:///ws"));
    assert!(!backend2.is_ignored_uri("file:///ws/scratch/foo.txt"));
    assert!(backend2.is_ignored_uri("file:///ws/common/scratch/foo.txt"));
}

#[test]
fn clear_ignored_file_state_removes_all_indexes() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = tower_lsp::lsp_types::Url::from_file_path(tmp.path())
        .unwrap()
        .to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    {
        let mut cfg = backend.state.config.write();
        let canon = std::fs::canonicalize(tmp.path()).unwrap();
        cfg.workspace_roots = vec![canon.clone()];
        cfg.refresh_roots();
        cfg.workspace_prefix = Some(crate::paths::workspace_prefix_of(&ws_uri));
    }
    let file_path = tmp.path().join("common/foo.txt");
    std::fs::create_dir_all(file_path.parent().unwrap()).unwrap();
    std::fs::write(&file_path, "").unwrap();
    let uri = tower_lsp::lsp_types::Url::from_file_path(&file_path)
        .unwrap()
        .to_string();
    let table = StringTable::new();
    let parsed = parse_string("my_type = { }", &table);
    {
        let mut info = backend.state.info_service.write();
        Arc::make_mut(&mut info.type_index)
            .file_index
            .claim_workspace("common/foo.txt");
        assert!(info.type_index.file_index.contains("common/foo.txt"));
    }
    backend.state.doc_tokens.write().insert(
        uri.clone(),
        crate::validate::collect_doc_tokens(&parsed, &backend.state.string_table),
    );
    let mut uses = cwtools_validation::references::UsedInstances::default();
    uses.mark("my_type", "foo");
    backend.state.type_uses.write().insert(uri.clone(), uses);
    backend
        .state
        .loc_live_overlay
        .write()
        .insert(uri.clone(), ["loc_key".to_string()].into_iter().collect());
    backend
        .state
        .watched_signatures
        .lock()
        .insert(uri.clone(), (123, 456));
    backend.index_parsed_file(&uri, &parsed, None);
    let rev_before = backend
        .state
        .type_uses_revision
        .load(std::sync::atomic::Ordering::Acquire);
    backend.clear_ignored_file_state(&uri);

    assert_eq!(
        backend.state.info_service.read().export_fingerprint(&uri),
        0,
        "type index must be cleared"
    );
    assert!(!backend.state.doc_tokens.read().contains_key(uri.as_str()));
    assert!(!backend.state.type_uses.read().contains_key(uri.as_str()));
    assert!(
        !backend
            .state
            .loc_live_overlay
            .read()
            .contains_key(uri.as_str())
    );
    assert!(
        !backend
            .state
            .watched_signatures
            .lock()
            .contains_key(uri.as_str())
    );
    assert!(
        !backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .contains("common/foo.txt"),
        "file_index entry must be removed"
    );
    assert!(
        backend
            .state
            .pending_changed_names
            .lock()
            .contains(&name_token_hash("foo")),
        "clear must queue dropped type uses for dependent sweep"
    );
    assert!(
        backend
            .state
            .type_uses_revision
            .load(std::sync::atomic::Ordering::Acquire)
            > rev_before,
        "type_uses_revision must bump"
    );
}

#[tokio::test]
async fn did_close_ignored_clears_index_state() {
    let backend = backend_with_ignore(vec!["ignored.txt".into()], Some("file:///ws"));
    let uri = Url::parse("file:///ws/ignored.txt").unwrap();
    let uri_string = uri.to_string();
    backend
        .state
        .documents
        .lock()
        .open(
            uri_string.clone(),
            ParsedDoc {
                version: 1,
                text: Arc::from("my_type = { }"),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    backend
        .state
        .watched_signatures
        .lock()
        .insert(uri_string.clone(), (123, 456));

    backend
        .did_close(tower_lsp::lsp_types::DidCloseTextDocumentParams {
            text_document: tower_lsp::lsp_types::TextDocumentIdentifier { uri },
        })
        .await;

    assert!(!backend.state.documents.lock().contains_key(&uri_string));
    assert!(
        !backend
            .state
            .watched_signatures
            .lock()
            .contains_key(&uri_string)
    );
}

#[tokio::test]
async fn parse_and_validate_ignored_returns_empty_and_clears_index() {
    let backend = backend_with_ignore(vec!["ignored.txt".into()], Some("file:///ws"));
    let uri = "file:///ws/ignored.txt";
    let text = "my_type = { broken }";
    let table = StringTable::new();
    let seed = parse_string("my_type = { }", &table);
    backend.index_parsed_file("file:///ws/common/keep.txt", &seed, None);
    backend.index_parsed_file(uri, &seed, None);
    {
        let mut info = backend.state.info_service.write();
        info.clear_file(uri);
        drop(info);
        backend.index_parsed_file(uri, &seed, None);
    }
    let (diags, ast) = backend
        .parse_and_validate(uri, text, crate::ValidateTrigger::DidOpen, None)
        .await;
    assert!(diags.is_empty(), "ignored file must produce no diagnostics");
    assert!(ast.is_none(), "ignored file must not return an AST");
    assert_eq!(
        backend.state.info_service.read().export_fingerprint(uri),
        0,
        "ignored file must be cleared from the type index"
    );
    assert!(!backend.state.doc_tokens.read().contains_key(uri));
}

#[tokio::test]
async fn index_parsed_file_defensively_skips_ignored() {
    let backend = backend_with_ignore(vec!["README.txt".into()], Some("file:///ws"));
    let uri = "file:///ws/README.txt";
    let parsed = parse_string("x = 1", &StringTable::new());
    backend.index_parsed_file(uri, &parsed, None);
    assert_eq!(
        backend.state.info_service.read().export_fingerprint(uri),
        0,
        "engine-baseline ignored file must never enter the index"
    );
}

#[tokio::test]
async fn validate_parsed_prebuilt_returns_empty_for_ignored() {
    let backend = backend_with_ignore(vec!["ignored.txt".into()], Some("file:///ws"));
    let uri = "file:///ws/ignored.txt";
    let parsed = parse_string("x = 1", &StringTable::new());
    let lines = DocLines::new("x = 1", tower_lsp::lsp_types::PositionEncodingKind::UTF16);
    let diags = backend
        .validate_parsed_prebuilt(
            uri,
            &parsed,
            &std::collections::HashSet::new(),
            &cwtools_rules::rules_types::RuleSet::default(),
            None,
            None,
            &lines,
            true,
        )
        .0;
    assert!(
        diags.is_empty(),
        "prebuilt validation of ignored file must be empty"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn did_open_ignored_is_not_indexed() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec!["ignored.txt".into()], Some(&ws_uri));
    let file_path = tmp.path().join("ignored.txt");
    std::fs::write(&file_path, "").unwrap();
    let uri = Url::from_file_path(&file_path).unwrap();
    backend
        .did_open(tower_lsp::lsp_types::DidOpenTextDocumentParams {
            text_document: tower_lsp::lsp_types::TextDocumentItem {
                uri: uri.clone(),
                language_id: "paradox".into(),
                version: 1,
                text: "my_type = { }\n".into(),
            },
        })
        .await;
    assert!(backend.state.documents.lock().contains_key(uri.as_str()));
    assert_eq!(
        backend
            .state
            .info_service
            .read()
            .export_fingerprint(uri.as_str()),
        0
    );
    assert!(!backend.state.doc_tokens.read().contains_key(uri.as_str()));
}

#[tokio::test(flavor = "multi_thread")]
async fn did_change_ignored_clears_index_and_tokens() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec!["ignored.txt".into()], Some(&ws_uri));
    let file_path = tmp.path().join("kept.txt");
    std::fs::create_dir_all(file_path.parent().unwrap()).unwrap();
    std::fs::write(&file_path, "").unwrap();
    let uri = Url::from_file_path(&file_path).unwrap();
    backend
        .did_open(tower_lsp::lsp_types::DidOpenTextDocumentParams {
            text_document: tower_lsp::lsp_types::TextDocumentItem {
                uri: uri.clone(),
                language_id: "paradox".into(),
                version: 1,
                text: "kept = { }\n".into(),
            },
        })
        .await;
    {
        let mut cfg = backend.state.config.write();
        cfg.ignore_file_patterns = vec!["kept.txt".into()];
    }
    backend
        .did_change(tower_lsp::lsp_types::DidChangeTextDocumentParams {
            text_document: tower_lsp::lsp_types::VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 2,
            },
            content_changes: vec![tower_lsp::lsp_types::TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "kept = { changed }\n".into(),
            }],
        })
        .await;
    backend.wait_for_notifications().await;
    assert_eq!(
        backend
            .state
            .info_service
            .read()
            .export_fingerprint(uri.as_str()),
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn revalidate_all_open_docs_ignored_is_cleared_and_kept_stays() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    let ignored_path = tmp.path().join("ignored.txt");
    let kept_path = tmp.path().join("kept.txt");
    std::fs::write(&ignored_path, "").unwrap();
    std::fs::write(&kept_path, "").unwrap();
    let ignored_uri = Url::from_file_path(&ignored_path).unwrap().to_string();
    let kept_uri = Url::from_file_path(&kept_path).unwrap().to_string();
    {
        let mut docs = backend.state.documents.lock();
        docs.open(
            ignored_uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from("ignored = { }"),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
        docs.open(
            kept_uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from("kept = { }"),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    }
    let table = StringTable::new();
    let parsed = parse_string("x = 1", &table);
    backend.state.doc_tokens.write().insert(
        ignored_uri.clone(),
        collect_doc_tokens(&parsed, &backend.state.string_table),
    );
    backend.state.doc_tokens.write().insert(
        kept_uri.clone(),
        collect_doc_tokens(&parsed, &backend.state.string_table),
    );
    {
        let mut info = backend.state.info_service.write();
        let type_index = Arc::make_mut(&mut info.type_index);
        // Workspace claims: the config change must drop only the ignored one (#1067).
        type_index.file_index.claim_workspace("ignored.txt");
        type_index.file_index.claim_workspace("kept.txt");
    }
    {
        let mut cfg = backend.state.config.write();
        cfg.ignore_file_patterns = vec!["ignored.txt".into()];
    }
    backend
        .revalidate_all_open_docs(crate::state::ValidateTrigger::Reindex)
        .await;
    assert!(
        !backend
            .state
            .doc_tokens
            .read()
            .contains_key(ignored_uri.as_str()),
        "ignored open doc must be cleared from doc_tokens"
    );
    assert!(
        backend
            .state
            .doc_tokens
            .read()
            .contains_key(kept_uri.as_str()),
        "kept doc must keep its tokens"
    );
    assert!(
        !backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .contains("ignored.txt"),
        "ignored file_index entry must be removed"
    );
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .contains("kept.txt"),
        "kept file_index entry must stay"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn revalidate_open_dependents_skips_ignored() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec!["ignored.txt".into()], Some(&ws_uri));
    let kept_path = tmp.path().join("kept.txt");
    let ignored_path = tmp.path().join("ignored.txt");
    std::fs::write(&kept_path, "").unwrap();
    std::fs::write(&ignored_path, "").unwrap();
    let kept_uri = Url::from_file_path(&kept_path).unwrap().to_string();
    let ignored_uri = Url::from_file_path(&ignored_path).unwrap().to_string();
    let table = StringTable::new();
    let kept_parsed = Arc::new(parse_string("kept = { }", &table));
    let ignored_parsed = Arc::new(parse_string("ignored = { }", &table));
    {
        let mut docs = backend.state.documents.lock();
        docs.open(
            kept_uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from("kept"),
                ast: Some(kept_parsed.clone()),
                ast_version: Some(1),
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
        docs.open(
            ignored_uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from("ignored"),
                ast: Some(ignored_parsed.clone()),
                ast_version: Some(1),
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    }
    backend.state.doc_tokens.write().insert(
        kept_uri.clone(),
        collect_doc_tokens(&kept_parsed, &backend.state.string_table),
    );
    backend.state.doc_tokens.write().insert(
        ignored_uri.clone(),
        collect_doc_tokens(&ignored_parsed, &backend.state.string_table),
    );
    let token = ignored_parsed
        .arena
        .leaves
        .first()
        .and_then(|l| table.get_string(l.key.lower))
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "ignored".into());
    let changed: NameTokens = name_tokens([token]).collect();
    backend
        .revalidate_open_dependents(&kept_uri, 1, Some(&changed))
        .await;
    assert!(!backend.is_ignored_uri(&kept_uri));
    assert!(backend.is_ignored_uri(&ignored_uri));
}

#[tokio::test(flavor = "multi_thread")]
async fn watched_batch_ignored_not_inserted_into_file_index() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec!["ignored.txt".into()], Some(&ws_uri));
    let ignored_path = tmp.path().join("ignored.txt");
    let kept_path = tmp.path().join("kept.txt");
    std::fs::write(&ignored_path, "ignored = { }").unwrap();
    std::fs::write(&kept_path, "kept = { }").unwrap();
    let ignored_uri = Url::from_file_path(&ignored_path).unwrap().to_string();
    let kept_uri = Url::from_file_path(&kept_path).unwrap().to_string();
    {
        let mut info = backend.state.info_service.write();
        Arc::make_mut(&mut info.type_index)
            .file_index
            .insert("dummy.txt");
    }
    let mut changes = std::collections::HashSet::new();
    changes.insert(ignored_uri.clone());
    changes.insert(kept_uri.clone());
    backend.process_watched_batch(changes, vec![]).await;
    assert!(
        !backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .contains("ignored.txt"),
        "watched batch must not index ignored file"
    );
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .contains("kept.txt"),
        "watched batch must index kept file"
    );
    assert!(
        !backend
            .state
            .watched_signatures
            .lock()
            .contains_key(ignored_uri.as_str()),
        "ignored watched file must not retain signature"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn watched_batch_resources_update_only_the_file_index() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    let texture = tmp.path().join("gfx/new.dds");
    std::fs::create_dir_all(texture.parent().unwrap()).unwrap();
    std::fs::write(&texture, [0xFF, 0xFE, 0x00]).unwrap();
    let uri = Url::from_file_path(&texture).unwrap().to_string();
    {
        let mut info = backend.state.info_service.write();
        Arc::make_mut(&mut info.type_index)
            .file_index
            .insert("dummy.txt");
    }
    let revision = || backend.state.info_revision.load(Ordering::Relaxed);
    let indexed = || {
        backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .contains("gfx/new.dds")
    };

    let created = std::collections::HashSet::from([uri.clone()]);
    backend.process_watched_batch(created.clone(), vec![]).await;
    assert!(indexed(), "a created resource must reach the file index");
    assert!(
        !backend
            .state
            .watched_signatures
            .lock()
            .contains_key(uri.as_str()),
        "a resource is never read, so it keeps no stat signature"
    );

    let after_create = revision();
    backend.process_watched_batch(created, vec![]).await;
    assert_eq!(
        revision(),
        after_create,
        "re-saving an indexed resource must not touch the index"
    );

    // A delete drops only the workspace's own contribution (#1067): nothing else
    // provides gfx/new.dds here, so the entry must leave and leave a CW113 hole.
    std::fs::remove_file(&texture).unwrap();
    backend
        .process_watched_batch(Default::default(), vec![uri])
        .await;
    assert!(
        !indexed(),
        "a workspace-only resource delete must drop its file-index entry"
    );
    assert!(
        revision() > after_create,
        "dropping an index entry must bump the info revision"
    );

    let ghost = Url::from_file_path(tmp.path().join("gfx/ghost.dds"))
        .unwrap()
        .to_string();
    backend
        .process_watched_batch(std::collections::HashSet::from([ghost]), vec![])
        .await;
    assert!(
        !backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .contains("gfx/ghost.dds"),
        "an event for a file that is gone must not index it"
    );
}

/// Loads a `filepath[gfx/]` rule and opens `gfx/ref.gfx` under `workspace` with a
/// `texturefile` naming `value`, so the file index decides whether it reports CW113.
/// Returns the document's URI.
fn open_filepath_dependent(backend: &Backend, workspace: &std::path::Path, value: &str) -> String {
    let doc_text = format!("spriteType = {{ texturefile = \"{value}\" }}");
    open_filepath_document(backend, workspace, doc_text)
}

/// Like `open_filepath_dependent`, with the document body supplied by the caller.
fn open_filepath_document(
    backend: &Backend,
    workspace: &std::path::Path,
    doc_text: String,
) -> String {
    let table = StringTable::new();
    let parsed = parse_string(
        "spriteType = {\n    texturefile = filepath[gfx/]\n}\ntypes = {\n    type[spriteType] = {\n        path = \"gfx\"\n    }\n}\n",
        &table,
    );
    let ruleset = cwtools_rules::rules_converter::ast_to_ruleset(&parsed, &table);
    backend.state.rules.write().ruleset = Some(Arc::new(ruleset));
    let doc_uri = Url::from_file_path(workspace.join("gfx/ref.gfx"))
        .unwrap()
        .to_string();
    // Parse like `parse_and_validate` does, so string ids resolve through the shared table.
    let doc_ast = parse_string(&doc_text, &backend.state.string_table);
    backend
        .state
        .documents
        .lock()
        .open(
            doc_uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from(doc_text),
                ast: Some(Arc::new(doc_ast)),
                ast_version: Some(1),
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    doc_uri
}

/// A workspace-only watched delete (here of a base texture) must drop the file-index
/// entry so an open dependent's filepath reference reports CW113 (#1067).
#[tokio::test(flavor = "multi_thread")]
async fn watched_workspace_delete_reports_cw113_to_open_dependents() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let primary = tmp.path().join("mod");
    std::fs::create_dir_all(primary.join("gfx")).unwrap();
    let texture = primary.join("gfx/thing.dds");
    std::fs::write(&texture, [0x00]).unwrap();
    let ws_uri = Url::from_file_path(&primary).unwrap().to_string();
    let (backend, mut socket) = handshaken_backend_with_workspace(&ws_uri).await;
    let doc_uri = open_filepath_dependent(&backend, &primary, "thing.dds");
    {
        let mut info = backend.state.info_service.write();
        let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
        // Workspace claims: CW113 is gated on a non-empty index, and the delete must
        // drop only thing.dds (#1067).
        file_index.claim_workspace("gfx/other.dds");
        file_index.claim_workspace("gfx/thing.dds");
    }
    let cw113_code =
        |d: &Diagnostic| matches!(d.code, Some(NumberOrString::String(ref c)) if c == "CW113");

    // The reference resolves while the file exists: no CW113 before the delete.
    backend.revalidate_open_dependents("", 0, None).await;
    let clean = socket.next().await.expect("initial dependent publish");
    assert_eq!(clean.method(), "textDocument/publishDiagnostics");
    let clean: PublishDiagnosticsParams =
        serde_json::from_value(clean.params().cloned().unwrap_or_default())
            .expect("publishDiagnostics params");
    assert!(
        !clean.diagnostics.iter().any(cw113_code),
        "the reference must resolve while the file is indexed: {:?}",
        clean.diagnostics
    );

    // Resource events only touch the file index, so the editor refreshes (which drop
    // the semantic token cache) must not run for a texture delete.
    backend.state.semantic_tokens_cache.lock().insert(
        doc_uri.clone(),
        crate::SemanticCacheEntry {
            result_id: "1".to_string(),
            data: Vec::new(),
            hash: 0,
        },
    );
    std::fs::remove_file(&texture).unwrap();
    let texture_uri = Url::from_file_path(&texture).unwrap().to_string();
    backend
        .process_watched_batch(Default::default(), vec![texture_uri.clone()])
        .await;
    assert!(
        !backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .contains("gfx/thing.dds"),
        "a workspace-only delete must drop its file-index entry"
    );
    assert!(
        backend
            .state
            .semantic_tokens_cache
            .lock()
            .contains_key(doc_uri.as_str()),
        "a resource delete must not invalidate semantic tokens"
    );
    let published = socket
        .next()
        .await
        .expect("dependent publish after the delete");
    assert_eq!(published.method(), "textDocument/publishDiagnostics");
    let published: PublishDiagnosticsParams =
        serde_json::from_value(published.params().cloned().unwrap_or_default())
            .expect("publishDiagnostics params");
    assert_eq!(
        published
            .diagnostics
            .iter()
            .filter(|d| cw113_code(d))
            .count(),
        1,
        "the open dependent must report CW113 after the watched delete: {:?}",
        published.diagnostics
    );

    // Re-creating the file restores resolution with no further edit (#1067).
    std::fs::write(&texture, [0x00]).unwrap();
    backend
        .process_watched_batch(
            std::collections::HashSet::from([texture_uri]),
            Default::default(),
        )
        .await;
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .contains("gfx/thing.dds"),
        "a re-created file must re-enter the file index"
    );
    let restored = socket
        .next()
        .await
        .expect("dependent publish after re-create");
    assert_eq!(restored.method(), "textDocument/publishDiagnostics");
    let restored: PublishDiagnosticsParams =
        serde_json::from_value(restored.params().cloned().unwrap_or_default())
            .expect("publishDiagnostics params");
    assert!(
        !restored.diagnostics.iter().any(cw113_code),
        "the reference must resolve again after the re-create: {:?}",
        restored.diagnostics
    );
}

/// A re-save of an already-owned resource changes nothing, so the InfoService's
/// retained Arc keeps its identity instead of cloning the whole index (#1067).
#[tokio::test(flavor = "multi_thread")]
async fn watched_resource_resave_keeps_the_index_snapshot() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    let texture = tmp.path().join("gfx/new.dds");
    std::fs::create_dir_all(texture.parent().unwrap()).unwrap();
    std::fs::write(&texture, [0xFF, 0xFE, 0x00]).unwrap();
    let uri = Url::from_file_path(&texture).unwrap().to_string();
    {
        let mut info = backend.state.info_service.write();
        Arc::make_mut(&mut info.type_index)
            .file_index
            .insert("dummy.txt");
    }
    let revision = || backend.state.info_revision.load(Ordering::Relaxed);
    let created = std::collections::HashSet::from([uri.clone()]);
    backend.process_watched_batch(created.clone(), vec![]).await;
    let snapshot = Arc::clone(&backend.state.info_service.read().type_index);
    let revision_after_create = revision();

    backend.process_watched_batch(created, vec![]).await;

    assert!(
        Arc::ptr_eq(&snapshot, &backend.state.info_service.read().type_index),
        "an unchanged re-save must not clone the index snapshot"
    );
    assert_eq!(revision(), revision_after_create);
}

/// A created resource over a path only the base game provides gains workspace
/// ownership without adding a key or bumping the revision, and the base game keeps
/// the path visible after the override's delete (#1067).
#[tokio::test(flavor = "multi_thread")]
async fn watched_lower_only_resource_create_claims_ownership() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let primary = tmp.path().join("mod");
    std::fs::create_dir_all(primary.join("gfx")).unwrap();
    let ws_uri = Url::from_file_path(&primary).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    backend.stage_vanilla_payload(cwtools_info::vanilla_cache::VanillaCacheData {
        per_type: std::collections::HashMap::new(),
        aux: cwtools_info::vanilla_cache::VanillaCacheAux {
            file_paths: vec!["gfx/base.dds".to_string()],
            ..Default::default()
        },
    });
    backend.merge_pending_vanilla_index().unwrap();
    let texture = primary.join("gfx/Base.dds");
    std::fs::write(&texture, [0x00]).unwrap();
    let uri = Url::from_file_path(&texture).unwrap().to_string();
    let revision = || backend.state.info_revision.load(Ordering::Relaxed);
    let revision_before = revision();

    backend
        .process_watched_batch(std::collections::HashSet::from([uri.clone()]), vec![])
        .await;

    {
        let index = &backend.state.info_service.read().type_index.file_index;
        assert!(index.contains("gfx/base.dds"));
        assert!(
            index.is_workspace_claimed("gfx/base.dds"),
            "the create must claim the lower-only path, not just leave the key"
        );
    }
    assert_eq!(revision(), revision_before, "no new key, no revision bump");

    std::fs::remove_file(&texture).unwrap();
    backend
        .process_watched_batch(Default::default(), vec![uri])
        .await;
    let index = &backend.state.info_service.read().type_index.file_index;
    assert!(
        index.contains("gfx/base.dds"),
        "the base game keeps the path visible"
    );
    assert!(!index.is_workspace_claimed("gfx/base.dds"));
}

/// The file index ignores case, so a rename that only changes case reaches the batch
/// as a delete of the old spelling plus a create of the new one. The delete must run
/// before the create claims the key, or it releases the key the file still needs
/// and leaves a false CW113 (#1067).
#[tokio::test(flavor = "multi_thread")]
async fn watched_case_variant_resource_rename_stays_indexed() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    let renamed = tmp.path().join("gfx/thing.dds");
    std::fs::create_dir_all(renamed.parent().unwrap()).unwrap();
    std::fs::write(&renamed, [0x00]).unwrap();
    {
        let mut info = backend.state.info_service.write();
        let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
        file_index.claim_workspace("gfx/Thing.dds");
        file_index.claim_workspace("gfx/other.dds");
    }
    let created = Url::from_file_path(&renamed).unwrap().to_string();
    let deleted = Url::from_file_path(tmp.path().join("gfx/Thing.dds"))
        .unwrap()
        .to_string();

    backend
        .process_watched_batch(std::collections::HashSet::from([created]), vec![deleted])
        .await;

    let info = backend.state.info_service.read();
    let file_index = &info.type_index.file_index;
    assert!(
        file_index.contains("gfx/thing.dds"),
        "the renamed file still exists, so its key must stay indexed"
    );
    assert!(file_index.is_workspace_claimed("gfx/thing.dds"));
}

/// A delete the workspace never contributed (a base-game-only path, or an ignored
/// file) changes nothing, so it must not clone an index snapshot a reader still
/// holds (#1067).
#[tokio::test(flavor = "multi_thread")]
async fn watched_resource_delete_of_an_unowned_path_keeps_the_index_snapshot() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    std::fs::create_dir_all(tmp.path().join("gfx")).unwrap();
    {
        let mut info = backend.state.info_service.write();
        let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
        file_index.claim_workspace("gfx/other.dds");
        file_index.add_paths(["gfx/base.dds".to_string()]);
    }
    let snapshot = Arc::clone(&backend.state.info_service.read().type_index);
    let revision = backend.state.info_revision.load(Ordering::Relaxed);
    let base = Url::from_file_path(tmp.path().join("gfx/base.dds"))
        .unwrap()
        .to_string();

    backend
        .process_watched_batch(Default::default(), vec![base])
        .await;

    let info = backend.state.info_service.read();
    assert!(
        Arc::ptr_eq(&snapshot, &info.type_index),
        "an unowned delete must not clone the index snapshot"
    );
    assert!(info.type_index.file_index.contains("gfx/base.dds"));
    assert_eq!(
        backend.state.info_revision.load(Ordering::Relaxed),
        revision
    );
}

fn file_uri(dir: &std::path::Path, rel: &str) -> String {
    Url::from_file_path(dir.join(rel)).unwrap().to_string()
}

/// A folder delete reaches the server as one event for the folder. The workspace's
/// keys below it go on whole path segments, and so does the script, loc and signature
/// state of the files the server knew inside it (#1092).
#[tokio::test(flavor = "multi_thread")]
async fn watched_folder_delete_clears_what_the_server_held_below_it() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    let pack = tmp.path().join("gfx/pack");
    std::fs::create_dir_all(pack.join("sub")).unwrap();
    std::fs::remove_dir_all(&pack).unwrap();
    let script_in = file_uri(tmp.path(), "gfx/pack/sub/defs.gfx");
    let script_out = file_uri(tmp.path(), "gfx/packed/defs.gfx");
    let loc_in = file_uri(tmp.path(), "gfx/pack/localisation/l_english.yml");
    {
        let mut info = backend.state.info_service.write();
        for uri in [&script_in, &script_out] {
            info.files
                .insert(uri.clone(), cwtools_info::FileInfo::default());
        }
        let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
        for key in [
            "gfx/pack/a.dds",
            "gfx/pack/sub/b.dds",
            "gfx/packed/c.dds",
            "gfx/other.dds",
        ] {
            file_index.claim_workspace(key);
        }
        file_index.add_paths(["gfx/pack/base.dds".to_string()]);
    }
    backend
        .state
        .watched_signatures
        .lock()
        .insert(script_in.clone(), (1, 1));
    backend
        .loc_watched_overlay_mut()
        .insert(loc_in.clone(), ["PACK_KEY".to_string()].into());
    backend.state.loc_locations.write().insert(
        Arc::from("PACK_KEY"),
        &Arc::from(loc_in.as_str()),
        0,
        true,
    );
    backend.state.loc_text.write().insert(
        Arc::from("PACK_KEY"),
        &loc_in,
        cwtools_localization::Lang::English,
        "Pack".into(),
    );

    backend
        .process_watched_batch(Default::default(), vec![file_uri(tmp.path(), "gfx/pack")])
        .await;

    let info = backend.state.info_service.read();
    let file_index = &info.type_index.file_index;
    for gone in ["gfx/pack/a.dds", "gfx/pack/sub/b.dds"] {
        assert!(!file_index.contains(gone), "{gone} must leave the index");
    }
    for kept in ["gfx/packed/c.dds", "gfx/other.dds", "gfx/pack/base.dds"] {
        assert!(file_index.contains(kept), "{kept} must stay in the index");
    }
    assert!(!info.files.contains_key(&script_in));
    assert!(info.files.contains_key(&script_out));
    assert!(
        !backend
            .state
            .watched_signatures
            .lock()
            .contains_key(&script_in)
    );
    assert!(
        !backend
            .state
            .loc_watched_overlay
            .read()
            .contains_key(&loc_in)
    );
    assert!(!backend.state.loc_locations.read().contains_key("PACK_KEY"));
    assert!(backend.state.loc_text.read().get("PACK_KEY").is_none());
}

/// A delete that names nothing the server knew leaves the index snapshot alone, as
/// a folder, and as a file whose parent folder is gone too (#1092).
#[tokio::test(flavor = "multi_thread")]
async fn watched_delete_of_an_unknown_folder_keeps_the_index_snapshot() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    {
        let mut info = backend.state.info_service.write();
        Arc::make_mut(&mut info.type_index)
            .file_index
            .claim_workspace("gfx/other.dds");
    }
    let snapshot = Arc::clone(&backend.state.info_service.read().type_index);
    let revision = backend.state.info_revision.load(Ordering::Relaxed);

    backend
        .process_watched_batch(
            Default::default(),
            vec![
                file_uri(tmp.path(), "gfx/nothing"),
                file_uri(tmp.path(), "gfx/nothing/deeper/ghost.dds"),
            ],
        )
        .await;

    assert!(Arc::ptr_eq(
        &snapshot,
        &backend.state.info_service.read().type_index
    ));
    assert_eq!(
        backend.state.info_revision.load(Ordering::Relaxed),
        revision
    );
}

/// A folder event for a path that still exists is stale: nothing below it is gone.
#[tokio::test(flavor = "multi_thread")]
async fn watched_delete_of_a_folder_that_exists_releases_nothing() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    std::fs::create_dir_all(tmp.path().join("gfx/pack")).unwrap();
    {
        let mut info = backend.state.info_service.write();
        let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
        file_index.claim_workspace("gfx/pack/a.dds");
    }

    backend
        .process_watched_batch(Default::default(), vec![file_uri(tmp.path(), "gfx/pack")])
        .await;

    let info = backend.state.info_service.read();
    assert!(info.type_index.file_index.contains("gfx/pack/a.dds"));
}

/// Per-file deletes can outrun their parent folder's removal, so neither the file
/// nor its parent canonicalizes. The rel still resolves, and only inside the
/// workspace (#1092).
#[tokio::test(flavor = "multi_thread")]
async fn watched_deletes_resolve_when_the_parent_folder_is_gone() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let primary = tmp.path().join("mod");
    let outside = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&primary).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let ws_uri = Url::from_file_path(&primary).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    {
        let mut info = backend.state.info_service.write();
        let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
        file_index.claim_workspace("gfx/deep/er/a.dds");
        file_index.claim_workspace("gfx/other.dds");
    }
    let owned = |rel: &str| {
        backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .is_workspace_owned(rel)
    };

    backend
        .process_watched_batch(
            Default::default(),
            vec![file_uri(&outside, "gfx/deep/er/a.dds")],
        )
        .await;
    assert!(owned("gfx/deep/er/a.dds"), "outside the workspace");

    backend
        .process_watched_batch(
            Default::default(),
            vec![file_uri(&primary, "gfx/deep/er/a.dds")],
        )
        .await;
    assert!(!owned("gfx/deep/er/a.dds"));
    assert!(owned("gfx/other.dds"));
}

/// Same contract for an ignored file the workspace never indexed: its state clear
/// runs on every edit event, so it must not clone the index snapshot (#1067).
#[test]
fn clear_ignored_file_state_of_an_unowned_path_keeps_the_index_snapshot() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    std::fs::create_dir_all(tmp.path().join("gfx")).unwrap();
    {
        let mut info = backend.state.info_service.write();
        Arc::make_mut(&mut info.type_index)
            .file_index
            .claim_workspace("gfx/other.dds");
    }
    let snapshot = Arc::clone(&backend.state.info_service.read().type_index);
    let ignored = Url::from_file_path(tmp.path().join("gfx/skipped.dds"))
        .unwrap()
        .to_string();

    backend.clear_ignored_file_state(&ignored);

    assert!(
        Arc::ptr_eq(&snapshot, &backend.state.info_service.read().type_index),
        "clearing an unowned ignored file must not clone the index snapshot"
    );
}

/// The #1067 acceptance through the script delete path: deleting a workspace `.gfx`
/// that overrides a base-game file leaves a filepath reference to it clean on the
/// next validation, with no reindex.
#[tokio::test(flavor = "multi_thread")]
async fn watched_script_override_delete_keeps_filepath_references_clean() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let primary = tmp.path().join("mod");
    std::fs::create_dir_all(primary.join("gfx")).unwrap();
    let script = primary.join("gfx/thing.gfx");
    std::fs::write(&script, "# override\n").unwrap();
    let ws_uri = Url::from_file_path(&primary).unwrap().to_string();
    let (backend, mut socket) = handshaken_backend_with_workspace(&ws_uri).await;
    backend.stage_vanilla_payload(cwtools_info::vanilla_cache::VanillaCacheData {
        per_type: std::collections::HashMap::new(),
        aux: cwtools_info::vanilla_cache::VanillaCacheAux {
            // A second path keeps the index non-empty, which CW113 is gated on.
            file_paths: vec!["gfx/thing.gfx".to_string(), "gfx/other.gfx".to_string()],
            ..Default::default()
        },
    });
    backend.merge_pending_vanilla_index().unwrap();
    let doc_uri = open_filepath_dependent(&backend, &primary, "thing.gfx");
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .is_workspace_claimed("gfx/thing.gfx"),
        "setup: the workspace override owns the path"
    );

    std::fs::remove_file(&script).unwrap();
    let script_uri = Url::from_file_path(&script).unwrap().to_string();
    // A script delete publishes empty diagnostics for the deleted file, and the client
    // channel holds one message, so the batch needs a reader to finish.
    let (_, deleted_publish) = tokio::join!(
        backend.process_watched_batch(Default::default(), vec![script_uri.clone()]),
        socket.next(),
    );
    let deleted_publish = deleted_publish.expect("publish for the deleted file");
    assert_eq!(deleted_publish.method(), "textDocument/publishDiagnostics");
    // Read alongside the revalidation: a batch that dropped the key sweeps the
    // dependents itself and leaves its publish queued, which would block this one.
    let (_, published) = tokio::join!(
        backend.revalidate_open_dependents("", 0, None),
        socket.next(),
    );
    let published = published.expect("dependent publish");
    assert_eq!(published.method(), "textDocument/publishDiagnostics");
    let published: PublishDiagnosticsParams =
        serde_json::from_value(published.params().cloned().unwrap_or_default())
            .expect("publishDiagnostics params");
    assert_eq!(published.uri.as_str(), doc_uri);
    assert!(
        !published
            .diagnostics
            .iter()
            .any(|d| matches!(d.code, Some(NumberOrString::String(ref c)) if c == "CW113")),
        "the base game still provides the file, so the reference must stay clean: {:?}",
        published.diagnostics
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn watched_batch_skips_resources_under_the_excluded_root_folder() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    let skipped = tmp.path().join("resources/shot.png");
    let nested = tmp.path().join("gfx/resources/shot.png");
    for path in [&skipped, &nested] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, [0x00]).unwrap();
    }
    {
        let mut info = backend.state.info_service.write();
        Arc::make_mut(&mut info.type_index)
            .file_index
            .insert("dummy.txt");
    }

    let changes = [&skipped, &nested]
        .map(|path| Url::from_file_path(path).unwrap().to_string())
        .into_iter()
        .collect();
    backend.process_watched_batch(changes, vec![]).await;

    let info = backend.state.info_service.read();
    let index = &info.type_index.file_index;
    assert!(
        !index.contains("resources/shot.png"),
        "discovery skips a root-level resources folder"
    );
    assert!(
        index.contains("gfx/resources/shot.png"),
        "only the root-level folder is excluded"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn watched_batch_ignored_dir_not_inserted_into_file_index() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore_and_dirs(vec![], vec!["scratch".into()], Some(&ws_uri));
    let ignored_path = tmp.path().join("scratch/ignored.txt");
    let kept_path = tmp.path().join("kept.txt");
    std::fs::create_dir_all(ignored_path.parent().unwrap()).unwrap();
    std::fs::write(&ignored_path, "ignored = { }").unwrap();
    std::fs::write(&kept_path, "kept = { }").unwrap();
    let ignored_uri = Url::from_file_path(&ignored_path).unwrap().to_string();
    let kept_uri = Url::from_file_path(&kept_path).unwrap().to_string();
    {
        let mut info = backend.state.info_service.write();
        Arc::make_mut(&mut info.type_index)
            .file_index
            .insert("dummy.txt");
    }
    let mut changes = std::collections::HashSet::new();
    changes.insert(ignored_uri.clone());
    changes.insert(kept_uri.clone());
    backend.process_watched_batch(changes, vec![]).await;
    assert!(
        !backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .contains("scratch/ignored.txt"),
        "watched batch must not index file under ignored directory"
    );
    assert!(
        backend
            .state
            .info_service
            .read()
            .type_index
            .file_index
            .contains("kept.txt"),
        "watched batch must index kept file"
    );
    assert!(
        !backend
            .state
            .watched_signatures
            .lock()
            .contains_key(ignored_uri.as_str()),
        "ignored watched file must not retain signature"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn superseded_validation_waiting_for_a_permit_skips_stale_text() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/ideas/edit.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    open_stale_publication_doc(&backend, &uri, "obsolete = {");
    let held = backend
        .state
        .validation_permits
        .acquire_many(2)
        .await
        .unwrap();
    let never_cancelled = CancelFlag::default();
    let stale = backend.debounced_validate(
        uri.clone(),
        1,
        0,
        crate::ValidateTrigger::DidChange,
        &never_cancelled,
    );
    tokio::pin!(stale);
    assert!(futures_util::poll!(&mut stale).is_pending());

    backend
        .state
        .documents
        .lock()
        .change(&uri, 2, Arc::from("current = { cost = 1 }"))
        .unwrap();
    drop(held);
    tokio::time::timeout(std::time::Duration::from_secs(5), stale)
        .await
        .unwrap();
    assert!(
        backend
            .state
            .documents
            .lock()
            .get(&uri)
            .unwrap()
            .ast
            .is_none()
    );

    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        backend.debounced_validate(
            uri.clone(),
            2,
            0,
            crate::ValidateTrigger::DidChange,
            &never_cancelled,
        ),
    )
    .await
    .expect("the current validation must finish");
    let mut publications = Vec::new();
    while let Some(Some(message)) = socket.next().now_or_never() {
        if message.method() == "textDocument/publishDiagnostics" {
            let params: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
            publications.push(params);
        }
    }
    assert_eq!(publications.len(), 1);
    assert_eq!(publications[0].uri.as_str(), uri);
    assert_eq!(publications[0].version, Some(2));
    assert!(publications[0].diagnostics.is_empty());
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
    assert_eq!(backend.state.validation_permits.available_permits(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn superseded_validation_cannot_replace_current_document_tokens() {
    use crate::state::{HoldGate, HoldPoint};

    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/ideas/edit.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    open_stale_publication_doc(&backend, &uri, "old = { ref = obsolete_name }");

    let gate = HoldGate::new(HoldPoint::ValidateBeforeAcceptance);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let worker = backend.clone();
    let old_uri = uri.clone();
    let old = tokio::spawn(async move {
        worker
            .debounced_validate(
                old_uri,
                1,
                0,
                crate::ValidateTrigger::DidChange,
                &CancelFlag::default(),
            )
            .await;
    });
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("old validation did not reach acceptance");
    }
    backend
        .state
        .documents
        .lock()
        .change(&uri, 2, Arc::from("new = { ref = current_name }"))
        .unwrap();
    backend
        .debounced_validate(
            uri.clone(),
            2,
            0,
            crate::ValidateTrigger::DidChange,
            &CancelFlag::default(),
        )
        .await;
    gate.release();
    old.await.unwrap();

    let current = doc_token_hash("current_name");
    let obsolete = doc_token_hash("obsolete_name");
    {
        let tokens = backend.state.doc_tokens.read();
        let tokens = tokens.get(&uri).expect("current tokens");
        assert!(tokens.contains(&current));
        assert!(!tokens.contains(&obsolete));
    }

    while let Some(Some(_)) = socket.next().now_or_never() {}
    assert!(
        backend
            .revalidate_open_dependents("", 0, Some(&NameTokens::from_iter([current])))
            .await
    );
    let mut published = false;
    while let Some(Some(message)) = socket.next().now_or_never() {
        if message.method() == "textDocument/publishDiagnostics" {
            let params: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
            published |= params.uri.as_str() == uri && params.version == Some(2);
        }
    }
    assert!(
        published,
        "the current name must select the document for a sweep"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn superseded_in_flight_validation_publishes_only_the_latest_edit() {
    use crate::state::{HoldGate, HoldPoint};

    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/ideas/edit.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset =
        Some(Arc::new(cwtools_rules::rules_types::RuleSet::default()));
    let spare = backend.state.validation_permits.acquire().await.unwrap();
    let gate = HoldGate::new(HoldPoint::ValidatePrepared);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    backend
        .did_open_impl(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: Url::parse(&uri).unwrap(),
                language_id: "paradox".into(),
                version: 1,
                text: "obsolete = {".into(),
            },
        })
        .await;
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("the first validation must reach its synchronous phase");
    }
    let first = backend
        .state
        .debounce_handles
        .lock()
        .get(&uri)
        .unwrap()
        .abort
        .clone();
    let change = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        backend.did_change_impl(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: Url::parse(&uri).unwrap(),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "current = { cost = 1 }".into(),
            }],
        }),
    )
    .await;
    let first_still_running = !first.is_finished();
    let permits_while_held = backend.state.validation_permits.available_permits();
    gate.release();
    change.expect("accepting a new edit must not wait for synchronous validation");
    assert!(
        first_still_running,
        "the stale validation must still be parked"
    );
    assert_eq!(
        permits_while_held, 0,
        "both validation permits must be in use"
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !first.is_finished() || !backend.state.debounce_handles.lock().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("validation permits and debounce tasks must recover");

    let mut publications = Vec::new();
    while let Some(Some(message)) = socket.next().now_or_never() {
        if message.method() == "textDocument/publishDiagnostics" {
            let params: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
            publications.push(params);
        }
    }
    assert_eq!(publications.len(), 1);
    assert_eq!(publications[0].uri.as_str(), uri);
    assert_eq!(publications[0].version, Some(2));
    assert!(publications[0].diagnostics.is_empty());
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
    assert_eq!(backend.state.validation_permits.available_permits(), 1);
    drop(spare);
    assert_eq!(backend.state.validation_permits.available_permits(), 2);
}

/// A `should_be_used` type, so validation installs tracked `<thing>` uses.
const TRACKING_RULES: &str = r#"
types = {
    type[thing] = { path = "game/common/things" should_be_used = yes }
    type[user] = { path = "game/common/users" }
}
thing = { x = scalar }
user = { uses = <thing> }
"#;

fn tracking_ruleset() -> RuleSet {
    let table = cwtools_string_table::string_table::StringTable::new();
    cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(TRACKING_RULES, &table), &table)
}

/// The tracked type uses installed for `uri`, by instance name.
fn installed_use_names(backend: &Backend, uri: &str) -> Vec<String> {
    let store = backend.state.type_uses.read();
    let Some(uses) = store.get(uri) else {
        return Vec::new();
    };
    let mut names: Vec<String> = uses
        .changed_names(&UsedInstances::default())
        .into_iter()
        .collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn candidate_uses_replace_previous_uses_for_unused_diagnostics() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
    let (backend, _) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    let table = cwtools_string_table::string_table::StringTable::new();
    let rules = TRACKING_RULES.replace("thing = { x = scalar }", "thing = { uses = <thing> }");
    backend.state.rules.write().ruleset = Some(Arc::new(
        cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(&rules, &table), &table),
    ));
    let mut previous = UsedInstances::default();
    previous.mark("thing", "t2");
    backend
        .state
        .type_uses
        .write()
        .insert(uri.clone(), previous);
    let cancel = CancelFlag::default();
    let (diagnostics, script) = backend
        .parse_and_validate_cancellable(
            &uri,
            "t1 = { uses = t1 }\nt2 = {}",
            crate::ValidateTrigger::DidChange,
            None,
            &cancel,
        )
        .await
        .unwrap();
    assert!(
        script.unwrap().covered_export_revision.is_none(),
        "tracked validation must revisit the source if uses can change concurrently"
    );
    let unused: Vec<_> = diagnostics
            .iter()
            .filter(|d| {
                d.code
                    .as_ref()
                    .is_some_and(|c| matches!(c, tower_lsp::lsp_types::NumberOrString::String(code) if code == "CW239"))
            })
            .collect();
    assert_eq!(unused.len(), 1, "{diagnostics:?}");
    assert!(unused[0].message.contains("t2"), "{unused:?}");
    assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn renaming_out_of_a_type_path_publishes_missing_references() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let source = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
    let renamed = crate::paths::path_to_uri(&workspace.path().join("other/t.txt"));
    let other = crate::paths::path_to_uri(&workspace.path().join("common/things/other.txt"));
    let dependent = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let other_ast = parse_string("t2 = {}", &backend.state.string_table);
    backend.index_parsed_file(&other, &other_ast, None);
    Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
    open_stale_publication_doc(&backend, &source, "t1 = {}");
    open_stale_publication_doc(&backend, &dependent, "u = { uses = t1 }");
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
    for uri in [&source, &dependent] {
        backend
            .debounced_validate(
                uri.clone(),
                1,
                0,
                crate::ValidateTrigger::DidOpen,
                &CancelFlag::default(),
            )
            .await;
    }
    publications.lock().clear();
    backend
        .did_rename_files(RenameFilesParams {
            files: vec![FileRename {
                old_uri: source,
                new_uri: renamed,
            }],
        })
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if publications.lock().iter().any(|p| {
                p.uri.as_str() == dependent
                    && p.diagnostics.iter().any(|d| {
                        d.code == Some(NumberOrString::String("CW500".into()))
                            && d.message.contains("t1")
                    })
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a renamed-away definition must publish missing dependent references");
    drain.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_export_sweep_publishes_dependent_diagnostics() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let source = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
    let dependent = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let old = parse_string("t1 = {}", &backend.state.string_table);
    backend.index_parsed_file(&source, &old, None);
    let changed = "t2 = {}";
    let changed_ast = Arc::new(parse_string(changed, &backend.state.string_table));
    let dependent_text = "u = { uses = t1 }";
    let dependent_ast = Arc::new(parse_string(dependent_text, &backend.state.string_table));
    {
        let mut docs = backend.state.documents.lock();
        for (uri, text, ast) in [
            (&source, changed, changed_ast.clone()),
            (&dependent, dependent_text, dependent_ast),
        ] {
            docs.open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(text),
                    ast: Some(ast),
                    ast_version: Some(1),
                    ast_source_bytes: text.len(),
                    loc_cache: None,
                },
            )
            .unwrap();
        }
    }
    backend.index_parsed_file(&source, &changed_ast, Some(1));
    Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
    let mut publications = Vec::new();
    let sweep = backend.sweep_pending_exports(0);
    tokio::pin!(sweep);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                tokio::select! {
                    _ = &mut sweep => break,
                    message = socket.next() => {
                        let message = message.unwrap();
                        if message.method() == "textDocument/publishDiagnostics" {
                            publications.push(serde_json::from_value::<PublishDiagnosticsParams>(message.params().cloned().unwrap()).unwrap());
                        }
                    }
                }
            }
        }).await.expect("the sweep must finish");
    while let Some(Some(message)) = socket.next().now_or_never() {
        if message.method() == "textDocument/publishDiagnostics" {
            publications.push(
                serde_json::from_value::<PublishDiagnosticsParams>(
                    message.params().cloned().unwrap(),
                )
                .unwrap(),
            );
        }
    }
    let dependent_result = publications
        .iter()
        .find(|p| p.uri.as_str() == dependent)
        .unwrap();
    assert!(
        !dependent_result.diagnostics.is_empty(),
        "removed t1 must be diagnosed"
    );
    assert!(!backend.state.pending_export_sweep.lock().pending);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_export_sweep_preserves_inline_suppression() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let source = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
    let dependent = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let old = parse_string("t1 = {}", &backend.state.string_table);
    backend.index_parsed_file(&source, &old, None);
    let changed = "t2 = {}";
    let changed_ast = Arc::new(parse_string(changed, &backend.state.string_table));
    let dependent_text = "u = { uses = t1 } # cwtools-ignore CW500";
    let dependent_ast = Arc::new(parse_string(dependent_text, &backend.state.string_table));
    {
        let mut docs = backend.state.documents.lock();
        for (uri, text, ast) in [
            (&source, changed, changed_ast.clone()),
            (&dependent, dependent_text, dependent_ast),
        ] {
            docs.open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(text),
                    ast: Some(ast),
                    ast_version: Some(1),
                    ast_source_bytes: text.len(),
                    loc_cache: None,
                },
            )
            .unwrap();
        }
    }
    backend.index_parsed_file(&source, &changed_ast, Some(1));
    Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
    let mut publications = Vec::new();
    let sweep = backend.sweep_pending_exports(0);
    tokio::pin!(sweep);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                tokio::select! {
                    _ = &mut sweep => break,
                    message = socket.next() => {
                        let message = message.unwrap();
                        if message.method() == "textDocument/publishDiagnostics" {
                            publications.push(serde_json::from_value::<PublishDiagnosticsParams>(message.params().cloned().unwrap()).unwrap());
                        }
                    }
                }
            }
        }).await.expect("the sweep must finish");
    while let Some(Some(message)) = socket.next().now_or_never() {
        if message.method() == "textDocument/publishDiagnostics" {
            publications.push(
                serde_json::from_value::<PublishDiagnosticsParams>(
                    message.params().cloned().unwrap(),
                )
                .unwrap(),
            );
        }
    }
    let dependent_result = publications
        .iter()
        .find(|p| p.uri.as_str() == dependent)
        .unwrap();
    assert!(
        dependent_result
            .diagnostics
            .iter()
            .all(|d| !matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW500")),
        "inline suppression must survive the dependent sweep"
    );
    assert!(!backend.state.pending_export_sweep.lock().pending);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn superseded_index_change_revalidates_open_dependent() {
    use crate::state::{HoldGate, HoldPoint};
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let source = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
    let dependent = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let old = "t1 = {}";
    let old_ast = Arc::new(parse_string(old, &backend.state.string_table));
    backend.index_parsed_file(&source, &old_ast, None);
    Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
    let dep_text = "u = { uses = t1 }";
    let dep_ast = Arc::new(parse_string(dep_text, &backend.state.string_table));
    {
        let mut docs = backend.state.documents.lock();
        for (uri, text, ast) in [(&source, old, old_ast), (&dependent, dep_text, dep_ast)] {
            docs.open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(text),
                    ast: Some(ast),
                    ast_version: Some(1),
                    ast_source_bytes: text.len(),
                    loc_cache: None,
                },
            )
            .unwrap();
        }
    }
    let publications = Arc::new(Mutex::new(Vec::new()));
    let results = publications.clone();
    let drain = tokio::spawn(async move {
        while let Some(message) = socket.next().await {
            if message.method() == "textDocument/publishDiagnostics" {
                results.lock().push(
                    serde_json::from_value::<PublishDiagnosticsParams>(
                        message.params().cloned().unwrap(),
                    )
                    .unwrap(),
                );
            }
        }
    });
    let gate = HoldGate::new(HoldPoint::ValidatePrepared);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let change = |version| DidChangeTextDocumentParams {
        text_document: VersionedTextDocumentIdentifier {
            uri: Url::parse(&source).unwrap(),
            version,
        },
        content_changes: vec![TextDocumentContentChangeEvent {
            range: None,
            range_length: None,
            text: "t2 = {}".into(),
        }],
    };
    backend.did_change_impl(change(2)).await;
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("first edit did not reach validation");
    }
    backend.did_change_impl(change(3)).await;
    gate.release();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if backend.state.debounce_handles.lock().is_empty() && publications.lock().iter().any(|p| p.uri.as_str() == dependent && p.diagnostics.iter().any(|d| matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW500"))) { break; }
                tokio::task::yield_now().await;
            }
        }).await.expect("dependent must receive the missing-type diagnostic after supersession");
    drain.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_after_cancelled_index_change_revalidates_open_dependent() {
    use crate::state::{HoldGate, HoldPoint};
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let source = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
    let dependent = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let old = "t1 = {}";
    let old_ast = Arc::new(parse_string(old, &backend.state.string_table));
    backend.index_parsed_file(&source, &old_ast, None);
    Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
    let dep_text = "u = { uses = t1 }";
    let dep_ast = Arc::new(parse_string(dep_text, &backend.state.string_table));
    {
        let mut docs = backend.state.documents.lock();
        for (uri, text, ast) in [(&source, old, old_ast), (&dependent, dep_text, dep_ast)] {
            docs.open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(text),
                    ast: Some(ast),
                    ast_version: Some(1),
                    ast_source_bytes: text.len(),
                    loc_cache: None,
                },
            )
            .unwrap();
        }
    }
    let publications = Arc::new(Mutex::new(Vec::new()));
    let results = publications.clone();
    let drain = tokio::spawn(async move {
        while let Some(message) = socket.next().await {
            if message.method() == "textDocument/publishDiagnostics" {
                results.lock().push(
                    serde_json::from_value::<PublishDiagnosticsParams>(
                        message.params().cloned().unwrap(),
                    )
                    .unwrap(),
                );
            }
        }
    });
    let gate = HoldGate::new(HoldPoint::ValidatePrepared);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let change = |version| DidChangeTextDocumentParams {
        text_document: VersionedTextDocumentIdentifier {
            uri: Url::parse(&source).unwrap(),
            version,
        },
        content_changes: vec![TextDocumentContentChangeEvent {
            range: None,
            range_length: None,
            text: "t2 = {}".into(),
        }],
    };
    backend.did_change_impl(change(2)).await;
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("first edit did not reach validation");
    }
    std::fs::create_dir_all(workspace.path().join("common/things")).unwrap();
    std::fs::write(workspace.path().join("common/things/t.txt"), "t2 = {}").unwrap();
    let close_backend = backend.clone();
    let close_uri = Url::parse(&source).unwrap();
    let closing = tokio::spawn(async move {
        close_backend
            .did_close_impl(DidCloseTextDocumentParams {
                text_document: TextDocumentIdentifier { uri: close_uri },
            })
            .await;
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let cancelled = backend
                .state
                .debounce_handles
                .lock()
                .get(&source)
                .is_none_or(|task| task.cancel_flag.is_cancelled());
            if cancelled {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("close must cancel the held validation");
    gate.release();
    closing.await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if backend.state.debounce_handles.lock().is_empty() && publications.lock().iter().any(|p| p.uri.as_str() == dependent && p.diagnostics.iter().any(|d| matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW500"))) { break; }
                tokio::task::yield_now().await;
            }
        }).await.expect("dependent must receive the missing-type diagnostic after close");
    drain.abort();
}

/// Snapshot the sweep while an edit has current text but only the old AST.
/// Let the document's own validation finish before releasing the sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_ast_sweep_cannot_publish_or_replace_newer_validation() {
    use crate::state::{HoldGate, HoldPoint};
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let definitions = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let definitions_ast = parse_string("t2 = {}", &backend.state.string_table);
    backend.index_parsed_file(&definitions, &definitions_ast, None);
    Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;

    let old = "u = { uses = t1 }";
    let current: Arc<str> = Arc::from("u = { uses = t2 }");
    let old_ast = Arc::new(parse_string(old, &backend.state.string_table));
    {
        let mut docs = backend.state.documents.lock();
        docs.open(
            uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from(old),
                ast: Some(old_ast),
                ast_version: Some(1),
                ast_source_bytes: old.len(),
                loc_cache: None,
            },
        )
        .unwrap();
        docs.change(&uri, 2, Arc::clone(&current)).unwrap();
    }
    let mut previous = UsedInstances::default();
    previous.mark("thing", "t1");
    backend.refresh_type_uses(&uri, previous);

    let publications = Arc::new(Mutex::new(Vec::<PublishDiagnosticsParams>::new()));
    let results = publications.clone();
    let marker_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let marker_reader = marker_seen.clone();
    let drain = tokio::spawn(async move {
        while let Some(message) = socket.next().await {
            if message.method() == "textDocument/publishDiagnostics" {
                results
                    .lock()
                    .push(serde_json::from_value(message.params().cloned().unwrap()).unwrap());
            } else if message.method() == "window/logMessage"
                && message
                    .params()
                    .is_some_and(|params| params["message"] == "sweep finished")
            {
                marker_reader.store(true, Ordering::Release);
            }
        }
    });
    let gate = HoldGate::new(HoldPoint::DependentSnapshot);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let worker = backend.clone();
    let sweep = tokio::spawn(async move { worker.revalidate_open_dependents("", 0, None).await });
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("dependent sweep did not reach its snapshot gate");
    }
    let cancel = CancelFlag::default();
    let validated = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        backend.debounced_validate(
            uri.clone(),
            2,
            0,
            crate::ValidateTrigger::DidChange,
            &cancel,
        ),
    )
    .await;
    if validated.is_err() {
        gate.release();
        panic!("the current document validation did not finish");
    }
    gate.release();
    assert!(
        !sweep.await.unwrap(),
        "the snapshot with a stale AST is incomplete"
    );
    assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
    backend
        .client
        .log_message(MessageType::LOG, "sweep finished")
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !marker_seen.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the publication stream must reach the marker");
    let published = publications.lock();
    let relevant: Vec<_> = published.iter().filter(|p| p.uri.as_str() == uri).collect();
    assert!(!relevant.is_empty(), "current validation must publish");
    assert!(
        relevant.iter().all(|p| p.version == Some(2)),
        "{relevant:?}"
    );
    assert!(
        relevant
            .iter()
            .all(|p| !p.diagnostics.iter().any(|d| {
                matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW500")
            })),
        "{relevant:?}"
    );
    drop(published);
    drain.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dependent_sweep_does_not_overwrite_newer_accepted_uses() {
    use crate::state::{HoldGate, HoldPoint};
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let (backend, _) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let old_text = "u = { uses = t1 }";
    let old = Arc::new(parse_string(old_text, &backend.state.string_table));
    backend
        .state
        .documents
        .lock()
        .open(
            uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from(old_text),
                ast: Some(old),
                ast_version: Some(1),
                ast_source_bytes: old_text.len(),
                loc_cache: None,
            },
        )
        .unwrap();
    let gate = HoldGate::new(HoldPoint::DependentUsesPrepared);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let worker = backend.clone();
    let task = tokio::spawn(async move { worker.revalidate_open_dependents("", 0, None).await });
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("dependent traversal did not reach the use gate");
    }
    let latest_text = "u = { uses = t2 }";
    {
        let mut docs = backend.state.documents.lock();
        docs.change(&uri, 2, Arc::from(latest_text)).unwrap();
        docs.set_ast(
            &uri,
            2,
            Arc::new(parse_string(latest_text, &backend.state.string_table)),
        );
    }
    let mut latest = UsedInstances::default();
    latest.mark("thing", "t2");
    backend.refresh_type_uses(&uri, latest);
    gate.release();
    task.await.unwrap();
    assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dependent_sweep_records_uses_from_changed_inline_script() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let definitions = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
    let script =
        crate::paths::path_to_uri(&workspace.path().join("common/inline_scripts/bonus.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let text = "u = { inline_script = { script = bonus } }";
    let ast = Arc::new(parse_string(text, &backend.state.string_table));
    backend
        .state
        .documents
        .lock()
        .open(
            uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from(text),
                ast: Some(ast),
                ast_version: Some(1),
                ast_source_bytes: text.len(),
                loc_cache: None,
            },
        )
        .unwrap();
    let definitions_text = "t1 = {}\nt2 = {}";
    let definitions_ast = Arc::new(parse_string(definitions_text, &backend.state.string_table));
    backend.index_parsed_file(&definitions, &definitions_ast, None);
    backend
        .state
        .documents
        .lock()
        .open(
            definitions.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from(definitions_text),
                ast: Some(definitions_ast),
                ast_version: Some(1),
                ast_source_bytes: definitions_text.len(),
                loc_cache: None,
            },
        )
        .unwrap();
    let mut previous = UsedInstances::default();
    previous.mark("thing", "t1");
    backend.refresh_type_uses(&uri, previous);
    assert!(
        backend
            .refresh_inline_script(&script, "uses = t2")
            .is_some()
    );
    let publications = Arc::new(Mutex::new(Vec::new()));
    let results = publications.clone();
    let drain = tokio::spawn(async move {
        while let Some(message) = socket.next().await {
            if message.method() == "textDocument/publishDiagnostics" {
                results.lock().push(
                    serde_json::from_value::<PublishDiagnosticsParams>(
                        message.params().cloned().unwrap(),
                    )
                    .unwrap(),
                );
            }
        }
    });
    backend.revalidate_open_dependents("", 0, None).await;
    backend.sweep_pending_exports(0).await;
    assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
    assert!(!backend.state.pending_export_sweep.lock().pending);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if publications
                .lock()
                .iter()
                .rev()
                .find(|p| p.uri.as_str() == definitions)
                .is_some_and(|p| {
                    p.diagnostics.iter().any(|d| {
                        matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW239")
                            && d.message.contains("t1")
                    }) && !p.diagnostics.iter().any(|d| {
                        matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW239")
                            && d.message.contains("t2")
                    })
                })
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the definition must report t1 unused and t2 used");
    drain.abort();
}

/// A newer edit of the same document cancels the in-flight rule traversal
/// without installing its partial work, and the latest buffer completes (#1196).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn superseded_rule_validation_cancels_instead_of_completing() {
    use crate::state::{HoldGate, HoldPoint};

    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let first_gate = HoldGate::new(HoldPoint::ValidatePrepared);
    *backend.state.hold_gate.lock() = Some(first_gate.clone());
    backend
        .did_open_impl(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: Url::parse(&uri).unwrap(),
                language_id: "paradox".into(),
                version: 1,
                text: "u1 = { uses = t1 }".into(),
            },
        })
        .await;
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !first_gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        first_gate.release();
        panic!("the first validation must reach its synchronous phase");
    }
    let first_task = {
        let tasks = backend.state.debounce_handles.lock();
        let task = tasks.get(&uri).unwrap();
        (task.abort.clone(), task.cancel_flag.clone())
    };

    // Park the superseding run first so the assertions see the cancelled run's leftovers.
    let second_gate = HoldGate::new(HoldPoint::ValidatePrepared);
    *backend.state.hold_gate.lock() = Some(second_gate.clone());
    let change = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        backend.did_change_impl(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: Url::parse(&uri).unwrap(),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "u2 = { uses = t2 }".into(),
            }],
        }),
    )
    .await;
    change.expect("accepting a new edit must not wait for synchronous validation");
    if !first_task.1.is_cancelled() {
        first_gate.release();
        second_gate.release();
        panic!("superseding must set the in-flight run's cancel signal");
    }
    first_gate.release();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !first_task.0.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the cancelled run must finish promptly");
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !second_gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        second_gate.release();
        panic!("the latest edit's validation must reach its synchronous phase");
    }
    let stale_uses = installed_use_names(&backend, &uri);
    if !stale_uses.is_empty() {
        second_gate.release();
        panic!("a cancelled run must not install partial tracked type uses: {stale_uses:?}");
    }

    second_gate.release();
    let mut publications = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !backend.state.debounce_handles.lock().is_empty() {
            while let Some(Some(message)) = socket.next().now_or_never() {
                if message.method() == "textDocument/publishDiagnostics" {
                    publications.push(
                        serde_json::from_value::<PublishDiagnosticsParams>(
                            message.params().cloned().unwrap(),
                        )
                        .unwrap(),
                    );
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the latest edit's validation must finish");

    // The latest buffer completes normally.
    assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
    while let Some(Some(message)) = socket.next().now_or_never() {
        if message.method() == "textDocument/publishDiagnostics" {
            let params: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
            publications.push(params);
        }
    }
    assert!(!publications.is_empty());
    assert!(publications.iter().all(|p| p.version == Some(2)));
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

/// A completed obsolete traversal cannot install tracked uses before version acceptance.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn completed_obsolete_validation_does_not_install_tracked_uses() {
    use crate::state::{HoldGate, HoldPoint};

    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let first_gate = HoldGate::new(HoldPoint::ValidateBeforeAcceptance);
    *backend.state.hold_gate.lock() = Some(first_gate.clone());
    backend
        .did_open_impl(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: Url::parse(&uri).unwrap(),
                language_id: "paradox".into(),
                version: 1,
                text: "u1 = { uses = t1 }".into(),
            },
        })
        .await;
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !first_gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        first_gate.release();
        panic!("the first validation must reach its synchronous phase");
    }
    let first_task = {
        let tasks = backend.state.debounce_handles.lock();
        let task = tasks.get(&uri).unwrap();
        (task.abort.clone(), task.cancel_flag.clone())
    };

    // Park the superseding run first so the assertions see the cancelled run's leftovers.
    let second_gate = HoldGate::new(HoldPoint::ValidateBeforeAcceptance);
    *backend.state.hold_gate.lock() = Some(second_gate.clone());
    let change = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        backend.did_change_impl(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: Url::parse(&uri).unwrap(),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "u2 = { uses = t2 }".into(),
            }],
        }),
    )
    .await;
    change.expect("accepting a new edit must not wait for synchronous validation");
    if !first_task.1.is_cancelled() {
        first_gate.release();
        second_gate.release();
        panic!("superseding must set the in-flight run's cancel signal");
    }
    first_gate.release();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !first_task.0.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the cancelled run must finish promptly");
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !second_gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        second_gate.release();
        panic!("the latest edit's validation must reach its synchronous phase");
    }
    let stale_uses = installed_use_names(&backend, &uri);
    if !stale_uses.is_empty() {
        second_gate.release();
        panic!("a cancelled run must not install partial tracked type uses: {stale_uses:?}");
    }

    second_gate.release();
    let mut publications = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !backend.state.debounce_handles.lock().is_empty() {
            while let Some(Some(message)) = socket.next().now_or_never() {
                if message.method() == "textDocument/publishDiagnostics" {
                    publications.push(
                        serde_json::from_value::<PublishDiagnosticsParams>(
                            message.params().cloned().unwrap(),
                        )
                        .unwrap(),
                    );
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the latest edit's validation must finish");

    // The latest buffer completes normally.
    assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
    while let Some(Some(message)) = socket.next().now_or_never() {
        if message.method() == "textDocument/publishDiagnostics" {
            let params: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
            publications.push(params);
        }
    }
    assert!(!publications.is_empty());
    assert!(publications.iter().all(|p| p.version == Some(2)));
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

/// Closing the document cancels the in-flight rule traversal the same way (#1196).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_the_document_cancels_the_in_flight_rule_validation() {
    use crate::state::{HoldGate, HoldPoint};

    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let gate = HoldGate::new(HoldPoint::ValidatePrepared);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    backend
        .did_open_impl(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: Url::parse(&uri).unwrap(),
                language_id: "paradox".into(),
                version: 1,
                text: "u1 = { uses = t1 }".into(),
            },
        })
        .await;
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("the in-flight validation must reach its synchronous phase");
    }
    let in_flight_task = {
        let tasks = backend.state.debounce_handles.lock();
        let task = tasks.get(&uri).unwrap();
        (task.abort.clone(), task.cancel_flag.clone())
    };

    let closing = {
        let backend = backend.clone();
        let uri = Url::parse(&uri).unwrap();
        tokio::spawn(async move {
            backend
                .did_close_impl(DidCloseTextDocumentParams {
                    text_document: TextDocumentIdentifier { uri },
                })
                .await;
        })
    };
    // The close signals cancellation before it waits for the task to end.
    let signalled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !in_flight_task.1.is_cancelled() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if signalled.is_err() {
        gate.release();
        panic!("closing must set the in-flight run's cancel signal");
    }
    gate.release();
    tokio::time::timeout(std::time::Duration::from_secs(5), closing)
        .await
        .expect("the close must finish once the cancelled run exits")
        .expect("the close task must not panic");
    assert!(in_flight_task.0.is_finished());
    assert_eq!(
        backend.state.type_uses_revision.load(Ordering::Acquire),
        0,
        "a cancelled run must not install tracked type uses"
    );
    let versions = drain_publication_versions(&mut socket);
    assert!(
        !versions.contains(&Some(1)),
        "the cancelled run must not publish: {versions:?}"
    );
}

/// The signal is per-debounce: an edit to another document must not cancel this run (#1196).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unrelated_document_edit_does_not_cancel_the_in_flight_validation() {
    use crate::state::{HoldGate, HoldPoint};

    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let other_uri = crate::paths::path_to_uri(&workspace.path().join("common/users/other.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    // The client channel holds one message; drain while both validations publish.
    let drain = tokio::spawn(async move { while socket.next().await.is_some() {} });
    let gate = HoldGate::new(HoldPoint::ValidatePrepared);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    backend
        .did_open_impl(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: Url::parse(&uri).unwrap(),
                language_id: "paradox".into(),
                version: 1,
                text: "u1 = { uses = t1 }".into(),
            },
        })
        .await;
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("the in-flight validation must reach its synchronous phase");
    }
    let in_flight_cancel = backend
        .state
        .debounce_handles
        .lock()
        .get(&uri)
        .unwrap()
        .cancel_flag
        .clone();

    backend
        .did_open_impl(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: Url::parse(&other_uri).unwrap(),
                language_id: "paradox".into(),
                version: 1,
                text: "u3 = { uses = t3 }".into(),
            },
        })
        .await;
    if in_flight_cancel.is_cancelled() {
        gate.release();
        panic!("an edit to another document must not cancel this run");
    }
    gate.release();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !backend.state.debounce_handles.lock().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both validations must finish");

    assert_eq!(installed_use_names(&backend, &uri), ["t1".to_string()]);
    assert!(
        backend.state.documents.lock().is_validated(&uri),
        "the untouched run must complete and mark its version validated"
    );
    drain.abort();
}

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

fn drain_publication_versions(socket: &mut tower_lsp::ClientSocket) -> Vec<Option<i32>> {
    let mut versions = Vec::new();
    while let Some(Some(message)) = socket.next().now_or_never() {
        if message.method() == "textDocument/publishDiagnostics" {
            let params: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
            versions.push(params.version);
        }
    }
    versions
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

#[tokio::test(flavor = "multi_thread")]
async fn watched_skipped_files_keep_semantic_cache_but_real_changes_invalidate_it() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let path = workspace.path().join("events/test.txt");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "test = yes").unwrap();
    let uri = crate::paths::path_to_uri(&path);
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    let changes = HashSet::from([uri.clone()]);
    backend
        .process_watched_batch(changes.clone(), Vec::new())
        .await;
    drain_publication_versions(&mut socket);
    backend.state.semantic_tokens_cache.lock().insert(
        uri.clone(),
        crate::SemanticCacheEntry {
            result_id: "keep".into(),
            data: Vec::new(),
            hash: 1,
        },
    );

    backend
        .process_watched_batch(changes.clone(), Vec::new())
        .await;
    assert_eq!(
        backend.state.semantic_tokens_cache.lock()[&uri].result_id,
        "keep"
    );
    assert!(drain_publication_versions(&mut socket).is_empty());

    open_stale_publication_doc(&backend, &uri, "test = no");
    std::fs::write(&path, "changed_on_disk = yes").unwrap();
    backend
        .process_watched_batch(changes.clone(), Vec::new())
        .await;
    assert_eq!(
        backend.state.semantic_tokens_cache.lock()[&uri].result_id,
        "keep"
    );
    assert!(drain_publication_versions(&mut socket).is_empty());

    backend.state.documents.lock().remove(&uri);
    backend.process_watched_batch(changes, Vec::new()).await;
    assert!(backend.state.semantic_tokens_cache.lock().is_empty());
    assert_eq!(drain_publication_versions(&mut socket), [None]);
    backend.state.semantic_tokens_cache.lock().insert(
        uri.clone(),
        crate::SemanticCacheEntry {
            result_id: "delete".into(),
            data: Vec::new(),
            hash: 2,
        },
    );
    std::fs::remove_file(path).unwrap();
    backend
        .process_watched_batch(HashSet::new(), vec![uri])
        .await;
    assert!(backend.state.semantic_tokens_cache.lock().is_empty());
    assert_eq!(drain_publication_versions(&mut socket), [None]);
}

/// #477: a watched batch must take a validation slot per file, not per
/// batch. With one slot already taken (a `didClose` or another sweep), a
/// batch-wide permit would leave a keystroke validation queued behind every
/// file in the batch. The gate parks the batch at the top of its first
/// iteration, outside any permit, and the keystroke has to publish while
/// the batch is still there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watched_batch_does_not_starve_keystroke_validation() {
    use crate::state::{HoldGate, HoldPoint};

    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let (backend, mut socket) = handshaken_backend_with_workspace(&ws_uri).await;
    backend
        .state
        .index_ready
        .store(true, std::sync::atomic::Ordering::Relaxed);

    let ideas = tmp.path().join("common/ideas");
    std::fs::create_dir_all(&ideas).unwrap();
    let changes: std::collections::HashSet<String> = (0..50)
        .map(|i| {
            let path = ideas.join(format!("f{i}.txt"));
            std::fs::write(&path, format!("idea_{i} = {{ cost = {i} }}")).unwrap();
            Url::from_file_path(&path).unwrap().to_string()
        })
        .collect();

    let edit_uri = Url::from_file_path(ideas.join("edit.txt"))
        .unwrap()
        .to_string();
    backend
        .state
        .documents
        .lock()
        .open(
            edit_uri.clone(),
            ParsedDoc {
                version: 1,
                text: Arc::from("idea = {"),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();

    // The second slot is busy, as it is whenever a close or another sweep
    // overlaps the batch. Only one permit is left for everything else.
    let held = backend
        .state
        .validation_permits
        .acquire()
        .await
        .expect("semaphore open");

    let gate = HoldGate::new(HoldPoint::WatchedFile);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let batch_backend = Backend {
        client: backend.client.clone(),
        state: backend.state.clone(),
    };
    let batch = tokio::spawn(async move {
        batch_backend.process_watched_batch(changes, vec![]).await;
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !gate.has_arrived() {
        assert!(
            std::time::Instant::now() < deadline,
            "the watched batch never reached its first file"
        );
        tokio::task::yield_now().await;
    }

    let keystroke_backend = Backend {
        client: backend.client.clone(),
        state: backend.state.clone(),
    };
    let keystroke_uri = edit_uri.clone();
    let generation = backend
        .state
        .edit_generation
        .load(std::sync::atomic::Ordering::Relaxed);
    let keystroke = tokio::spawn(async move {
        keystroke_backend
            .debounced_validate(
                keystroke_uri,
                1,
                generation,
                crate::ValidateTrigger::DidChange,
                &CancelFlag::default(),
            )
            .await;
    });

    let published = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let message = socket.next().await.expect("socket closed");
            if message.method() != "textDocument/publishDiagnostics" {
                continue;
            }
            let params: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap_or_default())
                    .expect("publishDiagnostics params");
            if params.uri.as_str() == edit_uri {
                return params;
            }
        }
    })
    .await
    .expect("keystroke diagnostics must land while the watched batch is still running");
    assert!(
        !published.diagnostics.is_empty(),
        "the open document's parse error must be reported"
    );
    assert!(
        !batch.is_finished(),
        "the batch must still be parked at its first file when the keystroke publishes"
    );

    // The client channel holds one message, so keep draining while the
    // batch publishes its fifty files.
    let drain = tokio::spawn(async move { while socket.next().await.is_some() {} });
    gate.release();
    drop(held);
    keystroke.await.expect("keystroke validation task");
    batch.await.expect("watched batch task");
    drain.abort();
}

/// #1171: the dependent sweep is sync CPU work, so it must not pin an async worker. With
/// one worker, a held worker shows up as one long gap in an unrelated ticking task.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn dependent_sweep_does_not_hold_the_async_worker() {
    use std::time::{Duration, Instant};

    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let primary = tmp.path().join("mod");
    std::fs::create_dir_all(&primary).unwrap();
    let ws_uri = Url::from_file_path(&primary).unwrap().to_string();
    let (backend, mut socket) = handshaken_backend_with_workspace(&ws_uri).await;
    let text = "spriteType = { texturefile = \"thing.dds\" }\n".repeat(100_000);
    let doc_uri = open_filepath_document(&backend, &primary, text);
    {
        let mut info = backend.state.info_service.write();
        let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
        file_index.claim_workspace("gfx/thing.dds");
    }

    let ticks = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let ticker = tokio::spawn({
        let ticks = ticks.clone();
        async move {
            loop {
                tokio::time::sleep(Duration::from_millis(1)).await;
                ticks.lock().push(Instant::now());
            }
        }
    });
    while ticks.lock().len() < 5 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    let sweeper = Backend {
        client: backend.client.clone(),
        state: backend.state.clone(),
    };
    let sweep = tokio::spawn(async move {
        let started = Instant::now();
        sweeper.revalidate_open_dependents("", 0, None).await;
        (started, Instant::now())
    });
    let (started, finished) = sweep.await.expect("sweep task");
    while ticks.lock().last().is_none_or(|tick| *tick < finished) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    ticker.abort();

    let published = socket.next().await.expect("dependent publish");
    assert_eq!(published.method(), "textDocument/publishDiagnostics");
    let published: PublishDiagnosticsParams =
        serde_json::from_value(published.params().cloned().unwrap_or_default())
            .expect("publishDiagnostics params");
    assert_eq!(published.uri.as_str(), doc_uri);

    let sweep_time = finished - started;
    let longest_gap = ticks
        .lock()
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .max()
        .expect("ticks around the sweep");
    assert!(
        longest_gap * 4 < sweep_time,
        "the ticker stalled for {longest_gap:?} during a {sweep_time:?} sweep"
    );
}
