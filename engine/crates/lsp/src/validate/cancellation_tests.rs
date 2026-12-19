use super::test_support::*;
use super::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures_util::FutureExt;
use futures_util::stream::StreamExt;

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
