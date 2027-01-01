use super::test_support::*;
use super::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::state::ParsedDoc;
use cwtools_parser::parser::parse_string;
use futures_util::FutureExt;
use futures_util::stream::StreamExt;
use parking_lot::Mutex;
use tower_lsp::LanguageServer;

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
            .add_paths(["dummy.txt"]);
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

/// #1718: a running scan may have read the map already, so the change waits for the next batch.
#[tokio::test(flavor = "multi_thread")]
async fn watched_batch_keeps_a_province_map_changed_during_a_scan() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    let table = cwtools_string_table::string_table::StringTable::new();
    let rules = cwtools_parser::parser::parse_string(
        r#"enums = { complex_enum[provinces] = {
            path = "game/map/strategicregions"
            name = { provinces = { enum_name } }
        } }"#,
        &table,
    );
    let ruleset = cwtools_rules::rules_converter::ast_to_ruleset(&rules, &table);
    backend.state.rules.write().ruleset = Some(Arc::new(ruleset));
    {
        let mut config = backend.state.config.write();
        config.language = "hoi4".to_string();
        config.workspace_uri = Some(ws_uri.into());
    }
    let map = tmp.path().join("map/definition.csv");
    std::fs::create_dir_all(map.parent().unwrap()).unwrap();
    std::fs::write(&map, "1;0;0;0;land\n").unwrap();
    let uri = Url::from_file_path(&map).unwrap().to_string();
    *backend.state.province_map_stamp.lock() = Some(0);
    backend.state.scan_in_progress.store(true, Ordering::SeqCst);

    backend
        .process_watched_batch(std::collections::HashSet::from([uri.clone()]), vec![])
        .await;

    assert!(backend.state.watched_pending.lock().contains(&uri));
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
            .add_paths(["dummy.txt"]);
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
            .add_paths(["dummy.txt"]);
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
        assert_eq!(index.paths().collect::<Vec<_>>(), ["gfx/Base.dds"]);
        assert!(
            index.is_workspace_claimed("gfx/Base.dds"),
            "the create must claim the lower-only path, not just leave the key"
        );
    }
    assert_eq!(revision(), revision_before, "no new key, no revision bump");

    std::fs::remove_file(&texture).unwrap();
    backend
        .process_watched_batch(Default::default(), vec![uri])
        .await;
    let index = &backend.state.info_service.read().type_index.file_index;
    assert_eq!(
        index.paths().collect::<Vec<_>>(),
        ["gfx/base.dds"],
        "the base game keeps the path visible"
    );
    assert!(!index.is_workspace_owned("gfx/base.dds"));
}

/// What a base game file defines counts only while the mod has no file of the same path, so a
/// full scan follows when that one comes or goes, but not when its text changes (#2047).
#[tokio::test(flavor = "multi_thread")]
async fn a_replacing_file_that_comes_or_goes_takes_a_full_scan() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
    let backend = backend_with_ignore(vec![], Some(&ws_uri));
    std::fs::create_dir_all(tmp.path().join("common")).unwrap();
    std::fs::write(tmp.path().join("common/replacing.txt"), "").unwrap();
    std::fs::write(tmp.path().join("common/own.txt"), "").unwrap();
    {
        let mut info = backend.state.info_service.write();
        let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
        file_index.claim_workspace("common/replacing.txt");
        file_index.claim_workspace("common/own.txt");
        file_index.add_paths(["common/replacing.txt", "common/later.txt"]);
    }
    let takes_full_scan = async |changed: &[&str], deleted: &[&str]| {
        let uris = |rels: &[&str]| -> Vec<String> {
            rels.iter().map(|rel| file_uri(tmp.path(), rel)).collect()
        };
        let before = Some((1, 1));
        *backend.state.last_scan_fingerprint.lock() = before;
        backend
            .process_watched_batch(uris(changed).into_iter().collect(), uris(deleted))
            .await;
        *backend.state.last_scan_fingerprint.lock() != before
    };

    assert!(!takes_full_scan(&["common/replacing.txt", "common/own.txt"], &[]).await);
    std::fs::write(tmp.path().join("common/later.txt"), "").unwrap();
    assert!(takes_full_scan(&["common/later.txt"], &[]).await);

    std::fs::remove_file(tmp.path().join("common/own.txt")).unwrap();
    assert!(!takes_full_scan(&[], &["common/own.txt"]).await);
    std::fs::remove_file(tmp.path().join("common/replacing.txt")).unwrap();
    assert!(takes_full_scan(&[], &["common/replacing.txt"]).await);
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

