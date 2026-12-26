use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use cwtools_parser::ast::ParsedFile;
use cwtools_rules::rules_types::{NewRule, RootRule, RuleSet, RuleType};
use cwtools_validation::position::{rules_at_pos, value_rules_for_key};

use crate::meta_names::{MetaBlocks, is_name_char};
use crate::paths::{
    current_token_range_in_line, current_token_text_in_line, current_token_text_with_encoding,
    line_at, logical_path_from_uri, lsp_pos_to_source_in_line, suffix_in_line, value_key_in_line,
};
use crate::state::{LineIndex, ModifierScopes};
use crate::{AstSource, Backend, CompletionCacheEntry};

use super::gui_entries::gui_entries;
use super::{
    BuildFilter, CONTEXT_CAP, CONTEXT_COMPLETE_THRESHOLD, ValueCompletionSets, anchor_items,
    anchor_names, best_matches, completions_from_rules, completions_from_rules_with, cwt,
    filter_by_token, keep_typed_operator, loc_completions, loc_keys, prepare_context_items,
    root_type_snippets, scope_names, sort_for_kind, value_completions, value_rules_need_loc_keys,
    variable_names,
};

// The identifier replacement range excludes any quotes already typed.
fn reuse_value_quotes(items: &mut [CompletionItem], line: &str, end: usize, token: &str) {
    if !line[..end - token.len()].ends_with('"') {
        return;
    }
    let closed = line[end..].starts_with('"');
    for item in items {
        if let Some(text) = &mut item.insert_text
            && text.starts_with('"')
            && text.ends_with('"')
        {
            text.remove(0);
            if closed {
                text.pop();
            }
        }
    }
}

fn completion_request_is_current(
    generations: &HashMap<String, u64>,
    uri: &str,
    request_id: u64,
) -> bool {
    generations.get(uri).copied() == Some(request_id)
}

fn scripted_loc_child_rules(
    ruleset: &RuleSet,
) -> Option<&[(RuleType, cwtools_rules::rules_types::Options)]> {
    ruleset.root_rules.iter().find_map(|root| {
        let RootRule::TypeRule(name, (RuleType::NodeRule { rules, .. }, _)) = root else {
            return None;
        };
        name.eq_ignore_ascii_case("scripted_loc")
            .then_some(rules.as_ref())
    })
}

fn fallback_scripted_loc_items() -> Vec<CompletionItem> {
    vec![
        CompletionItem {
            label: "name".to_string(),
            kind: Some(CompletionItemKind::FIELD),
            insert_text: Some("name = $0".to_string()),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            sort_text: Some("1_name".to_string()),
            ..Default::default()
        },
        CompletionItem {
            label: "text".to_string(),
            kind: Some(CompletionItemKind::FIELD),
            insert_text: Some("text = {\n\t$0\n}".to_string()),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            sort_text: Some("1_text".to_string()),
            ..Default::default()
        },
    ]
}

type RulesSnapshot = (
    Option<Arc<RuleSet>>,
    Arc<HashSet<String>>,
    Arc<ModifierScopes>,
    Option<Arc<cwtools_game::scope_registry::ScopeRegistry>>,
);

/// Phase timings for one completion request, logged once at whichever exit it takes.
struct CompletionTimings {
    start: Instant,
    ast: Duration,
    rules: Duration,
    build: Duration,
}

impl CompletionTimings {
    fn start() -> Self {
        Self {
            start: Instant::now(),
            ast: Duration::ZERO,
            rules: Duration::ZERO,
            build: Duration::ZERO,
        }
    }

    fn log(&self, items: usize, strategy: &str, path: &str, ast_source: &str) {
        let incomplete = strategy == "filtered";
        tracing::info!(
            target: "cwtools_completion",
            total_us = self.start.elapsed().as_micros() as u64,
            ast_us = self.ast.as_micros() as u64,
            rules_us = self.rules.as_micros() as u64,
            build_us = self.build.as_micros() as u64,
            items,
            incomplete,
            strategy,
            path,
            ast_source,
        );
    }
}

impl Backend {
    fn completion_loc_keys(&self, token: &str) -> HashSet<String> {
        let index = self.state.loc_key_index.read().clone();
        if let Some(index) = index {
            let overlay = self.state.loc_live_overlay.read();
            let watched = self.state.loc_watched_overlay.read();
            return index.select(
                token,
                overlay
                    .values()
                    .chain(watched.values())
                    .flat_map(|keys| keys.iter().map(String::as_str)),
                CONTEXT_CAP,
            );
        }
        let overlay_keys = self.loc_overlay_keys();
        let index_guard = self.state.loc_index.read();
        let keys = index_guard
            .as_deref()
            .map(|index| index.union())
            .into_iter()
            .flat_map(|keys| keys.iter().map(AsRef::as_ref))
            .chain(overlay_keys.iter().map(String::as_str));
        loc_keys::select_loc_keys(keys, token, CONTEXT_CAP)
    }

