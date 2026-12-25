use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use cwtools_error_codes::ErrorSeverity;
use cwtools_info::path_matcher;
use cwtools_rules::rules_types::RuleSet;
use cwtools_rules::ruleset_loader::{RuleParseError, load_ruleset_from_dir};
use cwtools_validation::build_scope_registry_arc;
use cwtools_validation::inline_ignore::{extract_inline_ignored_codes, inline_suppressed};

use crate::Backend;
use crate::cache_purge::purge_caches;
use crate::command_progress::{CommandProgress, Phase, ScanOutcome};
use crate::paths::default_cache_dir;

/// Maximum entries accepted from a single ignore array in the init/didChange payload,
/// and maximum length of one glob, in chars. Longer input is cut at the boundary so a
/// hostile or accidental config can't grow the per-scan matcher work without bound (#169).
const MAX_IGNORE_ENTRIES: usize = 200;
const MAX_IGNORE_PATTERN_LEN: usize = 1024;
const MAX_IGNORED_ERROR_CODES: usize = 200;
const MAX_PARENT_MODS: usize = 16;

fn store_client_capability(value: Option<bool>, target: &AtomicBool) {
    target.store(value.unwrap_or(false), Ordering::Relaxed);
}

pub(crate) fn extract_ignore_patterns(opts: &Value) -> (Vec<String>, Vec<String>) {
    (
        extract_bounded_string_list(
            opts,
            "ignoreFilePatterns",
            MAX_IGNORE_ENTRIES,
            MAX_IGNORE_PATTERN_LEN,
        ),
        extract_bounded_string_list(
            opts,
            "ignoreDirectories",
            MAX_IGNORE_ENTRIES,
            MAX_IGNORE_PATTERN_LEN,
        ),
    )
}

fn extract_bounded_string_list(
    opts: &Value,
    key: &str,
    max_entries: usize,
    max_entry_len: usize,
) -> Vec<String> {
    let Some(arr) = opts.get(key).and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    if arr.len() > max_entries {
        tracing::warn!(
            key,
            count = arr.len(),
            max = max_entries,
            "truncating list to the first {} entries",
            max_entries
        );
    }
    let mut out = Vec::new();
    for v in arr.iter().take(max_entries) {
        let Some(s) = v.as_str() else { continue };
        if s.is_empty() {
            continue;
        }
        if s.chars().count() > max_entry_len {
            tracing::warn!(
                key,
                len = s.chars().count(),
                max = max_entry_len,
                "dropping entry over length limit"
            );
            continue;
        }
        out.push(s.to_string());
    }
    out
}

pub(crate) fn extract_ignored_error_codes(opts: &Value) -> Vec<String> {
    extract_bounded_string_list(
        opts,
        "ignoredErrorCodes",
        MAX_IGNORED_ERROR_CODES,
        MAX_IGNORE_PATTERN_LEN,
    )
    .into_iter()
    .map(|s| s.to_ascii_lowercase())
    .collect()
}

pub(crate) fn extract_u64_setting(opts: &Value, key: &str) -> Option<u64> {
    let v = opts.get(key)?;
    let parsed = v.as_u64();
    if parsed.is_none() {
        tracing::warn!(key, value = %v, "ignoring setting: expected a non-negative integer");
    }
    parsed
}

fn extract_localisation_languages(opts: &Value) -> Option<Option<Vec<cwtools_localization::Lang>>> {
    let value = opts.get("localisationLanguages")?;
    let Some(languages) = value.as_array() else {
        tracing::warn!(value = %value, "ignoring localisationLanguages: expected an array");
        return None;
    };
    let parsed = languages
        .iter()
        .filter_map(|value| value.as_str())
        .filter_map(cwtools_localization::Lang::from_name)
        .collect::<Vec<_>>();
    Some((!parsed.is_empty()).then_some(parsed))
}

fn extract_bool_setting(opts: &Value, key: &str) -> Option<bool> {
    let value = opts.get(key)?;
    let parsed = value.as_bool();
    if parsed.is_none() {
        tracing::warn!(key, value = %value, "ignoring setting: expected a boolean");
    }
    parsed
}

fn apply_formatting_settings(
    opts: &Value,
    mut current: cwtools_parser::format::FormatOptions,
) -> cwtools_parser::format::FormatOptions {
    if let Some(style) = opts.get("formattingIndentStyle").and_then(|v| v.as_str()) {
        match style {
            "tab" => current.indent_style = cwtools_parser::format::IndentStyle::Tab,
            "space" => current.indent_style = cwtools_parser::format::IndentStyle::Space,
            _ => tracing::warn!(
                value = style,
                "ignoring formattingIndentStyle: expected space or tab"
            ),
        }
    }
    if let Some(size) = extract_u64_setting(opts, "formattingIndentSize") {
        current.indent_size = (size as u32).clamp(1, 16);
    }
    if let Some(width) = extract_u64_setting(opts, "formattingMaxLineWidth") {
        current.max_line_width = usize::try_from(width).unwrap_or(usize::MAX);
    }
    if let Some(trim) = extract_bool_setting(opts, "formattingTrimTrailingWhitespace") {
        current.trim_trailing_whitespace = trim;
    }
    if let Some(newline) = extract_bool_setting(opts, "formattingInsertFinalNewline") {
        current.insert_final_newline = newline;
    }
    current
}

fn extract_hover_scope_display(opts: &Value) -> Option<bool> {
    let value = opts.get("hoverScopeDisplay")?;
    match value.as_str() {
        Some("context") => Some(false),
        Some("resolved") => Some(true),
        _ => {
            tracing::warn!(value = %value, "ignoring hoverScopeDisplay: expected context or resolved");
            None
        }
    }
}

fn folders_to_paths(uris: &[String]) -> Vec<std::path::PathBuf> {
    uris.iter()
        .filter_map(|uri| crate::access::file_uri_to_path(uri))
        .collect()
}

/// The warning for workspace folders the server accepted but does not scan (#1240), or
/// `None` when the primary is the only folder. The server scans one root; the rest stay
/// tracked so removing the primary promotes the next one (#661).
fn inactive_roots_notice(
    primary_uri: Option<&str>,
    roots: &[std::path::PathBuf],
) -> Option<String> {
    let primary = primary_uri.and_then(crate::access::file_uri_to_path)?;
    let ignored: Vec<String> = roots
        .iter()
        .filter(|root| **root != primary)
        .map(|root| root.display().to_string())
        .collect();
    if ignored.is_empty() {
        return None;
    }
    Some(format!(
        "CWTools scans one workspace folder per server. Scanning {}; not scanning {}. \
         Open each folder in its own server, or remove the first folder to switch.",
        primary.display(),
        ignored.join(", "),
    ))
}

/// The primary after a folder change (#661): a surviving primary stays put,
/// otherwise an added folder wins, else the first surviving root is promoted.
fn replacement_primary(
    current: Option<&str>,
    removed: &[String],
    added: &[String],
    surviving_roots: &[std::path::PathBuf],
) -> Option<String> {
    let primary_survives = match current {
        Some(uri) => !removed.iter().any(|r| r == uri),
        None => false,
    };
    if primary_survives {
        return current.map(str::to_string);
    }
    added.first().cloned().or_else(|| {
        surviving_roots
            .first()
            .map(|p| crate::paths::path_to_uri(p))
    })
}

fn locale_tag(params: &InitializeParams) -> Option<&str> {
    params.locale.as_deref().or_else(|| {
        params
            .initialization_options
            .as_ref()
            .and_then(|opts| opts.get("locale"))
            .and_then(|v| v.as_str())
    })
}

/// Drops the problems that a `# cwtools-ignore` comment on their line covers.
fn drop_inline_suppressed(problems: Vec<RuleParseError>) -> Vec<RuleParseError> {
    let mut ignored = std::collections::HashMap::new();
    problems
        .into_iter()
        .filter(|problem| {
            let codes = ignored.entry(problem.file.clone()).or_insert_with(|| {
                cwtools_file_manager::read_text(&problem.file)
                    .map(|text| extract_inline_ignored_codes(&text))
                    .unwrap_or_default()
            });
            !inline_suppressed(codes, problem.line, problem.code)
        })
        .collect()
}

fn message_type(severity: ErrorSeverity) -> MessageType {
    match severity {
        ErrorSeverity::Error => MessageType::ERROR,
        ErrorSeverity::Warning => MessageType::WARNING,
        ErrorSeverity::Information | ErrorSeverity::Hint => MessageType::INFO,
    }
}

/// The user-visible `reloadrulesconfig` status. The client toasts this string verbatim,
/// so the wording is the contract: each half (rules loaded or not, revalidation ran /
/// queued / still pending) must report honestly.
fn reload_status_message(loaded: bool, outcome: ScanOutcome, dir: &std::path::Path) -> String {
    let status = cwtools_i18n::t(match outcome {
        ScanOutcome::Ran => cwtools_i18n::Key::StatusRevalidated,
        ScanOutcome::Cancelled => cwtools_i18n::Key::StatusRevalidationCancelled,
        ScanOutcome::Busy if loaded => cwtools_i18n::Key::StatusRevalidationQueued,
        ScanOutcome::Busy => cwtools_i18n::Key::StatusRevalidationPending,
    });
    if loaded {
        cwtools_i18n::format(cwtools_i18n::Key::CommandRulesReloaded, &[status])
    } else {
        cwtools_i18n::format(
            cwtools_i18n::Key::CommandNoRulesLoaded,
            &[&dir.display().to_string(), status],
        )
    }
}

/// Render one loc stub file for `lang` covering every `missing` key, as
/// `{language, filename_suggestion, content}`: an `l_<lang>:` header then ` KEY:0 "TODO"`
/// entries. The file needs a UTF-8 BOM on save, which the client prepends.
fn render_loc_stub(lang: cwtools_localization::Lang, missing: &BTreeSet<String>) -> Value {
    let mut content = format!("l_{}:\n", lang);
    for key in missing {
        content.push_str(&format!(" {}:0 \"TODO\"\n", key));
    }
    serde_json::json!({
        "language": lang.to_string(),
        "filename_suggestion": format!("generated_l_{}.yml", lang),
        "content": content,
    })
}

impl Backend {
    pub(crate) fn set_ruleset(&self, ruleset: RuleSet) {
        let game = self.state.config.read().game();
        let registry = build_scope_registry_arc(&ruleset, game);
        let var_effects = cwtools_info::variable_defining_effects(&ruleset);
        // Serialize the rules update and generation bump with vanilla publication.
        // Lock order: vanilla_state -> rules -> info_service.
        let vanilla = self.state.vanilla_state.lock();
        let mut rules = self.state.rules.write();
        rules.ruleset = Some(Arc::new(ruleset));
        rules.scope_registry = registry;
        self.state
            .info_service
            .write()
            .update_ruleset_data(var_effects);
        drop(rules);
        self.state
            .settings_generation
            .fetch_add(1, Ordering::SeqCst);
        drop(vanilla);
        self.reindex_open_scripts(&std::collections::HashSet::new());
        self.refresh_open_reference_sites();
        self.bump_info_revision();
    }

