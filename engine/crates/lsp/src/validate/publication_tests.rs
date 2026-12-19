use super::test_support::*;
use super::*;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::testing::test_backend_with_socket;
use futures_util::FutureExt;
use futures_util::stream::StreamExt;

fn stale_publication_uri() -> String {
    if cfg!(windows) {
        "file:///C:/ws/common/ideas/00_ideas.txt".to_string()
    } else {
        "file:///ws/common/ideas/00_ideas.txt".to_string()
    }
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
