//! Loads the base game index from its cache or its files, and publishes it to the running server.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tower_lsp::lsp_types::*;

use cwtools_file_manager::file_manager::FileError;
use cwtools_game::constants::Game;
use cwtools_localization::Lang;
use cwtools_rules::rules_types::RuleSet;

use crate::command_progress::CommandProgress;
use crate::paths::{base_game_uri, default_cache_dir, discover_vanilla_dir};
use crate::{Backend, LocLocations, LocText};

use super::loc::collect_loc_display;

type VanillaIndexPayload = (
    HashMap<String, Vec<(Arc<str>, cwtools_info::TypeInstance)>>,
    cwtools_info::vanilla_cache::VanillaCacheAux,
);
type VanillaIndexResult = Result<VanillaIndexPayload, FileError>;
/// Test override for the base-game index load (`vanilla_loader_override`).
#[cfg(test)]
pub(crate) type VanillaLoader = fn(
    &std::path::Path,
    &RuleSet,
    &cwtools_string_table::string_table::StringTable,
    Option<&std::path::Path>,
    &str,
    Option<&cwtools_file_manager::file_manager::LayerShadow>,
) -> VanillaIndexResult;

/// Test override for the merge's file-index walk (`file_index_builder_override`).
#[cfg(test)]
pub(crate) type FileIndexBuilder = fn(
    &std::path::Path,
    &[std::path::PathBuf],
    &[String],
    &[String],
    Option<&[String]>,
    Option<&cwtools_file_manager::file_manager::LayerShadow>,
) -> Result<cwtools_info::FileIndex, FileError>;

pub(crate) fn index_vanilla_dir(
    dir: &std::path::Path,
    ruleset: &RuleSet,
    table: &cwtools_string_table::string_table::StringTable,
    parse_cache_dir: Option<&std::path::Path>,
    game: &str,
) -> VanillaIndexResult {
    index_vanilla_dir_with_shadow(dir, ruleset, table, parse_cache_dir, game, None)
}

pub(super) fn index_vanilla_dir_with_shadow(
    dir: &std::path::Path,
    ruleset: &RuleSet,
    table: &cwtools_string_table::string_table::StringTable,
    parse_cache_dir: Option<&std::path::Path>,
    game: &str,
    replacement_shadow: Option<&cwtools_file_manager::file_manager::LayerShadow>,
) -> VanillaIndexResult {
    let var_effects = cwtools_info::variable_defining_effects(ruleset);
    let index = match (parse_cache_dir, replacement_shadow) {
        (Some(cache_dir), Some(shadow)) => {
            cwtools_driver::index_game_dir_with_parse_cache_and_shadow(
                dir,
                ruleset,
                table,
                &var_effects,
                cache_dir,
                game,
                shadow,
            )
        }
        (None, Some(shadow)) => {
            cwtools_driver::index_game_dir_with_shadow(dir, ruleset, table, &var_effects, shadow)
        }
        (Some(cache_dir), None) => cwtools_driver::index_game_dir_with_parse_cache(
            dir,
            ruleset,
            table,
            &var_effects,
            cache_dir,
            game,
        ),
        (None, None) => cwtools_driver::index_game_dir(dir, ruleset, table, &var_effects),
    }?;
    let aux = cwtools_driver::build_vanilla_cache_aux(
        dir,
        &index,
        Game::from_str(game),
        replacement_shadow,
    )?;
    let per_type = index.into_map().into_iter().collect();
    Ok((per_type, aux))
}