    #[tracing::instrument(
        skip_all,
        fields(
            uri = %params.text_document_position.text_document.uri,
            line = params.text_document_position.position.line,
            col = params.text_document_position.position.character,
        )
    )]
    pub(crate) async fn completion_impl(
        &self,
        params: CompletionParams,
    ) -> Result<Option<CompletionResponse>> {
        tokio::task::block_in_place(|| self.completion_impl_sync(params))
    }

    fn completion_impl_sync(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        self.mark_activity();
        let mut timings = CompletionTimings::start();

        let uri = params.text_document_position.text_document.uri.to_string();
        let pos = params.text_document_position.position;
        let position_encoding = self.state.config.read().position_encoding.clone();

        if crate::paths::is_cwt_file(&uri) {
            let text = self
                .state
                .documents
                .lock()
                .get(&uri)
                .map(|doc| Arc::clone(&doc.text))
                .unwrap_or_default();
            let range = cwt::cwt_completion_range(&text, pos, &position_encoding);
            let token = current_token_text_with_encoding(
                &text,
                pos.line,
                pos.character,
                range.start.character,
                &position_encoding,
            );
            let filter_token = token
                .split_once('[')
                .map_or(token.as_str(), |(head, _)| head);
            let mut items = filter_by_token(
                cwt::cwt_completions(&text, pos, &position_encoding),
                filter_token,
            );
            let line = line_at(&text, None, pos.line);
            keep_typed_operator(
                &mut items,
                suffix_in_line(line, pos.character, &position_encoding),
            );
            anchor_items(&mut items, range);
            let strategy = if items.is_empty() { "none" } else { "complete" };
            timings.log(items.len(), strategy, "cwt", AstSource::None.as_str());
            return Ok(
                (!items.is_empty()).then_some(CompletionResponse::List(CompletionList {
                    is_incomplete: true,
                    items,
                })),
            );
        }

        if !crate::paths::is_loc_file(&uri) && !crate::paths::is_script_file(&uri) {
            timings.log(0, "none", "unsupported", AstSource::None.as_str());
            return Ok(None);
        }
        let my_generation = {
            let documents = self.state.documents.lock();
            if !documents.contains_key(&uri) {
                return Ok(None);
            }
            let request_id = self
                .state
                .next_completion_id
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.state
                .completion_generation
                .lock()
                .insert(uri.clone(), request_id);
            request_id
        };
        let is_stale = || {
            !completion_request_is_current(
                &self.state.completion_generation.lock(),
                &uri,
                my_generation,
            )
        };
        if is_stale() {
            timings.log(0, "none", "none", AstSource::None.as_str());
            return Ok(None);
        }

        let (ws_prefix, language, scope_checks, var_checks) = {
            let cfg = self.state.config.read();
            (
                cfg.workspace_prefix.clone(),
                cfg.language.clone(),
                cfg.scope_checks,
                cfg.var_checks,
            )
        };
        let logical_path = logical_path_from_uri(&uri, &ws_prefix);

        let (doc_text, line_index): (Arc<str>, Option<Arc<LineIndex>>) = {
            let docs = self.state.documents.lock();
            let text = docs.text_of(&uri).unwrap_or_default();
            let index = docs.line_index_for_text(&uri, &text);
            (text, index)
        };
        let cursor_line = line_at(&doc_text, line_index.as_deref(), pos.line);
        let after_cursor = suffix_in_line(cursor_line, pos.character, &position_encoding);
        let (lsp_line, lsp_col) = lsp_pos_to_source_in_line(cursor_line, pos, &position_encoding);
        let replace_range =
            current_token_range_in_line(cursor_line, pos.line, pos.character, &position_encoding);
        let token = current_token_text_in_line(
            cursor_line,
            pos.character,
            replace_range.start.character,
            &position_encoding,
        );
        let (ruleset_arc, modifier_keys_arc, modifier_scopes_arc, scope_registry_arc): RulesSnapshot = {
            let rules_guard = self.state.rules.read();
            (
                rules_guard.ruleset.clone(),
                rules_guard.modifier_keys.clone(),
                rules_guard.modifier_scopes.clone(),
                rules_guard.scope_registry.clone(),
            )
        };
        if is_stale() {
            timings.log(0, "none", "none", AstSource::None.as_str());
            return Ok(None);
        }

        if crate::paths::is_scripted_loc_file(&uri)
            && scope_names::in_scripted_loc_key_context(&doc_text, pos, &position_encoding)
        {
            let t_build = Instant::now();
            let mut items = ruleset_arc
                .as_deref()
                .and_then(|ruleset| scripted_loc_child_rules(ruleset).map(|rules| (ruleset, rules)))
                .map(|(ruleset, rules)| {
                    let info_guard = self.state.info_service.read();
                    // Uncapped: this list is returned whole and marked complete.
                    completions_from_rules_with(
                        rules,
                        ruleset,
                        &info_guard,
                        &language,
                        &modifier_keys_arc,
                        &modifier_scopes_arc,
                        scope_registry_arc.as_deref(),
                        None,
                        BuildFilter::uncapped(&token),
                    )
                    .0
                })
                .unwrap_or_else(fallback_scripted_loc_items);
            timings.build = t_build.elapsed();
            items = filter_by_token(items, &token);
            keep_typed_operator(&mut items, after_cursor);
            anchor_items(&mut items, replace_range);
            timings.log(
                items.len(),
                if items.is_empty() { "none" } else { "context" },
                "scripted-loc",
                AstSource::None.as_str(),
            );
            return Ok(
                (!items.is_empty()).then_some(CompletionResponse::List(CompletionList {
                    is_incomplete: false,
                    items,
                })),
            );
        }

        if crate::paths::is_loc_file(&uri) {
            let context = scope_names::loc_completion_context(&doc_text, pos, &position_encoding);
            let loc_range =
                scope_names::loc_completion_range(&doc_text, pos, context, &position_encoding);
            let loc_token = current_token_text_in_line(
                cursor_line,
                pos.character,
                loc_range.start.character,
                &position_encoding,
            );
            let t_build = Instant::now();
            let loc_keys = if context == scope_names::LocCompletionContext::DataFunction {
                HashSet::new()
            } else {
                self.completion_loc_keys(&loc_token)
            };
            let items =
                loc_completions(&loc_keys, &language, scope_registry_arc.as_deref(), context);
            timings.build = t_build.elapsed();
            let mut items = filter_by_token(items, &loc_token);
            anchor_items(&mut items, loc_range);
            timings.log(
                items.len(),
                if items.is_empty() { "none" } else { "filtered" },
                "loc",
                AstSource::None.as_str(),
            );
            return Ok(
                (!items.is_empty()).then_some(CompletionResponse::List(CompletionList {
                    is_incomplete: true,
                    items,
                })),
            );
        }

        // The dot of a decimal does not end a scope, so no name can follow it.
        if token.contains('.') && token.parse::<f64>().is_ok() {
            timings.log(0, "none", "number", AstSource::None.as_str());
            return Ok(None);
        }

        let t_ast = Instant::now();
        let mut ast_source = AstSource::None;
        let effective_ast: Option<Arc<ParsedFile>> = self.ast_snapshot(&uri).map(|snapshot| {
            ast_source = snapshot.source;
            snapshot.ast
        });
        timings.ast = t_ast.elapsed();
        // This reads a file, so it comes before the locks below.
        let gui_block = effective_ast
            .as_deref()
            .and_then(|ast| self.gui_block_at(ast, &logical_path, (lsp_line, lsp_col)));
        let mut context_is_clean = false;
        let constants = |ast: &_, info: &_| {
            super::constant_items(ast, &self.state.string_table, info, &language)
        };
        let before_token = cursor_line.len() - after_cursor.len() - token.len();
        let in_brackets =
            cursor_line[..before_token].ends_with('[') && token.chars().all(is_name_char);
        let meta_blocks = |ast: &ParsedFile| {
            MetaBlocks::around(
                (lsp_line, lsp_col),
                ast,
                &self.state.string_table,
                &doc_text,
            )
        };
        let context_items: Option<(Vec<CompletionItem>, usize, bool)> =
            match (effective_ast, ruleset_arc.as_ref()) {
                // Only a constant starts with `@`.
                (Some(ast), _) if token.starts_with('@') => {
                    let info = self.state.info_service.read();
                    Some((constants(&ast, &info), 0, true))
                }
                (Some(ast), _) if in_brackets && meta_blocks(&ast).in_text() => {
                    Some((meta_blocks(&ast).name_items(after_cursor), 0, true))
                }
                (Some(ast), Some(rs)) => {
                    if is_stale() {
                        timings.log(0, "none", "none", ast_source.as_str());
                        return Ok(None);
                    }
                    context_is_clean = ast.errors.is_empty();
                    let info_guard = self.state.info_service.read();
                    let inline_guard = self.state.inline_scripts.read();
                    let game = cwtools_game::constants::Game::from_str(&language);
                    let prepared = crate::validate::make_prepared(
                        rs,
                        &self.state.string_table,
                        game,
                        &info_guard.type_index,
                        &modifier_keys_arc,
                        None,
                        None,
                        Some(&inline_guard),
                        scope_registry_arc.as_ref(),
                        scope_checks,
                        var_checks,
                    );
                    let t_rules = Instant::now();
                    let mut rctx_opt =
                        rules_at_pos(&ast, &logical_path, &prepared, lsp_line, lsp_col, true);
                    timings.rules = t_rules.elapsed();
                    let t_build = Instant::now();
                    let gui_items = match (&gui_block, &mut rctx_opt) {
                        (Some(block), Some(rctx)) => gui_entries(block, &mut rctx.child_rules, rs),
                        _ => Vec::new(),
                    };
                    let items = match rctx_opt {
                        None => root_type_snippets(
                            rs,
                            &info_guard,
                            &self.state.string_table,
                            &ast,
                            &logical_path,
                            (lsp_line, lsp_col),
                            &token,
                        )
                        .map(|(items, dropped)| {
                            let nothing_fits = items.is_empty();
                            (items, dropped, nothing_fits)
                        }),
                        Some(rctx) => {
                            // The rules of the value at the cursor, or `None` where a key is due.
                            let value_rules: Option<Cow<[NewRule]>> = match &rctx.leaf {
                                Some(leaf) if leaf.in_value => {
                                    let is_bare_key =
                                        leaf.key.is_empty() && rctx.value_rules.is_empty();
                                    (!is_bare_key).then_some(Cow::Borrowed(&rctx.value_rules))
                                }
                                _ => value_key_in_line(
                                    cursor_line,
                                    pos.character,
                                    &position_encoding,
                                )
                                .map(|key| {
                                    let index = Some(&*info_guard.type_index);
                                    let rules =
                                        value_rules_for_key(rs, index, &rctx.child_rules, &key);
                                    rules.into_iter().cloned().collect()
                                }),
                            };
                            let scope = rctx.scope.as_ref().map(|s| s.current());
                            let (items, built_dropped) = match &value_rules {
                                Some(rules) => {
                                    let loc_keys = if value_rules_need_loc_keys(rules) {
                                        self.completion_loc_keys(&token)
                                    } else {
                                        Default::default()
                                    };
                                    value_completions(
                                        rules,
                                        rs,
                                        &info_guard,
                                        scope_registry_arc.as_deref(),
                                        &language,
                                        ValueCompletionSets {
                                            modifier_keys: &modifier_keys_arc,
                                            modifier_scopes: &modifier_scopes_arc,
                                            loc_keys: &loc_keys,
                                            constants: &constants(&ast, &info_guard),
                                        },
                                        scope,
                                        &token,
                                    )
                                }
                                None => completions_from_rules(
                                    &rctx.child_rules,
                                    rs,
                                    &info_guard,
                                    &language,
                                    &modifier_keys_arc,
                                    &modifier_scopes_arc,
                                    scope_registry_arc.as_deref(),
                                    scope,
                                    &token,
                                ),
                            };
                            let resolved = value_rules.is_some_and(|rules| !rules.is_empty());
                            Some((items, built_dropped, resolved))
                        }
                    };
                    let items = items.map(|(mut items, dropped, resolved_value_pos)| {
                        if !resolved_value_pos {
                            items.extend(meta_blocks(&ast).field_items());
                        }
                        (items, dropped, resolved_value_pos)
                    });
                    timings.build = t_build.elapsed();
                    items.map(|(mut items, dropped, resolved)| {
                        items.extend(gui_items);
                        (items, dropped, resolved || gui_block.is_some())
                    })
                }
                _ => None,
            };

        if let Some((items, built_dropped, resolved_value_pos)) = context_items {
            if !items.is_empty() || built_dropped > 0 {
                let (mut items, is_incomplete, strategy) = prepare_context_items(
                    items,
                    built_dropped,
                    &token,
                    context_is_clean,
                    CONTEXT_COMPLETE_THRESHOLD,
                    CONTEXT_CAP,
                );
                if resolved_value_pos {
                    let end = cursor_line.len() - after_cursor.len();
                    reuse_value_quotes(&mut items, cursor_line, end, &token);
                }
                keep_typed_operator(&mut items, after_cursor);
                anchor_names(&mut items, &token, replace_range.end, &position_encoding);
                timings.log(items.len(), strategy, "context", ast_source.as_str());
                return Ok(Some(CompletionResponse::List(CompletionList {
                    is_incomplete,
                    items,
                })));
            }
            // A concretely matched value position with no items must not fall back to the
            // flat variable dump (the #74/#75/#79 bug), nor must one that only takes blocks.
            // Key positions and unresolved contexts still fall back.
            if resolved_value_pos {
                timings.log(0, "none", "none", ast_source.as_str());
                return Ok(None);
            }
        }

        const FALLBACK_CAP: usize = 2000;
        let revision = self
            .state
            .info_revision
            .load(std::sync::atomic::Ordering::Relaxed);
        let hit = {
            let guard = self.state.fallback_cache.lock();
            match guard.as_ref() {
                Some(cached) if cached.revision == revision && !cached.items.is_empty() => {
                    Some(best_matches(&cached.items, &token, FALLBACK_CAP))
                }
                _ => None,
            }
        };
        if let Some(mut items) = hit {
            anchor_names(&mut items, &token, replace_range.end, &position_encoding);
            timings.log(items.len(), "filtered", "fallback", ast_source.as_str());
            return Ok(Some(CompletionResponse::List(CompletionList {
                is_incomplete: true,
                items,
            })));
        }
        let mut items = Vec::new();

        let t_fallback_build = Instant::now();
        let info = self.state.info_service.read();
        // Build the whole list: it is cached for later keystrokes, and the cap applies only
        // after the typed token has filtered it.
        for var in variable_names(&info).collect::<HashSet<_>>() {
            items.push(CompletionItem {
                label: var.to_string(),
                kind: Some(CompletionItemKind::CONSTANT),
                detail: Some("Variable".to_string()),
                sort_text: sort_for_kind(Some(CompletionItemKind::CONSTANT), var),
                ..Default::default()
            });
        }
        for et in info.event_target_counts.keys() {
            let label = format!("event_target:{}", et);
            items.push(CompletionItem {
                label: label.clone(),
                kind: Some(CompletionItemKind::VARIABLE),
                detail: Some("Event target".to_string()),
                sort_text: sort_for_kind(Some(CompletionItemKind::VARIABLE), &label),
                ..Default::default()
            });
        }
        timings.build += t_fallback_build.elapsed();

        if items.is_empty() {
            timings.log(0, "none", "none", ast_source.as_str());
            Ok(None)
        } else {
            // Always flag the fallback `is_incomplete` so the client re-requests on each
            // keystroke; otherwise VS Code keeps filtering this generic dump after the
            // parse recovers and a context-aware list is available (#41).
            let mut returned = best_matches(&items, &token, FALLBACK_CAP);
            *self.state.fallback_cache.lock() = Some(CompletionCacheEntry { revision, items });
            anchor_names(&mut returned, &token, replace_range.end, &position_encoding);
            timings.log(returned.len(), "filtered", "fallback", ast_source.as_str());
            Ok(Some(CompletionResponse::List(CompletionList {
                is_incomplete: true,
                items: returned,
            })))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use cwtools_parser::parser::parse_string;
    use cwtools_string_table::string_table::StringTable;
    use tower_lsp::lsp_types::{
        CompletionParams, Position, TextDocumentIdentifier, TextDocumentPositionParams,
    };

    use super::*;

    #[test]
    fn completion_generation_rejects_closed_and_replaced_requests() {
        let mut generations = HashMap::from([("file:///doc".to_string(), 1)]);
        assert!(completion_request_is_current(
            &generations,
            "file:///doc",
            1
        ));

        generations.remove("file:///doc");
        assert!(!completion_request_is_current(
            &generations,
            "file:///doc",
            1
        ));
        generations.insert("file:///doc".to_string(), 2);
        assert!(!completion_request_is_current(
            &generations,
            "file:///doc",
            1
        ));
    }

    fn completion_list_items(
        response: tower_lsp::jsonrpc::Result<Option<CompletionResponse>>,
    ) -> Vec<CompletionItem> {
        match response.expect("completion request failed") {
            Some(CompletionResponse::List(list)) => list.items,
            other => panic!("expected a completion list, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn completion_does_not_hold_the_async_worker() {
        use std::sync::mpsc;

        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path())
            .expect("workspace url")
            .to_string();
        let backend = crate::testing::test_backend();
        backend.state.config.write().workspace_prefix =
            Some(crate::paths::workspace_prefix_of(&ws_uri));

        const CHILDREN: usize = 3;
        let mut rules_text = String::from(
            "types = {\n    type[idea] = {\n        path = \"common/ideas\"\n    }\n}\nidea = {\n",
        );
        for i in 0..CHILDREN {
            rules_text.push_str(&format!("    field_{i} = scalar\n"));
        }
        rules_text.push_str("}\n");
        let table = StringTable::new();
        let parsed = parse_string(&rules_text, &table);
        assert!(parsed.errors.is_empty(), "rules fixture must parse");
        backend.state.rules.write().ruleset = Some(Arc::new(
            cwtools_rules::rules_converter::ast_to_ruleset(&parsed, &table),
        ));

        let doc_text = "idea = {\n\t\n}\n";
        let doc_ast = parse_string(doc_text, &backend.state.string_table);
        let doc_url = Url::from_file_path(tmp.path().join("common/ideas/fixtures.txt"))
            .expect("document url");
        backend
            .state
            .documents
            .lock()
            .open(
                doc_url.to_string(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: doc_text.into(),
                    ast: Some(Arc::new(doc_ast)),
                    ast_version: Some(1),
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .expect("open document");
        let params = CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: doc_url },
                position: Position {
                    line: 1,
                    character: 1,
                },
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: None,
        };

        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let state = Arc::clone(&backend.state);
        let holder = std::thread::spawn(move || {
            // Rule traversal reads this lock, so the request parks inside that section.
            let _guard = state.info_service.write();
            locked_tx.send(()).expect("lock-ready receiver");
            // The timeout releases a broken request without relying on its blocked runtime.
            release_rx.recv_timeout(Duration::from_secs(5))
        });
        locked_rx.await.expect("info service lock held");

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let completer = tokio::spawn(async move {
            started_tx.send(()).expect("request-start receiver");
            backend.completion_impl(params).await
        });
        started_rx.await.expect("completion started");
        let progress = tokio::spawn(async move { release_tx.send(()) });
        let response = completer.await.expect("completion task");
        assert!(
            holder.join().expect("lock holder").is_ok(),
            "the async worker could not release the lock while completion was running"
        );
        progress
            .await
            .expect("progress task")
            .expect("lock release");

        assert_eq!(
            completion_list_items(response).len(),
            CHILDREN,
            "the request must still answer from the rule traversal"
        );
    }

    /// #1794: a block typed since the last validation is not in the stored tree,
    /// so completion inside it has to come from the current text.
    #[tokio::test(flavor = "multi_thread")]
    async fn completion_uses_a_block_opened_before_validation_catches_up() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path())
            .expect("workspace url")
            .to_string();
        let backend = crate::testing::test_backend();
        backend.state.config.write().workspace_prefix =
            Some(crate::paths::workspace_prefix_of(&ws_uri));
        let rules_text = "types = {\n\ttype[idea] = {\n\t\tpath = \"common/ideas\"\n\t}\n}\n\
            idea = {\n\
            \ton_add = { alias_name[effect] = alias_match_left[effect] }\n\
            \tallowed = { alias_name[trigger] = alias_match_left[trigger] }\n\
            \tmodifier = { alias_name[modifier] = alias_match_left[modifier] }\n\
            }\n\
            alias[effect:add_political_power] = float\n\
            alias[trigger:original_tag] = scalar\n\
            alias[modifier:stability_factor] = float\n";
        let table = StringTable::new();
        let parsed = parse_string(rules_text, &table);
        assert!(parsed.errors.is_empty(), "rules fixture must parse");
        backend.state.rules.write().ruleset = Some(Arc::new(
            cwtools_rules::rules_converter::ast_to_ruleset(&parsed, &table),
        ));

        // Validated at version 1, before any block was typed.
        let validated = "idea = {\n\t\n}\n";
        let doc_url = Url::from_file_path(tmp.path().join("common/ideas/fixtures.txt"))
            .expect("document url");
        let uri = doc_url.to_string();
        crate::testing::open_document(&backend, &uri, validated);
        let ast = Arc::new(parse_string(validated, &backend.state.string_table));
        assert!(backend.state.documents.lock().set_ast(&uri, 1, ast));

        for (version, (block, typed, want)) in (2..).zip([
            ("on_add", "add_pol", "add_political_power"),
            ("allowed", "original_", "original_tag"),
            ("modifier", "stabil", "stability_factor"),
        ]) {
            let line = format!("\t{block} = {{ {typed} }}");
            backend
                .state
                .documents
                .lock()
                .change(&uri, version, Arc::from(format!("idea = {{\n{line}\n}}\n")))
                .expect("edit document");
            let character = (line.len() - " }".len()) as u32;
            let params = CompletionParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier {
                        uri: doc_url.clone(),
                    },
                    position: Position { line: 1, character },
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: None,
            };
            let labels: Vec<String> = completion_list_items(backend.completion_impl(params).await)
                .into_iter()
                .map(|item| item.label)
                .collect();
            assert!(
                labels.iter().any(|label| label == want),
                "{typed} in {block}: {labels:?}"
            );
        }
    }

    #[test]
    fn fallback_offers_a_matching_variable_past_the_cap() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path())
            .expect("workspace url")
            .to_string();
        let backend = crate::testing::test_backend();
        backend.state.config.write().workspace_prefix =
            Some(crate::paths::workspace_prefix_of(&ws_uri));
        {
            let mut info = backend.state.info_service.write();
            // Far more than the cap, so map order puts the match past it most of the time.
            for i in 0..20_000 {
                info.variable_counts.insert(format!("filler_{i:05}"), 1);
            }
            info.variable_counts.insert("zzz_target_var".into(), 1);
            info.event_target_counts.insert("zzz_target_et".into(), 1);
        }
        let text = "zzz_tar";
        let doc_url = Url::from_file_path(tmp.path().join("common/ideas/fallback.txt"))
            .expect("document url");
        let ast = parse_string(text, &backend.state.string_table);
        backend
            .state
            .documents
            .lock()
            .open(
                doc_url.to_string(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: text.into(),
                    ast: Some(Arc::new(ast)),
                    ast_version: Some(1),
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .expect("open document");
        let request = |character| CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: doc_url.clone(),
                },
                position: Position { line: 0, character },
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: None,
        };

        // The first request builds and caches the list; the second filters the cache.
        for character in [7, 6] {
            let labels: Vec<String> =
                completion_list_items(backend.completion_impl_sync(request(character)))
                    .into_iter()
                    .map(|item| item.label)
                    .collect();
            assert!(
                labels.iter().any(|label| label == "zzz_target_var"),
                "{labels:?}"
            );
            assert!(
                labels
                    .iter()
                    .any(|label| label == "event_target:zzz_target_et"),
                "{labels:?}"
            );
        }
    }

    /// A HOI4 backend for the ideas in `folder`, with `rules`.
    fn idea_backend(folder: &Path, rules: &str) -> Backend {
        let ws_uri = Url::from_file_path(folder)
            .expect("workspace url")
            .to_string();
        let backend = crate::testing::test_backend();
        {
            let mut config = backend.state.config.write();
            config.workspace_prefix = Some(crate::paths::workspace_prefix_of(&ws_uri));
            config.language = "hoi4".into();
        }
        let table = StringTable::new();
        let parsed = parse_string(rules, &table);
        assert!(parsed.errors.is_empty(), "rules fixture must parse");
        let rules = cwtools_rules::rules_converter::ast_to_ruleset(&parsed, &table);
        backend.state.rules.write().ruleset = Some(Arc::new(rules));
        backend
    }

    /// The lines that the completions at the `|` in `line` leave behind, sorted.
    fn completed_lines(backend: &Backend, folder: &Path, line: &str) -> Vec<String> {
        let doc_url = Url::from_file_path(folder.join("common/ideas/names.txt")).expect("url");
        let (before, after) = line.split_once('|').expect("a cursor");
        let text = format!("idea = {{\n{before}{after}\n}}\n");
        crate::testing::open_document(backend, doc_url.as_str(), &text);
        let response = backend.completion_impl_sync(CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: doc_url.clone(),
                },
                position: Position::new(1, before.len() as u32),
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: None,
        });
        backend.state.documents.lock().remove(doc_url.as_str());
        let Some(CompletionResponse::List(list)) = response.expect("completion request") else {
            return Vec::new();
        };
        let left_behind = |item: CompletionItem| match item.text_edit {
            Some(CompletionTextEdit::Edit(edit)) => {
                let start = edit.range.start.character as usize;
                format!("{}{}{after}", &before[..start], edit.new_text)
            }
            _ => panic!("{} has no text edit", item.label),
        };
        let mut lines: Vec<String> = list.items.into_iter().map(left_behind).collect();
        lines.sort_unstable();
        lines
    }

    #[test]
    fn a_name_completes_from_its_scope_namespace_or_folder() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let rules = "types = { type[idea] = { path = \"common/ideas\" } }
            links = {
                owner = { output_scope = country }
                var = { prefix = var: from_data = yes data_source = value[variable] }
            }
            alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
            idea = {
                fire = value[event_id]
                name = localisation
                picture = filepath
                amount = variable_field
                check = { value[variable] = int }
                target = scope_field
                effect = { alias_name[effect] = alias_match_left[effect] }
            }";
        let backend = idea_backend(tmp.path(), rules);
        let names = |names: [&str; 3]| names.map(String::from).to_vec();
        {
            let mut info = backend.state.info_service.write();
            let events = names(["armenia.1", "belarus.1", "belarus.2"]);
            let index = Arc::make_mut(&mut info.type_index);
            index.value_set_values.merge_file(
                "file:///e.txt",
                HashMap::from([("event_id".into(), events)]),
            );
            let pictures = names(["gfx/Flags/big one.dds", "gfx/Flags/Bigger.dds", "gfx/x.dds"]);
            index.file_index.add_paths(pictures);
            let variables = names(["ROOT.treasury", "global.treasury", "GER_two-plus-four"]);
            info.variable_counts = variables.into_iter().map(|name| (name, 1)).collect();
        }
        let texts = ["armenia.1.t", "belarus.1.d", "belarus.1.t"];
        *backend.state.loc_key_index.write() =
            Some(Arc::new(loc_keys::LocKeyIndex::build(texts.into_iter())));

        for (line, want) in [
            (
                "fire = belarus.|",
                &["fire = belarus.1", "fire = belarus.2"][..],
            ),
            (
                "name = belarus.1.|",
                &["name = belarus.1.d", "name = belarus.1.t"],
            ),
            ("amount = FRA.trea|", &["amount = FRA.treasury"]),
            ("amount = global.tr|", &["amount = global.treasury"]),
            ("amount = GER_two-pl|", &["amount = GER_two-plus-four"]),
            (
                "picture = \"gfx/Flags/big o|\"",
                &["picture = \"gfx/Flags/big one.dds\""],
            ),
            (
                "picture = \"GFX/flags/bigg|\"",
                &["picture = \"gfx/Flags/Bigger.dds\""],
            ),
            (
                "check = { FRA.trea| > 5 }",
                &["check = { FRA.treasury > 5 }"],
            ),
            ("target = ROOT.ow|", &["target = ROOT.owner"]),
            ("target = var:ROOT.trea|", &["target = var:ROOT.treasury"]),
            (
                "effect = { ROOT.ow| }",
                &["effect = { ROOT.owner = {\n\t$0\n} }"],
            ),
            ("amount = 0.|", &[]),
        ] {
            assert_eq!(completed_lines(&backend, tmp.path(), line), want, "{line}");
        }

        let keys = completed_lines(&backend, tmp.path(), "amo| = 5");
        assert!(keys.contains(&"amount = 5".to_string()), "{keys:?}");
        assert!(
            keys.iter().all(|line| line.matches('=').count() == 1),
            "{keys:?}"
        );
    }

    #[test]
    fn the_name_in_front_of_an_at_sign_decides_what_follows_it() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let rules = "types = { type[idea] = { path = \"common/ideas\" } }
            enums = {
                enum[tag] = { FRA GER }
                enum[resource] = { oil steel }
                enum[modifier] = {
                    <idea>_cost_factor
                    stability
                }
            }
            links = {
                owner = { output_scope = country }
                tag = { output_scope = country from_data = yes data_source = enum[tag] }
                var = { prefix = var: from_data = yes data_source = value[variable] }
            }
            values = {
                value[variable] = {
                    resource_made@enum[resource]
                    opinion@scope[country]
                    opinion@enum[tag]
                    modifier@enum[modifier]
                    popularity@ruling_party
                }
            }
            idea = {
                amount = variable_field
                check = { value[variable] = int }
                flag = value_set[flag]
            }";
        let backend = idea_backend(tmp.path(), rules);
        {
            let mut info = backend.state.info_service.write();
            info.variable_counts.insert("host".into(), 1);
            let idea = parse_string("ideas = { }", &backend.state.string_table);
            let rules = backend.state.rules.read().ruleset.clone().expect("rules");
            let (uri, path) = ("file:///ideas.txt", "common/ideas/ideas.txt");
            info.index_file_with_path(uri, &idea, &backend.state.string_table, &rules, path);
        }
        let words = ["FROM", "PREV", "ROOT", "THIS", "owner"];
        for (line, want) in [
            ("amount = ROOT.resource_made@st|", &["steel"][..]),
            ("check = { resource_made@| > 5 }", &["oil", "steel"]),
            ("amount = popularity@|", &["ruling_party"]),
            ("amount = modifier@|", &["ideas_cost_factor", "stability"]),
            (
                "amount = opinion@R|",
                &["FRA", "FROM", "GER", "PREV", "ROOT", "owner"],
            ),
            // The name in a variable, and a variable or flag of the mod.
            ("amount = popularity@var:h|", &["var:host"]),
            ("amount = host@|", &words),
            ("flag = my_flag@|", &words),
            ("flag = my_flag@ROOT.ow|", &["owner"]),
        ] {
            let (before, after) = line.split_once('|').expect("a cursor");
            let start = before.rfind(['@', '.']).map_or(0, |at| at + 1);
            let want: Vec<String> = want
                .iter()
                .map(|name| format!("{}{name}{after}", &before[..start]))
                .collect();
            assert_eq!(completed_lines(&backend, tmp.path(), line), want, "{line}");
        }
    }

    #[test]
    fn a_constant_completes_where_a_number_can_stand_in_the_file_that_defines_it() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path())
            .expect("workspace url")
            .to_string();
        let backend = crate::testing::test_backend();
        backend.state.config.write().workspace_prefix =
            Some(crate::paths::workspace_prefix_of(&ws_uri));
        let rules_text = "types = {\n\ttype[idea] = {\n\t\tpath = \"common/ideas\"\n\t}\n}\n\
            idea = {\n\
            \tcost = int\n\
            \tfactor = float\n\
            \tshare = percentage_field\n\
            \tamount = variable_field\n\
            \tweight = value_field\n\
            \tactive = bool\n\
            \tname = scalar\n\
            }\n";
        let table = &backend.state.string_table;
        let rules =
            cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(rules_text, table), table);
        for (path, constant) in [
            ("common/ideas/other.txt", "@other = 7"),
            ("common/scripted_variables/shared.txt", "@shared = 9"),
        ] {
            let file = parse_string(constant, table);
            let mut info = backend.state.info_service.write();
            info.index_file_with_path(&format!("{ws_uri}/{path}"), &file, table, &rules, path);
        }
        backend.state.rules.write().ruleset = Some(Arc::new(rules));
        let complete = |language: &str, line: &str| {
            backend.state.config.write().language = language.to_string();
            completed_lines(&backend, tmp.path(), &format!("@cap = 5 {line}"))
        };

        for key in ["cost", "factor", "share"] {
            for typed in ["", "@", "@c", "ca"] {
                let line = format!("{key} = {typed}|");
                let want = [format!("@cap = 5 {key} = @cap")];
                assert_eq!(complete("hoi4", &line), want, "{line}");
            }
        }
        // Scopes fit there too.
        for key in ["amount", "weight"] {
            let offered = complete("hoi4", &format!("{key} = |"));
            assert!(offered.contains(&format!("@cap = 5 {key} = @cap")));
        }
        assert_eq!(
            complete("hoi4", "active = |"),
            ["@cap = 5 active = no", "@cap = 5 active = yes"]
        );
        assert!(complete("hoi4", "name = |").is_empty());
        assert!(complete("hoi4", "cost = @oth|").is_empty());

        assert_eq!(
            complete("stellaris", "cost = |"),
            ["@cap = 5 cost = @cap", "@cap = 5 cost = @shared"]
        );
        assert!(complete("stellaris", "cost = @oth|").is_empty());
    }

    const IDEA_RULES: &str = "types = {\n    type[idea] = {\n        path = \"common/ideas\"\n    }\n}\n\
        enums = {\n    enum[modes] = {\n        fast\n        slow\n        steady\n    }\n}\n\
        idea = {\n    alpha_key = scalar\n    alpha_other = scalar\n    beta_key = scalar\n    \
        mode = enum[modes]\n}\n";
    const IDEA_KEYS: [&str; 4] = ["alpha_key", "alpha_other", "beta_key", "mode"];
    const MODES: [&str; 3] = ["fast", "slow", "steady"];

    /// Completion at `(line0, char0)` of `text`, as an idea file in the encoding `encoding`.
    /// The expected replace range and token come from the helpers the request used to call,
    /// which walked the text for the line each time. `labels`, when given, are the candidates
    /// the position offers: all of them in a complete list, those the token leaves in an
    /// incomplete one. Returns the items, which must not be empty.
    fn complete_like_before(
        text: &str,
        line0: u32,
        char0: u32,
        encoding: &PositionEncodingKind,
        labels: Option<&[&str]>,
    ) -> Vec<CompletionItem> {
        use crate::paths::cursor_line_parity::oracle;

        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path())
            .expect("workspace url")
            .to_string();
        let backend = crate::testing::test_backend();
        {
            let mut config = backend.state.config.write();
            config.workspace_prefix = Some(crate::paths::workspace_prefix_of(&ws_uri));
            config.position_encoding = encoding.clone();
        }
        let table = StringTable::new();
        let rules = parse_string(IDEA_RULES, &table);
        assert!(rules.errors.is_empty(), "rules fixture must parse");
        backend.state.rules.write().ruleset = Some(Arc::new(
            cwtools_rules::rules_converter::ast_to_ruleset(&rules, &table),
        ));
        let doc_url = Url::from_file_path(tmp.path().join("common/ideas/fixtures.txt"))
            .expect("document url");
        let ast = parse_string(text, &backend.state.string_table);
        backend
            .state
            .documents
            .lock()
            .open(
                doc_url.to_string(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: text.into(),
                    ast: Some(Arc::new(ast)),
                    ast_version: Some(1),
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .expect("open document");

        let response = backend.completion_impl_sync(CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: doc_url },
                position: Position {
                    line: line0,
                    character: char0,
                },
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: None,
        });
        let Some(CompletionResponse::List(CompletionList {
            items,
            is_incomplete,
        })) = response.expect("completion request failed")
        else {
            panic!("expected a completion list for {encoding:?} {line0}:{char0}");
        };
        assert!(!items.is_empty(), "{encoding:?} {line0}:{char0}");

        let want_range = oracle::token_range(text, line0, char0, encoding);
        for item in &items {
            let Some(CompletionTextEdit::Edit(edit)) = &item.text_edit else {
                panic!("{} has no text edit", item.label);
            };
            assert_eq!(edit.range, want_range, "{encoding:?} {}", item.label);
        }
        if let Some(labels) = labels {
            let token =
                oracle::token_text(text, line0, char0, want_range.start.character, encoding);
            let want: Vec<&str> = labels
                .iter()
                .copied()
                .filter(|label| {
                    !is_incomplete || crate::completion::subsequence_match(label, &token)
                })
                .collect();
            let mut got: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
            got.sort_unstable();
            assert_eq!(got, want, "{encoding:?} token {token:?}");
        }
        items
    }

    const ENCODINGS: [PositionEncodingKind; 2] =
        [PositionEncodingKind::UTF16, PositionEncodingKind::UTF32];

    /// A clean document answers with every key; one with a parse error answers with the keys
    /// the token leaves, which is what makes the token visible in the result. The unclosed
    /// quote is the error and takes the first line.
    const DOCUMENT_HEADS: [(&str, u32, usize); 2] = [("", 0, 4), ("junk = \"oops\r\n", 1, 2)];

    #[test]
    fn completion_on_the_last_line_of_a_long_crlf_document_matches_the_walking_helpers() {
        for (head, head_lines, want_items) in DOCUMENT_HEADS {
            let text = format!(
                "{head}{}idea = {{ alp }}",
                "idea = { alpha_key = x }\r\n".repeat(3_000)
            );
            for encoding in &ENCODINGS {
                let items =
                    complete_like_before(&text, head_lines + 3_000, 12, encoding, Some(&IDEA_KEYS));
                assert_eq!(items.len(), want_items, "{encoding:?} head {head:?}");
            }
        }
    }

    #[test]
    fn completion_on_a_line_with_astral_characters_matches_the_walking_helpers() {
        let line = "\talpha_key = \"😀\" alp";
        for (head, head_lines, want_items) in DOCUMENT_HEADS {
            let text = format!(
                "{head}{}idea = {{\r\n{line}\r\n}}\r\n",
                "idea = { alpha_key = x }\r\n".repeat(500)
            );
            for encoding in &ENCODINGS {
                let col = crate::paths::encoded_position_len(line, encoding);
                let items =
                    complete_like_before(&text, head_lines + 501, col, encoding, Some(&IDEA_KEYS));
                assert_eq!(items.len(), want_items, "{encoding:?} head {head:?}");
            }
        }
    }

    #[test]
    fn completion_after_an_operator_on_an_astral_line_matches_the_walking_helpers() {
        let line = "\t😀 mode = ";
        let text = format!(
            "{}idea = {{\r\n{line}\r\n}}\r\n",
            "idea = { alpha_key = x }\r\n".repeat(500)
        );
        for encoding in &ENCODINGS {
            let col = crate::paths::encoded_position_len(line, encoding);
            let items = complete_like_before(&text, 501, col, encoding, Some(&MODES));
            assert_eq!(items.len(), MODES.len());
        }
    }

    #[test]
    fn completion_after_a_final_lone_carriage_return_matches_the_walking_helpers() {
        // The cursor sits after the `\r`, which `str::lines` keeps on the last line.
        let line = "idea = { alp }\r";
        let text = format!("{}{line}", "idea = { alpha_key = x }\r\n".repeat(50));
        for encoding in &ENCODINGS {
            let col = crate::paths::encoded_position_len(line, encoding);
            complete_like_before(&text, 50, col, encoding, None);
        }
    }
}
