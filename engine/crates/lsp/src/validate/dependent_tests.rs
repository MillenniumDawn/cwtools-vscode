use super::test_support::*;
use super::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use cwtools_parser::parser::parse_string;
use futures_util::FutureExt;
use futures_util::stream::StreamExt;
use parking_lot::Mutex;
use tower_lsp::LanguageServer;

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

/// Run `step` to its end and return the diagnostics `uri` shows then.
async fn shown_after(
    socket: &mut tower_lsp::ClientSocket,
    uri: &str,
    step: impl Future<Output = ()>,
) -> Vec<Diagnostic> {
    let mut shown = None;
    let mut keep = |message: tower_lsp::jsonrpc::Request| {
        if message.method() == "textDocument/publishDiagnostics" {
            let params: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
            if params.uri.as_str() == uri {
                shown = Some(params.diagnostics);
            }
        }
    };
    tokio::pin!(step);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            tokio::select! {
                () = &mut step => break,
                message = socket.next() => keep(message.unwrap()),
            }
        }
    })
    .await
    .expect("the step must finish");
    while let Some(Some(message)) = socket.next().now_or_never() {
        keep(message);
    }
    shown.expect("the step must publish diagnostics")
}

/// As after a `git pull`: a file that is not open starts to define a name that an open file uses.
/// The open file must then show what an edit of it would show.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_on_disk_updates_the_open_files_that_use_its_names() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let source_path = workspace.path().join("common/things/t.txt");
    std::fs::create_dir_all(source_path.parent().unwrap()).unwrap();
    let source = crate::paths::path_to_uri(&source_path);
    let dependent = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
    let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
    let old = parse_string("t1 = {}", &backend.state.string_table);
    backend.index_parsed_file(&source, &old, None);
    Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
    // More errors than one file may show, so a last line counts the others.
    let text = format!("u = {{ uses = t2 {} }}", "uses = nothing ".repeat(150));
    open_stale_publication_doc(&backend, &dependent, &text);
    let cancel = CancelFlag::default();
    let edit = || {
        backend.debounced_validate(
            dependent.clone(),
            1,
            0,
            crate::ValidateTrigger::DidChange,
            &cancel,
        )
    };
    let is_missing =
        |diagnostics: &[Diagnostic]| diagnostics.iter().any(|d| d.message.contains("t2"));
    assert!(is_missing(
        &shown_after(&mut socket, &dependent, edit()).await
    ));

    for (on_disk, missing) in [("t2 = {}", false), ("t1 = {}", true)] {
        std::fs::write(&source_path, on_disk).unwrap();
        let batch = backend.process_watched_batch(HashSet::from([source.clone()]), Vec::new());
        let after_change = shown_after(&mut socket, &dependent, batch).await;
        assert_eq!(is_missing(&after_change), missing, "{after_change:?}");
        let after_edit = shown_after(&mut socket, &dependent, edit()).await;
        assert_eq!(after_change, after_edit);
    }

    // The base game may still have a file of that name, so only the names tell what changed.
    let other = crate::paths::path_to_uri(&workspace.path().join("common/things/other.txt"));
    backend.index_parsed_file(&other, &old, None);
    std::fs::write(&source_path, "t2 = {}").unwrap();
    let batch = backend.process_watched_batch(HashSet::from([source.clone()]), Vec::new());
    assert!(!is_missing(
        &shown_after(&mut socket, &dependent, batch).await
    ));
    std::fs::remove_file(&source_path).unwrap();
    let batch = backend.process_watched_batch(HashSet::new(), vec![source.clone()]);
    assert!(is_missing(
        &shown_after(&mut socket, &dependent, batch).await
    ));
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

/// `<thing.big>` in another file depends on more than the name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_definition_that_changes_its_subtype_queues_the_files_that_name_it() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace_uri = crate::paths::path_to_uri(workspace.path());
    let uri = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
    let (backend, _) = handshaken_backend_with_workspace(&workspace_uri).await;
    let table = cwtools_string_table::string_table::StringTable::new();
    let rules = TRACKING_RULES.replace(
        "should_be_used = yes",
        "subtype[big] = {
            ## cardinality = 0..1
            x = big
            ## cardinality = 0..1
            like = <thing.big>
        }",
    );
    backend.state.rules.write().ruleset = Some(Arc::new(
        cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(&rules, &table), &table),
    ));
    open_stale_publication_doc(&backend, &uri, "t1 = {}");
    let queued_by = |text: &str| {
        let ast = parse_string(text, &backend.state.string_table);
        backend.index_parsed_file(&uri, &ast, Some(1));
        std::mem::take(&mut *backend.state.pending_export_sweep.lock()).names
    };
    queued_by("t1 = { x = small }");
    assert!(queued_by("t1 = { x = tiny }").is_empty());
    let named: NameTokens = name_tokens(["t1"]).collect();
    assert_eq!(queued_by("t1 = { x = big }"), named);
    assert_eq!(queued_by("t1 = { x = small }"), named);
    assert_eq!(queued_by("t1 = { like = t2 }"), named);
    assert!(queued_by("t1 = { like = t2 y = 1 }").is_empty());
    assert_eq!(queued_by("t1 = { like = t3 }"), named);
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
