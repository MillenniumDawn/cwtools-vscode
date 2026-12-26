// Backend implementations and the `LanguageServer` trait dispatch for the
// cwtools-server binary. Lives in its own module so the Rust coverage gate
// can measure it without having to also include the thin `main()` entrypoint
// (#662). Tests live alongside it in lib.rs so they can stay as
// `#[cfg(test)] mod tests` against the crate root.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use tower_lsp::LanguageServer;
use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use cwtools_info::{PositionElement, ReferenceHint};
use cwtools_parser::ast::ParsedFile;
use cwtools_validation::position::rules_at_pos;

use crate::cursor::{
    CursorResolution, RuleCursorInfo, enum_has_value, hint_from_rule_left, hint_from_rule_right,
    linked_type_ref, outermost_block_rule, scope_link_key_hint, scope_value_type_ref,
    value_sets_at,
};
use crate::paths::{canonicalize_uri_string, canonicalize_url, logical_path_from_uri};
use crate::state::{
    AstSnapshot, AstSource, Backend, DebounceTask, DeferredRulesMessage, DiskState,
    DocumentRejection, Indexed, LocOverlayWrite, MAX_DOCUMENT_BYTES, MAX_DOCUMENT_URI_BYTES,
    ParsedDoc, ValidateTrigger, remove_debounce_task,
};
use crate::validate::{NameTokens, export_name_tokens, name_token_hash, name_tokens};

pub(crate) enum LoadingBar {}
impl tower_lsp::lsp_types::notification::Notification for LoadingBar {
    type Params = serde_json::Value;
    const METHOD: &'static str = "loadingBar";
}

pub(crate) enum UpdateFileList {}
impl tower_lsp::lsp_types::notification::Notification for UpdateFileList {
    type Params = serde_json::Value;
    const METHOD: &'static str = "updateFileList";
}

const DEBOUNCE_MS: u64 = 250;

/// The toast for an open or change whose URI is too long to quote. Its refusal
/// record is keyed by this sentence alone, so the record never holds the URI
/// and every oversized URI shares one toast (#1137).
const URI_LIMIT_NOTICE: &str =
    "CWTools ignored a document because its URI exceeds the maximum supported length.";

/// Test-only one-shot panic switch for `CWTOOLS_VALIDATE_PANIC_ONCE` (#182). Fires at most
/// once per server process so the e2e suite can prove a panicking validation is logged
/// without arming every later edit.
static VALIDATE_PANIC_ONCE: AtomicBool = AtomicBool::new(true);