// The driver has its own budgeted auxiliary-discovery tests. This private loader
// injects the same failure at the LSP acquisition boundary to test both callers.
#[cfg(test)]
pub(crate) fn test_capped_vanilla_loader(
    dir: &std::path::Path,
    ruleset: &RuleSet,
    table: &cwtools_string_table::string_table::StringTable,
    parse_cache_dir: Option<&std::path::Path>,
    game: &str,
    shadow: Option<&cwtools_file_manager::file_manager::LayerShadow>,
) -> VanillaIndexResult {
    use cwtools_file_manager::file_manager::{FileKind, FileManagerConfig, ScanBudget};
    let config = FileManagerConfig {
        include_dirs: vec![".".into()],
        scan_budget: ScanBudget {
            max_files: 1,
            ..ScanBudget::default()
        },
        ..Default::default()
    };
    let report = cwtools_driver::discover_workspace(cwtools_driver::WorkspaceDiscoveryRequest {
        roots: vec![dir.to_path_buf()],
        kinds: vec![FileKind::Script, FileKind::Localisation, FileKind::Resource],
        config,
        policy: cwtools_driver::DiscoveryPolicy::Vanilla,
    })?;
    if let Some(failure) = report
        .failures
        .iter()
        .find(|failure| failure.is_file_count_budget())
    {
        return Err(FileError::FileCountBudget(failure.path.clone()));
    }
    index_vanilla_dir_with_shadow(dir, ruleset, table, parse_cache_dir, game, shadow)
}

pub(crate) struct VanillaLoc {
    pub(crate) index: cwtools_localization::LocIndex,
    pub(crate) text: LocText,
    pub(crate) locations: LocLocations,
}

pub(crate) type VanillaLocKey = (
    std::path::PathBuf,
    String,
    Option<Vec<Lang>>,
    Lang,
    bool,
    Option<Game>,
);

/// The fingerprint the editor keys its base-game cache by, for the install at `dir`.
pub(crate) fn vanilla_fingerprint(
    dir: &std::path::Path,
    ruleset: &RuleSet,
    shadow: Option<&cwtools_file_manager::file_manager::LayerShadow>,
) -> String {
    shadow.map_or_else(
        || cwtools_info::vanilla_cache::combined_fingerprint(dir, ruleset),
        |shadow| cwtools_driver::replacement_aware_vanilla_fingerprint(dir, ruleset, shadow),
    )
}

impl VanillaLoc {
    pub(crate) fn build(
        service: &cwtools_localization::LocService,
        index: cwtools_localization::LocIndex,
        primary_lang: Lang,
        hover_all: bool,
    ) -> Self {
        let mut text = LocText::default();
        let mut locations = LocLocations::default();
        collect_loc_display(
            service,
            &index,
            primary_lang,
            hover_all,
            false,
            &mut text,
            &mut locations,
        );
        Self {
            index,
            text,
            locations,
        }
    }
}

impl Backend {
    pub(crate) fn merge_vanilla_dynamic_values(
        &self,
        complex_enums: Vec<(String, Vec<String>)>,
        value_sets: Vec<(String, Vec<String>)>,
    ) {
        // Merged even when empty, so a rebuild that finds no members drops the old build's.
        let mut info = self.state.info_service.write();
        let type_index = Arc::make_mut(&mut info.type_index);
        type_index
            .complex_enum_values
            .merge_file("<vanilla-dynamic>", complex_enums.into_iter().collect());
        type_index
            .value_set_values
            .merge_file("<vanilla-dynamic>", value_sets.into_iter().collect());
        drop(info);
        self.bump_info_revision();
    }

    /// Stage the index and its auxiliary payload together so concurrent cache
    /// loads cannot interleave their two halves (#283).
    pub(crate) fn stage_vanilla_payload(
        &self,
        data: cwtools_info::vanilla_cache::VanillaCacheData,
    ) -> usize {
        self.stage_vanilla_payload_transaction(data, None)
    }