/// The #1067 acceptance through the script delete path: a filepath reference to a base-game
/// file stays clean when the workspace's `.gfx` that replaced it is deleted.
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
    let shown = shown_after(&mut socket, &doc_uri, async {
        backend
            .process_watched_batch(Default::default(), vec![script_uri])
            .await;
        backend.revalidate_open_dependents("", 0, None).await;
    })
    .await;
    assert!(
        !shown
            .iter()
            .any(|d| matches!(d.code, Some(NumberOrString::String(ref c)) if c == "CW113")),
        "the base game still provides the file, so the reference must stay clean: {shown:?}",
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
            .add_paths(["dummy.txt"]);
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
            .add_paths(["dummy.txt"]);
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
    let validations = backend.state.next_debounce_id.load(Ordering::Relaxed);
    backend
        .process_watched_batch(changes.clone(), Vec::new())
        .await;
    assert_eq!(
        backend.state.next_debounce_id.load(Ordering::Relaxed),
        validations,
        "the open script is checked as the editor has it"
    );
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

/// A server after its workspace scan, with two types whose instances name each other. A `thing`
/// also has to be used somewhere.
async fn scanned_backend(workspace: &std::path::Path) -> (Backend, tower_lsp::ClientSocket) {
    let workspace_uri = crate::paths::path_to_uri(workspace);
    let (backend, socket) = handshaken_backend_with_workspace(&workspace_uri).await;
    let rules = r#"
        types = {
            type[item] = { path = "game/common/items" }
            type[thing] = { path = "game/common/things" should_be_used = yes }
        }
        item = { uses = <item> }
        thing = { uses = <thing> }
    "#;
    let rules = parse_string(rules, &backend.state.string_table);
    backend.state.rules.write().ruleset = Some(Arc::new(
        cwtools_rules::rules_converter::ast_to_ruleset(&rules, &backend.state.string_table),
    ));
    Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
    backend.state.index_ready.store(true, Ordering::Relaxed);
    (backend, socket)
}

fn write_file(workspace: &std::path::Path, rel: &str, text: &str) -> String {
    let path = workspace.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    crate::paths::path_to_uri(&path)
}

/// Every report that `step` publishes, in order, as its codes.
async fn published_during(
    socket: &mut tower_lsp::ClientSocket,
    step: impl Future<Output = ()>,
) -> Vec<(String, Vec<String>)> {
    let mut shown = Vec::new();
    let mut keep = |message: tower_lsp::jsonrpc::Request| {
        if message.method() == "textDocument/publishDiagnostics" {
            let params: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
            let codes = params
                .diagnostics
                .into_iter()
                .filter_map(|d| match d.code? {
                    NumberOrString::String(code) => Some(code),
                    NumberOrString::Number(_) => None,
                });
            shown.push((params.uri.to_string(), codes.collect()));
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
    shown
}

/// As after a `git pull`: new files that use each other. Whichever the batch takes first, what
/// it needs from the others has to be known, or it shows a false error until the next scan.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_that_arrive_together_know_each_other() {
    let workspace = tempfile::tempdir().unwrap();
    let (backend, mut socket) = scanned_backend(workspace.path()).await;
    let open = crate::paths::path_to_uri(&workspace.path().join("common/items/open.txt"));
    open_stale_publication_doc(&backend, &open, "item_open = { uses = item_a }");
    let cancel = CancelFlag::default();
    let opened = crate::ValidateTrigger::DidOpen;
    let opening = backend.debounced_validate(open.clone(), 1, 0, opened, &cancel);
    let shown = published_during(&mut socket, opening).await;
    assert_eq!(shown.last().unwrap().1, ["CW500"], "item_a does not exist");

    let files = [
        ("common/items/a.txt", "item_a = { uses = item_b }"),
        ("common/items/b.txt", "item_b = { uses = item_a }"),
        ("common/things/a.txt", "thing_a = { uses = thing_b }"),
        ("common/things/b.txt", "thing_b = { uses = thing_a }"),
        (
            "localisation/a_l_english.yml",
            "\u{feff}l_english:\n a_key: \"see $b_key$\"\n",
        ),
        (
            "localisation/b_l_english.yml",
            "\u{feff}l_english:\n b_key: \"see $a_key$\"\n",
        ),
    ];
    let changes: HashSet<String> = files
        .into_iter()
        .map(|(rel, text)| write_file(workspace.path(), rel, text))
        .collect();
    let batch = backend.process_watched_batch(changes.clone(), Vec::new());
    let mut shown = published_during(&mut socket, batch).await;

    shown.sort();
    let mut expected: Vec<_> = changes.into_iter().map(|uri| (uri, Vec::new())).collect();
    expected.push((open, Vec::new()));
    expected.sort();
    assert_eq!(shown, expected, "every file has one report without errors");
}