impl Backend {
    /// Spawn a debounced background validation for `uri`, aborting any predecessor for it.
    /// A panic is logged instead of vanishing with the handle (#182); this keeps its own join
    /// rather than `scan::spawn_logging_panics` so a supersede/close abort isn't reported.
    fn spawn_debounced_validate(
        &self,
        uri: String,
        version: i32,
        generation: u64,
        trigger: ValidateTrigger,
        delay_ms: u64,
    ) {
        let id = self.state.next_debounce_id.fetch_add(1, Ordering::Relaxed);
        let client = self.client.clone();
        let state = self.state.clone();
        let key = uri.clone();
        // Per-debounce cancel signal: the abort cannot reach the sync traversal
        // inside `block_in_place` (#1196).
        let cancel_flag = Arc::new(cwtools_validation::CancelFlag::default());
        let task_cancel_flag = Arc::clone(&cancel_flag);
        let (start_tx, start_rx) = tokio::sync::oneshot::channel();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            if start_rx.await.is_err() {
                return;
            }
            if crate::scan::env_flag("CWTOOLS_VALIDATE_PANIC_ONCE")
                && VALIDATE_PANIC_ONCE.swap(false, Ordering::SeqCst)
            {
                panic!("CWTOOLS_VALIDATE_PANIC_ONCE: injected panic for #182 test coverage");
            }
            if delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
            Backend { client, state }
                .debounced_validate(uri, version, generation, trigger, &task_cancel_flag)
                .await;
        });
        let abort = handle.abort_handle();
        let cleanup_state = self.state.clone();
        let cleanup_key = key.clone();
        tokio::spawn(async move {
            match handle.await {
                Ok(()) => {}
                Err(error) if error.is_cancelled() => {}
                Err(error) => {
                    tracing::error!(%error, uri = %cleanup_key, "document validation task panicked")
                }
            }
            let mut tasks = cleanup_state.debounce_handles.lock();
            remove_debounce_task(&mut tasks, &cleanup_key, id);
            drop(tasks);
            let _ = finished_tx.send(());
        });
        let previous = self.state.debounce_handles.lock().insert(
            key,
            DebounceTask {
                id,
                abort,
                finished: finished_rx,
                cancel_flag,
            },
        );
        let _ = start_tx.send(());
        if let Some(previous) = previous {
            previous.cancel();
        }
    }

    /// Queues one notification body behind every notification already queued,
    /// off tower-lsp's message pump (#470). The transport reserves the slot when
    /// it reads the notification, so a following request can snapshot the exact
    /// preceding state even if the executor polls a later handler first.
    /// Sending backpressures on a full queue, which yields the pump rather than
    /// parking its thread.
    ///
    /// Runs the job inline when no worker is draining the queue — the unit
    /// tests' bare `DocumentState`, or a shutdown that has already dropped the
    /// worker. Inline is the old, pump-blocking behaviour, but dropping a
    /// notification outright would lose an edit.
    pub(crate) async fn enqueue_notification<F>(&self, job: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let queue = &self.state.notifications;
        let reservation = crate::transport::claim_notification(queue);
        if queue.is_running() {
            reservation.send_background(Box::pin(job)).await;
        } else {
            reservation.send(Box::pin(job)).await;
        }
    }

    pub(crate) async fn wait_for_notifications(&self) {
        crate::transport::wait_for_notifications(&self.state.notifications).await;
    }

    pub(crate) fn is_shutting_down(&self) -> bool {
        *self.state.shutdown.borrow()
    }

    pub(crate) fn bump_info_revision(&self) {
        self.state
            .info_revision
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn loc_live_overlay_mut(&self) -> LocOverlayWrite<'_> {
        LocOverlayWrite {
            guard: self.state.loc_live_overlay.write(),
            revision: &self.state.loc_overlay_revision,
        }
    }

    pub(crate) fn loc_watched_overlay_mut(&self) -> LocOverlayWrite<'_> {
        LocOverlayWrite {
            guard: self.state.loc_watched_overlay.write(),
            revision: &self.state.loc_overlay_revision,
        }
    }

    pub(crate) fn invalidate_semantic_tokens(&self, uri: &str) {
        self.state.semantic_tokens_cache.lock().remove(uri);
    }

    pub(crate) fn invalidate_all_semantic_tokens(&self) {
        self.state.semantic_tokens_cache.lock().clear();
    }

    pub(crate) async fn request_semantic_refresh(&self) {
        if !self
            .state
            .semantic_tokens_refresh_support
            .load(Ordering::Relaxed)
        {
            return;
        }
        let client = self.client.clone();
        let refresh = async move { client.semantic_tokens_refresh().await };
        let _ = crate::scan::detached_client_request(refresh).await;
    }

    pub(crate) async fn request_code_lens_refresh(&self) {
        if !self.state.code_lens_refresh_support.load(Ordering::Relaxed) {
            return;
        }
        // The debounced validation that ends here is aborted by the next edit,
        // so the request has to outlive it (#675).
        let client = self.client.clone();
        let refresh = async move { client.code_lens_refresh().await };
        let _ = crate::scan::detached_client_request(refresh).await;
    }

    pub(crate) async fn on_did_focus_file(&self, _params: Value) {
        self.mark_activity();
    }

    pub(crate) fn rule_info_at_cursor(
        &self,
        uri: &str,
        pos: tower_lsp::lsp_types::Position,
        logical_path: &str,
    ) -> Option<RuleCursorInfo> {
        let CursorResolution { rctx, ruleset, .. } =
            self.resolve_at_cursor(uri, pos, logical_path)?;
        let rs = ruleset.as_ref();
        let leaf = rctx.leaf?;

        let element = if leaf.key.is_empty() {
            PositionElement::LeafValue {
                value: leaf.value.clone(),
            }
        } else {
            PositionElement::Leaf {
                key: leaf.key.clone(),
                value: leaf.value.clone(),
            }
        };

        let value_sets = value_sets_at(&rctx.value_rules, leaf.in_value);
        let mut hint = ReferenceHint::Unknown;
        let mut description: Option<String> = None;
        let mut scopes: Vec<String> = Vec::new();
        for (rule_type, opts) in &rctx.value_rules {
            if description.is_none() && opts.description.is_some() {
                description = opts.description.clone();
            }
            if scopes.is_empty() && !opts.required_scopes.is_empty() {
                scopes = opts.required_scopes.clone();
            }
            if matches!(hint, ReferenceHint::Unknown) {
                hint = hint_from_rule_right(rule_type, &leaf.value, rs);
            }
        }
        if matches!(hint, ReferenceHint::Unknown) && !leaf.key.is_empty() {
            for (rule_type, _) in &rctx.value_rules {
                let left_hint = hint_from_rule_left(rule_type, &leaf.key);
                if !matches!(left_hint, ReferenceHint::Unknown) {
                    hint = left_hint;
                    break;
                }
            }
        }
        let mut scope_link_key = false;
        let info_guard = self.state.info_service.read();
        if leaf.in_value
            && let Some(linked) = linked_type_ref(&leaf.value, rs, &info_guard.type_index)
        {
            hint = linked;
        }
        // `owns_state = 669` matches `scope[state]` before `<state>`, and
        // `state = 698` in a special project has only `scope[state]`. A value that
        // names an existing instance, through another overload or a link such as
        // `state`, refers to that instance.
        if let ReferenceHint::ScopeName { name } = &hint {
            let value = cwtools_parser::unquote(name);
            let type_ref = rctx
                .value_rules
                .iter()
                .map(|(rule_type, _)| hint_from_rule_right(rule_type, &leaf.value, rs))
                .find(|candidate| {
                    matches!(candidate, ReferenceHint::TypeRef { type_name, value }
                        if !info_guard
                            .type_index
                            .instances_named(type_name, cwtools_parser::unquote(value))
                            .is_empty())
                })
                .or_else(|| {
                    rctx.value_rules.iter().find_map(|(rule_type, _)| {
                        scope_value_type_ref(rule_type, value, rs, &info_guard.type_index)
                    })
                })
                // `tag = UKR` matches `scope[country]` before `enum[country_tags]`.
                .or_else(|| {
                    rctx.value_rules
                        .iter()
                        .map(|(rule_type, _)| hint_from_rule_right(rule_type, &leaf.value, rs))
                        .find(|candidate| {
                            matches!(candidate, ReferenceHint::EnumRef { enum_name, value }
                                if enum_has_value(rs, &info_guard.type_index, enum_name, cwtools_parser::unquote(value)))
                        })
                });
            if let Some(type_ref) = type_ref {
                hint = type_ref;
            }
        }
        if !leaf.in_value
            && !leaf.key.is_empty()
            && !matches!(
                hint,
                ReferenceHint::TypeRef { .. } | ReferenceHint::EnumRef { .. }
            )
            && let Some(key_hint) = scope_link_key_hint(rs, &info_guard.type_index, &leaf.key)
        {
            hint = key_hint;
            description = None;
            scope_link_key = true;
        }
        let category = if leaf.key.is_empty() || scope_link_key {
            None
        } else {
            cwtools_validation::position::alias_category_for_key(
                rs,
                Some(&info_guard.type_index),
                &rctx.child_rules,
                &leaf.key,
            )
        };
        drop(info_guard);
        let resolve_scope = |sc: &cwtools_game::scope_engine::ScopeContext,
                             id: cwtools_game::ScopeId| {
            let name = sc.registry.name_of(id);
            let placeholder = name == "any"
                || name == "invalid"
                || name.strip_prefix("scope_").and_then(|s| s.parse().ok()) == Some(id.0);
            (!placeholder).then_some(name)
        };
        let (current_scope, root_scope, prev_scope, from_scopes) = match rctx.scope.as_ref() {
            Some(sc) => {
                let current = resolve_scope(sc, sc.current());
                let root = resolve_scope(sc, sc.root);
                let prev = (sc.scopes.len() >= 2)
                    .then(|| sc.scopes[sc.scopes.len() - 2])
                    .and_then(|id| resolve_scope(sc, id));
                let from = sc
                    .from
                    .iter()
                    .filter_map(|id| resolve_scope(sc, *id))
                    .collect();
                (current, root, prev, from)
            }
            None => (None, None, None, Vec::new()),
        };
        // `hover.scopeDisplay = "resolved"` setting is on. (#37)
        let resolved_scope = self
            .state
            .hover_resolved_scope
            .load(Ordering::Relaxed)
            .then(|| match (rctx.scope.as_ref(), &element) {
                (Some(sc), PositionElement::Leaf { key, .. }) if !key.is_empty() => {
                    let mut probe = sc.clone();
                    probe.change_scope(key);
                    resolve_scope(&probe, probe.current())
                }
                _ => None,
            })
            .flatten();
        Some(RuleCursorInfo {
            element,
            hint,
            value_sets,
            category,
            description,
            required_scopes: scopes,
            current_scope,
            root_scope,
            prev_scope,
            from_scopes,
            resolved_scope,
        })
    }
}

impl Backend {
    /// Snapshot the document AST for `uri`, re-parsing the live text when none is cached so
    /// hover/goto/completion still resolve mid-edit. The fresh parse is memoized by
    /// `(uri, version)` (#87), since a document has no stored AST until its first validate.
    /// The memoized parse of `text`, if `uri` is still at `version` with that text.
    pub(crate) fn memoized_parse(
        &self,
        uri: &str,
        version: i32,
        text: &str,
    ) -> Option<Arc<ParsedFile>> {
        self.state
            .fresh_ast_cache
            .lock()
            .as_ref()
            .filter(|fresh| fresh.matches(uri, version, text))
            .map(|fresh| Arc::clone(&fresh.ast))
    }