    fn stage_vanilla_payload_transaction(
        &self,
        data: cwtools_info::vanilla_cache::VanillaCacheData,
        rules_shape: Option<&str>,
    ) -> usize {
        let cwtools_info::vanilla_cache::VanillaCacheData { per_type, aux } = data;
        let cwtools_info::vanilla_cache::VanillaCacheAux {
            loc_keys,
            file_paths,
            var_names,
            complex_enum_values,
            value_set_values,
            scripted_loc_names,
            scripted_gui_names,
        } = aux;

        let total: usize = per_type.values().map(|v| v.len()).sum();
        let mut vanilla = self.state.vanilla_state.lock();
        vanilla.publication_revision = vanilla.publication_revision.wrapping_add(1);
        *self.state.last_scan_fingerprint.lock() = None;
        vanilla.index = Some(per_type);
        if !loc_keys.is_empty() {
            vanilla.loc_keys = Some(loc_keys);
        }
        vanilla.file_paths = Some(Arc::new(file_paths));
        vanilla.var_names = Some(Arc::new(var_names));
        vanilla.scripted_loc_names = Some(Arc::new(scripted_loc_names));
        vanilla.scripted_gui_names = Some(Arc::new(scripted_gui_names));
        #[cfg(test)]
        self.hold(crate::state::HoldPoint::VanillaStageAfterPayload);
        vanilla.rules_shape = rules_shape.map(str::to_owned);
        self.merge_vanilla_dynamic_values(complex_enum_values, value_set_values);
        drop(vanilla);
        total
    }

    /// Stage a payload built under `rules_shape`, so a later scan can tell a reload made it stale.
    fn stage_vanilla_payload_under(
        &self,
        data: cwtools_info::vanilla_cache::VanillaCacheData,
        rules_shape: &str,
    ) -> usize {
        self.stage_vanilla_payload_transaction(data, Some(rules_shape))
    }

    /// Whether the held base-game data exists and was not built under another ruleset shape.
    fn base_game_is_current(&self, ruleset: Option<&RuleSet>) -> bool {
        let built_shape = {
            let vanilla = self.state.vanilla_state.lock();
            if vanilla.index.is_none() && !self.state.vanilla_merged.load(Ordering::SeqCst) {
                return false;
            }
            vanilla.rules_shape.clone()
        };
        match (built_shape, ruleset) {
            (Some(built), Some(ruleset)) => {
                built == cwtools_info::vanilla_cache::ruleset_shape_hash(ruleset)
            }
            _ => true,
        }
    }

    pub(crate) fn merge_pending_vanilla_index(&self) -> Result<(), FileError> {
        self.merge_pending_vanilla_index_versioned().map(|_| ())
    }

    pub(crate) fn merge_pending_vanilla_index_versioned(&self) -> Result<u64, FileError> {
        #[cfg(test)]
        {
            let build = *self.state.file_index_builder_override.lock();
            if let Some(build) = build {
                return self.merge_pending_vanilla_index_with_revision(build);
            }
        }
        self.merge_pending_vanilla_index_with_revision(
            |workspace_root, parent_roots, ignore_files, ignore_dirs, vanilla_paths, shadow| {
                let game = self
                    .state
                    .config
                    .read()
                    .game()
                    .unwrap_or(cwtools_game::constants::Game::Custom);
                let vanilla = match vanilla_paths {
                    Some(paths) => cwtools_driver::VanillaFiles::Cached(game, Cow::Borrowed(paths)),
                    None => cwtools_driver::VanillaFiles::Missing,
                };
                cwtools_driver::build_file_index_with_vanilla_shadow(
                    workspace_root,
                    parent_roots,
                    ignore_files,
                    ignore_dirs,
                    vanilla,
                    false,
                    shadow,
                )
            },
        )
    }

    #[cfg(test)]
    pub(super) fn merge_pending_vanilla_index_with<F>(
        &self,
        build_file_index: F,
    ) -> Result<(), FileError>
    where
        F: FnOnce(
            &std::path::Path,
            &[std::path::PathBuf],
            &[String],
            &[String],
            Option<&[String]>,
            Option<&cwtools_file_manager::file_manager::LayerShadow>,
        ) -> Result<cwtools_info::FileIndex, FileError>,
    {
        self.merge_pending_vanilla_index_with_revision(build_file_index)
            .map(|_| ())
    }

