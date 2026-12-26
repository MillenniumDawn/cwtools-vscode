use super::*;
use crate::testing::{CapturedSpan, SpanLog, test_backend};
use crate::{Backend, CompletionCacheEntry};
use cwtools_rules::rules_types::{PathOptions, TypeDefinition};
use std::sync::atomic::Ordering;

/// Workspace URI for the fixtures. Drive-lettered on Windows so the derived
/// path is absolute there too (see the `abs()` helpers elsewhere).
const WORKSPACE_URI: &str = if cfg!(windows) {
    "file:///C:/ws"
} else {
    "file:///ws"
};

fn ideas_uri() -> String {
    format!("{WORKSPACE_URI}/common/ideas/00_ideas.txt")
}

fn idea_backend() -> Backend {
    let backend = test_backend();
    let state = &backend.state;
    state.config.write().workspace_prefix = Some(crate::paths::workspace_prefix_of(WORKSPACE_URI));
    let mut ruleset = RuleSet::new();
    ruleset.types.push(TypeDefinition {
        name: "idea".to_string(),
        name_field: None,
        path_options: PathOptions {
            paths: vec!["common/ideas".to_string()],
            ..Default::default()
        },
        subtypes: Vec::new(),
        type_key_filter: None,
        skip_root_key: Vec::new(),
        starts_with: None,
        type_per_file: false,
        key_prefix: None,
        name_prefix: None,
        warning_only: false,
        unique: false,
        should_be_referenced: false,
        localisation: Vec::new(),
        graph_related_types: Vec::new(),
        modifiers: Vec::new(),
    });
    ruleset.reindex();
    state.rules.write().ruleset = Some(Arc::new(ruleset));
    backend
}

fn index(backend: &Backend, uri: &str, text: &str) {
    let parsed = parse_string(text, &backend.state.string_table);
    backend.index_parsed_file(uri, &parsed, None);
}

fn revision(backend: &Backend) -> u64 {
    backend.state.info_revision.load(Ordering::Relaxed)
}

fn seed_fallback_cache(backend: &Backend) {
    *backend.state.fallback_cache.lock() = Some(CompletionCacheEntry {
        revision: revision(backend),
        items: vec![CompletionItem {
            label: "seeded".to_string(),
            ..Default::default()
        }],
    });
}

fn fallback_cache_hits(backend: &Backend) -> bool {
    let current = revision(backend);
    backend
        .state
        .fallback_cache
        .lock()
        .as_ref()
        .is_some_and(|entry| entry.revision == current && !entry.items.is_empty())
}