    /// Memoize `ast` as the parse of `text`, unless the document has moved on.
    /// A parse can finish after its document was edited, or closed and reopened
    /// with its versions starting again; storing it then would hand an old tree
    /// to whoever asks for that version next. The check and the store happen
    /// under the document lock, the order `did_close` evicts in.
    pub(crate) fn memoize_parse(&self, uri: &str, version: i32, text: &str, ast: &Arc<ParsedFile>) {
        let documents = self.state.documents.lock();
        let Some(document) = documents.get(uri) else {
            return;
        };
        if document.version != version || !crate::state::same_text(&document.text, text) {
            return;
        }
        *self.state.fresh_ast_cache.lock() = Some(crate::state::FreshAst {
            uri: uri.to_string(),
            version,
            text: Arc::clone(&document.text),
            ast: Arc::clone(ast),
        });
    }

    pub(crate) fn ast_snapshot_for(&self, uri: &str) -> Option<AstSnapshot> {
        self.ast_snapshot(uri, true)
    }

    /// `allow_stale` hands back the AST of the last validated version when the current
    /// text does not parse cleanly. Completion wants that, since text being typed is
    /// often malformed. A clean parse still wins, because the older tree lacks any
    /// block opened since (#1794). Everything else maps positions with the current
    /// text, so it needs the tree of that same text.
    fn ast_snapshot(&self, uri: &str, allow_stale: bool) -> Option<AstSnapshot> {
        let (text, version, stored) = {
            let docs = self.state.documents.lock();
            let doc = docs.get(uri)?;
            if let Some(ast) = &doc.ast
                && doc.ast_version == Some(doc.version)
            {
                return Some(AstSnapshot {
                    ast: ast.clone(),
                    source: AstSource::StoredCurrent,
                });
            }
            (doc.text.clone(), doc.version, doc.ast.clone())
        };
        let fresh = self.parse_current(uri, version, &text);
        if allow_stale
            && !fresh.errors.is_empty()
            && let Some(ast) = stored
        {
            return Some(AstSnapshot {
                ast,
                source: AstSource::StoredStale,
            });
        }
        Some(AstSnapshot {
            ast: fresh,
            source: AstSource::FreshParse,
        })
    }

    /// The parse of `text` at `version`, memoized per `(uri, version)`, so validation
    /// of the same version reuses it.
    pub(crate) fn parse_current(&self, uri: &str, version: i32, text: &str) -> Arc<ParsedFile> {
        if let Some(ast) = self.memoized_parse(uri, version, text) {
            return ast;
        }
        // Speculative parse of a buffer the user is still typing into: its novel
        // strings go to a reclaimable region, freed when the next keystroke
        // replaces this cache slot (#475).
        let table = self.state.string_table.with_overlay();
        tokio::task::block_in_place(|| {
            let ast = Arc::new(cwtools_parser::parser::parse_string(text, &table));
            self.memoize_parse(uri, version, text, &ast);
            ast
        })
    }

    /// The AST of the document's current text: the stored one when validation has
    /// caught up, otherwise a parse memoized per `(uri, version)`. A stale tree
    /// under new positions resolves the wrong element, and semantic tokens built
    /// from one are cached against the new text until the next edit.
    pub(crate) fn ast_for(&self, uri: &str) -> Option<Arc<ParsedFile>> {
        self.ast_snapshot(uri, false).map(|snapshot| snapshot.ast)
    }

    pub(crate) fn element_at_cursor(
        &self,
        uri: &str,
        pos: tower_lsp::lsp_types::Position,
    ) -> Option<PositionElement> {
        let (ast, line, col) = self.ast_at_cursor(uri, pos)?;
        cwtools_info::element_at_position(&ast, line, col, &self.state.string_table)
    }

    /// Whether the cursor is on a leaf's key rather than its value.
    pub(crate) fn cursor_on_key(
        &self,
        uri: &str,
        pos: tower_lsp::lsp_types::Position,
    ) -> Option<bool> {
        let (ast, line, col) = self.ast_at_cursor(uri, pos)?;
        cwtools_info::position_is_on_key(&ast, line, col)
    }

    /// An open document's AST with the cursor's place in it.
    pub(crate) fn ast_at_cursor(
        &self,
        uri: &str,
        pos: tower_lsp::lsp_types::Position,
    ) -> Option<(Arc<ParsedFile>, u32, u16)> {
        let ast = self.ast_for(uri)?;
        let text = {
            let docs = self.state.documents.lock();
            docs.get(uri).map(|doc| doc.text.clone())
        }?;
        let position_encoding = self.state.config.read().position_encoding.clone();
        let (line, col) = crate::paths::lsp_pos_to_source_in_text(&text, pos, &position_encoding);
        Some((ast, line, col))
    }

    pub(crate) fn resolve_at_cursor(
        &self,
        uri: &str,
        pos: tower_lsp::lsp_types::Position,
        logical_path: &str,
    ) -> Option<CursorResolution> {
        let (game, scope_checks, var_checks, position_encoding) = {
            let cfg = self.state.config.read();
            (
                cfg.game(),
                cfg.scope_checks,
                cfg.var_checks,
                cfg.position_encoding.clone(),
            )
        };
        let ast = self.ast_for(uri)?;
        let (ruleset, modifier_keys, scope_registry) = {
            let rules_guard = self.state.rules.read();
            (
                rules_guard.ruleset.clone()?,
                rules_guard.modifier_keys.clone(),
                rules_guard.scope_registry.clone(),
            )
        };
        let document_text = {
            let docs = self.state.documents.lock();
            docs.get(uri).map(|doc| Arc::clone(&doc.text))
        };
        let (line, col) = document_text.as_deref().map_or_else(
            || crate::paths::lsp_pos_to_source(pos),
            |text| crate::paths::lsp_pos_to_source_in_text(text, pos, &position_encoding),
        );
        let table = self.table_for(&ast);
        let info_guard = self.state.info_service.read();
        let inline_guard = self.state.inline_scripts.read();
        let prepared = crate::validate::make_prepared(
            &ruleset,
            &table,
            game,
            &info_guard.type_index,
            &modifier_keys,
            None,
            None,
            Some(&inline_guard),
            scope_registry.as_ref(),
            scope_checks,
            var_checks,
        );
        let rctx = rules_at_pos(&ast, logical_path, &prepared, line, col, false)
            .or_else(|| outermost_block_rule(&ast, &table, &ruleset, logical_path, (line, col)))?;
        drop(inline_guard);
        drop(info_guard);
        Some(CursorResolution { rctx, ruleset })
    }

    /// The `$KEY$` loc reference under the cursor in an open `.yml` document, plus its
    /// `[start, end)` range in the negotiated position encoding. `None` when the cursor isn't
    /// on a reference (or the document isn't open). Shared by hover and goto.
    pub(crate) fn loc_ref_at_cursor_doc(
        &self,
        uri: &str,
        pos: tower_lsp::lsp_types::Position,
    ) -> Option<(String, u32, u32)> {
        let position_encoding = self.state.config.read().position_encoding.clone();
        let docs = self.state.documents.lock();
        let doc = docs.get(uri)?;
        let line = doc.text.lines().nth(pos.line as usize)?;
        crate::paths::loc_ref_at_cursor_with_encoding(line, pos.character, &position_encoding)
    }
}