    pub(super) fn merge_pending_vanilla_index_with_revision<F>(
        &self,
        build_file_index: F,
    ) -> Result<u64, FileError>
    where
        F: FnOnce(
            &std::path::Path,
            &[std::path::PathBuf],
            &[String],
            &[String],
            Option<&[String]>,
            Option<&cwtools_file_manager::file_manager::LayerShadow>,
        ) -> Result<cwtools_info::FileIndex, FileError>,
    {
        let settings_generation = self.state.settings_generation.load(Ordering::SeqCst);
        let (
            var_names,
            scripted_loc_names,
            scripted_gui_names,
            file_paths,
            sources,
            attempt_revision,
            publication_revision,
        ) = {
            // Snapshot the auxiliary payload without taking its index. An older
            // walk must not consume or publish it after a newer stage or settings change.
            let mut vanilla = self.state.vanilla_state.lock();
            vanilla.merge_attempt_revision = vanilla.merge_attempt_revision.wrapping_add(1);
            (
                vanilla.var_names.clone(),
                vanilla.scripted_loc_names.clone(),
                vanilla.scripted_gui_names.clone(),
                vanilla.file_paths.clone(),
                vanilla.index.as_ref().map(distinct_sources),
                vanilla.merge_attempt_revision,
                vanilla.publication_revision,
            )
        };
        let (
            vanilla_dir,
            workspace_roots,
            parent_roots,
            ignore_files,
            ignore_dirs,
            replacement_shadow,
        ) = {
            let config = self.state.config.read();
            (
                config.vanilla_dir.clone(),
                config.workspace_roots.clone(),
                config.parent_roots.clone(),
                config.ignore_file_patterns.clone(),
                config.ignore_dir_patterns.clone(),
                config.workspace_roots.first().map(|primary| {
                    cwtools_driver::vanilla_replacement_shadow(primary, &config.parent_roots)
                }),
            )
        };
        // Build the fallible auxiliary index before consuming or publishing the staged
        // payload. A failed walk must leave it available for a later scan to retry.
        let file_index = if let Some(workspace_root) = workspace_roots.first() {
            match build_file_index(
                workspace_root,
                &parent_roots,
                &ignore_files,
                &ignore_dirs,
                file_paths.as_deref().map(Vec::as_slice),
                replacement_shadow.as_ref(),
            ) {
                Ok(index) => Some(index),
                Err(error) if file_paths.is_none() => {
                    // Without the base game's files the index only completes paths.
                    tracing::warn!(error = %error, "listing the mod's files failed");
                    None
                }
                Err(error) => {
                    // A staged payload gets a fresh Arc, even if its paths are equal.
                    // Keep this lock through invalidation so a newer stage cannot be
                    // installed between the identity check and the state update.
                    let vanilla = self.state.vanilla_state.lock();
                    let same_payload = file_paths
                        .as_ref()
                        .zip(vanilla.file_paths.as_ref())
                        .is_some_and(|(old, current)| Arc::ptr_eq(old, current));
                    let same_settings = self.state.settings_generation.load(Ordering::SeqCst)
                        == settings_generation;
                    let same_publication = vanilla.publication_revision == publication_revision;
                    if same_payload && same_settings && same_publication {
                        let mut vanilla = vanilla;
                        vanilla.publication_revision = vanilla.publication_revision.wrapping_add(1);
                        let mut info = self.state.info_service.write();
                        Arc::make_mut(&mut info.type_index).complete = false;
                        self.state.vanilla_merged.store(false, Ordering::SeqCst);
                    }
                    return Err(error);
                }
            }
        } else {
            None
        };
        // The filesystem work of the merge runs here, before any publication lock.
        // The result is only used if the revisions below still match; the staged
        // index stays in `vanilla_state` until then, so a lost race loses nothing.
        let resolved = sources.map(|sources| {
            resolve_vanilla_sources(
                &sources,
                vanilla_dir.as_deref(),
                replacement_shadow.as_ref(),
            )
        });
        #[cfg(test)]
        self.hold(crate::state::HoldPoint::VanillaMergeIo);
        // Match validation's info -> config order. Taking config first and then
        // waiting for info can deadlock behind a queued config writer.
        let mut vanilla = self.state.vanilla_state.lock();
        let mut info = self.state.info_service.write();
        let config = self.state.config.read();
        let same_payload = match (file_paths.as_ref(), vanilla.file_paths.as_ref()) {
            (Some(old), Some(current)) => Arc::ptr_eq(old, current),
            (None, None) => true,
            _ => false,
        };
        let same_settings = self.state.settings_generation.load(Ordering::SeqCst)
            == settings_generation
            && config.vanilla_dir == vanilla_dir
            && config.workspace_roots == workspace_roots
            && config.parent_roots == parent_roots
            && config.ignore_file_patterns == ignore_files
            && config.ignore_dir_patterns == ignore_dirs;
        let same_attempt = vanilla.merge_attempt_revision == attempt_revision;
        let same_publication = vanilla.publication_revision == publication_revision;
        if !same_payload || !same_settings || !same_attempt || !same_publication {
            return Err(publication_retry());
        }
        // `resolved` exists exactly when an index was staged at the snapshot, and the
        // checks above prove it is still the one staged.
        let per_type = resolved.as_ref().and_then(|_| vanilla.index.take());
        let merged_index = per_type.is_some();
        // No staged index with a retained file-path payload means the type half
        // was already merged. A later successful auxiliary retry restores its
        // completeness after a failed walk, even if no install is available.
        let retry_retained = !merged_index
            && file_paths.is_some()
            && file_index.is_some()
            && !self.state.vanilla_merged.load(Ordering::SeqCst);
        if let (Some(per_type), Some((uri_cache, filtered))) = (per_type, resolved) {
            // Convert raw source paths to `file://` URIs, as workspace files are keyed, so goto
            // lands in the real base-game file; paths outside the install root are dropped. The
            // old "<vanilla-cache>" sentinel silently fell back to the open document (#62).
            // A source missing from `uri_cache` is hidden by a `replace_path`.
            let mut converted: HashMap<String, Vec<(Arc<str>, cwtools_info::TypeInstance)>> =
                HashMap::with_capacity(per_type.len());
            for (type_name, instances) in per_type {
                let mut out = Vec::with_capacity(instances.len());
                let mut any_visible = false;
                for (path, inst) in instances {
                    let Some(uri) = uri_cache.get(&path) else {
                        continue;
                    };
                    any_visible = true;
                    if let Some(uri) = uri {
                        out.push((Arc::clone(uri), inst));
                    }
                }
                if !filtered || any_visible {
                    converted.insert(type_name, out);
                }
            }
            let uris: HashSet<Arc<str>> = uri_cache.into_values().flatten().collect();
            let old = std::mem::replace(&mut vanilla.merged_uris, uris);

            let type_index = Arc::make_mut(&mut info.type_index);
            type_index.remove_files(&old);
            type_index.merge_base_game_with_uris(converted);
            type_index.complete = true;
            self.state.vanilla_merged.store(true, Ordering::SeqCst);
        }

        // Base-game variables are a distinct provenance, so a re-merge replaces the previous set
        // and a mod file sharing a name does not strip the vanilla definition (#306).
        if let Some(var_names) = var_names {
            Arc::make_mut(&mut info.type_index)
                .var_index
                .set_vanilla_names(&var_names);
        }

        // Base-game scripted loc names, same provenance split: a loc command naming one
        // must resolve without the mod having to define it (#348).
        if let Some(names) = scripted_loc_names {
            Arc::make_mut(&mut info.type_index)
                .scripted_loc_index
                .set_vanilla_names(&names);
        }

        if let Some(names) = scripted_gui_names {
            Arc::make_mut(&mut info.type_index)
                .scripted_gui_index
                .set_vanilla_names(&names);
        }

        if let Some(file_index) = file_index {
            let type_index = Arc::make_mut(&mut info.type_index);
            type_index.file_index = file_index;
            if retry_retained {
                type_index.complete = true;
                self.state.vanilla_merged.store(true, Ordering::SeqCst);
            }
        }
        vanilla.publication_revision = vanilla.publication_revision.wrapping_add(1);
        let revision = vanilla.publication_revision;
        drop(config);
        drop(info);
        drop(vanilla);
        self.bump_info_revision();
        if merged_index && !self.state.scan_in_progress.load(Ordering::SeqCst) {
            self.refresh_open_reference_sites();
        }
        Ok(revision)
    }