    fn bump_settings_generation(&self) {
        let _vanilla = self.state.vanilla_state.lock();
        self.state
            .settings_generation
            .fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) async fn initialize_impl(
        &self,
        params: InitializeParams,
    ) -> Result<InitializeResult> {
        self.client
            .log_message(
                MessageType::INFO,
                format!("★ CWTools Rust LSP server v{}", env!("CARGO_PKG_VERSION")),
            )
            .await;
        if let Some(tag) = locale_tag(&params) {
            let locale = cwtools_i18n::Locale::from_tag(tag);
            cwtools_i18n::set_locale(locale);
            self.client
                .log_message(
                    MessageType::INFO,
                    format!("locale: {} (from {})", locale.tag(), tag),
                )
                .await;
        }

        if let Some(opts) = &params.initialization_options {
            if let Some(lang) = opts.get("language").and_then(|v| v.as_str()) {
                self.state.config.write().language = lang.to_string();
                self.client
                    .log_message(MessageType::INFO, format!("language: {}", lang))
                    .await;
            }

            if let Some(languages) = extract_localisation_languages(opts) {
                if let Some(langs) = &languages {
                    self.client
                        .log_message(
                            MessageType::INFO,
                            format!("localisation languages scoped to: {:?}", langs),
                        )
                        .await;
                }
                self.state.config.write().loc_languages = languages;
            }

            if let Some(all) = extract_bool_setting(opts, "hoverShowAllLanguages") {
                self.state
                    .hover_show_all_languages
                    .store(all, std::sync::atomic::Ordering::Relaxed);
            }

            if let Some(dbg) = extract_bool_setting(opts, "hoverDebug") {
                self.state
                    .hover_debug
                    .store(dbg, std::sync::atomic::Ordering::Relaxed);
            }

            // Scope display: "resolved" adds a `Resolves to` line; "context" (default)
            // shows only the ambient current scope (#37).
            if let Some(resolved) = extract_hover_scope_display(opts) {
                self.state
                    .hover_resolved_scope
                    .store(resolved, std::sync::atomic::Ordering::Relaxed);
            }

            if let Some(on) = opts.get("inlayHintsLocTitles").and_then(|v| v.as_bool()) {
                self.state
                    .inlay_hints_loc_titles
                    .store(on, std::sync::atomic::Ordering::Relaxed);
            }
            if let Some(on) = opts.get("inlayHintsScopes").and_then(|v| v.as_bool()) {
                self.state
                    .inlay_hints_scopes
                    .store(on, std::sync::atomic::Ordering::Relaxed);
            }
            {
                let mut cfg = self.state.config.write();
                cfg.formatting = apply_formatting_settings(opts, cfg.formatting);
            }

            if let Some(cd) = opts.get("cacheDir").and_then(|v| v.as_str()) {
                self.state.config.write().cache_dir = Some(std::path::PathBuf::from(cd));
            }

            if let Some(mins) = extract_u64_setting(opts, "backgroundReindexIntervalMinutes") {
                self.state
                    .config
                    .write()
                    .background_reindex_interval_minutes = mins;
            }

            if let Some(secs) = extract_u64_setting(opts, "backgroundReindexIdleSeconds") {
                self.state.config.write().background_reindex_idle_seconds = secs;
            }

            if let Some(wide) = extract_bool_setting(opts, "workspaceWideDiagnostics") {
                self.state.config.write().workspace_wide_diagnostics = wide;
            }
            self.client
                .log_message(MessageType::INFO, format!("init options: {:?}", opts))
                .await;

            if let Some(vc) = opts.get("vanillaCache").and_then(|v| v.as_str()) {
                match cwtools_info::vanilla_cache::load(std::path::Path::new(vc)) {
                    Ok((game, _fingerprint, data)) => {
                        let total = self.stage_vanilla_payload(data);
                        self.client
                            .log_message(
                                MessageType::INFO,
                                format!(
                                    "Loaded {} base-game instances from vanilla cache {} (game {})",
                                    total, vc, game
                                ),
                            )
                            .await;
                    }
                    Err(e) => {
                        self.client
                            .log_message(
                                MessageType::WARNING,
                                format!("Could not load vanilla cache {}: {}", vc, e),
                            )
                            .await;
                    }
                }
            }

            if let Some(vd) = opts.get("vanilla").and_then(|v| v.as_str()) {
                let p = std::path::PathBuf::from(vd);
                if p.is_dir() {
                    {
                        let mut cfg = self.state.config.write();
                        cfg.vanilla_dir = Some(p);
                        cfg.refresh_roots();
                    }
                    self.client
                        .log_message(MessageType::INFO, format!("Base-game dir set: {}", vd))
                        .await;
                } else {
                    self.client
                        .log_message(
                            MessageType::WARNING,
                            format!("`vanilla` dir does not exist: {}", vd),
                        )
                        .await;
                }
            }

            if let Some(cache) = opts.get("rulesCache").and_then(|v| v.as_str()) {
                let cache_path = std::path::PathBuf::from(cache);
                {
                    let mut cfg = self.state.config.write();
                    cfg.rules_dir = Some(cache_path.clone());
                    cfg.defer_initial_scan = opts["deferInitialScan"] == true;
                    cfg.refresh_roots();
                }
                self.load_rules_config(&cache_path).await;
            }
        }

        // Canonicalized like the document URIs (#319): `workspace_prefix` is stripped from
        // them by a plain compare, so a spelling like `file:///d%3A/mod` would otherwise
        // leave every logical path unstripped.
        let folders: Vec<String> = match &params.workspace_folders {
            Some(folders) if !folders.is_empty() => folders
                .iter()
                .map(|f| crate::paths::canonical_uri(f.uri.as_str()))
                .collect(),
            _ => params
                .root_uri
                .iter()
                .map(|u| crate::paths::canonical_uri(u.as_str()))
                .collect(),
        };
        if let Some(root) = folders.first() {
            let mut cfg = self.state.config.write();
            cfg.workspace_prefix = Some(crate::paths::workspace_prefix_of(root));
            cfg.workspace_uri = Some(root.as_str().into());
            cfg.workspace_roots = folders_to_paths(&folders);
            cfg.refresh_roots();
        }

        if let Some(opts) = &params.initialization_options {
            if let Some(setting) = opts.get("diagnosticsBaseline").and_then(Value::as_str) {
                self.reload_baseline(setting.to_string()).await;
            }
            let entries = extract_bounded_string_list(
                opts,
                "parentMods",
                MAX_PARENT_MODS,
                MAX_IGNORE_PATTERN_LEN,
            );
            let (roots, dropped) = {
                let cfg = self.state.config.read();
                let workspace = cfg.workspace_roots.first().map(std::path::PathBuf::as_path);
                if !entries.is_empty() {
                    cwtools_driver::parent_mods::resolve_parent_roots(
                        &entries,
                        workspace,
                        cfg.vanilla_dir.as_deref(),
                    )
                } else if let Some(workspace) = workspace {
                    cwtools_driver::parent_mods::discover_parent_roots(
                        workspace,
                        &cfg.language,
                        cfg.vanilla_dir.as_deref(),
                        None,
                    )
                } else {
                    (Vec::new(), Vec::new())
                }
            };
            for message in dropped {
                self.client.log_message(MessageType::WARNING, message).await;
            }
            if !roots.is_empty() {
                self.client
                    .log_message(
                        MessageType::INFO,
                        format!("Parent mods (load order): {roots:?}"),
                    )
                    .await;
                let mut cfg = self.state.config.write();
                cfg.parent_roots = roots;
                cfg.refresh_roots();
            }

            let (files, dirs) = extract_ignore_patterns(opts);
            let codes = extract_ignored_error_codes(opts);
            if !files.is_empty() || !dirs.is_empty() || !codes.is_empty() {
                let (n_files, n_dirs, n_codes) = (files.len(), dirs.len(), codes.len());
                {
                    let mut cfg = self.state.config.write();
                    cfg.ignore_file_patterns = files;
                    cfg.ignore_dir_patterns = dirs;
                    cfg.ignored_error_codes = codes;
                }
                self.client
                    .log_message(
                        MessageType::INFO,
                        format!(
                            "ignore patterns: {} files, {} dirs, {} suppressed codes (engine defaults still apply)",
                            n_files, n_dirs, n_codes,
                        ),
                    )
                    .await;
            }
        }

        // Negotiate position encoding. The parser counts chars, which equal UTF-32 code units,
        // so advertise utf-32 when the client lists it for exact columns with no conversion.
        // Clients that don't (VS Code) stay on the LSP default (utf-16).
        let position_encoding = params
            .capabilities
            .general
            .as_ref()
            .and_then(|g| g.position_encodings.as_ref())
            .filter(|encs| encs.contains(&PositionEncodingKind::UTF32))
            .map(|_| PositionEncodingKind::UTF32);
        self.state.config.write().position_encoding = position_encoding
            .clone()
            .unwrap_or(PositionEncodingKind::UTF16);

        store_client_capability(
            params
                .capabilities
                .text_document
                .as_ref()
                .and_then(|td| td.document_symbol.as_ref())
                .and_then(|ds| ds.hierarchical_document_symbol_support),
            &self.state.hierarchical_symbols,
        );
        store_client_capability(
            params
                .capabilities
                .text_document
                .as_ref()
                .and_then(|td| td.completion.as_ref())
                .and_then(|c| c.completion_item.as_ref())
                .and_then(|ci| ci.label_details_support),
            &self.state.completion_label_details,
        );
        store_client_capability(
            params
                .capabilities
                .workspace
                .as_ref()
                .and_then(|w| w.workspace_edit.as_ref())
                .and_then(|we| we.document_changes),
            &self.state.workspace_edit_document_changes,
        );
        store_client_capability(
            params
                .capabilities
                .window
                .as_ref()
                .and_then(|w| w.work_done_progress),
            &self.state.client_work_done_progress,
        );
        store_client_capability(
            params
                .capabilities
                .workspace
                .as_ref()
                .and_then(|w| w.semantic_tokens.as_ref())
                .and_then(|s| s.refresh_support),
            &self.state.semantic_tokens_refresh_support,
        );
        store_client_capability(
            params
                .capabilities
                .workspace
                .as_ref()
                .and_then(|w| w.code_lens.as_ref())
                .and_then(|c| c.refresh_support),
            &self.state.code_lens_refresh_support,
        );
        store_client_capability(
            params
                .capabilities
                .workspace
                .as_ref()
                .and_then(|w| w.did_change_watched_files.as_ref())
                .and_then(|c| c.dynamic_registration),
            &self.state.watched_files_dynamic_registration,
        );

        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                position_encoding,
                text_document_sync: Some(TextDocumentSyncCapability::Options(
                    TextDocumentSyncOptions {
                        open_close: Some(true),
                        change: Some(TextDocumentSyncKind::FULL),
                        will_save: None,
                        will_save_wait_until: None,
                        save: Some(TextDocumentSyncSaveOptions::SaveOptions(SaveOptions {
                            include_text: Some(false),
                        })),
                    },
                )),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                completion_provider: Some(CompletionOptions {
                    resolve_provider: Some(true),
                    trigger_characters: Some(vec![
                        "=".to_string(),
                        "<".to_string(),
                        "[".to_string(),
                        "$".to_string(),
                        "#".to_string(),
                    ]),
                    work_done_progress_options: Default::default(),
                    all_commit_characters: None,
                    completion_item: None,
                }),
                definition_provider: Some(OneOf::Left(true)),
                references_provider: Some(OneOf::Left(true)),
                call_hierarchy_provider: Some(CallHierarchyServerCapability::Simple(true)),
                code_lens_provider: Some(CodeLensOptions {
                    resolve_provider: Some(true),
                }),
                execute_command_provider: Some(ExecuteCommandOptions {
                    commands: vec![
                        "getFileTypes".to_string(),
                        "exportProfilingLog".to_string(),
                        "cacheVanilla".to_string(),
                        "clearAllCaches".to_string(),
                        "reloadrulesconfig".to_string(),
                        "genlocall".to_string(),
                        "fixAllWorkspace".to_string(),
                        "formatWorkspace".to_string(),
                        "reindexWorkspace".to_string(),
                        "validateWorkspace".to_string(),
                        "writeDiagnosticsBaseline".to_string(),
                        "getGraphData".to_string(),
                        "getGraphEntityAtPosition".to_string(),
                        "getSetupReport".to_string(),
                    ],
                    work_done_progress_options: WorkDoneProgressOptions {
                        work_done_progress: Some(true),
                    },
                }),
                document_symbol_provider: Some(OneOf::Left(true)),
                workspace_symbol_provider: Some(OneOf::Left(true)),
                folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
                document_highlight_provider: Some(OneOf::Left(true)),
                selection_range_provider: Some(SelectionRangeProviderCapability::Simple(true)),
                document_link_provider: Some(DocumentLinkOptions {
                    resolve_provider: Some(false),
                    work_done_progress_options: Default::default(),
                }),
                rename_provider: Some(OneOf::Right(RenameOptions {
                    prepare_provider: Some(true),
                    work_done_progress_options: Default::default(),
                })),
                code_action_provider: Some(CodeActionProviderCapability::Options(
                    CodeActionOptions {
                        code_action_kinds: Some(vec![
                            CodeActionKind::QUICKFIX,
                            CodeActionKind::SOURCE_FIX_ALL,
                        ]),
                        resolve_provider: Some(false),
                        work_done_progress_options: Default::default(),
                    },
                )),
                inlay_hint_provider: Some(OneOf::Left(true)),
                // Semantic tokens: the per-URI delta cache is invalidated on file change,
                // rename, rules reload and full reindex (#184). A
                // `workspace/semanticTokens/refresh` follows bulk index changes.
                semantic_tokens_provider: Some(
                    SemanticTokensServerCapabilities::SemanticTokensOptions(
                        SemanticTokensOptions {
                            legend: crate::semantic::legend(),
                            full: Some(SemanticTokensFullOptions::Delta { delta: Some(true) }),
                            range: Some(true),
                            work_done_progress_options: Default::default(),
                        },
                    ),
                ),
                color_provider: Some(ColorProviderCapability::Simple(true)),
                document_formatting_provider: Some(OneOf::Left(true)),
                document_range_formatting_provider: Some(OneOf::Left(true)),
                workspace: Some(WorkspaceServerCapabilities {
                    workspace_folders: Some(WorkspaceFoldersServerCapabilities {
                        supported: Some(true),
                        change_notifications: Some(OneOf::Left(true)),
                    }),
                    file_operations: Some(WorkspaceFileOperationsServerCapabilities {
                        did_create: Some(FileOperationRegistrationOptions {
                            filters: vec![FileOperationFilter {
                                scheme: Some("file".to_string()),
                                pattern: FileOperationPattern {
                                    glob: "**/*.{txt,gui,gfx,asset,yml,cwt}".to_string(),
                                    matches: None,
                                    options: None,
                                },
                            }],
                        }),
                        will_create: None,
                        did_rename: Some(FileOperationRegistrationOptions {
                            filters: vec![FileOperationFilter {
                                scheme: Some("file".to_string()),
                                pattern: FileOperationPattern {
                                    glob: "**/*.{txt,gui,gfx,asset,yml,cwt}".to_string(),
                                    matches: None,
                                    options: None,
                                },
                            }],
                        }),
                        will_rename: None,
                        did_delete: Some(FileOperationRegistrationOptions {
                            filters: vec![FileOperationFilter {
                                scheme: Some("file".to_string()),
                                pattern: FileOperationPattern {
                                    glob: "**/*.{txt,gui,gfx,asset,yml,cwt}".to_string(),
                                    matches: None,
                                    options: None,
                                },
                            }],
                        }),
                        will_delete: None,
                    }),
                }),
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "cwtools-server".to_string(),
                version: Some(env!("CARGO_PKG_VERSION").to_string()),
            }),
        })
    }

    pub(crate) async fn load_rules_config(&self, cache_path: &std::path::Path) -> bool {
        self.load_rules_config_with_budget(
            cache_path,
            cwtools_file_manager::file_manager::ScanBudget::default(),
        )
        .await
    }

    async fn load_rules_config_with_budget(
        &self,
        cache_path: &std::path::Path,
        budget: cwtools_file_manager::file_manager::ScanBudget,
    ) -> bool {
        // Surface a missing rules dir explicitly. The client may hand us a path that
        // doesn't resolve here (e.g. a Windows `rules_folder`), which otherwise degrades
        // silently to a generic "no rules loaded" with an empty error list.
        if !cache_path.is_dir() {
            self.client
                .log_message(
                    MessageType::WARNING,
                    format!("`rulesCache` dir does not exist: {}", cache_path.display()),
                )
                .await;
        }
        let dir = cache_path.to_path_buf();
        let table = self.state.string_table.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let (ruleset, problems) = load_ruleset_from_dir(&dir, &table, budget);
            (ruleset, drop_inline_suppressed(problems))
        })
        .await;
        let (combined_ruleset, parse_errors) = match loaded {
            Ok(result) => result,
            Err(error) => {
                self.client
                    .log_message(
                        MessageType::ERROR,
                        format!("Rules config load failed: {error}"),
                    )
                    .await;
                return false;
            }
        };

        if self.state.config.read().rules_dir.as_deref() != Some(cache_path) {
            return false;
        }

        // Rules errors are logged, toasted and published, all of which can run inside
        // `initialize` where tower-lsp drops notifications, so each defers via the handshake
        // gate (#98). The one snapshot is sound only while the park sites stay await-free.
        let handshake_complete = self
            .state
            .handshake_complete
            .load(std::sync::atomic::Ordering::Relaxed);
        if handshake_complete {
            for err in &parse_errors {
                self.client
                    .log_message(message_type(err.severity), err.to_string())
                    .await;
            }
        } else {
            self.state
                .deferred_rules_messages
                .lock()
                .extend(parse_errors.iter().map(|err| {
                    crate::DeferredRulesMessage::Log(message_type(err.severity), err.to_string())
                }));
        }
        let mut diags_by_file: std::collections::HashMap<String, Vec<Diagnostic>> =
            std::collections::HashMap::new();
        for err in &parse_errors {
            // Shared with the live per-file CWT lint (#43). No file text here to widen
            // the squiggle, so pass no line info.
            diags_by_file
                .entry(crate::paths::path_to_uri(&err.file))
                .or_default()
                .push(crate::validate::rule_parse_error_to_diagnostic(
                    err,
                    &crate::lines::DocLines::none(),
                ));
        }
        for diags in diags_by_file.values_mut() {
            crate::validate::truncate_diagnostics(diags, &crate::lines::DocLines::none());
        }
        let mut to_publish: Vec<(String, Vec<Diagnostic>)> =
            diags_by_file.clone().into_iter().collect();
        {
            let mut current = self.state.rule_diagnostics.lock();
            let previous = std::mem::replace(&mut *current, diags_by_file);
            let open = self.state.documents.lock();
            to_publish.extend(
                previous
                    .into_keys()
                    .filter(|uri| !current.contains_key(uri) && !open.contains_key(uri))
                    .map(|uri| (uri, Vec::new())),
            );
        }

        // Dropped on the floor before `initialized`, so park them for the handshake to
        // flush (#98).
        if handshake_complete {
            for (uri, diags) in to_publish {
                if let Ok(url) = uri.parse() {
                    self.publish_if_closed(url, diags, None).await;
                }
            }
        } else {
            self.state
                .deferred_rule_diagnostics
                .lock()
                .extend(to_publish);
        }
        // Most users only load the rules, so a mere warning in them stays out of the toast.
        let errors: Vec<_> = parse_errors
            .iter()
            .filter(|err| err.severity == ErrorSeverity::Error)
            .collect();
        if let Some(first) = errors.first() {
            let summary = format!(
                "CWTools: {} rules-config error(s), first: {first}",
                errors.len()
            );
            let dedupe_key = {
                let mut errs: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
                errs.sort_unstable();
                errs.join("\n")
            };
            let is_new = {
                let mut last = self.state.last_rules_toast.lock();
                if last.as_deref() == Some(dedupe_key.as_str()) {
                    false
                } else {
                    *last = Some(dedupe_key);
                    true
                }
            };
            if is_new {
                if self
                    .state
                    .handshake_complete
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    self.client.show_message(MessageType::ERROR, summary).await;
                } else {
                    self.state
                        .deferred_rules_messages
                        .lock()
                        .push(crate::DeferredRulesMessage::Toast(summary));
                }
            }
        } else {
            *self.state.last_rules_toast.lock() = None;
        }

        // Empty is a valid ruleset. Any acquisition failure, including scan
        // limits as well as I/O errors, retains the last good rules because an
        // incomplete read cannot represent the configured directory reliably.
        if parse_errors
            .iter()
            .any(|error| error.code == cwtools_error_codes::CW600_RULES_FILE_UNREADABLE.id)
        {
            self.client
                .log_message(
                    MessageType::WARNING,
                    format!(
                        "Could not read all rules from {}; retaining previous rules",
                        cache_path.display()
                    ),
                )
                .await;
            return false;
        }
        self.client
            .log_message(
                MessageType::INFO,
                format!(
                    "Loaded rules from {} ({} types, {} enums, {} aliases, {} errors)",
                    cache_path.display(),
                    combined_ruleset.types.len(),
                    combined_ruleset.enums.len(),
                    combined_ruleset.aliases.len(),
                    parse_errors.len(),
                ),
            )
            .await;
        if self.state.config.read().rules_dir.as_deref() != Some(cache_path) {
            return false;
        }
        self.set_ruleset(combined_ruleset);
        self.rebuild_modifier_keys();
        // Rule-driven tokens change globally: drop the delta cache so edits do not
        // patch stale data, and tell the client to re-request them (#184).
        self.invalidate_all_semantic_tokens();
        self.request_semantic_refresh().await;
        true
    }

    /// Tells the client about accepted folders that are not scanned (#1240).
    pub(crate) async fn warn_inactive_roots(&self) {
        let notice = {
            let cfg = self.state.config.read();
            inactive_roots_notice(cfg.workspace_uri.as_deref(), &cfg.workspace_roots)
        };
        if let Some(notice) = notice {
            self.client.show_message(MessageType::WARNING, notice).await;
        }
    }

    pub(crate) async fn did_change_workspace_folders_impl(
        &self,
        params: DidChangeWorkspaceFoldersParams,
    ) {
        // Both lists use the spelling `initialize_impl` stored (canonicalized), so the removal
        // compare below still recognizes the primary folder and a new primary keys its
        // `workspace_prefix` the way documents are keyed (#319).
        let removed: Vec<String> = params
            .event
            .removed
            .iter()
            .map(|f| crate::paths::canonical_uri(f.uri.as_str()))
            .collect();
        let added: Vec<String> = params
            .event
            .added
            .iter()
            .map(|f| crate::paths::canonical_uri(f.uri.as_str()))
            .collect();
        let removed_paths = folders_to_paths(&removed);
        let added_paths = folders_to_paths(&added);

        // Derive roots and primary under one write lock so concurrent
        // unordered notifications each apply as one transaction (#661).
        let next = {
            let mut cfg = self.state.config.write();
            let current = cfg.workspace_uri.as_deref().map(str::to_string);
            let surviving_roots = {
                let mut roots: Vec<std::path::PathBuf> = cfg
                    .workspace_roots
                    .iter()
                    .filter(|r| !removed_paths.contains(r))
                    .cloned()
                    .collect();
                for path in &added_paths {
                    if !roots.contains(path) {
                        roots.push(path.clone());
                    }
                }
                roots
            };
            let next = replacement_primary(current.as_deref(), &removed, &added, &surviving_roots);
            if next != current {
                match &next {
                    Some(uri) => {
                        cfg.workspace_prefix = Some(crate::paths::workspace_prefix_of(uri));
                        cfg.workspace_uri = Some(uri.as_str().into());
                    }
                    None => {
                        cfg.workspace_prefix = None;
                        cfg.workspace_uri = None;
                    }
                }
            }
            cfg.workspace_roots = surviving_roots;
            cfg.refresh_roots();
            self.state
                .workspace_roots_generation
                .fetch_add(1, Ordering::Release);
            next
        };
        self.warn_inactive_roots().await;
        let open_uris: Vec<String> = {
            let documents = self.state.documents.lock();
            documents.keys().cloned().collect()
        };
        for uri in open_uris {
            if self.is_workspace_document(&uri) {
                continue;
            }
            if let Ok(uri) = Url::parse(&uri) {
                // We are already inside the serial notification worker. Calling
                // the trait method here would enqueue a nested job behind this
                // one and wait for it, so run the body inline.
                self.did_close_impl(DidCloseTextDocumentParams {
                    text_document: TextDocumentIdentifier { uri },
                })
                .await;
            }
        }
        self.client
            .log_message(
                MessageType::INFO,
                format!(
                    "workspace folders changed (+{} / -{}); primary folder: {}",
                    added.len(),
                    removed.len(),
                    next.as_deref().unwrap_or("<none>"),
                ),
            )
            .await;
        let baseline = self.state.baseline.lock().setting.clone();
        self.reload_baseline(baseline).await;
        if next.is_none() {
            self.wait_for_active_workspace_scan().await;
            self.clear_workspace_index(&removed_paths).await;
            return;
        }
        self.bump_settings_generation();
        let outcome = self
            .wait_for_scan(
                std::time::Instant::now() + std::time::Duration::from_secs(60),
                None,
            )
            .await;
        if outcome != ScanOutcome::Ran {
            self.client
                .log_message(
                    MessageType::WARNING,
                    "workspace folders changed but the scan did not complete; the index may be incomplete",
                )
                .await;
        }
    }

    pub(crate) async fn did_change_configuration_impl(&self, params: DidChangeConfigurationParams) {
        let baseline_changed = if let Some(setting) = params
            .settings
            .get("diagnosticsBaseline")
            .and_then(Value::as_str)
        {
            self.reload_baseline(setting.to_string()).await
        } else {
            false
        };
        let (files, dirs) = extract_ignore_patterns(&params.settings);
        let files = params.settings.get("ignoreFilePatterns").map(|_| files);
        let dirs = params.settings.get("ignoreDirectories").map(|_| dirs);
        let codes = params
            .settings
            .get("ignoredErrorCodes")
            .map(|_| extract_ignored_error_codes(&params.settings));
        let counts = (
            files.as_ref().map(Vec::len),
            dirs.as_ref().map(Vec::len),
            codes.as_ref().map(Vec::len),
        );
        let reindex_minutes =
            extract_u64_setting(&params.settings, "backgroundReindexIntervalMinutes");
        let reindex_idle_secs =
            extract_u64_setting(&params.settings, "backgroundReindexIdleSeconds");
        let localisation_languages = extract_localisation_languages(&params.settings);
        let hover_all_languages = extract_bool_setting(&params.settings, "hoverShowAllLanguages");
        let hover_debug = extract_bool_setting(&params.settings, "hoverDebug");
        let hover_resolved_scope = extract_hover_scope_display(&params.settings);
        let workspace_wide_diagnostics =
            extract_bool_setting(&params.settings, "workspaceWideDiagnostics");
        let requested_rules_cache = params
            .settings
            .get("rulesCache")
            .and_then(|value| value.as_str())
            .map(std::path::PathBuf::from);
        let current_rules_dir = self.state.config.read().rules_dir.clone();
        let rules_cache = match requested_rules_cache {
            Some(path) if current_rules_dir.as_ref() != Some(&path) => {
                if path.is_dir() {
                    Some(path)
                } else {
                    self.client
                        .log_message(
                            MessageType::WARNING,
                            format!("`rulesCache` dir does not exist: {}", path.display()),
                        )
                        .await;
                    None
                }
            }
            _ => None,
        };
        {
            let mut cfg = self.state.config.write();
            cfg.formatting = apply_formatting_settings(&params.settings, cfg.formatting);
        }

        let (
            current_loc_languages,
            current_files,
            current_dirs,
            current_codes,
            current_reindex_minutes,
            current_reindex_idle_secs,
            current_workspace_wide,
        ) = {
            let cfg = self.state.config.read();
            (
                cfg.loc_languages.clone(),
                cfg.ignore_file_patterns.clone(),
                cfg.ignore_dir_patterns.clone(),
                cfg.ignored_error_codes.clone(),
                cfg.background_reindex_interval_minutes,
                cfg.background_reindex_idle_seconds,
                cfg.workspace_wide_diagnostics,
            )
        };
        let (current_hover_all, current_hover_debug, current_hover_resolved_scope) = (
            self.state.hover_show_all_languages.load(Ordering::Relaxed),
            self.state.hover_debug.load(Ordering::Relaxed),
            self.state.hover_resolved_scope.load(Ordering::Relaxed),
        );
        let rules_cache_changed = rules_cache.is_some();
        let ignore_changed = files.as_ref().is_some_and(|files| files != &current_files)
            || dirs.as_ref().is_some_and(|dirs| dirs != &current_dirs);
        let localisation_changed = localisation_languages
            .as_ref()
            .is_some_and(|languages| languages != &current_loc_languages);
        let hover_all_changed = hover_all_languages.is_some_and(|all| all != current_hover_all);
        let workspace_wide_changed =
            workspace_wide_diagnostics.is_some_and(|wide| wide != current_workspace_wide);
        let codes_changed = codes.as_ref().is_some_and(|codes| codes != &current_codes);
        let rescan = baseline_changed
            || rules_cache_changed
            || ignore_changed
            || localisation_changed
            || hover_all_changed
            || workspace_wide_changed
            || codes_changed;
        // These apply in place; none needs a scan.
        let applies_live = reindex_minutes
            .is_some_and(|minutes| minutes != current_reindex_minutes)
            || reindex_idle_secs.is_some_and(|seconds| seconds != current_reindex_idle_secs)
            || hover_debug.is_some_and(|debug| debug != current_hover_debug)
            || hover_resolved_scope
                .is_some_and(|resolved| resolved != current_hover_resolved_scope);
        if !rescan && !applies_live {
            tracing::debug!("didChangeConfiguration: no relevant change; skipping revalidate");
            return;
        }

        {
            let mut cfg = self.state.config.write();
            if let Some(files) = files {
                cfg.ignore_file_patterns = files;
            }
            if let Some(dirs) = dirs {
                cfg.ignore_dir_patterns = dirs;
            }
            if let Some(codes) = codes {
                cfg.ignored_error_codes = codes;
            }
            if let Some(mins) = reindex_minutes {
                cfg.background_reindex_interval_minutes = mins;
            }
            if let Some(secs) = reindex_idle_secs {
                cfg.background_reindex_idle_seconds = secs;
            }
            if let Some(wide) = workspace_wide_diagnostics {
                cfg.workspace_wide_diagnostics = wide;
            }
            if let Some(rules_dir) = rules_cache.as_ref() {
                cfg.rules_dir = Some(rules_dir.clone());
                cfg.refresh_roots();
            }
            if let Some(languages) = localisation_languages {
                cfg.loc_languages = languages;
            }
        }
        let reload_rules = rules_cache.clone().or_else(|| {
            baseline_changed
                .then(|| self.state.config.read().rules_dir.clone())
                .flatten()
        });
        if let Some(rules_dir) = reload_rules {
            self.load_rules_config(&rules_dir).await;
        }
        if let Some(all) = hover_all_languages {
            self.state
                .hover_show_all_languages
                .store(all, Ordering::Relaxed);
        }
        if let Some(debug) = hover_debug {
            self.state.hover_debug.store(debug, Ordering::Relaxed);
        }
        if let Some(resolved) = hover_resolved_scope {
            self.state
                .hover_resolved_scope
                .store(resolved, Ordering::Relaxed);
        }
        if ignore_changed {
            *self.state.loc_discovery_cache.lock() = None;
        }
        if rescan {
            self.bump_settings_generation();
        }
        let (n_files, n_dirs, n_codes) = counts;
        tracing::info!(
            file_globs = ?n_files,
            dir_globs = ?n_dirs,
            ignored_codes = ?n_codes,
            reindex_minutes = ?reindex_minutes,
            reindex_idle_secs = ?reindex_idle_secs,
            "config updated via didChangeConfiguration"
        );
        // A workspace scan normally revalidates open documents at its end.
        // With no workspace root the scan returns early, so keep open buffers
        // responsive to code-filter changes through the direct path instead.
        let revalidate_without_workspace =
            codes_changed && self.state.config.read().workspace_uri.is_none();
        // Only a scan that lost the scan flag is retried. A failed one would fail again.
        if rescan && self.validate_entire_workspace_tracked(false, None).await == ScanOutcome::Busy
        {
            self.spawn_deferred_revalidation("didChangeConfiguration");
        }
        if revalidate_without_workspace && self.state.index_ready.load(Ordering::Relaxed) {
            self.revalidate_all_open_docs(crate::ValidateTrigger::Reindex)
                .await;
        }
    }

    pub(crate) async fn execute_command_impl(
        &self,
        params: ExecuteCommandParams,
    ) -> Result<Option<Value>> {
        let token = params.work_done_progress_params.work_done_token.clone();
        match params.command.as_str() {
            "getFileTypes" => {
                if let Some(uri_val) = params.arguments.first() {
                    let uri = uri_val.as_str().unwrap_or("");
                    let types = self.determine_file_types(uri).await;
                    let arr: Vec<Value> = types.into_iter().map(Value::String).collect();
                    return Ok(Some(Value::Array(arr)));
                }
                Ok(Some(Value::Array(vec![])))
            }
            "exportProfilingLog" => Ok(Some(Value::String(
                cwtools_profiling::export_profiling_log(),
            ))),
            "cacheVanilla" => self.cache_vanilla_command(token).await,
            "clearAllCaches" => self.clear_all_caches_command(token).await,
            "reloadrulesconfig" => self.reload_rules_config_command(token).await,
            "genlocall" => {
                let progress =
                    CommandProgress::begin(self, token, "CWTools: Generate missing loc", false)
                        .await;
                let stubs = self.generate_missing_loc();
                progress.finish(None).await;
                Ok(Some(Value::Array(stubs)))
            }
            "fixAllWorkspace" => Ok(Some(Value::String(self.fix_all_workspace_impl().await))),
            "formatWorkspace" => Ok(Some(Value::String(self.format_workspace_impl(token).await))),
            "reindexWorkspace" => self.reindex_workspace_command(token).await,
            "validateWorkspace" => self.validate_workspace_command(token).await,
            "writeDiagnosticsBaseline" => {
                self.write_baseline_command(&params.arguments, token).await
            }
            "getGraphData" => self.get_graph_data(&params.arguments).await,
            "getGraphEntityAtPosition" => {
                self.get_graph_entity_at_position(&params.arguments).await
            }
            "getSetupReport" => Ok(Some(tokio::task::block_in_place(|| {
                self.get_setup_report()
            }))),
            other => Err(tower_lsp::jsonrpc::Error::invalid_params(format!(
                "unknown command: {other}"
            ))),
        }
    }

    fn clear_vanilla_state(&self) {
        // Keep the payload and its auxiliary names under one publication fence.
        // A new stage/merge must not be cleared by an older clear operation.
        let mut vanilla = self.state.vanilla_state.lock();
        vanilla.publication_revision = vanilla.publication_revision.wrapping_add(1);
        *self.state.last_scan_fingerprint.lock() = None;
        self.state.vanilla_merged.store(false, Ordering::SeqCst);
        vanilla.index = None;
        vanilla.loc_keys = None;
        vanilla.file_paths = None;
        vanilla.var_names = None;
        vanilla.scripted_loc_names = None;
        vanilla.scripted_gui_names = None;
        // Keep merged_uris: the next merge uses it to remove old provenance.
        *self.state.vanilla_loc.lock() = None;
        #[cfg(test)]
        self.hold(crate::state::HoldPoint::VanillaClearBeforeInfo);
        {
            let mut info = self.state.info_service.write();
            let type_index = Arc::make_mut(&mut info.type_index);
            type_index.complete = false;
            type_index.var_index.clear_vanilla_names();
            type_index.scripted_loc_index.set_vanilla_names(&[]);
            type_index.scripted_gui_index.set_vanilla_names(&[]);
        }
        drop(vanilla);
        self.bump_info_revision();
    }

    fn reset_scan_publication_state(&self) {
        *self.state.last_scan_summary.lock() = None;
        self.state.published_workspace_uris.lock().clear();
    }

    async fn wait_for_active_workspace_scan(&self) {
        loop {
            let finished = self.state.workspace_scan_finished.notified();
            if !self.state.scan_in_progress.load(Ordering::Acquire) {
                return;
            }
            finished.await;
        }
    }

    async fn clear_workspace_index(&self, removed_roots: &[std::path::PathBuf]) {
        let uri_is_under_removed_root = |uri: &str| {
            crate::access::file_uri_to_path(uri)
                .is_some_and(|path| removed_roots.iter().any(|root| path.starts_with(root)))
        };
        let (uris, file_index_changed) = {
            let mut info = self.state.info_service.write();
            let uris = info
                .files
                .keys()
                .filter(|uri| uri_is_under_removed_root(uri))
                .cloned()
                .collect::<Vec<_>>();
            for uri in &uris {
                info.clear_file(uri);
            }
            let file_index_changed = Arc::make_mut(&mut info.type_index)
                .file_index
                .release_all_workspace();
            (uris, file_index_changed)
        };
        if !uris.is_empty() || file_index_changed {
            self.bump_info_revision();
        }
        let loc_languages = self.state.config.read().loc_languages.clone();
        let parent_loc = self.state.parent_loc.lock().clone();
        let vanilla_loc = self.state.vanilla_loc.lock().clone();
        let has_authorized_loc = parent_loc.is_some() || vanilla_loc.is_some();
        let mut loc_index = cwtools_localization::LocIndex::default();
        if let Some((_, layer)) = parent_loc.as_ref() {
            loc_index.merge_from(&layer.index, loc_languages.as_deref());
        }
        if let Some((_, layer)) = vanilla_loc.as_ref() {
            loc_index.merge_from(&layer.index, loc_languages.as_deref());
        }
        if has_authorized_loc {
            let loc_key_index = Arc::new(crate::completion::LocKeyIndex::build(
                loc_index.union().iter().map(AsRef::as_ref),
            ));
            *self.state.loc_index.write() = Some(Arc::new(loc_index));
            *self.state.loc_key_index.write() = Some(loc_key_index);
        } else {
            *self.state.loc_index.write() = None;
            *self.state.loc_key_index.write() = None;
        }
        let mut loc_uris: std::collections::HashSet<Arc<str>> = std::collections::HashSet::new();
        for uri in self.state.loc_locations.read().uris() {
            loc_uris.insert(Arc::clone(uri));
        }
        for uri in self.state.loc_text.read().uris() {
            loc_uris.insert(Arc::clone(uri));
        }
        for uri in self.state.published_loc_uris.lock().iter() {
            if !loc_uris.contains(uri.as_str()) {
                loc_uris.insert(Arc::from(uri.as_str()));
            }
        }
        loc_uris.retain(|uri| uri_is_under_removed_root(uri));
        {
            let mut loc_text = self.state.loc_text.write();
            let mut loc_locations = self.state.loc_locations.write();
            for uri in &loc_uris {
                loc_text.remove_file(uri);
                loc_locations.remove_file(uri);
            }
        }
        self.state.loc_live_overlay.write().clear();
        self.state.loc_watched_overlay.write().clear();
        self.state
            .loc_overlay_revision
            .fetch_add(1, Ordering::Release);
        *self.state.loc_overlay_keys_cache.lock() = None;
        *self.state.loc_ref_names_cache.lock() = None;
        *self.state.inline_scripts.write() = Default::default();
        self.state.type_uses.write().clear();
        self.state
            .type_uses_revision
            .fetch_add(1, Ordering::Release);
        *self.state.type_uses_merged.lock() = None;
        *self.state.last_scan_fingerprint.lock() = None;
        *self.state.last_scan_summary.lock() = None;
        let published: Vec<String> = {
            let mut published = self.state.published_workspace_uris.lock();
            let removed = published
                .iter()
                .filter(|uri| uri_is_under_removed_root(uri))
                .cloned()
                .collect::<Vec<_>>();
            published.retain(|uri| !uri_is_under_removed_root(uri));
            removed
        };
        let published_loc: Vec<String> = {
            let mut published = self.state.published_loc_uris.lock();
            let removed = published
                .iter()
                .filter(|uri| uri_is_under_removed_root(uri))
                .cloned()
                .collect::<Vec<_>>();
            published.retain(|uri| !uri_is_under_removed_root(uri));
            removed
        };
        for uri in published.into_iter().chain(published_loc) {
            if let Ok(uri) = Url::parse(&uri) {
                self.publish_if_closed(uri, Vec::new(), None).await;
            }
        }
    }

    pub(crate) async fn cache_vanilla_command(
        &self,
        token: Option<ProgressToken>,
    ) -> Result<Option<Value>> {
        let progress =
            CommandProgress::begin(self, token, "CWTools: Rebuild base-game cache", false).await;
        if progress.is_cancelled() {
            let msg = "Cancelled before the rebuild started.".to_string();
            progress.finish(Some(msg.clone())).await;
            return Ok(Some(Value::String(msg)));
        }
        progress.report_phase(Phase::Vanilla).await;
        self.clear_vanilla_state();
        // `ensure_vanilla_index` turns the loading bar on but, unlike a full workspace scan,
        // this command never reaches the code that turns it off. The guard covers both
        // exits: the normal one below, and the client cancelling the command mid-index (#204).
        let guard = crate::scan::ScanGuard::for_command(self);
        let result = match self
            .ensure_vanilla_index(Some(&progress), true, false)
            .await
        {
            Ok(()) => tokio::task::block_in_place(|| self.merge_pending_vanilla_index()),
            Err(error) => Err(error),
        };
        if result.is_ok() {
            self.rebuild_modifier_keys();
        } else {
            // Do not let an earlier workspace fingerprint skip the next retry.
            self.invalidate_vanilla_scan();
        }
        guard.finish().await;
        let msg = match result {
            Ok(()) => "Vanilla cache rebuilt.".to_string(),
            Err(error) => format!("Vanilla cache rebuild failed: {error}"),
        };
        progress.finish(Some(msg.clone())).await;
        Ok(Some(Value::String(msg)))
    }

    async fn clear_all_caches_command(
        &self,
        token: Option<ProgressToken>,
    ) -> Result<Option<Value>> {
        let progress =
            CommandProgress::begin(self, token, "CWTools: Clear all caches and reindex", true)
                .await;
        if progress.is_cancelled() {
            let msg = "Cancelled; no caches were cleared.".to_string();
            progress.finish(Some(msg.clone())).await;
            return Ok(Some(Value::String(msg)));
        }
        progress.report_phase(Phase::Discover).await;
        let dir = self
            .state
            .config
            .read()
            .cache_dir
            .clone()
            .or_else(default_cache_dir);
        let (removed, failures) = match dir {
            Some(dir) => tokio::task::block_in_place(|| purge_caches(&dir)),
            None => (0, Vec::new()),
        };
        self.clear_vanilla_state();
        self.reset_scan_publication_state();
        let outcome = self
            .wait_for_scan(
                std::time::Instant::now() + std::time::Duration::from_secs(180),
                Some(&progress),
            )
            .await;
        let status = cwtools_i18n::t(match outcome {
            ScanOutcome::Ran => cwtools_i18n::Key::StatusReindexed,
            ScanOutcome::Busy => cwtools_i18n::Key::StatusReindexPending,
            // A client cancel still wants the rebuild it was promised. A failed scan would
            // fail again, so it is not retried.
            ScanOutcome::Cancelled if progress.is_cancelled() => {
                self.spawn_deferred_revalidation("clearAllCaches");
                cwtools_i18n::Key::StatusReindexCancelledRebuilding
            }
            ScanOutcome::Cancelled => cwtools_i18n::Key::StatusRevalidationCancelled,
        });
        let msg = if failures.is_empty() {
            cwtools_i18n::format(
                cwtools_i18n::Key::CommandCachesCleared,
                &[&removed.to_string(), status],
            )
        } else {
            cwtools_i18n::format(
                cwtools_i18n::Key::CommandCachesClearedWithErrors,
                &[
                    &removed.to_string(),
                    &failures.len().to_string(),
                    status,
                    &failures.join("; "),
                ],
            )
        };
        progress.finish(Some(msg.clone())).await;
        Ok(Some(Value::String(msg)))
    }

    async fn reload_rules_config_command(
        &self,
        token: Option<ProgressToken>,
    ) -> Result<Option<Value>> {
        let dir = self.state.config.read().rules_dir.clone();
        let Some(dir) = dir else {
            return Ok(Some(Value::String(
                cwtools_i18n::t(cwtools_i18n::Key::CommandNoRulesDirectory).to_string(),
            )));
        };
        let progress =
            CommandProgress::begin(self, token, "CWTools: Reload config rules", true).await;
        let loaded = self.load_rules_config(&dir).await;
        let outcome = self
            .wait_for_scan(
                crate::scan::retry_deadline(std::time::Duration::from_secs(60)),
                Some(&progress),
            )
            .await;
        if outcome == ScanOutcome::Busy && loaded {
            self.spawn_deferred_revalidation("reloadrulesconfig");
        }
        let msg = reload_status_message(loaded, outcome, &dir);
        progress.finish(Some(msg.clone())).await;
        Ok(Some(Value::String(msg)))
    }

    async fn reindex_workspace_command(
        &self,
        token: Option<ProgressToken>,
    ) -> Result<Option<Value>> {
        let progress =
            CommandProgress::begin(self, token, "CWTools: Re-index workspace", true).await;
        let outcome = self
            .wait_for_scan(
                crate::scan::retry_deadline(std::time::Duration::from_secs(60)),
                Some(&progress),
            )
            .await;
        let msg = cwtools_i18n::t(match outcome {
            ScanOutcome::Ran => cwtools_i18n::Key::CommandWorkspaceReindexed,
            ScanOutcome::Busy => cwtools_i18n::Key::CommandReindexInProgress,
            ScanOutcome::Cancelled => cwtools_i18n::Key::CommandReindexCancelled,
        })
        .to_string();
        progress.finish(Some(msg.clone())).await;
        Ok(Some(Value::String(msg)))
    }

    async fn validate_workspace_command(
        &self,
        token: Option<ProgressToken>,
    ) -> Result<Option<Value>> {
        let progress = CommandProgress::begin(
            self,
            token,
            cwtools_i18n::t(cwtools_i18n::Key::CommandValidateWorkspace),
            true,
        )
        .await;
        let outcome = self
            .wait_for_scan(
                crate::scan::retry_deadline(std::time::Duration::from_secs(60)),
                Some(&progress),
            )
            .await;

        let value = match outcome {
            ScanOutcome::Cancelled => serde_json::json!({ "cancelled": true }),
            ScanOutcome::Busy => serde_json::json!({ "busy": true }),
            ScanOutcome::Ran => {
                let summary = self.state.last_scan_summary.lock().clone();
                match summary {
                    Some(s) => s.to_json(),
                    None => serde_json::json!({
                        "message": "workspace validation did not complete",
                    }),
                }
            }
        };
        progress.finish(None).await;
        Ok(Some(value))
    }

    pub(crate) fn generate_missing_loc(&self) -> Vec<Value> {
        let langs: Vec<cwtools_localization::Lang> = self
            .state
            .config
            .read()
            .loc_languages
            .clone()
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| vec![cwtools_localization::Lang::English]);
        let overlay = self.loc_overlay_keys();
        // Lock order: rules -> info_service -> loc_index.
        let rules = self.state.rules.read();
        let Some(ruleset) = rules.ruleset.as_ref() else {
            return Vec::new();
        };
        let info = self.state.info_service.read();
        let loc_guard = self.state.loc_index.read();
        let Some(loc) = loc_guard.as_deref().filter(|l| !l.union().is_empty()) else {
            return Vec::new();
        };
        let exists = |key: &str| loc.exists_any(key) || overlay.contains(key);

        let mut missing: BTreeSet<String> = BTreeSet::new();
        for td in &ruleset.types {
            if td.localisation.is_empty() {
                continue;
            }
            for (_uri, inst) in info.type_index.instances(&td.name) {
                for locdef in &td.localisation {
                    if !locdef.is_required_name_derived() {
                        continue;
                    }
                    let expected = locdef.derived_key(&inst.name);
                    if !exists(&expected.to_ascii_lowercase()) {
                        missing.insert(expected);
                    }
                }
            }
        }
        if missing.is_empty() {
            return Vec::new();
        }
        langs
            .into_iter()
            .map(|lang| render_loc_stub(lang, &missing))
            .collect()
    }

    pub(crate) async fn determine_file_types(&self, uri: &str) -> Vec<String> {
        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let rules = self.state.rules.read();

        if let Some(rs) = rules.ruleset.as_ref() {
            let logical_path = crate::paths::logical_path_from_uri(uri, &ws_prefix);
            let matches_path = path_matcher(&logical_path);
            let types: Vec<String> = rs
                .types
                .iter()
                .filter(|td| matches_path(&td.path_options))
                .map(|td| td.name.clone())
                .collect();
            if !types.is_empty() {
                return types;
            }
        }
        drop(rules);

        let path = uri.to_lowercase();
        let mut types = Vec::new();

        if path.contains("/events/") {
            types.push("event".to_string());
        }
        if path.contains("/common/") {
            types.push("script".to_string());
        }
        if path.contains("/common/scripted_effects") {
            types.push("scripted_effect".to_string());
        }
        if path.contains("/common/scripted_triggers") {
            types.push("scripted_trigger".to_string());
        }
        if path.ends_with(".txt") {
            types.push("txt".to_string());
        }

        types
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::*;
    use cwtools_info::vanilla_cache::{VanillaCacheAux, VanillaCacheData};
    use cwtools_info::{SourceLocation, TypeInstance};
    use cwtools_localization::Lang;
    use serde_json::json;

    use crate::testing::test_backend;

    #[tokio::test(flavor = "multi_thread")]
    async fn final_root_cleanup_removes_every_shadowing_loc_file_but_keeps_fallbacks() {
        let backend = test_backend();
        let workspace = tempfile::tempdir().unwrap();
        let fallback = tempfile::tempdir().unwrap();
        let first = Url::from_file_path(workspace.path().join("localisation/first.yml")).unwrap();
        let second = Url::from_file_path(workspace.path().join("localisation/second.yml")).unwrap();
        let base = Url::from_file_path(fallback.path().join("base.yml")).unwrap();
        let first_uri: Arc<str> = Arc::from(first.as_str());
        let second_uri: Arc<str> = Arc::from(second.as_str());
        let base_uri: Arc<str> = Arc::from(base.as_str());
        let key: Arc<str> = Arc::from("shared_key");
        {
            let mut text = backend.state.loc_text.write();
            text.insert(Arc::clone(&key), &first_uri, Lang::English, "first".into());
            text.insert(
                Arc::clone(&key),
                &second_uri,
                Lang::English,
                "second".into(),
            );
            text.insert_fallback(&key, Lang::English, "base");
        }
        {
            let mut locations = backend.state.loc_locations.write();
            locations.insert(Arc::clone(&key), &first_uri, 1, true);
            locations.insert(Arc::clone(&key), &second_uri, 2, true);
            locations.insert_fallback(&key, &base_uri, 3);
        }

        backend
            .clear_workspace_index(&[workspace.path().to_path_buf()])
            .await;

        let texts: Vec<_> = backend
            .state
            .loc_text
            .read()
            .get("shared_key")
            .expect("independent fallback text remains")
            .map(|(_, text)| text.to_string())
            .collect();
        assert_eq!(texts, ["base"]);
        let locations = backend.state.loc_locations.read();
        let (uri, line) = locations
            .get("shared_key")
            .expect("independent fallback location remains");
        assert_eq!(uri.as_ref(), base_uri.as_ref());
        assert_eq!(line, 3);
    }

    type LoadedPayload = std::result::Result<
        (
            HashMap<String, Vec<(Arc<str>, TypeInstance)>>,
            VanillaCacheAux,
        ),
        cwtools_file_manager::file_manager::FileError,
    >;

    fn loader_staging_one_file_path(
        _: &std::path::Path,
        _: &RuleSet,
        _: &cwtools_string_table::string_table::StringTable,
        _: Option<&std::path::Path>,
        _: &str,
        _: Option<&cwtools_file_manager::file_manager::LayerShadow>,
    ) -> LoadedPayload {
        Ok((
            HashMap::new(),
            VanillaCacheAux {
                loc_keys: Vec::new(),
                file_paths: vec!["gfx/staged.dds".into()],
                var_names: Vec::new(),
                complex_enum_values: Vec::new(),
                value_set_values: Vec::new(),
                scripted_loc_names: Vec::new(),
                scripted_gui_names: Vec::new(),
            },
        ))
    }

    fn file_index_over_budget(
        _: &std::path::Path,
        _: &[std::path::PathBuf],
        _: &[String],
        _: &[String],
        _: &[String],
        _: Option<&cwtools_file_manager::file_manager::LayerShadow>,
    ) -> std::result::Result<cwtools_info::FileIndex, cwtools_file_manager::file_manager::FileError>
    {
        Err(
            cwtools_file_manager::file_manager::FileError::FileCountBudget(
                "budget-exceeded".into(),
            ),
        )
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn vanilla_rebuild_reports_auxiliary_index_failure() {
        let backend = test_backend();
        let tmp = tempfile::tempdir().unwrap();
        {
            let mut config = backend.state.config.write();
            config.workspace_roots = vec![tmp.path().join("workspace")];
            config.vanilla_dir = Some(tmp.path().to_path_buf());
            config.cache_dir = Some(tmp.path().join("cache"));
        }
        backend.set_ruleset(RuleSet::new());
        *backend.state.vanilla_loader_override.lock() = Some(loader_staging_one_file_path);
        *backend.state.file_index_builder_override.lock() = Some(file_index_over_budget);
        *backend.state.last_scan_fingerprint.lock() = Some((123, 456));
        backend
            .state
            .loading_bar_active
            .store(true, Ordering::SeqCst);
        let outcome = backend.cache_vanilla_command(None).await.unwrap();
        let Some(Value::String(message)) = outcome else {
            panic!("rebuild must return a status message");
        };
        assert!(
            message.starts_with("Vanilla cache rebuild failed:"),
            "{message}"
        );
        assert!(backend.state.last_scan_fingerprint.lock().is_none());
        assert!(!backend.state.loading_bar_active.load(Ordering::SeqCst));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn vanilla_rebuild_reports_cold_loader_failure() {
        let backend = test_backend();
        let tmp = tempfile::tempdir().unwrap();
        let vanilla = tmp.path().join("vanilla");
        let resources = vanilla.join("gfx");
        std::fs::create_dir_all(&resources).unwrap();
        for name in ["one.dds", "two.dds"] {
            std::fs::write(resources.join(name), b"").unwrap();
        }
        {
            let mut config = backend.state.config.write();
            config.vanilla_dir = Some(vanilla);
            config.cache_dir = Some(tmp.path().join("cache"));
        }
        backend.set_ruleset(RuleSet::new());
        *backend.state.vanilla_loader_override.lock() =
            Some(crate::scan::test_capped_vanilla_loader);
        *backend.state.last_scan_fingerprint.lock() = Some((123, 456));
        let failed = backend.cache_vanilla_command(None).await.unwrap();
        assert!(matches!(failed, Some(Value::String(message))
            if message.starts_with("Vanilla cache rebuild failed:")));
        assert!(backend.state.last_scan_fingerprint.lock().is_none());
        assert!(backend.state.vanilla_state.lock().index.is_none());
        assert!(!backend.state.vanilla_merged.load(Ordering::SeqCst));
        assert!(!backend.state.info_service.read().type_index.complete);
        assert!(!backend.state.loading_bar_active.load(Ordering::SeqCst));
        std::fs::remove_file(resources.join("two.dds")).unwrap();
        let recovered = backend.cache_vanilla_command(None).await.unwrap();
        assert_eq!(
            recovered,
            Some(Value::String("Vanilla cache rebuilt.".into()))
        );
        assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn workspace_folder_change_does_not_retry_discovery_failure() {
        let backend = test_backend();
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing-workspace");
        let uri = Url::from_file_path(&missing).unwrap();
        let change = DidChangeWorkspaceFoldersParams {
            event: WorkspaceFoldersChangeEvent {
                added: vec![WorkspaceFolder {
                    uri,
                    name: "missing".to_string(),
                }],
                removed: Vec::new(),
            },
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            backend.did_change_workspace_folders_impl(change),
        )
        .await
        .expect("failed discovery must not retry as though a scan were busy");
        assert!(!backend.state.scan_in_progress.load(Ordering::SeqCst));
        assert!(backend.state.last_scan_summary.lock().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn did_change_configuration_reloads_rules_and_changes_rule_diagnostics() {
        let backend = test_backend();
        let temp = tempfile::tempdir().unwrap();
        let initial_rules = temp.path().join("initial");
        let changed_rules = temp.path().join("changed");
        std::fs::create_dir_all(&initial_rules).unwrap();
        std::fs::create_dir_all(&changed_rules).unwrap();
        std::fs::write(
            initial_rules.join("types.cwt"),
            "types = { type[custom] = { path = \"common/custom\" } }\n",
        )
        .unwrap();
        std::fs::write(
            changed_rules.join("types.cwt"),
            "types = { type[other] = { path = \"common/other\" } }\n",
        )
        .unwrap();
        {
            let mut config = backend.state.config.write();
            config.language = "hoi4".to_string();
            config.rules_dir = Some(initial_rules.clone());
            config.refresh_roots();
        }
        assert!(backend.load_rules_config(&initial_rules).await);

        let probe = temp.path().join("probe.cwt");
        let probe_uri = crate::paths::path_to_uri(&probe);
        let probe_text = "some_rule = { value = <custom> }\n";
        let before = backend
            .parse_and_validate(
                &probe_uri,
                probe_text,
                crate::ValidateTrigger::DidChange,
                None,
            )
            .await
            .0;
        assert!(
            before.is_empty(),
            "initial rules should define custom: {before:?}"
        );

        let missing = temp.path().join("missing-rules");
        backend
            .did_change_configuration_impl(DidChangeConfigurationParams {
                settings: json!({ "rulesCache": missing }),
            })
            .await;
        assert_eq!(
            backend.state.config.read().rules_dir.as_ref(),
            Some(&initial_rules)
        );

        backend
            .did_change_configuration_impl(DidChangeConfigurationParams {
                settings: json!({ "rulesCache": changed_rules }),
            })
            .await;
        assert_eq!(
            backend.state.config.read().rules_dir.as_ref(),
            Some(&changed_rules)
        );
        let canonical_changed = std::fs::canonicalize(&changed_rules).unwrap();
        assert!(
            backend
                .state
                .config
                .read()
                .authorized_roots
                .contains(&canonical_changed)
        );
        let after = backend
            .parse_and_validate(
                &probe_uri,
                probe_text,
                crate::ValidateTrigger::DidChange,
                None,
            )
            .await
            .0;
        assert!(
            after
                .iter()
                .any(|diagnostic| diagnostic.message.contains("custom")),
            "new rules should make the now-undefined custom type diagnostic appear: {after:?}"
        );
        assert!(!backend.load_rules_config(&initial_rules).await);
        let after_stale_load = backend
            .parse_and_validate(
                &probe_uri,
                probe_text,
                crate::ValidateTrigger::DidChange,
                None,
            )
            .await
            .0;
        assert!(
            after_stale_load
                .iter()
                .any(|diagnostic| diagnostic.message.contains("custom")),
            "stale rules must not replace the selected folder's rules: {after_stale_load:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn did_change_configuration_reloads_rules_only_for_new_rules_cache_or_baseline() {
        let (backend, workspace) = crate::testing::workspace_backend();
        let rules = workspace.path().join("rules");
        std::fs::create_dir_all(&rules).unwrap();
        std::fs::write(
            rules.join("types.cwt"),
            "types = { type[custom] = { path = \"common/custom\" } }\n",
        )
        .unwrap();
        std::fs::write(workspace.path().join("baseline.txt"), "0123456789abcdef\n").unwrap();
        {
            let mut config = backend.state.config.write();
            config.rules_dir = Some(rules.clone());
            config.refresh_roots();
        }
        assert!(backend.load_rules_config(&rules).await);
        let loaded = || backend.state.rules.read().ruleset.clone().unwrap();
        let generation = || backend.state.settings_generation.load(Ordering::SeqCst);
        let change = |settings| {
            backend.did_change_configuration_impl(DidChangeConfigurationParams { settings })
        };
        let (before, before_generation) = (loaded(), generation());

        // Repeating the current rules dir is a no-op, and a formatting-only
        // payload applies in place without a reload or a rescan.
        change(json!({ "rulesCache": rules })).await;
        change(json!({ "formattingIndentSize": 2 })).await;
        assert_eq!(backend.state.config.read().formatting.indent_size, 2);
        assert!(Arc::ptr_eq(&before, &loaded()));
        assert_eq!(generation(), before_generation);

        // A new baseline reloads the rules and rescans once; repeating it does neither.
        change(json!({ "diagnosticsBaseline": "baseline.txt" })).await;
        assert_eq!(backend.state.baseline.lock().setting, "baseline.txt");
        let after = loaded();
        let after_generation = generation();
        assert!(!Arc::ptr_eq(&before, &after));
        assert!(after_generation > before_generation);
        change(json!({ "diagnosticsBaseline": "baseline.txt" })).await;
        assert!(Arc::ptr_eq(&after, &loaded()));
        assert_eq!(generation(), after_generation);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn empty_rules_replace_previous_rules_but_io_failure_retains_them() {
        let backend = test_backend();
        let temp = tempfile::tempdir().unwrap();
        let initial = temp.path().join("initial");
        let empty = temp.path().join("empty");
        std::fs::create_dir_all(&initial).unwrap();
        std::fs::create_dir_all(&empty).unwrap();
        let rule = initial.join("types.cwt");
        std::fs::write(
            &rule,
            "types = { type[custom] = { path = \"common/custom\" } }\ncustom = { value = scalar }\n",
        )
        .unwrap();
        backend.state.config.write().rules_dir = Some(initial.clone());
        assert!(backend.load_rules_config(&initial).await);
        {
            let rules = backend.state.rules.read();
            let rules = rules.ruleset.as_ref().unwrap();
            assert!(!rules.types.is_empty());
            assert!(!rules.root_rules.is_empty());
        }

        backend.state.config.write().rules_dir = Some(empty.clone());
        assert!(backend.load_rules_config(&empty).await);
        {
            let rules = backend.state.rules.read();
            let rules = rules.ruleset.as_ref().unwrap();
            assert!(rules.types.is_empty());
            assert!(rules.root_rules.is_empty());
        }

        backend.state.config.write().rules_dir = Some(initial.clone());
        assert!(backend.load_rules_config(&initial).await);
        std::fs::remove_file(&rule).unwrap();
        assert!(backend.load_rules_config(&initial).await);
        {
            let rules = backend.state.rules.read();
            let rules = rules.ruleset.as_ref().unwrap();
            assert!(rules.types.is_empty());
            assert!(rules.root_rules.is_empty());
        }

        // Per-file and aggregate scan caps are acquisition failures too,
        // even though the loader classifies them as non-retryable.
        std::fs::write(
            &rule,
            "types = { type[custom] = { path = \"common/custom\" } }\n",
        )
        .unwrap();
        assert!(backend.load_rules_config(&initial).await);
        let previous = Arc::clone(backend.state.rules.read().ruleset.as_ref().unwrap());
        for budget in [
            cwtools_file_manager::file_manager::ScanBudget {
                max_file_size: 1,
                ..Default::default()
            },
            cwtools_file_manager::file_manager::ScanBudget {
                max_bytes: 1,
                ..Default::default()
            },
        ] {
            assert!(
                !backend
                    .load_rules_config_with_budget(&initial, budget)
                    .await
            );
            assert!(Arc::ptr_eq(
                &previous,
                backend.state.rules.read().ruleset.as_ref().unwrap()
            ));
        }

        // Missing input reports a retryable I/O failure and preserves the
        // previously loaded nonempty rules instead of installing partial data.
        std::fs::write(
            &rule,
            "types = { type[custom] = { path = common/custom } }\n",
        )
        .unwrap();
        assert!(backend.load_rules_config(&initial).await);
        let missing = temp.path().join("missing");
        backend.state.config.write().rules_dir = Some(missing.clone());
        assert!(!backend.load_rules_config(&missing).await);
        assert!(
            !backend
                .state
                .rules
                .read()
                .ruleset
                .as_ref()
                .unwrap()
                .types
                .is_empty(),
            "an acquisition failure must retain the last good rules"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rules_syntax_error_published_at_startup_matches_the_live_cwt_lint() {
        let backend = test_backend();
        let temp = tempfile::tempdir().unwrap();
        let rules = temp.path().join("rules");
        std::fs::create_dir_all(&rules).unwrap();
        let broken = rules.join("broken.cwt");
        let text = "types = {\n    type[thing] = { path = \"game/thing }\n}\n";
        std::fs::write(&broken, text).unwrap();
        std::fs::write(
            rules.join("good.cwt"),
            "types = { type[ok] = { path = \"game/ok\" } }\n",
        )
        .unwrap();
        {
            let mut config = backend.state.config.write();
            config.language = "hoi4".to_string();
            config.rules_dir = Some(rules.clone());
            config.refresh_roots();
        }
        assert!(backend.load_rules_config(&rules).await);

        let published = backend.state.deferred_rule_diagnostics.lock().clone();
        let uri = crate::paths::path_to_uri(&broken);
        assert_eq!(
            published.iter().map(|(uri, _)| uri).collect::<Vec<_>>(),
            [&uri],
            "only the broken file gets startup diagnostics"
        );
        let startup = &published[0].1;
        let live = backend
            .parse_and_validate(&uri, text, crate::ValidateTrigger::DidChange, None)
            .await
            .0;

        let shape = |diagnostics: &[Diagnostic]| {
            diagnostics
                .iter()
                .map(|d| {
                    (
                        d.code.clone(),
                        d.source.clone(),
                        d.severity,
                        d.message.clone(),
                        d.range.start,
                    )
                })
                .collect::<Vec<_>>()
        };
        // The unclosed quote swallows the closing brace, so the clause is unclosed too.
        assert_eq!(startup.len(), 2, "startup: {startup:?}");
        assert_eq!(shape(startup), shape(&live), "live: {live:?}");
        assert_eq!(
            startup[0].code,
            Some(NumberOrString::String("CW604".to_string()))
        );
        assert_eq!(startup[0].range.start, Position::new(1, 27));
    }

    fn vanilla_data(
        file: &std::path::Path,
        instance_name: &str,
        var_name: &str,
        scripted_loc_name: &str,
        scripted_gui_name: &str,
    ) -> VanillaCacheData {
        VanillaCacheData {
            per_type: HashMap::from([(
                "test_type".to_string(),
                vec![(
                    Arc::from(file.to_string_lossy().as_ref()),
                    TypeInstance {
                        name: instance_name.to_string(),
                        location: SourceLocation {
                            line: 0,
                            col: 0,
                            end: (0, 1),
                        },
                        primary_loc_key: None,
                        required_loc_keys: Vec::new(),
                    },
                )],
            )]),
            aux: VanillaCacheAux {
                loc_keys: Vec::new(),
                file_paths: Vec::new(),
                var_names: vec![var_name.to_string()],
                complex_enum_values: Vec::new(),
                value_set_values: Vec::new(),
                scripted_loc_names: vec![scripted_loc_name.to_string()],
                scripted_gui_names: vec![scripted_gui_name.to_string()],
            },
        }
    }

    #[test]
    fn locale_tag_prefers_the_protocol_field_over_the_init_option() {
        let with_option = InitializeParams {
            initialization_options: Some(json!({ "locale": "fr" })),
            ..Default::default()
        };
        assert_eq!(locale_tag(&with_option), Some("fr"));

        let with_both = InitializeParams {
            locale: Some("de".to_string()),
            initialization_options: Some(json!({ "locale": "fr" })),
            ..Default::default()
        };
        assert_eq!(locale_tag(&with_both), Some("de"));

        assert_eq!(locale_tag(&InitializeParams::default()), None);
        let wrong_type = InitializeParams {
            initialization_options: Some(json!({ "locale": 5 })),
            ..Default::default()
        };
        assert_eq!(locale_tag(&wrong_type), None);
    }

    #[test]
    fn extract_ignored_error_codes_lowercases_and_drops_empties() {
        let opts = json!({ "ignoredErrorCodes": ["CW100", "cw246", "", 5] });
        let codes = extract_ignored_error_codes(&opts);
        assert_eq!(codes, vec!["cw100".to_string(), "cw246".to_string()]);
    }

    #[test]
    fn extract_ignore_patterns_bounds_count_per_list() {
        // #169: a hostile config must not be able to grow the per-scan matcher
        // work without bound. Only the first MAX_IGNORE_ENTRIES survive.
        let files: Vec<String> = (0..MAX_IGNORE_ENTRIES + 50)
            .map(|i| format!("file{i}.txt"))
            .collect();
        let dirs: Vec<String> = (0..MAX_IGNORE_ENTRIES + 50)
            .map(|i| format!("dir{i}"))
            .collect();
        let opts = json!({ "ignoreFilePatterns": files, "ignoreDirectories": dirs });
        let (files, dirs) = extract_ignore_patterns(&opts);
        assert_eq!(files.len(), MAX_IGNORE_ENTRIES);
        assert_eq!(dirs.len(), MAX_IGNORE_ENTRIES);
        assert_eq!(files[0], "file0.txt");
        assert_eq!(
            files[MAX_IGNORE_ENTRIES - 1],
            format!("file{}.txt", MAX_IGNORE_ENTRIES - 1)
        );
        assert_eq!(dirs[0], "dir0");
        assert_eq!(
            dirs[MAX_IGNORE_ENTRIES - 1],
            format!("dir{}", MAX_IGNORE_ENTRIES - 1)
        );
    }

    #[test]
    fn extract_ignore_patterns_drops_overlength_globs() {
        // (#169). Over-limit entries are dropped; valid ones pass through.
        let opts = json!({
            "ignoreFilePatterns": ["*.tmp", "x".repeat(MAX_IGNORE_PATTERN_LEN + 1), "**/skip.txt"],
        });
        let (files, _) = extract_ignore_patterns(&opts);
        assert_eq!(files, vec!["*.tmp".to_string(), "**/skip.txt".to_string()]);
        let at_cap = "?".repeat(MAX_IGNORE_PATTERN_LEN);
        let (files, _) = extract_ignore_patterns(&json!({ "ignoreFilePatterns": [at_cap] }));
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn extract_ignored_error_codes_bounds_count() {
        let codes: Vec<String> = (0..MAX_IGNORED_ERROR_CODES + 50)
            .map(|i| format!("CW{i}"))
            .collect();
        let opts = json!({ "ignoredErrorCodes": codes });
        let codes = extract_ignored_error_codes(&opts);
        assert_eq!(codes.len(), MAX_IGNORED_ERROR_CODES);
        assert_eq!(codes[0], "cw0");
        assert_eq!(
            codes[MAX_IGNORED_ERROR_CODES - 1],
            format!("cw{}", MAX_IGNORED_ERROR_CODES - 1)
        );
    }

    #[test]
    fn extract_ignored_error_codes_absent_is_empty() {
        assert!(extract_ignored_error_codes(&json!({})).is_empty());
    }

    #[test]
    fn extract_u64_setting_reads_valid_values() {
        let opts = json!({ "backgroundReindexIdleSeconds": 30 });
        assert_eq!(
            extract_u64_setting(&opts, "backgroundReindexIdleSeconds"),
            Some(30)
        );
        assert_eq!(
            extract_u64_setting(&json!({ "k": 0 }), "k"),
            Some(0),
            "0 is a valid value (disables), not an error"
        );
    }

    #[test]
    fn extract_u64_setting_absent_is_silently_none() {
        assert_eq!(extract_u64_setting(&json!({}), "k"), None);
    }

    #[test]
    fn extract_u64_setting_invalid_types_are_none() {
        for v in [json!("30"), json!(1.5), json!(-5), json!(null), json!([30])] {
            assert_eq!(extract_u64_setting(&json!({ "k": v }), "k"), None);
        }
    }

    #[test]
    fn reload_status_message_reports_every_state_combination() {
        // The client displays this string verbatim, so the exact wording is
        // the contract and each combination must stay honest.
        let dir = std::path::Path::new("my/rules/dir");
        assert_eq!(
            reload_status_message(true, ScanOutcome::Ran, dir),
            "Rules config reloaded; workspace re-validated."
        );
        assert_eq!(
            reload_status_message(true, ScanOutcome::Busy, dir),
            "Rules config reloaded; re-validation queued behind the running scan."
        );
        assert_eq!(
            reload_status_message(false, ScanOutcome::Ran, dir),
            "No rules loaded from my/rules/dir; workspace re-validated."
        );
        assert_eq!(
            reload_status_message(false, ScanOutcome::Busy, dir),
            "No rules loaded from my/rules/dir; re-validation still pending (a scan is running)."
        );
        assert_eq!(
            reload_status_message(true, ScanOutcome::Cancelled, dir),
            "Rules config reloaded; re-validation cancelled."
        );
        assert_eq!(
            reload_status_message(false, ScanOutcome::Cancelled, dir),
            "No rules loaded from my/rules/dir; re-validation cancelled."
        );
    }

    #[test]
    fn render_loc_stub_uses_paradox_shape() {
        let mut missing = BTreeSet::new();
        missing.insert("my_focus".to_string());
        missing.insert("my_focus_desc".to_string());
        let stub = render_loc_stub(Lang::English, &missing);
        assert_eq!(stub["language"], "english");
        assert_eq!(stub["filename_suggestion"], "generated_l_english.yml");
        assert_eq!(
            stub["content"].as_str().unwrap(),
            "l_english:\n my_focus:0 \"TODO\"\n my_focus_desc:0 \"TODO\"\n"
        );
    }

    #[test]
    fn extract_localisation_languages_handles_absent_and_empty() {
        assert_eq!(extract_localisation_languages(&json!({})), None);
        assert_eq!(
            extract_localisation_languages(&json!({ "localisationLanguages": "english" })),
            None
        );
        assert_eq!(
            extract_localisation_languages(&json!({ "localisationLanguages": [] })),
            Some(None)
        );
        assert_eq!(
            extract_localisation_languages(&json!({ "localisationLanguages": ["klingon"] })),
            Some(None)
        );
        assert_eq!(
            extract_localisation_languages(
                &json!({ "localisationLanguages": ["english", "klingon", "french"] })
            ),
            Some(Some(vec![Lang::English, Lang::French]))
        );
    }

    #[test]
    fn extract_bool_setting_distinguishes_absent_from_wrong_type() {
        assert_eq!(extract_bool_setting(&json!({}), "k"), None);
        assert_eq!(extract_bool_setting(&json!({ "k": true }), "k"), Some(true));
        assert_eq!(
            extract_bool_setting(&json!({ "k": false }), "k"),
            Some(false)
        );
        for v in [json!("true"), json!(1), json!(null)] {
            assert_eq!(extract_bool_setting(&json!({ "k": v }), "k"), None);
        }
    }

    #[test]
    fn extract_hover_scope_display_accepts_only_two_strings() {
        assert_eq!(extract_hover_scope_display(&json!({})), None);
        assert_eq!(
            extract_hover_scope_display(&json!({ "hoverScopeDisplay": "context" })),
            Some(false)
        );
        assert_eq!(
            extract_hover_scope_display(&json!({ "hoverScopeDisplay": "resolved" })),
            Some(true)
        );
        for v in [
            json!("Resolved"),
            json!("CONTEXT"),
            json!(true),
            json!(null),
        ] {
            assert_eq!(
                extract_hover_scope_display(&json!({ "hoverScopeDisplay": v })),
                None
            );
        }
    }

    #[test]
    fn folders_to_paths_drops_non_file_uris_and_empty() {
        assert!(folders_to_paths(&[]).is_empty());
        assert!(folders_to_paths(&["http://localhost/".to_string()]).is_empty());
        assert!(folders_to_paths(&["not a uri".to_string()]).is_empty());
        // A file URI with a drive letter parses on all platforms via `Url`.
        let file_uri = if cfg!(windows) {
            "file:///C:/repo"
        } else {
            "file:///repo"
        };
        let paths = folders_to_paths(&[file_uri.to_string()]);
        assert_eq!(paths.len(), 1);
    }

    #[test]
    fn inactive_roots_notice_names_every_unscanned_folder() {
        let uri = |name: &str| {
            if cfg!(windows) {
                format!("file:///C:/{name}")
            } else {
                format!("file:///{name}")
            }
        };
        let (a, b, c) = (uri("ws-a"), uri("ws-b"), uri("ws-c"));
        let roots = folders_to_paths(&[a.clone(), b, c]);
        let notice = inactive_roots_notice(Some(&a), &roots).expect("two folders are not scanned");
        assert!(
            notice.contains("one workspace folder per server"),
            "{notice}"
        );
        assert!(
            notice.contains("ws-b") && notice.contains("ws-c"),
            "{notice}"
        );
        assert!(notice.starts_with(&format!(
            "CWTools scans one workspace folder per server. Scanning {}",
            roots[0].display()
        )));

        assert_eq!(inactive_roots_notice(Some(&a), &roots[..1]), None);
        assert_eq!(inactive_roots_notice(None, &roots), None);
    }

    #[test]
    fn replacement_primary_promotes_a_surviving_root_when_the_primary_is_removed() {
        // Fixtures use the same URI→path→URI round trip as production.
        let uri = |name: &str| {
            if cfg!(windows) {
                format!("file:///C:/{name}")
            } else {
                format!("file:///{name}")
            }
        };
        let (a, b, c) = (uri("ws-a"), uri("ws-b"), uri("ws-c"));
        let roots = folders_to_paths(&[a.clone(), b.clone()]);
        assert_eq!(roots.len(), 2);
        let only_b = roots[1..].to_vec();
        let only_a = roots[..1].to_vec();

        // Removal-only: the surviving root becomes the primary (#661).
        assert_eq!(
            replacement_primary(Some(&a), std::slice::from_ref(&a), &[], &only_b),
            Some(b.clone())
        );
        // An added folder in the same event still wins over the survivors.
        assert_eq!(
            replacement_primary(
                Some(&a),
                std::slice::from_ref(&a),
                std::slice::from_ref(&c),
                &only_b
            ),
            Some(c.clone())
        );
        // Removing a folder that is not the primary leaves the primary alone.
        assert_eq!(
            replacement_primary(Some(&a), std::slice::from_ref(&b), &[], &only_a),
            Some(a.clone())
        );
        // Removing every root leaves no primary, so the rescan is skipped.
        assert_eq!(
            replacement_primary(Some(&a), std::slice::from_ref(&a), &[], &[]),
            None
        );
        // No primary to begin with, nothing arrives, nothing survives.
        assert_eq!(replacement_primary(None, &[], &[], &[]), None);
        // No primary to begin with, a folder arrives: it becomes the primary.
        assert_eq!(
            replacement_primary(None, &[], std::slice::from_ref(&c), &[]),
            Some(c)
        );
    }

    #[test]
    fn extract_ignore_patterns_filters_non_string_and_empty() {
        let opts = json!({
            "ignoreFilePatterns": ["*.tmp", "", 42, null, "keep.txt"],
            "ignoreDirectories": ["build", ""]
        });
        let (files, dirs) = extract_ignore_patterns(&opts);
        assert_eq!(files, vec!["*.tmp".to_string(), "keep.txt".to_string()]);
        assert_eq!(dirs, vec!["build".to_string()]);
    }

    #[test]
    fn concurrent_clear_cannot_erase_newly_merged_auxiliary_names() {
        let backend = test_backend();
        let tmp = tempfile::tempdir().unwrap();
        let vanilla_dir = tmp.path().join("vanilla");
        std::fs::create_dir_all(&vanilla_dir).unwrap();
        let path = vanilla_dir.join("new.txt");
        std::fs::write(&path, "").unwrap();
        backend.state.config.write().vanilla_dir = Some(vanilla_dir);
        let gate = crate::state::HoldGate::new(crate::state::HoldPoint::VanillaClearBeforeInfo);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        std::thread::scope(|scope| {
            let clear = scope.spawn(|| backend.clear_vanilla_state());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !gate.has_arrived() && std::time::Instant::now() < deadline {
                std::thread::yield_now();
            }
            let arrived = gate.has_arrived();
            // Parked inside the clear: the publication fence must still cover its cleanup.
            let fenced = arrived && backend.state.vanilla_state.try_lock().is_none();
            let restage = scope.spawn(|| {
                backend.stage_vanilla_payload(vanilla_data(
                    &path,
                    "new_instance",
                    "new_var",
                    "new_loc",
                    "new_gui",
                ));
                backend.merge_pending_vanilla_index().unwrap();
            });
            // Always release the clear before joining, even on an assertion failure.
            gate.release();
            clear.join().unwrap();
            restage.join().unwrap();
            assert!(arrived, "the clear never reached its index cleanup");
            assert!(fenced, "the publication fence must cover auxiliary cleanup");
        });
        let index = backend.state.info_service.read();
        assert!(index.type_index.var_index.contains("new_var"));
        assert!(index.type_index.scripted_loc_index.contains("new_loc"));
        assert!(index.type_index.scripted_gui_index.contains("new_gui"));
        assert!(index.type_index.complete);
        assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
    }

    #[test]
    fn clear_then_restage_removes_old_uris_and_replaces_auxiliary_names() {
        let backend = test_backend();
        let tmp = tempfile::tempdir().unwrap();
        let vanilla_dir = tmp.path().join("vanilla");
        std::fs::create_dir_all(&vanilla_dir).unwrap();
        let old_file = vanilla_dir.join("old.txt");
        let new_file = vanilla_dir.join("new.txt");
        std::fs::write(&old_file, "").unwrap();
        std::fs::write(&new_file, "").unwrap();
        {
            let mut config = backend.state.config.write();
            config.vanilla_dir = Some(vanilla_dir);
            config.refresh_roots();
        }

        backend.stage_vanilla_payload(vanilla_data(
            &old_file,
            "old_instance",
            "old_var",
            "old_scripted_loc",
            "old_scripted_gui",
        ));
        backend.merge_pending_vanilla_index().unwrap();
        let old_uri: Arc<str> =
            crate::paths::path_to_uri(&std::fs::canonicalize(&old_file).unwrap()).into();
        {
            let index = backend.state.info_service.read();
            assert!(index.type_index.var_index.contains("old_var"));
            assert!(
                index
                    .type_index
                    .scripted_loc_index
                    .contains("old_scripted_loc")
            );
            assert!(
                index
                    .type_index
                    .scripted_gui_index
                    .contains("old_scripted_gui")
            );
        }

        backend.clear_vanilla_state();
        assert!(
            backend
                .state
                .vanilla_state
                .lock()
                .merged_uris
                .contains(&old_uri),
            "the next merge needs the old URI to remove its provenance"
        );

        backend.stage_vanilla_payload(vanilla_data(
            &new_file,
            "new_instance",
            "new_var",
            "new_scripted_loc",
            "new_scripted_gui",
        ));
        backend.merge_pending_vanilla_index().unwrap();
        let new_uri: Arc<str> =
            crate::paths::path_to_uri(&std::fs::canonicalize(&new_file).unwrap()).into();
        let index = backend.state.info_service.read();
        let entries = index
            .type_index
            .map()
            .get("test_type")
            .expect("restaged base-game instance");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, new_uri);
        assert_eq!(entries[0].1.name, "new_instance");
        assert!(!index.type_index.var_index.contains("old_var"));
        assert!(index.type_index.var_index.contains("new_var"));
        assert!(
            !index
                .type_index
                .scripted_loc_index
                .contains("old_scripted_loc")
        );
        assert!(
            index
                .type_index
                .scripted_loc_index
                .contains("new_scripted_loc")
        );
        assert!(
            !index
                .type_index
                .scripted_gui_index
                .contains("old_scripted_gui")
        );
        assert!(
            index
                .type_index
                .scripted_gui_index
                .contains("new_scripted_gui")
        );
    }

    #[test]
    fn apply_formatting_settings_overlays_present_keys() {
        let base = cwtools_parser::format::FormatOptions::default();
        let out = apply_formatting_settings(
            &json!({
                "formattingIndentStyle": "tab",
                "formattingIndentSize": 2,
                "formattingMaxLineWidth": 80,
                "formattingTrimTrailingWhitespace": false,
                "formattingInsertFinalNewline": false,
            }),
            base,
        );
        assert_eq!(out.indent_style, cwtools_parser::format::IndentStyle::Tab);
        assert_eq!(out.indent_size, 2);
        assert_eq!(out.max_line_width, 80);
        assert!(!out.trim_trailing_whitespace);
        assert!(!out.insert_final_newline);
        assert_eq!(apply_formatting_settings(&json!({}), base), base);
    }
}