/// The bodies behind the document notifications. They are queued rather than run
/// on the message pump (#470), so they live outside the trait impl where the
/// unit tests can drive them directly without a worker.
impl Backend {
    pub(crate) async fn move_open_document(&self, old_uri: &str, new_uri: &str) -> bool {
        let publication = self.state.diagnostic_publication_lock.lock().await;
        let mut docs = self.state.documents.lock();
        let Some(content_hash) = docs.content_hash(old_uri) else {
            return false;
        };
        let Some(mut document) = docs.remove(old_uri) else {
            return false;
        };
        let document_version = document.version;
        document.loc_cache = None;
        if docs
            .open_with_hash(new_uri.to_string(), document, content_hash)
            .is_err()
        {
            self.state.fixable_edits.lock().remove(old_uri);
            // A rejected move has already removed the old buffer.
            drop(docs);
            self.relocate_uri_satellite_state(old_uri, None);
            return false;
        }
        {
            let mut fixable_edits = self.state.fixable_edits.lock();
            if let Some(edits) = fixable_edits.remove(old_uri)
                && edits.version == Some(document_version)
                && edits.content_hash == Some(content_hash)
            {
                fixable_edits.insert(new_uri.to_string(), edits);
            }
        }
        // Validation acquires doc_tokens before documents.
        drop(docs);
        self.relocate_uri_satellite_state(old_uri, Some(new_uri));
        drop(publication);
        // Revalidate pending edits and rules that depend on the new path.
        let generation = self.state.edit_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.spawn_debounced_validate(
            new_uri.to_string(),
            document_version,
            generation,
            ValidateTrigger::DidChange,
            0,
        );
        true
    }