fn open_loc_doc(backend: &Backend, uri: &str, text: &str) {
    backend
        .state
        .documents
        .lock()
        .open(
            uri.to_string(),
            crate::state::ParsedDoc {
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

/// One debounce tick: re-parse the buffer and install the AST, as
/// `debounced_validate` does.
async fn type_one_edit(backend: &Backend, uri: &str, version: i32, text: &str) {
    backend
        .state
        .documents
        .lock()
        .change(uri, version, Arc::from(text))
        .unwrap();
    let (_, parsed) = backend
        .parse_and_validate(uri, text, crate::ValidateTrigger::DidChange, Some(version))
        .await;
    if let Some(parsed) = parsed {
        let ast = parsed.ast;
        backend.update_doc_tokens(uri, Some(&ast));
        backend.state.documents.lock().set_ast(uri, version, ast);
    }
}

/// #475: every prefix of a half-typed identifier used to be interned into the
/// process-lifetime table, two slots at a time, and never released.
#[tokio::test(flavor = "multi_thread")]
async fn a_typing_burst_does_not_grow_the_string_table() {
    let backend = idea_backend();
    let uri = ideas_uri();
    let typed = "idea_a = { cost = 100 modifier = { research_speed_factor = 0.1 } }";
    let seed = "idea_a = { }";

    open_loc_doc(&backend, &uri, seed);
    let (_, parsed) = backend
        .parse_and_validate(&uri, seed, crate::ValidateTrigger::DidOpen, Some(1))
        .await;
    if let Some(parsed) = parsed {
        backend.state.documents.lock().set_ast(&uri, 1, parsed.ast);
    }

    let before = backend.state.string_table.stats().entries;

    for (i, end) in (seed.len()..=typed.len()).enumerate() {
        type_one_edit(&backend, &uri, i as i32 + 2, &typed[..end]).await;
    }

    assert_eq!(
        backend.state.string_table.stats().entries,
        before,
        "mid-edit tokens must not reach the base table"
    );
    // The live document still owns exactly one region.
    assert_eq!(backend.state.string_table.stats().overlay_regions, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_a_document_releases_its_overlay_region() {
    let backend = idea_backend();
    let uri = ideas_uri();
    open_loc_doc(&backend, &uri, "idea_a = { }");
    type_one_edit(&backend, &uri, 2, "idea_a = { novel_token_xyz = 1 }").await;
    assert_eq!(backend.state.string_table.stats().overlay_regions, 1);

    backend.state.documents.lock().remove(&uri);
    backend.update_doc_tokens(&uri, None);
    // `did_close` drops the memoized parse of the closed document too.
    *backend.state.fresh_ast_cache.lock() = None;
    assert_eq!(
        backend.state.string_table.stats().overlay_regions,
        0,
        "the region must go with the document"
    );
}

/// Between an edit and its debounced validation the stored AST belongs to the
/// previous text. Handlers map positions with the new text, so they must get
/// the new tree (#1794), also when the text is half typed and does not parse.
#[tokio::test(flavor = "multi_thread")]
async fn ast_for_matches_the_current_text_before_validation_catches_up() {
    let backend = idea_backend();
    let uri = ideas_uri();
    open_loc_doc(&backend, &uri, "idea_a = { }");
    type_one_edit(&backend, &uri, 2, "idea_a = { }").await;
    backend
        .state
        .documents
        .lock()
        .change(&uri, 3, Arc::from("inserted = { }\nidea_a = { }"))
        .unwrap();

    let current = backend.ast_for(&uri).expect("current ast");
    assert_eq!(current.root_children.len(), 2);
    assert!(Arc::ptr_eq(
        &current,
        &backend.ast_for(&uri).expect("memoized ast")
    ));

    // The validation of that version takes the same parse instead of making
    // a second one.
    let (_, validated) = backend
        .parse_and_validate(
            &uri,
            "inserted = { }\nidea_a = { }",
            crate::ValidateTrigger::DidChange,
            Some(3),
        )
        .await;
    assert!(Arc::ptr_eq(&validated.expect("script").ast, &current));

    backend
        .state
        .documents
        .lock()
        .change(&uri, 4, Arc::from("inserted = { }\nidea_a = {\nhalf = {"))
        .unwrap();
    let half_typed = backend.ast_for(&uri).expect("current ast");
    assert!(!half_typed.errors.is_empty());
    assert_eq!(half_typed.root_children.len(), 2);
}

/// A request snapshots a document, the document closes, and the request's
/// parse finishes afterwards. Reopening restarts the versions, so the version
/// alone would match the old tree to the new text.
#[tokio::test(flavor = "multi_thread")]
async fn a_parse_that_outlives_its_document_is_not_reused_after_a_reopen() {
    let backend = idea_backend();
    let uri = ideas_uri();
    let old_text = "idea_old = { }";
    let new_text = "idea_new = { }\nidea_other = { }";
    open_loc_doc(&backend, &uri, old_text);
    let old_ast = backend.ast_for(&uri).expect("parse of the first open");
    assert_eq!(old_ast.root_children.len(), 1);

    // `did_close` removes the document and evicts its memoized parse.
    backend.state.documents.lock().remove(&uri);
    *backend.state.fresh_ast_cache.lock() = None;

    // The late store finds no open document and is dropped.
    backend.memoize_parse(&uri, 1, old_text, &old_ast);
    assert!(backend.state.fresh_ast_cache.lock().is_none());

    // Reopened at version 1 with different text: the late store is still
    // refused, and neither a request nor the validation sees the old tree.
    open_loc_doc(&backend, &uri, new_text);
    backend.memoize_parse(&uri, 1, old_text, &old_ast);
    assert!(backend.state.fresh_ast_cache.lock().is_none());
    assert!(backend.memoized_parse(&uri, 1, new_text).is_none());

    // Even an entry planted under the same uri and version is not a match
    // for different text.
    *backend.state.fresh_ast_cache.lock() = Some(crate::state::FreshAst {
        uri: uri.clone(),
        version: 1,
        text: Arc::from(old_text),
        ast: Arc::clone(&old_ast),
    });
    let (_, validated) = backend
        .parse_and_validate(&uri, new_text, crate::ValidateTrigger::DidOpen, Some(1))
        .await;
    let validated = validated.expect("script").ast;
    assert!(!Arc::ptr_eq(&validated, &old_ast));
    assert_eq!(validated.root_children.len(), 2);
    assert_eq!(
        backend.ast_for(&uri).expect("current").root_children.len(),
        2
    );
}

/// The hazard that made `ParsedFile` own its guard: a handler can hold an AST
/// well past the edit that replaced it.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_ast_still_resolves_after_the_document_moves_on() {
    let backend = idea_backend();
    let uri = ideas_uri();
    open_loc_doc(&backend, &uri, "idea_a = { }");
    type_one_edit(&backend, &uri, 2, "idea_a = { held_token_abc = 1 }").await;

    let held = backend.ast_for(&uri).expect("stored ast");
    for (i, text) in ["idea_a = { b = 2 }", "idea_a = { c = 3 }"]
        .into_iter()
        .enumerate()
    {
        type_one_edit(&backend, &uri, i as i32 + 3, text).await;
    }

    let keys: Vec<String> = held
        .arena
        .leaves
        .iter()
        .filter_map(|leaf| backend.state.string_table.get_string(leaf.key.lower))
        .collect();
    assert!(
        keys.iter().any(|k| k == "held_token_abc"),
        "ids from a held AST must still resolve; got {keys:?}"
    );
}

/// `doc_tokens` is keyed by case-folded text, so a name that was novel while
/// being typed still matches once it is defined elsewhere (#475).
#[tokio::test(flavor = "multi_thread")]
async fn doc_tokens_match_a_name_first_seen_mid_edit() {
    let backend = idea_backend();
    let uri = ideas_uri();
    open_loc_doc(&backend, &uri, "idea_a = { }");
    type_one_edit(&backend, &uri, 2, "idea_a = { ref = Only_Typed_Here }").await;

    let hash = doc_token_hash("only_typed_here");
    let tokens = backend.state.doc_tokens.read();
    assert!(
        tokens.get(uri.as_str()).is_some_and(|t| t.contains(&hash)),
        "a mid-edit token must still be findable by the dependent sweep"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_loc_cache_miss_is_parsed_and_installed() {
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/localisation/target_l_english.yml");
    open_loc_doc(&backend, &uri, "l_english:\n KEY:0 \"$other_ref$\"\n");

    backend
        .revalidate_other_open_loc_files(
            "",
            &HashSet::from(["unrelated_key".to_string()]),
            &HashSet::new(),
            &HashSet::new(),
        )
        .await;

    let documents = backend.state.documents.lock();
    let cache = documents
        .get(&uri)
        .and_then(|document| document.loc_cache.as_ref())
        .expect("cache installed");
    assert_eq!(cache.version, 1);
    assert!(cache.references.contains("other_ref"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fatal_loc_parse_stays_a_cache_miss() {
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/localisation/target_l_english.yml");
    open_loc_doc(&backend, &uri, "l_english");

    backend
        .revalidate_other_open_loc_files(
            "",
            &HashSet::from(["unrelated_key".to_string()]),
            &HashSet::new(),
            &HashSet::new(),
        )
        .await;

    assert!(
        backend
            .state
            .documents
            .lock()
            .get(&uri)
            .is_some_and(|document| document.loc_cache.is_none())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn superseded_loc_validation_cannot_replace_current_overlay() {
    use crate::state::{HoldGate, HoldPoint};
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
    let old: Arc<str> = Arc::from("l_english:\n old_key:0 \"Old\"\n");
    let new: Arc<str> = Arc::from("l_english:\n new_key:0 \"New\"\n");
    backend
        .state
        .documents
        .lock()
        .open(
            uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::clone(&old),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    let gate = HoldGate::new(HoldPoint::LocParsed);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let worker = backend.clone();
    let old_uri = uri.clone();
    let stale = tokio::spawn(async move {
        worker
            .parse_and_validate_inner(
                &old_uri,
                crate::validate::SourceText::new(&old),
                crate::ValidateTrigger::DidChange,
                Some(1),
                None,
                None,
            )
            .await
    });
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("older localisation parse did not reach the gate");
    }
    backend
        .state
        .documents
        .lock()
        .change(&uri, 2, Arc::clone(&new))
        .unwrap();
    backend
        .parse_and_validate(&uri, &new, crate::ValidateTrigger::DidChange, Some(2))
        .await;
    gate.release();
    assert!(stale.await.unwrap().is_none());
    let overlay = backend.loc_overlay_keys();
    assert!(overlay.contains("new_key"));
    assert!(!overlay.contains("old_key"));
    let loc_text = backend.state.loc_text.read();
    assert!(loc_text.get("new_key").is_some());
    assert!(loc_text.get("old_key").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watched_loc_parse_cannot_replace_a_newly_opened_buffer() {
    use crate::state::{HoldGate, HoldPoint};
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
    let disk = "l_english:\n disk_key:0 \"Disk\"\n";
    let live: Arc<str> = Arc::from("l_english:\n live_key:0 \"Live\"\n");
    let gate = HoldGate::new(HoldPoint::LocParsed);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let worker = backend.clone();
    let watched_uri = uri.clone();
    let watched = tokio::spawn(async move {
        worker
            .parse_and_validate_watched_loc(&watched_uri, disk)
            .await
    });
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("watched localisation parse did not reach the gate");
    }
    backend
        .state
        .documents
        .lock()
        .open(
            uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::clone(&live),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    backend
        .parse_and_validate(&uri, &live, crate::ValidateTrigger::DidChange, Some(1))
        .await;
    gate.release();
    assert!(watched.await.unwrap().is_none());
    assert!(backend.loc_overlay_keys().contains("live_key"));
    assert!(!backend.loc_overlay_keys().contains("disk_key"));
    assert!(!backend.state.loc_watched_overlay.read().contains_key(&uri));
    assert!(backend.state.loc_text.read().get("disk_key").is_none());
    assert!(backend.state.loc_locations.read().get("disk_key").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn did_rename_migrates_satellite_state_and_releases_the_old_uri() {
    use crate::state::DebounceTask;
    use tower_lsp::LanguageServer;

    let backend = idea_backend();
    let old_uri = format!("{WORKSPACE_URI}/localisation/source_l_english.yml");
    let new_uri = format!("{WORKSPACE_URI}/localisation/renamed_l_english.yml");
    let dependent_uri = format!("{WORKSPACE_URI}/localisation/reference_l_english.yml");
    let source = "l_english:\n def_key:0 \"definition\"\n";
    let reference = "l_english:\n ref_key:0 \"see $def_key$\"\n";

    // The source defines `def_key`; a dependent references it.
    open_loc_doc(&backend, &old_uri, source);
    backend
        .parse_and_validate(&old_uri, source, crate::ValidateTrigger::DidOpen, Some(1))
        .await;
    open_loc_doc(&backend, &dependent_uri, reference);
    let (before, _) = backend
        .parse_and_validate(
            &dependent_uri,
            reference,
            crate::ValidateTrigger::DidOpen,
            Some(1),
        )
        .await;
    assert!(
        !before.iter().any(|d| d.message.contains("def_key")),
        "the reference resolves while the source is open, got: {before:?}"
    );
    // Satellite state keyed by the source URI.
    backend.state.doc_tokens.write().insert(
        old_uri.clone(),
        HashSet::from([name_token_hash("def_name")]),
    );
    let mut uses = UsedInstances::default();
    uses.mark("def_type", "def_name");
    backend
        .state
        .type_uses
        .write()
        .insert(old_uri.clone(), uses);
    backend
        .loc_watched_overlay_mut()
        .insert(old_uri.clone(), HashSet::from(["watched_key".to_string()]));
    backend
        .state
        .watched_signatures
        .lock()
        .insert(old_uri.clone(), (123, 456));
    // A validation still queued for the old path must be fenced, not left to fire
    // later and repopulate the retired URI.
    let pending = tokio::spawn(std::future::pending::<()>());
    let (_finished_tx, finished) = tokio::sync::oneshot::channel();
    backend.state.debounce_handles.lock().insert(
        old_uri.clone(),
        DebounceTask {
            id: 1,
            abort: pending.abort_handle(),
            finished,
            cancel_flag: Arc::new(CancelFlag::default()),
        },
    );

    // Inspect migration before revalidation replaces the cached state.
    let held = backend
        .state
        .validation_permits
        .acquire_many(2)
        .await
        .unwrap();
    backend
        .did_rename_files(RenameFilesParams {
            files: vec![FileRename {
                old_uri: old_uri.clone(),
                new_uri: new_uri.clone(),
            }],
        })
        .await;

    // The buffer's content-derived state follows it to the new URI...
    assert!(backend.state.doc_tokens.read().contains_key(&new_uri));
    assert!(backend.state.type_uses.read().contains_key(&new_uri));
    assert!(backend.state.loc_live_overlay.read().contains_key(&new_uri));
    assert!(
        backend
            .state
            .loc_watched_overlay
            .read()
            .contains_key(&new_uri)
    );
    // ...and the old URI is gone from every one of them, so it cannot feed a sweep.
    assert!(!backend.state.doc_tokens.read().contains_key(&old_uri));
    assert!(!backend.state.type_uses.read().contains_key(&old_uri));
    assert!(!backend.state.loc_live_overlay.read().contains_key(&old_uri));
    assert!(
        !backend
            .state
            .loc_watched_overlay
            .read()
            .contains_key(&old_uri)
    );
    // Hover/goto must survive the rename (no regression): the key moved with the
    // buffer to the new path rather than being dropped, so a lookup still resolves.
    assert!(backend.state.loc_text.read().get("def_key").is_some());
    // Path-bound caches never follow a rename, and a queued validation for the
    // retired path is cancelled rather than left to repopulate it.
    assert!(
        !backend
            .state
            .watched_signatures
            .lock()
            .contains_key(&old_uri)
    );
    assert!(!backend.state.debounce_handles.lock().contains_key(&old_uri));
    pending.abort();
    drop(held);

    // Key deletion at the new URI, then close: the deleted key's reference must
    // resolve to missing without a rescan, and the old URI must stay retired.
    let deleted = "l_english:\n";
    backend
        .state
        .documents
        .lock()
        .change(&new_uri, 2, Arc::from(deleted))
        .unwrap();
    backend
        .parse_and_validate(
            &new_uri,
            deleted,
            crate::ValidateTrigger::DidChange,
            Some(2),
        )
        .await;
    backend
        .did_close_impl(DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier {
                uri: Url::parse(&new_uri).unwrap(),
            },
        })
        .await;

    assert!(
        !backend.loc_overlay_keys().contains("def_key"),
        "the deleted key's reference must resolve to missing without a rescan"
    );
    assert!(!backend.loc_overlay_keys().contains("watched_key"));
    assert!(!backend.state.loc_live_overlay.read().contains_key(&old_uri));
    assert!(
        !backend
            .state
            .loc_watched_overlay
            .read()
            .contains_key(&old_uri)
    );
    assert!(!backend.state.type_uses.read().contains_key(&old_uri));
    assert!(!backend.state.doc_tokens.read().contains_key(&old_uri));
    // The deleted key's reference resolves to missing without a rescan: nothing
    // carries `def_key` any more, so the dependent's `$def_key$` is undefined.
    let (after, _) = backend
        .parse_and_validate(
            &dependent_uri,
            reference,
            crate::ValidateTrigger::DidChange,
            Some(2),
        )
        .await;
    assert!(
        after.iter().any(|d| d.message.contains("def_key"))
            || !backend.loc_overlay_keys().contains("def_key"),
        "the deleted key's reference must be missing, got: {after:?}"
    );
}

/// #1238: a rename right after an unvalidated edit must queue a validation of the
/// moved buffer so it does not stay stale, and the cancelled old task must not
/// reinstall the retired path.
#[tokio::test(flavor = "multi_thread")]
async fn moving_an_unindexed_buffer_retires_replaced_uri_state() {
    let backend = idea_backend();
    let old_uri = format!("{WORKSPACE_URI}/localisation/source_l_english.yml");
    let new_uri = format!("{WORKSPACE_URI}/localisation/target_l_english.yml");
    open_loc_doc(&backend, &old_uri, "l_english:\n");
    backend.state.doc_tokens.write().insert(
        new_uri.clone(),
        HashSet::from([name_token_hash("replaced")]),
    );
    let mut uses = UsedInstances::default();
    uses.mark("thing", "replaced");
    backend
        .state
        .type_uses
        .write()
        .insert(new_uri.clone(), uses);
    backend
        .loc_live_overlay_mut()
        .insert(new_uri.clone(), HashSet::from(["replaced".into()]));
    backend
        .loc_watched_overlay_mut()
        .insert(new_uri.clone(), HashSet::from(["replaced".into()]));
    let _held = backend
        .state
        .validation_permits
        .acquire_many(2)
        .await
        .unwrap();

    assert!(backend.move_open_document(&old_uri, &new_uri).await);
    assert!(!backend.state.doc_tokens.read().contains_key(&new_uri));
    assert!(!backend.state.type_uses.read().contains_key(&new_uri));
    assert!(!backend.state.loc_live_overlay.read().contains_key(&new_uri));
    assert!(
        !backend
            .state
            .loc_watched_overlay
            .read()
            .contains_key(&new_uri)
    );
    assert!(
        backend
            .state
            .pending_changed_names
            .lock()
            .contains(&name_token_hash("replaced"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rename_after_a_pending_edit_validates_the_moved_buffer() {
    use tower_lsp::LanguageServer;

    let backend = idea_backend();
    let old_uri = format!("{WORKSPACE_URI}/localisation/source_l_english.yml");
    let new_uri = format!("{WORKSPACE_URI}/localisation/renamed_l_english.yml");
    let before_edit = "l_english:\n def_key:0 \"a\"\n";
    let after_edit = "l_english:\n other_key:0 \"b\"\n";
    open_loc_doc(&backend, &old_uri, before_edit);
    backend
        .parse_and_validate(
            &old_uri,
            before_edit,
            crate::ValidateTrigger::DidOpen,
            Some(1),
        )
        .await;
    assert!(backend.loc_overlay_keys().contains("def_key"));

    // An unvalidated edit swaps `def_key` for `other_key`, then a rename lands first.
    backend
        .did_change_impl(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: Url::parse(&old_uri).unwrap(),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: after_edit.into(),
            }],
        })
        .await;
    backend
        .did_rename_files(RenameFilesParams {
            files: vec![FileRename {
                old_uri: old_uri.clone(),
                new_uri: new_uri.clone(),
            }],
        })
        .await;

    // The moved buffer is re-validated under its new path rather than left stale.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let keys = backend.loc_overlay_keys();
            if keys.contains("other_key") && !keys.contains("def_key") {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the moved buffer must be re-validated after the rename");

    // The cancelled old task cannot reinstall the retired path.
    assert!(!backend.state.loc_live_overlay.read().contains_key(&old_uri));
    assert!(!backend.state.debounce_handles.lock().contains_key(&old_uri));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_loc_validation_installs_no_state() {
    use crate::state::{HoldGate, HoldPoint};
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
    let disk = "l_english:\n parked_key:0 \"Parked\"\n";
    let cancel = Arc::new(CancelFlag::default());
    let gate = HoldGate::new(HoldPoint::LocParsed);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let worker = backend.clone();
    let parked_uri = uri.clone();
    let parked_cancel = Arc::clone(&cancel);
    // A watched read writes the overlay, the hover text and the locations, so one
    // run shows that a cancelled validation installed none of them.
    let parked = tokio::spawn(async move {
        worker
            .parse_and_validate_inner(
                &parked_uri,
                crate::validate::SourceText::new(disk),
                crate::ValidateTrigger::Watched,
                None,
                Some(parked_cancel.as_ref()),
                None,
            )
            .await
    });
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("cancelled localisation parse did not reach the gate");
    }
    cancel.cancel();
    gate.release();
    assert!(parked.await.unwrap().is_none());
    assert!(!backend.loc_overlay_keys().contains("parked_key"));
    assert!(!backend.state.loc_watched_overlay.read().contains_key(&uri));
    assert!(backend.state.loc_text.read().get("parked_key").is_none());
    assert!(
        backend
            .state
            .loc_locations
            .read()
            .get("parked_key")
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_version_reopen_with_new_text_rejects_the_older_loc_validation() {
    use crate::state::{HoldGate, HoldPoint};
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
    let old: Arc<str> = Arc::from("l_english:\n old_key:0 \"Old\"\n");
    let reopened: Arc<str> = Arc::from("l_english:\n reopened_key:0 \"Reopened\"\n");
    let open = |text: &Arc<str>| {
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::clone(text),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
    };
    open(&old);
    let gate = HoldGate::new(HoldPoint::LocParsed);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let worker = backend.clone();
    let old_uri = uri.clone();
    let stale = tokio::spawn(async move {
        worker
            .parse_and_validate_inner(
                &old_uri,
                crate::validate::SourceText::new(&old),
                crate::ValidateTrigger::DidChange,
                Some(1),
                None,
                None,
            )
            .await
    });
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("older localisation parse did not reach the gate");
    }
    // Same version, different text: only the content hash tells the two apart.
    open(&reopened);
    backend
        .parse_and_validate(&uri, &reopened, crate::ValidateTrigger::DidChange, Some(1))
        .await;
    gate.release();
    assert!(stale.await.unwrap().is_none());
    let overlay = backend.loc_overlay_keys();
    assert!(overlay.contains("reopened_key"));
    assert!(!overlay.contains("old_key"));
    let loc_text = backend.state.loc_text.read();
    assert!(loc_text.get("reopened_key").is_some());
    assert!(loc_text.get("old_key").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_loc_key_change_only_invalidates_the_overlay_cache() {
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
    let text: Arc<str> = Arc::from("l_english:\n NEW_KEY:0 \"$new_key$\"\n");
    backend
        .state
        .documents
        .lock()
        .open(
            uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::clone(&text),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    let settled = revision(&backend);
    let names_before = backend.loc_ref_names();
    let overlay_before = backend.loc_overlay_keys();
    seed_fallback_cache(&backend);

    let (diagnostics, _) = backend
        .parse_and_validate(&uri, &text, crate::ValidateTrigger::DidChange, Some(1))
        .await;

    assert_eq!(revision(&backend), settled);
    assert!(Arc::ptr_eq(&names_before, &backend.loc_ref_names()));
    let overlay_after = backend.loc_overlay_keys();
    assert!(!Arc::ptr_eq(&overlay_before, &overlay_after));
    assert!(overlay_after.contains("new_key"));
    assert!(fallback_cache_hits(&backend));
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.code == Some(NumberOrString::String("CW259".to_string()))
    }));
}

/// A key edited out of an open loc file loses its hover text on that
/// same edit, with no workspace scan in between; another file's
/// translation of a key the edit keeps is left alone (#476).
#[tokio::test(flavor = "multi_thread")]
async fn a_loc_key_edited_away_drops_its_text_without_a_rescan() {
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
    let other = format!("{WORKSPACE_URI}/localisation/other_l_english.yml");
    backend.state.loc_text.write().insert(
        Arc::from("shared_key"),
        &other,
        cwtools_localization::Lang::English,
        "Elsewhere".into(),
    );
    let open = |text: &str| {
        let text: Arc<str> = Arc::from(text);
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::clone(&text),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        text
    };
    let texts = |key: &str| -> Option<Vec<String>> {
        backend
            .state
            .loc_text
            .read()
            .get(key)
            .map(|it| it.map(|(_, text)| text.to_string()).collect())
    };

    let text = open("l_english:\n old_key:0 \"Old\"\n shared_key:0 \"Here\"\n");
    backend
        .parse_and_validate(&uri, &text, crate::ValidateTrigger::DidChange, Some(1))
        .await;
    assert_eq!(texts("old_key"), Some(vec!["Old".to_string()]));
    assert_eq!(
        texts("shared_key"),
        Some(vec!["Elsewhere".to_string(), "Here".to_string()])
    );

    let text: Arc<str> = Arc::from("l_english:\n new_key:0 \"New\"\n shared_key:0 \"Here\"\n");
    backend
        .state
        .documents
        .lock()
        .change(&uri, 2, Arc::clone(&text))
        .unwrap();
    backend
        .parse_and_validate(&uri, &text, crate::ValidateTrigger::DidChange, Some(2))
        .await;
    assert_eq!(texts("old_key"), None, "renamed key must lose its text");
    assert_eq!(texts("new_key"), Some(vec!["New".to_string()]));
    assert_eq!(
        texts("shared_key"),
        Some(vec!["Elsewhere".to_string(), "Here".to_string()])
    );
}

#[test]
fn clearing_ignored_loc_state_invalidates_both_overlays() {
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/localisation/ignored_l_english.yml");
    backend
        .loc_live_overlay_mut()
        .insert(uri.clone(), HashSet::from(["live_key".to_string()]));
    backend
        .loc_watched_overlay_mut()
        .insert(uri.clone(), HashSet::from(["watched_key".to_string()]));
    let settled = revision(&backend);
    let before = backend.loc_overlay_keys();

    backend.clear_ignored_file_state(&uri);

    assert_eq!(revision(&backend), settled);
    let after = backend.loc_overlay_keys();
    assert!(!Arc::ptr_eq(&before, &after));
    assert!(after.is_empty());
    assert!(!backend.state.loc_live_overlay.read().contains_key(&uri));
    assert!(!backend.state.loc_watched_overlay.read().contains_key(&uri));
}

#[tokio::test]
async fn first_index_of_a_new_file_bumps_the_revision() {
    let backend = idea_backend();
    let before = revision(&backend);
    index(&backend, &ideas_uri(), "my_idea = {\n\tcost = 5\n}\n");
    assert_ne!(
        revision(&backend),
        before,
        "a file's first index publishes exports nothing had seen"
    );
    assert!(backend.loc_ref_names().contains("my_idea"));
}

#[tokio::test]
async fn editing_a_rule_body_leaves_the_derived_caches_valid() {
    let backend = idea_backend();
    let uri = ideas_uri();
    index(&backend, &uri, "my_idea = {\n\tcost = 5\n}\n");
    let settled = revision(&backend);
    let names_before = backend.loc_ref_names();
    seed_fallback_cache(&backend);

    index(&backend, &uri, "my_idea = {\n\tcost = 7\n}\n");

    assert_eq!(
        revision(&backend),
        settled,
        "an edit inside a rule body exports the same symbols"
    );
    let names_after = backend.loc_ref_names();
    assert!(
        Arc::ptr_eq(&names_before, &names_after),
        "the loc `$ref$` name set must be served from the cache, not rebuilt"
    );
    assert!(
        names_after.contains("my_idea"),
        "and it must still be right"
    );
    assert!(
        fallback_cache_hits(&backend),
        "the completion fallback list must still be a cache hit"
    );
}

#[tokio::test]
async fn adding_an_export_bumps_and_invalidates() {
    let backend = idea_backend();
    let uri = ideas_uri();
    index(&backend, &uri, "my_idea = {\n\tcost = 5\n}\n");
    let settled = revision(&backend);
    let names_before = backend.loc_ref_names();
    seed_fallback_cache(&backend);

    index(
        &backend,
        &uri,
        "my_idea = {\n\tcost = 5\n}\nanother_idea = {\n\tcost = 1\n}\n",
    );

    assert_ne!(revision(&backend), settled, "a new definition is an export");
    assert!(!fallback_cache_hits(&backend));
    let names_after = backend.loc_ref_names();
    assert!(!Arc::ptr_eq(&names_before, &names_after));
    assert!(names_after.contains("another_idea"));
}

#[tokio::test]
async fn renaming_an_export_bumps_and_invalidates() {
    let backend = idea_backend();
    let uri = ideas_uri();
    index(&backend, &uri, "my_idea = {\n\tcost = 5\n}\n");
    let settled = revision(&backend);
    seed_fallback_cache(&backend);

    index(&backend, &uri, "renamed_idea = {\n\tcost = 5\n}\n");

    assert_ne!(revision(&backend), settled, "a rename moves two names");
    assert!(!fallback_cache_hits(&backend));
    let names = backend.loc_ref_names();
    assert!(names.contains("renamed_idea"));
    assert!(!names.contains("my_idea"), "the old name must be gone");
}

#[tokio::test]
async fn removing_every_export_bumps_and_invalidates() {
    let backend = idea_backend();
    let uri = ideas_uri();
    index(&backend, &uri, "my_idea = {\n\tcost = 5\n}\n");
    let settled = revision(&backend);
    seed_fallback_cache(&backend);

    index(&backend, &uri, "\n");

    assert_ne!(revision(&backend), settled);
    assert!(!fallback_cache_hits(&backend));
    assert!(
        !backend.loc_ref_names().contains("my_idea"),
        "a removed definition must not keep resolving"
    );
}

#[tokio::test]
async fn defined_variables_and_event_targets_bump_the_revision() {
    let backend = idea_backend();
    let uri = ideas_uri();
    index(&backend, &uri, "my_idea = {\n\tcost = 5\n}\n");

    let settled = revision(&backend);
    seed_fallback_cache(&backend);
    index(&backend, &uri, "@my_var = 3\nmy_idea = {\n\tcost = 5\n}\n");
    assert_ne!(revision(&backend), settled, "an @-var is an export");
    assert!(!fallback_cache_hits(&backend));
    assert!(
        !backend
            .state
            .info_service
            .read()
            .variable_definitions("@my_var")
            .is_empty()
    );

    let settled = revision(&backend);
    seed_fallback_cache(&backend);
    index(
        &backend,
        &uri,
        "@my_var = 3\nmy_idea = {\n\tsave_event_target_as = my_target\n}\n",
    );
    assert_ne!(revision(&backend), settled, "an event target is an export");
    assert!(!fallback_cache_hits(&backend));
    assert!(
        backend
            .state
            .info_service
            .read()
            .event_target_counts
            .contains_key("my_target")
    );
}

#[tokio::test]
async fn a_file_with_no_exports_never_bumps() {
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/events/some_events.txt");
    let before = revision(&backend);
    index(&backend, &uri, "country_event = {\n\tid = test.1\n}\n");
    assert_eq!(revision(&backend), before);
    index(&backend, &uri, "country_event = {\n\tid = test.2\n}\n");
    assert_eq!(revision(&backend), before);
}

fn exports(
    instances: &[&str],
    variables: &[(&str, &str)],
    targets: &[&str],
) -> cwtools_info::FileInfo {
    let location = cwtools_info::SourceLocation {
        line: 1,
        col: 0,
        end: (1, 0),
    };
    let mut file = cwtools_info::FileInfo {
        export_instances_hash: instances.iter().fold(0, |hash: u64, name| {
            hash.wrapping_add(cwtools_info::mix_export_symbol(&["t", "idea", name]))
        }),
        export_instance_names: instances.iter().map(|name| name.to_string()).collect(),
        saved_event_targets: targets.iter().map(|name| name.to_string()).collect(),
        ..Default::default()
    };
    for (namespace, name) in variables {
        file.defined_variables_ns
            .entry(namespace.to_string())
            .or_default()
            .push(cwtools_info::DefinedVariable {
                name: name.to_string(),
                location,
                value: None,
                write: Default::default(),
            });
    }
    file
}

/// The tokens `debounced_validate` would sweep for when `before` is reindexed as `after`,
/// and whether the export fingerprint moved with them.
fn changed_tokens(
    before: cwtools_info::FileInfo,
    after: cwtools_info::FileInfo,
) -> (NameTokens, bool) {
    let mut info = cwtools_info::InfoService::new();
    info.files.insert("f.txt".to_string(), before);
    let exports_before = info.export_fingerprint("f.txt");
    let names_before = export_name_tokens(&info, "f.txt");
    info.files.insert("f.txt".to_string(), after);
    let exports_after = info.export_fingerprint("f.txt");
    let names_after = export_name_tokens(&info, "f.txt");
    let changed = names_before
        .symmetric_difference(&names_after)
        .copied()
        .collect();
    (changed, exports_before != exports_after)
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_export_sweep_survives_supersession_and_stale_ast() {
    let backend = idea_backend();
    let uri = ideas_uri();
    let old = "old = {}";
    index(&backend, &uri, old);
    let ast = Arc::new(parse_string(old, &backend.state.string_table));
    backend
        .state
        .documents
        .lock()
        .open(
            uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from(old),
                ast: Some(ast),
                ast_version: Some(1),
                ast_source_bytes: old.len(),
                loc_cache: None,
            },
        )
        .unwrap();
    let changed = "new = {}";
    let changed_ast = parse_string(changed, &backend.state.string_table);
    backend
        .state
        .documents
        .lock()
        .change(&uri, 2, Arc::from(changed))
        .unwrap();
    backend.index_parsed_file(&uri, &changed_ast, Some(2));
    assert!(backend.state.pending_export_sweep.lock().pending);
    // A successor with identical exports must not erase the earlier dirty change.
    backend
        .state
        .documents
        .lock()
        .change(&uri, 3, Arc::from(changed))
        .unwrap();
    backend.index_parsed_file(&uri, &changed_ast, Some(3));
    backend.sweep_pending_exports(0).await;
    assert!(
        backend.state.pending_export_sweep.lock().pending,
        "a stale AST cannot complete the sweep"
    );
    backend
        .state
        .documents
        .lock()
        .set_ast(&uri, 3, Arc::new(changed_ast));
    backend.sweep_pending_exports(0).await;
    assert!(!backend.state.pending_export_sweep.lock().pending);
}

#[tokio::test(flavor = "multi_thread")]
async fn same_name_export_change_queues_its_name() {
    let backend = idea_backend();
    let uri = ideas_uri();
    let text = "x = {}";
    backend
        .state
        .documents
        .lock()
        .open(
            uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from(text),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    backend.replace_indexed_file(&uri, None, |info| {
        info.files
            .insert(uri.clone(), exports(&[], &[("variable", "shared")], &[]));
    });
    backend.replace_indexed_file(&uri, Some(1), |info| {
        info.files
            .insert(uri.clone(), exports(&[], &[("global", "shared")], &[]));
    });
    let pending = backend.state.pending_export_sweep.lock();
    assert!(pending.pending);
    assert!(pending.full || pending.names.contains(&name_token_hash("shared")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn newer_export_change_survives_an_older_in_flight_sweep() {
    use crate::state::{HoldGate, HoldPoint};
    let backend = idea_backend();
    let uri = ideas_uri();
    let text = "one = {}";
    backend
        .state
        .documents
        .lock()
        .open(
            uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from(text),
                ast: Some(Arc::new(parse_string(text, &backend.state.string_table))),
                ast_version: Some(1),
                ast_source_bytes: text.len(),
                loc_cache: None,
            },
        )
        .unwrap();
    backend.index_parsed_file(
        &uri,
        &parse_string(text, &backend.state.string_table),
        Some(1),
    );
    let gate = HoldGate::new(HoldPoint::ExportSweepSnapshot);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let worker = backend.clone();
    let task = tokio::spawn(async move {
        worker.sweep_pending_exports(0).await;
    });
    let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if arrived.is_err() {
        gate.release();
        panic!("sweep did not reach its snapshot gate");
    }
    let newer = "two = {}";
    backend
        .state
        .documents
        .lock()
        .change(&uri, 2, Arc::from(newer))
        .unwrap();
    let ast = parse_string(newer, &backend.state.string_table);
    backend.index_parsed_file(&uri, &ast, Some(2));
    backend
        .state
        .documents
        .lock()
        .set_ast(&uri, 2, Arc::new(ast));
    gate.release();
    task.await.unwrap();
    assert!(
        !backend.state.pending_export_sweep.lock().pending,
        "the newer revision must be swept before pending work clears"
    );
}

#[test]
fn unchanged_exports_have_no_changed_names() {
    let file = || {
        exports(
            &["idea_a"],
            &[("variable", "v1"), ("global", "v2")],
            &["t1"],
        )
    };
    let (changed, moved) = changed_tokens(file(), file());
    assert!(changed.is_empty());
    assert!(!moved);
}

#[test]
fn added_and_removed_names_of_every_kind_are_the_changed_names() {
    let small = || exports(&["keep_i"], &[("variable", "keep_v")], &["keep_t"]);
    let large = || {
        exports(
            &["keep_i", "new_i"],
            &[("variable", "keep_v"), ("global", "new_v")],
            &["keep_t", "new_t"],
        )
    };
    let expected: NameTokens = name_tokens(["new_i", "new_v", "new_t"]).collect();

    let (added, moved) = changed_tokens(small(), large());
    assert_eq!(added, expected);
    assert!(moved);

    let (removed, moved) = changed_tokens(large(), small());
    assert_eq!(removed, expected);
    assert!(moved);
}

/// The export fingerprint sees spelling, the names do not: a case-only edit moves the
/// fingerprint with no changed name, which `debounced_validate` answers with a full sweep.
#[test]
fn a_case_only_edit_changes_no_name_but_moves_the_fingerprint() {
    for (before, after) in [
        ("Foo_Var", "FOO_VAR"),
        ("\u{c9}cole", "\u{c9}COLE"),
        (
            "\u{3a9}\u{394}\u{39f}\u{3a3}",
            "\u{3a9}\u{3b4}\u{3bf}\u{3c2}",
        ),
    ] {
        let (changed, moved) = changed_tokens(
            exports(&[], &[("variable", before)], &[]),
            exports(&[], &[("variable", after)], &[]),
        );
        assert!(changed.is_empty(), "{before} vs {after}");
        assert!(moved, "{before} vs {after}");
    }
}

#[test]
fn a_variable_changing_namespace_moves_the_fingerprint_but_no_name() {
    let (changed, moved) = changed_tokens(
        exports(&[], &[("variable", "shared")], &[]),
        exports(&[], &[("global", "shared")], &[]),
    );
    assert!(changed.is_empty());
    assert!(moved);
}

/// `doc_tokens` holds the string table's case fold of each document token. An export
/// that hashed differently would never be found in the documents that mention it.
#[test]
fn export_tokens_equal_the_tokens_a_document_stores_for_the_name() {
    let backend = idea_backend();
    for (in_document, exported_as) in [
        ("plain_name", "plain_name"),
        ("Mixed_Case", "MIXED_case"),
        ("\u{c9}COLE_\u{dc}N\u{cf}", "\u{e9}cole_\u{dc}n\u{ef}"),
        (
            "\u{3a9}\u{394}\u{39f}\u{3a3}",
            "\u{3a9}\u{3b4}\u{3bf}\u{3c2}",
        ),
        ("\u{130}stanbul", "\u{130}STANBUL"),
        (
            "\u{422}\u{415}\u{421}\u{422}_\u{418}\u{43c}\u{44f}",
            "\u{442}\u{435}\u{441}\u{442}_\u{438}\u{43c}\u{44f}",
        ),
        ("\"quoted_name\"", "quoted_name"),
        ("event_target:My_Target.owner", "my_target"),
        ("my_flag@ROOT", "my_flag"),
        ("ROOT.my_array^0", "GER.my_array"),
        ("area_GER", "area_@ROOT"),
        ("7", "7"),
    ] {
        let parsed = parse_string(
            &format!("key = {{ ref = {in_document} }}"),
            &backend.state.string_table,
        );
        let document = collect_doc_tokens(&parsed, &backend.state.string_table, &[]);
        let mut info = cwtools_info::InfoService::new();
        info.files.insert(
            "f.txt".to_string(),
            exports(&[], &[("variable", exported_as)], &[]),
        );
        let exported = export_name_tokens(&info, "f.txt");
        assert_eq!(exported.len(), 1);
        assert!(
            exported.iter().all(|token| document.contains(token)),
            "{exported_as} must be found in a document that spells it {in_document}"
        );
    }
}

/// `my_flag@ROOT` sets what other scripts read as `my_flag@FROM` or `my_flagGER`.
#[test]
fn a_document_stores_the_token_of_each_scoped_flag_it_reads() {
    let table = cwtools_string_table::string_table::StringTable::new();
    for (in_document, flag) in [
        ("my_flag@FROM", "my_flag@"),
        ("my_event.1_seen@FROM", "my_event.1_seen@"),
        ("My_FlagGER", "my_flag@"),
        ("my_flag_GER", "my_flag_@"),
        ("my_flag_12", "my_flag_@"),
        ("my_flag1234", "my_flag@"),
    ] {
        let mut info = cwtools_info::InfoService::new();
        let flags = [("country_flag".to_string(), vec![flag.to_string()])];
        std::sync::Arc::make_mut(&mut info.type_index)
            .value_set_values
            .merge_file("f.txt", flags.into());
        let parsed = parse_string(&format!("key = {{ ref = {in_document} }}"), &table);
        let document = collect_doc_tokens(&parsed, &table, &[]);
        let exported = export_name_tokens(&info, "f.txt");
        assert_eq!(exported.len(), 1);
        assert!(
            exported.iter().all(|token| document.contains(token)),
            "{flag} must be found in a document that spells it {in_document}"
        );
    }
}

#[tokio::test]
async fn reindexing_a_file_changes_exactly_the_names_that_were_edited() {
    let backend = idea_backend();
    let uri = ideas_uri();
    let snapshot = || export_name_tokens(&backend.state.info_service.read(), &uri);
    let diff = |before: &NameTokens, after: &NameTokens| -> NameTokens {
        before.symmetric_difference(after).copied().collect()
    };

    index(
        &backend,
        &uri,
        "@Scale = 3\nIdea_A = {\n\tsave_event_target_as = My_Target\n}\n",
    );
    let first = snapshot();
    assert!(!first.is_empty());

    index(
        &backend,
        &uri,
        "@Scale = 3\nIdea_A = {\n\tsave_event_target_as = My_Target\n\tcost = 1\n}\n",
    );
    let unchanged = snapshot();
    assert!(diff(&first, &unchanged).is_empty());

    index(
        &backend,
        &uri,
        "@scale = 3\nidea_a = {\n\tsave_event_target_as = MY_TARGET\n}\n",
    );
    let recased = snapshot();
    assert!(diff(&unchanged, &recased).is_empty());

    index(
        &backend,
        &uri,
        "@scale = 3\nidea_b = {\n\tsave_event_target_as = other_target\n}\n",
    );
    let renamed = snapshot();
    assert_eq!(
        diff(&recased, &renamed),
        name_tokens(["idea_a", "idea_b", "my_target", "other_target"]).collect::<NameTokens>()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_superseded_sweep_queues_its_names_for_the_next_one() {
    let backend = idea_backend();
    let uri = ideas_uri();
    open_loc_doc(&backend, &uri, "idea_a = { }");
    type_one_edit(&backend, &uri, 2, "idea_a = { ref = Shared_Name }").await;
    backend.state.edit_generation.store(1, Ordering::Relaxed);

    // An older generation stops at its first document and hands the scope back.
    let scope: NameTokens = name_tokens(["SHARED_NAME"]).collect();
    backend
        .revalidate_open_dependents("", 0, Some(&scope))
        .await;
    assert_eq!(*backend.state.pending_changed_names.lock(), scope);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scoped_sweep_leaves_documents_that_do_not_mention_the_names() {
    let backend = idea_backend();
    let uri = ideas_uri();
    open_loc_doc(&backend, &uri, "idea_a = { }");
    type_one_edit(&backend, &uri, 2, "idea_a = { ref = Shared_Name }").await;
    backend.state.edit_generation.store(1, Ordering::Relaxed);

    // No open document mentions the name, so there is nothing to sweep or hand back.
    let scope: NameTokens = name_tokens(["unrelated_name"]).collect();
    backend
        .revalidate_open_dependents("", 0, Some(&scope))
        .await;
    assert!(backend.state.pending_changed_names.lock().is_empty());
}

/// The file never spells out a name the game builds from its value, yet adding that
/// definition has to clear the file's error.
#[test]
fn a_required_instance_makes_its_file_a_dependent() {
    let backend = idea_backend();
    let table = cwtools_string_table::string_table::StringTable::new();
    let rules = "types = { type[unit] = {\npath = \"game/common/units\"\n\
        ## required_instances = { sprite = GFX_$_key }\nsubtype[any] = { }\n} }\n\
        unit = {\n## required_instances = { sprite = GFX_$_black }\nsprite = scalar\n\
        filters = {\n## required_any_instance = { sprite = GFX_$ }\nscalar\n}\n}\n";
    backend.state.rules.write().ruleset = Some(Arc::new(
        cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(rules, &table), &table),
    ));
    let parsed = parse_string(
        "a = { sprite = \"Stealth\" other = ship filters = { Army x = y } }",
        &backend.state.string_table,
    );
    let tokens = backend.doc_tokens_of(&parsed);
    assert!(tokens.contains(&name_token_hash("GFX_stealth_black")));
    assert!(tokens.contains(&name_token_hash("GFX_a_key")));
    assert!(!tokens.contains(&name_token_hash("GFX_ship_black")));
    assert!(tokens.contains(&name_token_hash("GFX_army")));
    assert!(!tokens.contains(&name_token_hash("GFX_y")));
}

/// `idea_backend` with a `should_be_used` type, so validation tracks `<thing>` uses.
fn tracking_backend() -> Backend {
    let backend = idea_backend();
    let table = cwtools_string_table::string_table::StringTable::new();
    let rules = cwtools_test_support::unused_rules(true);
    backend.state.rules.write().ruleset = Some(Arc::new(
        cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(&rules, &table), &table),
    ));
    backend
}

/// Validate the open `uri` (version 1) as the editor would, and return the spans it opened.
async fn profile_edit(
    backend: &Backend,
    uri: &str,
    text: &str,
    cancel: Option<&CancelFlag>,
) -> SpanLog {
    let (log, _guard) = SpanLog::capture();
    let trigger = crate::ValidateTrigger::DidChange;
    match cancel {
        Some(flag) => {
            backend
                .parse_and_validate_cancellable(uri, text, trigger, Some(1), None, flag)
                .await;
        }
        None => {
            backend
                .parse_and_validate(uri, text, trigger, Some(1))
                .await;
        }
    }
    log
}

/// The one span called `name`: an entry point that opened none, or two, is a bug.
fn only(log: &SpanLog, name: &str) -> CapturedSpan {
    let mut spans = log.named(name);
    assert_eq!(spans.len(), 1, "{name} must be attributed once: {spans:?}");
    spans.remove(0)
}

/// #1391: the debounced entry point is attributed like `parse_and_validate`.
#[tokio::test(flavor = "multi_thread")]
async fn a_debounced_script_edit_is_profiled_once_per_stage() {
    let backend = idea_backend();
    let uri = ideas_uri();
    let text = "idea_a = { cost = 1 }";
    open_loc_doc(&backend, &uri, text);

    let log = profile_edit(&backend, &uri, text, Some(&CancelFlag::default())).await;

    let edit = only(&log, "parse_and_validate");
    assert_eq!(edit.field("trigger"), Some("didChange"));
    assert_eq!(edit.field("outcome"), Some("complete"));
    assert_eq!(edit.field("bytes"), Some("21"));
    only(&log, "index_parsed_file");
    let validated = only(&log, "validate_prepared");
    assert_eq!(validated.field("tracked"), Some("false"));
    assert_eq!(validated.field("outcome"), Some("complete"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_script_edit_is_not_profiled_as_complete() {
    let backend = idea_backend();
    let uri = ideas_uri();
    let text = "idea_a = { cost = 1 }";
    open_loc_doc(&backend, &uri, text);
    let cancel = CancelFlag::default();
    cancel.cancel();

    let log = profile_edit(&backend, &uri, text, Some(&cancel)).await;

    assert_eq!(
        only(&log, "parse_and_validate").field("outcome"),
        Some("cancelled")
    );
    assert_eq!(
        only(&log, "validate_prepared").field("outcome"),
        Some("cancelled")
    );
}

/// The use-tracking variants used to bypass the `validate_prepared` span.
#[tokio::test(flavor = "multi_thread")]
async fn use_tracking_validation_is_profiled_once_per_run() {
    let backend = tracking_backend();
    let uri = format!("{WORKSPACE_URI}/common/users/u.txt");
    let text = "u = { uses = t1 }";
    open_loc_doc(&backend, &uri, text);
    let cancelled = CancelFlag::default();
    cancelled.cancel();

    let uncancellable = profile_edit(&backend, &uri, text, None).await;
    let debounced = profile_edit(&backend, &uri, text, Some(&CancelFlag::default())).await;
    let cut_short = profile_edit(&backend, &uri, text, Some(&cancelled)).await;

    for (log, outcome) in [
        (uncancellable, "complete"),
        (debounced, "complete"),
        (cut_short, "cancelled"),
    ] {
        let validated = only(&log, "validate_prepared");
        assert_eq!(validated.field("tracked"), Some("true"));
        assert_eq!(validated.field("outcome"), Some(outcome));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_superseded_loc_validation_is_not_profiled_as_complete() {
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
    let old = "l_english:\n old_key:0 \"Old\"\n";
    open_loc_doc(&backend, &uri, old);
    // The editor is on version 2 by the time version 1's validation installs.
    backend
        .state
        .documents
        .lock()
        .change(&uri, 2, Arc::from("l_english:\n new_key:0 \"New\"\n"))
        .unwrap();

    let log = profile_edit(&backend, &uri, old, None).await;

    let edit = only(&log, "parse_and_validate");
    assert_eq!(edit.field("trigger"), Some("didChange"));
    assert_eq!(edit.field("outcome"), Some("superseded"));
}

#[tokio::test(flavor = "multi_thread")]
async fn watched_loc_validation_is_profiled_once_and_only_as_a_loc_stage() {
    let backend = idea_backend();
    let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
    let disk = "l_english:\n watched_key:0 \"Watched\"\n";
    let (log, _guard) = SpanLog::capture();

    let read = backend.parse_and_validate_watched_loc(&uri, disk).await;
    let cancel = CancelFlag::default();
    cancel.cancel();
    let cancelled = backend
        .parse_and_validate_cancellable(
            &uri,
            disk,
            crate::ValidateTrigger::Watched,
            None,
            None,
            &cancel,
        )
        .await;

    assert!(read.is_some());
    assert!(cancelled.is_none());
    let runs = log.named("parse_and_validate");
    let outcomes: Vec<_> = runs.iter().map(|run| run.field("outcome")).collect();
    assert_eq!(outcomes, [Some("complete"), Some("cancelled")], "{runs:?}");
    assert!(
        runs.iter()
            .all(|run| run.field("trigger") == Some("watched"))
    );
    // A localisation file is neither indexed as script nor run through the rule engine.
    assert!(log.named("index_parsed_file").is_empty());
    assert!(log.named("validate_prepared").is_empty());
}

/// A button added to a `.gui` file has to reach the open scripted GUI that handles its click.
#[test]
fn a_scripted_gui_stores_the_elements_its_events_belong_to() {
    let table = cwtools_string_table::string_table::StringTable::new();
    let script = "scripted_gui = { my_gui = { effects = { My_Button_right_click = { } } } }";
    let tokens = collect_doc_tokens(&parse_string(script, &table), &table, &[]);
    for element in ["My_Button_right", "my_button"] {
        assert!(tokens.contains(&name_token_hash(element)), "{element}");
    }
}

/// A new division template has to reach the open files that name it in the text of `create_unit`.
#[test]
fn the_text_of_a_division_stores_the_names_in_it() {
    let table = cwtools_string_table::string_table::StringTable::new();
    let script = r#"division = "name = \"1st\" division_template = \"St. Cyr Brigade\"""#;
    let tokens = collect_doc_tokens(&parse_string(script, &table), &table, &[]);
    assert!(tokens.contains(&name_token_hash("St. Cyr Brigade")));
}