    pub(crate) async fn ensure_vanilla_index(
        &self,
        progress: Option<&CommandProgress>,
        force_rebuild: bool,
        quiet: bool,
    ) -> Result<(), FileError> {
        let ruleset_opt = self.state.rules.read().ruleset.clone();
        if !force_rebuild && self.base_game_is_current(ruleset_opt.as_deref()) {
            return Ok(());
        }
        let (explicit_dir, game, replacement_shadow) = {
            let cfg = self.state.config.read();
            (
                cfg.vanilla_dir.clone(),
                cfg.language.clone(),
                cfg.workspace_roots.first().map(|primary| {
                    cwtools_driver::vanilla_replacement_shadow(primary, &cfg.parent_roots)
                }),
            )
        };
        let has_vanilla_replacements = replacement_shadow
            .as_ref()
            .is_some_and(cwtools_file_manager::file_manager::LayerShadow::has_replace_paths);
        let was_explicit = explicit_dir.is_some();
        let dir = explicit_dir.or_else(|| discover_vanilla_dir(&game));
        let dir = match dir {
            Some(d) if d.is_dir() => d,
            _ => return Ok(()),
        };
        if !was_explicit {
            let mut cfg = self.state.config.write();
            cfg.vanilla_dir = Some(dir.clone());
            cfg.refresh_roots();
        }

        let ruleset = match ruleset_opt {
            Some(rs) => rs,
            None => {
                self.client
                    .log_message(
                        MessageType::WARNING,
                        "Base-game dir set but no rules loaded yet; skipping vanilla index.",
                    )
                    .await;
                return Ok(());
            }
        };

        let rules_shape = cwtools_info::vanilla_cache::ruleset_shape_hash(&ruleset);
        let fingerprint = vanilla_fingerprint(&dir, &ruleset, replacement_shadow.as_ref());
        let cache_path = self.vanilla_cache_path(&game, &fingerprint);

        if !force_rebuild
            && let Some(cp) = &cache_path
            && !cp.exists()
        {
            self.client
                .log_message(
                    MessageType::INFO,
                    format!("No base-game cache at {}; building one", cp.display()),
                )
                .await;
        }

        if !force_rebuild
            && let Some(cp) = &cache_path
            && cp.exists()
        {
            match cwtools_info::vanilla_cache::load(cp) {
                Ok((cache_game, cache_fp, data))
                    if cache_game == game && cache_fp == fingerprint =>
                {
                    let total = self.stage_vanilla_payload_under(data, &rules_shape);
                    self.client
                        .log_message(
                            MessageType::INFO,
                            format!(
                                "Loaded {} base-game instances from cache {} ({})",
                                total,
                                cp.display(),
                                fingerprint
                            ),
                        )
                        .await;
                    return Ok(());
                }
                Ok((_, cache_fp, _)) => {
                    self.client
                        .log_message(
                            MessageType::INFO,
                            format!(
                                "Vanilla cache stale (cached {}, install {}); rebuilding",
                                cache_fp, fingerprint
                            ),
                        )
                        .await;
                }
                Err(e) => {
                    self.client
                        .log_message(
                            MessageType::WARNING,
                            format!("Could not load vanilla cache {}: {}", cp.display(), e),
                        )
                        .await;
                }
            }
        }

        if !quiet {
            self.send_loading_bar_pct(progress, true, "Indexing base game…", None)
                .await;
        }
        self.client
            .log_message(
                MessageType::INFO,
                format!(
                    "Indexing base game at {} ({}) …",
                    dir.display(),
                    fingerprint
                ),
            )
            .await;

        let parse_cache_dir = if force_rebuild {
            None
        } else {
            cache_path
                .as_deref()
                .and_then(std::path::Path::parent)
                .map(std::path::Path::to_path_buf)
        };
        let table = self.state.string_table.clone();
        let index_dir = dir.clone();
        let cache_game = game.clone();
        let shadow = replacement_shadow.clone();
        #[cfg(test)]
        let loader = *self.state.vanilla_loader_override.lock();
        let join_result = tokio::task::spawn_blocking(move || {
            let shadow = if has_vanilla_replacements {
                shadow.as_ref()
            } else {
                None
            };
            #[cfg(test)]
            if let Some(loader) = loader {
                return loader(
                    &index_dir,
                    &ruleset,
                    &table,
                    parse_cache_dir.as_deref(),
                    &cache_game,
                    shadow,
                );
            }
            if let Some(shadow) = shadow {
                index_vanilla_dir_with_shadow(
                    &index_dir,
                    &ruleset,
                    &table,
                    parse_cache_dir.as_deref(),
                    &cache_game,
                    Some(shadow),
                )
            } else {
                index_vanilla_dir(
                    &index_dir,
                    &ruleset,
                    &table,
                    parse_cache_dir.as_deref(),
                    &cache_game,
                )
            }
        })
        .await;
        let (per_type, aux) = match join_result {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => return Err(error),
            Err(error) => {
                tracing::error!("spawn_blocking vanilla index failed: {}", error);
                return Err(FileError::Io(std::io::Error::other(format!(
                    "base-game indexing task failed: {error}"
                ))));
            }
        };

        if let Some(cp) = &cache_path {
            match cwtools_info::vanilla_cache::save_per_type(
                &per_type,
                &game,
                &fingerprint,
                cp,
                aux.clone(),
            ) {
                Ok(n) => {
                    self.client
                        .log_message(
                            MessageType::INFO,
                            format!(
                                "Cached {} base-game instances to {} ({})",
                                n,
                                cp.display(),
                                fingerprint
                            ),
                        )
                        .await
                }
                Err(e) => {
                    self.client
                        .log_message(
                            MessageType::WARNING,
                            format!("Could not write vanilla cache {}: {}", cp.display(), e),
                        )
                        .await
                }
            }
        }

        let total = self.stage_vanilla_payload_under(
            cwtools_info::vanilla_cache::VanillaCacheData { per_type, aux },
            &rules_shape,
        );
        self.client
            .log_message(
                MessageType::INFO,
                format!("Indexed {} base-game instances.", total),
            )
            .await;
        Ok(())
    }

