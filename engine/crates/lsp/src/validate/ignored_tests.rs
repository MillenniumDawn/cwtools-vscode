use super::test_support::*;
use super::*;
use std::sync::Arc;

use crate::state::ParsedDoc;
use cwtools_parser::parser::parse_string;
use cwtools_string_table::string_table::StringTable;
use tower_lsp::LanguageServer;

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
        crate::validate::collect_doc_tokens(&parsed, &backend.state.string_table, &[]),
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
        collect_doc_tokens(&parsed, &backend.state.string_table, &[]),
    );
    backend.state.doc_tokens.write().insert(
        kept_uri.clone(),
        collect_doc_tokens(&parsed, &backend.state.string_table, &[]),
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
        collect_doc_tokens(&kept_parsed, &backend.state.string_table, &[]),
    );
    backend.state.doc_tokens.write().insert(
        ignored_uri.clone(),
        collect_doc_tokens(&ignored_parsed, &backend.state.string_table, &[]),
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