    /// Move URI-keyed state, or retire it when the buffer could not be moved.
    fn relocate_uri_satellite_state(&self, old_uri: &str, new_uri: Option<&str>) {
        {
            let mut doc_tokens = self.state.doc_tokens.write();
            let tokens = doc_tokens.remove(old_uri);
            if let Some(new) = new_uri {
                doc_tokens.remove(new);
                if let Some(tokens) = tokens {
                    doc_tokens.insert(new.to_string(), tokens);
                }
            }
        }
        let mut dropped_names: Vec<u64> = Vec::new();
        {
            let mut type_uses = self.state.type_uses.write();
            let uses = type_uses.remove(old_uri);
            let moved = uses.is_some();
            let discarded = if let Some(new) = new_uri {
                let replaced = type_uses.remove(new);
                if let Some(uses) = uses {
                    type_uses.insert(new.to_string(), uses);
                }
                replaced
            } else {
                uses
            };
            if moved || discarded.is_some() {
                self.state
                    .type_uses_revision
                    .fetch_add(1, Ordering::Release);
            }
            if let Some(discarded) = discarded {
                let gone: std::collections::HashSet<String> = discarded
                    .changed_names(&Default::default())
                    .into_iter()
                    .collect();
                dropped_names.extend(name_tokens(&gone));
            }
        }
        {
            let mut live = self.loc_live_overlay_mut();
            let keys = live.remove(old_uri);
            if let Some(new) = new_uri {
                live.remove(new);
                if let Some(keys) = keys {
                    live.insert(new.to_string(), keys);
                }
            }
        }
        {
            let mut watched = self.loc_watched_overlay_mut();
            let keys = watched.remove(old_uri);
            if let Some(new) = new_uri {
                watched.remove(new);
                if let Some(keys) = keys {
                    watched.insert(new.to_string(), keys);
                }
            }
        }
        {
            let mut loc_text = self.state.loc_text.write();
            match new_uri {
                Some(new) => loc_text.rename_file(old_uri, new),
                None => loc_text.remove_file(old_uri),
            }
        }
        {
            let mut loc_locations = self.state.loc_locations.write();
            match new_uri {
                Some(new) => loc_locations.rename_file(old_uri, new),
                None => loc_locations.remove_file(old_uri),
            }
        }
        // The new path may no longer export the old definitions.
        {
            let mut info = self.state.info_service.write();
            dropped_names.extend(export_name_tokens(&info, old_uri));
            info.clear_file(old_uri);
        }
        self.bump_info_revision();
        if let Some(name) = self.remove_inline_script(old_uri) {
            self.state
                .pending_changed_names
                .lock()
                .insert(name_token_hash(&name));
        }
        if !dropped_names.is_empty() {
            self.state
                .pending_changed_names
                .lock()
                .extend(dropped_names);
        }
        // Path-bound caches never follow a rename.
        self.state.watched_signatures.lock().remove(old_uri);
        self.state.completion_generation.lock().remove(old_uri);
        {
            let mut fresh = self.state.fresh_ast_cache.lock();
            if fresh.as_ref().is_some_and(|cached| cached.uri == old_uri) {
                *fresh = None;
            }
        }
        // The document version/hash checks reject any in-flight old-path install.
        let stale_validation = self.state.debounce_handles.lock().remove(old_uri);
        if let Some(validation) = stale_validation {
            validation.cancel();
        }
        // Invalidate snapshot-derived caches keyed on this counter.
        self.state.edit_generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Warn the user once per URI and reason that an open or change was
    /// refused, so an editor that shows nothing for the document knows why
    /// without the server loading the refused buffer (#1137).
    async fn report_document_refusal(&self, uri: &str, reason: &'static str, message: String) {
        if self.state.record_document_refusal(uri, reason) {
            self.client
                .show_message(MessageType::WARNING, message)
                .await;
        }
    }

    /// Finish an admitted ignored edit without scheduling validation. Bind the empty
    /// diagnostic publication to the admitted version and contents, just as for validation.
    async fn finish_ignored_edit(&self, uri: &str, version: i32, source_hash: u64) {
        self.clear_ignored_file_state(uri);
        self.update_doc_tokens(uri, None);
        self.invalidate_semantic_tokens(uri);
        if let Ok(url) = Url::parse(uri) {
            self.publish_filtered(url, Vec::new(), Some(version), Some(source_hash))
                .await;
        }
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn did_open_impl(&self, mut params: DidOpenTextDocumentParams) {
        canonicalize_url(&mut params.text_document.uri);
        let uri = params.text_document.uri.to_string();
        let text = params.text_document.text;
        let version = params.text_document.version;
        tracing::debug!(%uri, version, bytes = text.len(), "did_open");

        if uri.len() > MAX_DOCUMENT_URI_BYTES {
            tracing::warn!(bytes = uri.len(), "ignoring didOpen with an oversized URI");
            self.report_document_refusal("", URI_LIMIT_NOTICE, URI_LIMIT_NOTICE.to_string())
                .await;
            return;
        }
        if text.len() > MAX_DOCUMENT_BYTES {
            tracing::warn!(%uri, bytes = text.len(), "ignoring oversized didOpen document");
            let reason = DocumentRejection::TooLarge.reason();
            let message = format!("CWTools did not open {uri}: {reason}.");
            self.report_document_refusal(&uri, reason, message).await;
            return;
        }
        let source_hash = cwtools_cache::workspace::content_hash(&text);
        let text: Arc<str> = Arc::from(text);
        let publication = self.state.diagnostic_publication_lock.lock().await;
        let admission = self.state.open_workspace_document(
            uri.clone(),
            ParsedDoc {
                version,
                text,
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
            source_hash,
            || self.is_workspace_document(&uri),
        );
        if let Err(rejection) = admission {
            tracing::warn!(%uri, reason = rejection.reason(), "ignoring didOpen");
            drop(publication);
            if rejection.warns_user() {
                let message = format!("CWTools did not open {uri}: {}.", rejection.reason());
                self.report_document_refusal(&uri, rejection.reason(), message)
                    .await;
            }
            return;
        }
        drop(publication);
        self.state.clear_document_refusal(&uri);

        if crate::paths::is_loc_file(&uri) {
            self.loc_watched_overlay_mut().remove(&uri);
        }

        if self.is_ignored_uri(&uri) {
            self.finish_ignored_edit(&uri, version, source_hash).await;
            return;
        }

        // Offload validation off the message future so a burst of opens can't hold the
        // bounded request queue (#90). Bump the edit counter so `debounced_validate`'s
        // dependent sweep is tagged and a later edit supersedes it.
        let generation = self.state.edit_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.invalidate_semantic_tokens(&uri);
        self.spawn_debounced_validate(uri, version, generation, ValidateTrigger::DidOpen, 0);
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn did_change_impl(&self, mut params: DidChangeTextDocumentParams) {
        canonicalize_url(&mut params.text_document.uri);
        let uri = params.text_document.uri.to_string();
        let version = params.text_document.version;
        if uri.len() > MAX_DOCUMENT_URI_BYTES {
            tracing::warn!(
                bytes = uri.len(),
                "ignoring didChange with an oversized URI"
            );
            self.report_document_refusal("", URI_LIMIT_NOTICE, URI_LIMIT_NOTICE.to_string())
                .await;
            return;
        }

        let Some(change) = params.content_changes.into_iter().last() else {
            return;
        };
        let text = change.text;
        tracing::debug!(%uri, version, bytes = text.len(), "did_change");
        if text.len() > MAX_DOCUMENT_BYTES {
            tracing::warn!(%uri, bytes = text.len(), "ignoring oversized didChange document");
            let reason = DocumentRejection::TooLarge.reason();
            let message = format!("CWTools ignored the change to {uri}: {reason}.");
            self.report_document_refusal(&uri, reason, message).await;
            return;
        }

        let source_hash = cwtools_cache::workspace::content_hash(&text);
        // Bound here: an argument to the call below would be built under the lock.
        let text = Indexed::new(Arc::<str>::from(text));
        let publication = self.state.diagnostic_publication_lock.lock().await;
        let admission =
            self.state
                .documents
                .lock()
                .change_indexed(&uri, version, text, source_hash);
        if let Err(rejection) = admission {
            tracing::warn!(%uri, reason = rejection.reason(), "ignoring didChange");
            drop(publication);
            if rejection.warns_user() {
                let message = format!(
                    "CWTools ignored the change to {uri}: {}.",
                    rejection.reason()
                );
                self.report_document_refusal(&uri, rejection.reason(), message)
                    .await;
            }
            return;
        }
        drop(publication);
        self.state.clear_document_refusal(&uri);

        if self.is_ignored_uri(&uri) {
            self.finish_ignored_edit(&uri, version, source_hash).await;
            return;
        }

        let generation = self.state.edit_generation.fetch_add(1, Ordering::Relaxed) + 1;
        // Keep the previous token snapshot as a delta base. A delta request
        // can use it when its `previousResultId` is still current, then replace
        // it with tokens for the current buffer.

        // Validate after a short debounce so a burst of keystrokes coalesces into one run; the
        // helper aborts any pending sleeper so a burst can't stack hundreds of tasks (#47).
        self.spawn_debounced_validate(
            uri,
            version,
            generation,
            ValidateTrigger::DidChange,
            DEBOUNCE_MS,
        );
    }

    pub(crate) async fn did_save_impl(&self, mut params: DidSaveTextDocumentParams) {
        canonicalize_url(&mut params.text_document.uri);
        let uri = params.text_document.uri.to_string();
        self.invalidate_semantic_tokens(&uri);
        if self.is_ignored_uri(&uri) {
            let snapshot = {
                let docs = self.state.documents.lock();
                docs.get(&uri)
                    .and_then(|d| docs.content_hash(&uri).map(|hash| (d.version, hash)))
            };
            self.clear_ignored_file_state(&uri);
            self.update_doc_tokens(&uri, None);
            if let (Some((version, source_hash)), Ok(url)) = (snapshot, Url::parse(&uri)) {
                self.publish_filtered(url, Vec::new(), Some(version), Some(source_hash))
                    .await;
            } else if let Ok(url) = Url::parse(&uri) {
                self.publish_if_closed(url, Vec::new(), None).await;
            }
            return;
        }
        // A save isn't an edit, so don't bump the edit counter. Offload the validation like
        // did_change (#90); the entry version guard in `debounced_validate` makes a racing
        // did_change safe.
        let Some((version, validated)) = ({
            let docs = self.state.documents.lock();
            docs.get(&uri).map(|d| (d.version, docs.is_validated(&uri)))
        }) else {
            return;
        };
        if validated {
            tracing::debug!(%uri, version, "didSave already validated at this version");
            return;
        }
        if self.state.debounce_handles.lock().contains_key(&uri) {
            // A pending debounce covers this save; its version guard keeps a stale run
            // from publishing (#90).
            tracing::debug!(%uri, version, "didSave covered by pending validation");
            return;
        }
        let generation = self.state.edit_generation.load(Ordering::Relaxed);
        self.spawn_debounced_validate(uri, version, generation, ValidateTrigger::DidSave, 0);
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn did_close_impl(&self, mut params: DidCloseTextDocumentParams) {
        canonicalize_url(&mut params.text_document.uri);
        let uri = params.text_document.uri.to_string();
        self.state.clear_document_refusal(&uri);
        self.invalidate_semantic_tokens(&uri);
        tracing::debug!(%uri, "did_close");
        let publication = self.state.diagnostic_publication_lock.lock().await;
        let closed_doc = self.state.documents.lock().remove(&uri);
        drop(publication);
        let Some(closed_doc) = closed_doc else {
            return;
        };
        let pending_validation = self.state.debounce_handles.lock().remove(&uri);
        if let Some(validation) = pending_validation {
            validation.cancel();
            let _ = validation.finished.await;
        }

        if self.state.documents.lock().contains_key(&uri) {
            return;
        }
        if self.is_ignored_uri(&uri) {
            self.clear_ignored_file_state(&uri);
            {
                let documents = self.state.documents.lock();
                if documents.contains_key(&uri) {
                    return;
                }
                self.state.completion_generation.lock().remove(&uri);
                let mut fresh = self.state.fresh_ast_cache.lock();
                if fresh.as_ref().is_some_and(|cached| cached.uri == uri) {
                    *fresh = None;
                }
            }
            cwtools_profiling::log_rss("did_close");
            if !self.state.documents.lock().contains_key(&uri) {
                self.publish_if_closed(params.text_document.uri, vec![], None)
                    .await;
            }
            self.request_code_lens_refresh().await;
            return;
        }
        let disk_loc_text = if crate::paths::is_loc_file(&uri) {
            let roots = self.state.config.read().authorized_roots.clone();
            let uri_for_read = uri.clone();
            tokio::task::spawn_blocking(move || {
                crate::access::read_authorized_text(
                    &uri_for_read,
                    &roots,
                    crate::access::MAX_URI_READ_BYTES,
                )
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };

        let disk_loc_keys = disk_loc_text.as_ref().map(|text| {
            let path = crate::paths::uri_to_path_str(&uri);
            let game = self.state.config.read().game();
            tokio::task::block_in_place(|| crate::validate::loc_keys_of(text, &path, game))
        });

        let (exports_before, names_before) = {
            let info = self.state.info_service.read();
            (
                info.export_fingerprint(&uri),
                export_name_tokens(&info, &uri),
            )
        };
        let disk_ast = if !crate::paths::has_loc_ext(&uri) && !crate::paths::is_cwt_file(&uri) {
            let roots = self.state.config.read().authorized_roots.clone();
            let table = self.state.string_table.clone();
            let uri = uri.clone();
            let buffer_text = Arc::clone(&closed_doc.text);
            tokio::task::spawn_blocking(move || {
                use crate::access::{FileRead, MAX_URI_READ_BYTES, read_authorized};
                match read_authorized(&uri, &roots, MAX_URI_READ_BYTES) {
                    FileRead::Text(text) => DiskState::Parsed {
                        parsed: cwtools_parser::parser::parse_string(&text, &table),
                        discarded_edits: text != *buffer_text,
                        text,
                    },
                    FileRead::Missing | FileRead::Refused => DiskState::Absent,
                }
            })
            .await
            .unwrap_or(DiskState::Absent)
        } else {
            DiskState::Absent
        };

        let (exports_after, names_after, generation, changed_loc_keys) = {
            let mut doc_tokens = self.state.doc_tokens.write();
            let documents = self.state.documents.lock();
            if documents.contains_key(&uri) {
                return;
            }

            match &disk_ast {
                DiskState::Parsed { parsed, text, .. } => {
                    let ws_prefix = self.state.config.read().workspace_prefix.clone();
                    let logical_path = logical_path_from_uri(&uri, &ws_prefix);
                    self.index_parsed_file_as(&uri, parsed, None, &logical_path, false);
                    // (#259).
                    if let Some(name) = self.refresh_inline_script(&uri, text) {
                        self.state
                            .pending_changed_names
                            .lock()
                            .insert(name_token_hash(&name));
                    }
                }
                DiskState::Absent => {
                    self.state.info_service.write().clear_file(&uri);
                    self.bump_info_revision();
                    // Gone from disk too, so it can no longer expand at its callers; queue
                    // its name for the sweep below (#259).
                    if let Some(name) = self.remove_inline_script(&uri) {
                        self.state
                            .pending_changed_names
                            .lock()
                            .insert(name_token_hash(&name));
                    }
                    if let Some(uses) = self.state.type_uses.write().remove(&uri) {
                        let dropped = uses.changed_names(&Default::default());
                        if !dropped.is_empty() {
                            self.state
                                .type_uses_revision
                                .fetch_add(1, Ordering::Release);
                            self.state
                                .pending_changed_names
                                .lock()
                                .extend(name_tokens(&dropped));
                        }
                    }
                }
            }
            doc_tokens.remove(&uri);
            // A watched save may have been consumed while this document was
            // open. Replace its live keys with the actual disk keys before a
            // later didOpen can install another live overlay.
            let mut live = self.loc_live_overlay_mut();
            let mut watched = self.loc_watched_overlay_mut();
            let old_live = live.remove(&uri);
            let old_watched = watched.remove(&uri);
            let previous = old_live.or(old_watched).unwrap_or_default();
            let changed_loc_keys = if let Some(keys) = disk_loc_keys {
                let changed = previous.symmetric_difference(&keys).cloned().collect();
                watched.insert(uri.clone(), keys);
                changed
            } else {
                previous
            };
            drop(watched);
            drop(live);
            self.state.completion_generation.lock().remove(&uri);
            {
                let mut fresh = self.state.fresh_ast_cache.lock();
                if fresh.as_ref().is_some_and(|cached| cached.uri == uri) {
                    *fresh = None;
                }
            }

            let info = self.state.info_service.read();
            (
                info.export_fingerprint(&uri),
                export_name_tokens(&info, &uri),
                self.state.edit_generation.fetch_add(1, Ordering::Relaxed) + 1,
                changed_loc_keys,
            )
        };

        self.refresh_open_reference_sites();

        // The slot covers only the CPU-heavy tail — type-uses refresh, the disk
        // loc validation and the dependent sweep — not the disk reads and index
        // write above, so a keystroke queued behind a close waits less (#477).
        let Some(_permit) = self.validation_permit().await else {
            return;
        };

        // A close that discarded unsaved edits leaves `type_uses` describing text that never
        // reached disk, and no watched event fires to fix it, so a restored reference would
        // keep a false CW239 until the next full scan (#133). Rebuild the uses from the disk AST.
        if let DiskState::Parsed {
            parsed,
            discarded_edits: true,
            ..
        } = &disk_ast
            && !self.state.documents.lock().contains_key(&uri)
        {
            // block_in_place: a whole-file validate, the same sync CPU work the keystroke
            // path fences (#87).
            tokio::task::block_in_place(|| self.refresh_type_uses_from_parsed(&uri, parsed));
        }

        cwtools_profiling::log_rss("did_close");
        if !self.state.documents.lock().contains_key(&uri) {
            self.publish_if_closed(params.text_document.uri, vec![], None)
                .await;
            if let Some(text) = disk_loc_text
                && !self.state.documents.lock().contains_key(&uri)
            {
                let (diagnostics, _) = self
                    .parse_and_validate(&uri, &text, ValidateTrigger::DidClose, None)
                    .await;
                if !self.state.documents.lock().contains_key(&uri)
                    && let Ok(uri_obj) = Url::parse(&uri)
                {
                    self.publish_gated_if_closed(
                        uri_obj,
                        diagnostics,
                        Some(cwtools_cache::workspace::content_hash(&text)),
                    )
                    .await;
                }
            }
        }

        if !changed_loc_keys.is_empty() {
            self.refresh_after_watched_loc_changes(&changed_loc_keys)
                .await;
        }

        let mut changed_names: NameTokens = names_before
            .symmetric_difference(&names_after)
            .copied()
            .collect();
        changed_names.extend(self.state.pending_changed_names.lock().drain());
        if exports_before != exports_after || !changed_names.is_empty() {
            self.revalidate_open_dependents(
                &uri,
                generation,
                (!changed_names.is_empty()).then_some(&changed_names),
            )
            .await;
        }
        self.sweep_pending_exports(generation).await;
        self.refresh_province_report(&uri).await;
        self.request_code_lens_refresh().await;
    }
}

#[tower_lsp::async_trait]
impl LanguageServer for Backend {
    async fn initialize(&self, params: InitializeParams) -> Result<InitializeResult> {
        self.wait_for_notifications().await;
        self.initialize_impl(params).await
    }

    async fn initialized(&self, _params: InitializedParams) {
        self.client
            .log_message(MessageType::INFO, "CWTools server initialized!")
            .await;
        self.warn_inactive_roots().await;

        if self
            .state
            .watched_files_dynamic_registration
            .load(Ordering::Relaxed)
        {
            // The watched-file handler sorts and filters paths. The bundled extension
            // relies on this watcher and forwards only rules files outside the workspace.
            let registration = Registration {
                id: "cwtools-watched-files".to_string(),
                method: "workspace/didChangeWatchedFiles".to_string(),
                register_options: Some(serde_json::json!({
                    "watchers": [{ "globPattern": "**/*" }],
                })),
            };
            if let Err(error) = self.client.register_capability(vec![registration]).await {
                self.client
                    .log_message(
                        MessageType::WARNING,
                        format!("Could not register watched-file notifications: {error}"),
                    )
                    .await;
            }
        }

        self.state
            .handshake_complete
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let deferred = std::mem::take(&mut *self.state.deferred_rule_diagnostics.lock());
        for (uri, diags) in deferred {
            if let Ok(url) = uri.parse() {
                self.publish_if_closed(url, diags, None).await;
            }
        }
        let deferred_msgs = std::mem::take(&mut *self.state.deferred_rules_messages.lock());
        for msg in deferred_msgs {
            match msg {
                DeferredRulesMessage::Log(text) => {
                    self.client.log_message(MessageType::ERROR, text).await;
                }
                DeferredRulesMessage::Toast(text) => {
                    self.client.show_message(MessageType::ERROR, text).await;
                }
            }
        }

        let client = self.client.clone();
        let state = self.state.clone();
        let watch_state = self.state.clone();
        let handle = tokio::spawn(async move {
            let backend = Backend { client, state };
            // The first managed checkout triggers its own scan. Still offer limited
            // diagnostics if the fetch stalls, fails or the client never reloads.
            if backend.state.config.read().defer_initial_scan {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                if backend.state.index_ready.load(Ordering::Relaxed) {
                    return;
                }
            }
            backend.validate_entire_workspace(false).await;
        });
        tokio::spawn(async move {
            if let Err(e) = handle.await {
                tracing::error!("validate_entire_workspace panicked: {}", e);
                watch_state
                    .index_ready
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });

        let reindex_client = self.client.clone();
        let reindex_state = self.state.clone();
        tokio::spawn(async move {
            // Each pass is already panic-safe; this wraps the loop's own task so a panic in its
            // scaffolding is logged instead of silently ending periodic reindexing (#155).
            crate::scan::spawn_logging_panics("background reindex loop", async move {
                Backend {
                    client: reindex_client,
                    state: reindex_state,
                }
                .background_reindex_loop()
                .await;
            })
            .await;
        });
    }

    async fn shutdown(&self) -> Result<()> {
        self.state.shutdown.send_replace(true);
        // A publish already past the flag check finishes before the response goes out.
        drop(self.state.diagnostic_publication_lock.lock().await);
        self.wait_for_notifications().await;
        Ok(())
    }

    async fn did_change_configuration(&self, params: DidChangeConfigurationParams) {
        let backend = self.clone();
        self.enqueue_notification(async move {
            backend.did_change_configuration_impl(params).await;
        })
        .await;
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        // Cheap, and the background-reindex idle clock wants the real arrival
        // time rather than the time the queue got to this notification.
        self.mark_activity();
        let backend = self.clone();
        self.enqueue_notification(async move { backend.did_open_impl(params).await })
            .await;
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        self.mark_activity();
        let backend = self.clone();
        self.enqueue_notification(async move { backend.did_change_impl(params).await })
            .await;
    }

    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        let backend = self.clone();
        self.enqueue_notification(async move { backend.did_save_impl(params).await })
            .await;
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let backend = self.clone();
        self.enqueue_notification(async move { backend.did_close_impl(params).await })
            .await;
    }
    async fn hover(&self, mut params: HoverParams) -> Result<Option<Hover>> {
        self.wait_for_notifications().await;
        self.mark_activity();
        canonicalize_url(&mut params.text_document_position_params.text_document.uri);
        self.hover_impl(params).await
    }

    async fn code_lens(&self, mut params: CodeLensParams) -> Result<Option<Vec<CodeLens>>> {
        self.wait_for_notifications().await;
        self.mark_activity();
        canonicalize_url(&mut params.text_document.uri);
        self.code_lens_impl(params).await
    }

    async fn code_lens_resolve(&self, lens: CodeLens) -> Result<CodeLens> {
        self.wait_for_notifications().await;
        self.mark_activity();
        self.code_lens_resolve_impl(lens).await
    }

    async fn completion(&self, mut params: CompletionParams) -> Result<Option<CompletionResponse>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document_position.text_document.uri);
        let mut response = self.completion_impl(params).await;
        if self
            .state
            .completion_label_details
            .load(std::sync::atomic::Ordering::Relaxed)
            && let Ok(Some(resp)) = response.as_mut()
        {
            match resp {
                CompletionResponse::Array(items) => crate::completion::apply_label_details(items),
                CompletionResponse::List(list) => {
                    crate::completion::apply_label_details(&mut list.items)
                }
            }
        }
        response
    }

    async fn completion_resolve(&self, item: CompletionItem) -> Result<CompletionItem> {
        self.wait_for_notifications().await;
        Ok(self.completion_resolve_impl(item))
    }

    async fn goto_definition(
        &self,
        mut params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        self.wait_for_notifications().await;
        self.mark_activity();
        canonicalize_url(&mut params.text_document_position_params.text_document.uri);
        self.goto_definition_impl(params).await
    }

    async fn references(&self, mut params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        self.wait_for_notifications().await;
        self.mark_activity();
        canonicalize_url(&mut params.text_document_position.text_document.uri);
        self.references_impl(params).await
    }

    async fn prepare_call_hierarchy(
        &self,
        mut params: CallHierarchyPrepareParams,
    ) -> Result<Option<Vec<CallHierarchyItem>>> {
        self.wait_for_notifications().await;
        self.mark_activity();
        canonicalize_url(&mut params.text_document_position_params.text_document.uri);
        self.prepare_call_hierarchy_impl(params).await
    }

    async fn incoming_calls(
        &self,
        params: CallHierarchyIncomingCallsParams,
    ) -> Result<Option<Vec<CallHierarchyIncomingCall>>> {
        self.wait_for_notifications().await;
        self.mark_activity();
        self.incoming_calls_impl(params).await
    }

    async fn outgoing_calls(
        &self,
        params: CallHierarchyOutgoingCallsParams,
    ) -> Result<Option<Vec<CallHierarchyOutgoingCall>>> {
        self.wait_for_notifications().await;
        self.mark_activity();
        self.outgoing_calls_impl(params).await
    }

    async fn document_symbol(
        &self,
        mut params: DocumentSymbolParams,
    ) -> Result<Option<DocumentSymbolResponse>> {
        self.wait_for_notifications().await;
        self.mark_activity();
        canonicalize_url(&mut params.text_document.uri);
        self.document_symbol_impl(params).await
    }

    async fn symbol(
        &self,
        params: WorkspaceSymbolParams,
    ) -> Result<Option<Vec<SymbolInformation>>> {
        self.wait_for_notifications().await;
        self.mark_activity();
        self.symbol_request_impl(params).await
    }

    async fn folding_range(
        &self,
        mut params: FoldingRangeParams,
    ) -> Result<Option<Vec<FoldingRange>>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.folding_range_impl(params).await
    }

    async fn formatting(
        &self,
        mut params: DocumentFormattingParams,
    ) -> Result<Option<Vec<TextEdit>>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.formatting_impl(params).await
    }

    async fn range_formatting(
        &self,
        mut params: DocumentRangeFormattingParams,
    ) -> Result<Option<Vec<TextEdit>>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.range_formatting_impl(params).await
    }

    async fn document_highlight(
        &self,
        mut params: DocumentHighlightParams,
    ) -> Result<Option<Vec<DocumentHighlight>>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document_position_params.text_document.uri);
        self.document_highlight_impl(params).await
    }