    pub(crate) fn vanilla_cache_path(
        &self,
        game: &str,
        fingerprint: &str,
    ) -> Option<std::path::PathBuf> {
        let base = self
            .state
            .config
            .read()
            .cache_dir
            .clone()
            .or_else(default_cache_dir)?;
        Some(base.join(cwtools_info::vanilla_cache::cache_file_name(
            game,
            fingerprint,
        )))
    }
}

/// Every distinct source file the staged index names.
fn distinct_sources(
    index: &HashMap<String, Vec<(Arc<str>, cwtools_info::TypeInstance)>>,
) -> Vec<Arc<str>> {
    let distinct: HashSet<&Arc<str>> = index.values().flatten().map(|(path, _)| path).collect();
    distinct.into_iter().map(Arc::clone).collect()
}

/// The URI of each source the staged index names, or `None` outside the install
/// root. A source a `replace_path` hides has no entry. The flag is set when that
/// filter applied, so a type left with no visible instance is dropped. All the
/// filesystem work of a merge is here, so it runs before the publication locks.
fn resolve_vanilla_sources(
    sources: &[Arc<str>],
    vanilla_dir: Option<&std::path::Path>,
    shadow: Option<&cwtools_file_manager::file_manager::LayerShadow>,
) -> (HashMap<Arc<str>, Option<Arc<str>>>, bool) {
    let hiding = vanilla_dir
        .zip(shadow)
        .filter(|(_, shadow)| shadow.has_replace_paths());
    let visible = match hiding {
        Some((root, shadow)) => visible_sources(sources, root, shadow),
        None => sources.to_vec(),
    };
    let root = vanilla_dir.and_then(|root| std::fs::canonicalize(root).ok());
    let distinct: HashSet<&Arc<str>> = visible.iter().collect();
    (
        resolve_source_uris(&distinct, root.as_deref()),
        hiding.is_some(),
    )
}

/// The sources `replace_path` leaves visible. This runs `filter_vanilla_index`
/// over one probe instance per source, so the checks stay the driver's own.
fn visible_sources(
    sources: &[Arc<str>],
    root: &std::path::Path,
    shadow: &cwtools_file_manager::file_manager::LayerShadow,
) -> Vec<Arc<str>> {
    let probe = cwtools_info::TypeInstance {
        name: String::new(),
        location: cwtools_info::SourceLocation {
            line: 0,
            col: 0,
            end: (0, 0),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    };
    let probes = HashMap::from([(
        String::new(),
        sources
            .iter()
            .map(|source| (Arc::clone(source), probe.clone()))
            .collect(),
    )]);
    cwtools_driver::filter_vanilla_index(probes, root, shadow)
        .into_values()
        .flatten()
        .map(|(source, _)| source)
        .collect()
}

/// A merge that lost a race with a newer stage, settings change or merge. The
/// scan retries it rather than continuing without the file index.
fn publication_retry() -> FileError {
    FileError::Io(std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "base-game payload, settings, or merge attempt changed during file indexing; retry",
    ))
}

pub(super) fn is_publication_retry(error: &FileError) -> bool {
    matches!(error, FileError::Io(io) if io.kind() == std::io::ErrorKind::Interrupted)
}