    async fn selection_range(
        &self,
        mut params: SelectionRangeParams,
    ) -> Result<Option<Vec<SelectionRange>>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.selection_range_impl(params).await
    }

    async fn document_link(
        &self,
        mut params: DocumentLinkParams,
    ) -> Result<Option<Vec<DocumentLink>>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.document_link_impl(params).await
    }

    async fn prepare_rename(
        &self,
        mut params: TextDocumentPositionParams,
    ) -> Result<Option<PrepareRenameResponse>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.prepare_rename_impl(params).await
    }

    async fn rename(&self, mut params: RenameParams) -> Result<Option<WorkspaceEdit>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document_position.text_document.uri);
        self.rename_impl(params).await
    }

    async fn code_action(
        &self,
        mut params: CodeActionParams,
    ) -> Result<Option<CodeActionResponse>> {
        self.wait_for_notifications().await;
        self.mark_activity();
        canonicalize_url(&mut params.text_document.uri);
        self.code_action_impl(params).await
    }

    async fn inlay_hint(&self, mut params: InlayHintParams) -> Result<Option<Vec<InlayHint>>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.inlay_hint_impl(params).await
    }

    async fn semantic_tokens_full(
        &self,
        mut params: SemanticTokensParams,
    ) -> Result<Option<SemanticTokensResult>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.semantic_tokens_full_impl(params).await
    }

    async fn semantic_tokens_full_delta(
        &self,
        mut params: SemanticTokensDeltaParams,
    ) -> Result<Option<SemanticTokensFullDeltaResult>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.semantic_tokens_full_delta_impl(params).await
    }

    async fn semantic_tokens_range(
        &self,
        mut params: SemanticTokensRangeParams,
    ) -> Result<Option<SemanticTokensRangeResult>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.semantic_tokens_range_impl(params).await
    }

    async fn document_color(
        &self,
        mut params: DocumentColorParams,
    ) -> Result<Vec<ColorInformation>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.document_color_impl(params).await
    }

    async fn color_presentation(
        &self,
        mut params: ColorPresentationParams,
    ) -> Result<Vec<ColorPresentation>> {
        self.wait_for_notifications().await;
        canonicalize_url(&mut params.text_document.uri);
        self.color_presentation_impl(params).await
    }

    async fn execute_command(&self, params: ExecuteCommandParams) -> Result<Option<Value>> {
        self.wait_for_notifications().await;
        self.execute_command_impl(params).await
    }

    async fn did_change_watched_files(&self, mut params: DidChangeWatchedFilesParams) {
        let backend = self.clone();
        self.enqueue_notification(async move {
            for change in &mut params.changes {
                canonicalize_url(&mut change.uri);
            }
            backend.did_change_watched_files_impl(params).await;
        })
        .await;
    }

    async fn did_create_files(&self, mut params: CreateFilesParams) {
        let backend = self.clone();
        self.enqueue_notification(async move {
            for f in &mut params.files {
                canonicalize_uri_string(&mut f.uri);
                backend.invalidate_semantic_tokens(f.uri.as_str());
            }
            backend.request_semantic_refresh().await;
        })
        .await;
    }

    async fn did_rename_files(&self, mut params: RenameFilesParams) {
        let backend = self.clone();
        self.enqueue_notification(async move {
            for f in &mut params.files {
                canonicalize_uri_string(&mut f.old_uri);
                canonicalize_uri_string(&mut f.new_uri);
                let old = f.old_uri.as_str();
                let new = f.new_uri.as_str();
                if backend.move_open_document(old, new).await {
                    let old_uri = old.to_string();
                    let new_uri = new.to_string();
                    // Move cached tokens to the new URI so delta resumes. Bound to a `let` so the
                    // take's guard drops before the insert re-locks the same non-reentrant
                    // mutex (#334).
                    let moved_tokens = backend.state.semantic_tokens_cache.lock().remove(&old_uri);
                    if let Some(entry) = moved_tokens {
                        backend
                            .state
                            .semantic_tokens_cache
                            .lock()
                            .insert(new_uri, entry);
                    } else {
                        backend.invalidate_semantic_tokens(&new_uri);
                    }
                    backend.invalidate_semantic_tokens(&old_uri);
                } else {
                    backend.invalidate_semantic_tokens(old);
                    backend.invalidate_semantic_tokens(new);
                    // Closed files can also have URI-keyed index entries.
                    let _publication = backend.state.diagnostic_publication_lock.lock().await;
                    backend.relocate_uri_satellite_state(old, Some(new));
                }
                if let Ok(old_url) = Url::parse(old) {
                    backend.publish_if_closed(old_url, Vec::new(), None).await;
                }
            }
            backend.request_semantic_refresh().await;
            backend.request_code_lens_refresh().await;
        })
        .await;
    }

    async fn did_delete_files(&self, mut params: DeleteFilesParams) {
        let backend = self.clone();
        self.enqueue_notification(async move {
            for f in &mut params.files {
                canonicalize_uri_string(&mut f.uri);
                backend.invalidate_semantic_tokens(f.uri.as_str());
            }
            backend.request_semantic_refresh().await;
            backend.request_code_lens_refresh().await;
        })
        .await;
    }

    async fn did_change_workspace_folders(&self, params: DidChangeWorkspaceFoldersParams) {
        let backend = self.clone();
        self.enqueue_notification(async move {
            backend.did_change_workspace_folders_impl(params).await;
        })
        .await;
    }
}