/// From this many distinct source paths up, canonicalization runs on the rayon pool. The cutoff
/// matches the scan stat signature's (#1153).
const PARALLEL_CANONICALIZE_MIN_PATHS: usize = 512;

/// Map each source path to its `file://` URI, or `None` when it is missing, outside `root`, or
/// there is no `root`.
pub fn resolve_source_uris(
    paths: &HashSet<&Arc<str>>,
    root: Option<&std::path::Path>,
) -> HashMap<Arc<str>, Option<Arc<str>>> {
    if paths.len() >= PARALLEL_CANONICALIZE_MIN_PATHS {
        use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
        paths
            .par_iter()
            .map(|&path| (Arc::clone(path), source_uri(path, root)))
            .collect()
    } else {
        paths
            .iter()
            .map(|&path| (Arc::clone(path), source_uri(path, root)))
            .collect()
    }
}

pub fn source_uri(path: &str, root: Option<&std::path::Path>) -> Option<Arc<str>> {
    let root = root?;
    let canonical = match cwtools_file_manager::split_packed_path(std::path::Path::new(path)) {
        Some((archive, name)) => std::fs::canonicalize(archive).ok()?.join(name),
        None => std::fs::canonicalize(path).ok()?,
    };
    canonical
        .starts_with(root)
        .then(|| Arc::from(base_game_uri(&canonical).as_str()))
}

#[cfg(test)]
mod tests;
