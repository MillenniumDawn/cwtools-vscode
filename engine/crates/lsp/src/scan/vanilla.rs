//! Loads the base game index from its cache or its files, and publishes it to the running server.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tower_lsp::lsp_types::*;

use cwtools_driver::index_base_game;
use cwtools_file_manager::file_manager::{FileError, LayerShadow};
use cwtools_info::BaseGameFiles;
use cwtools_info::vanilla_cache::{VanillaCacheAux, VanillaCacheData};
use cwtools_localization::Lang;
use cwtools_rules::rules_types::RuleSet;

use crate::command_progress::CommandProgress;
use crate::paths::{base_game_uri, default_cache_dir, discover_vanilla_dir};
use crate::{Backend, LocLocations, LocText};

use super::loc::collect_loc_display;

/// Test override for the base-game index load (`vanilla_loader_override`).
#[cfg(test)]
pub(crate) type VanillaLoader = fn(
    &std::path::Path,
    &RuleSet,
    &cwtools_string_table::string_table::StringTable,
    Option<(&std::path::Path, &str)>,
    &LayerShadow,
) -> Result<BaseGameFiles, FileError>;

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

// The driver has its own budgeted auxiliary-discovery tests. This private loader
// injects the same failure at the LSP acquisition boundary to test both callers.
#[cfg(test)]
pub(crate) fn test_capped_vanilla_loader(
    dir: &std::path::Path,
    ruleset: &RuleSet,
    table: &cwtools_string_table::string_table::StringTable,
    parse_cache: Option<(&std::path::Path, &str)>,
    shadow: &LayerShadow,
) -> Result<BaseGameFiles, FileError> {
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
    index_base_game(dir, ruleset, table, parse_cache, shadow)
}

pub(crate) struct VanillaLoc {
    pub(crate) index: cwtools_localization::LocIndex,
    pub(crate) text: LocText,
    pub(crate) locations: LocLocations,
}

pub(crate) type VanillaLocKey = (std::path::PathBuf, u64, Option<Vec<Lang>>, Lang, bool);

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

    /// Keep what hides base-game files: the `replace_path`s, and `files`, the game paths of the
    /// mod's and its parents' own files.
    pub(super) fn note_replaced_files<'a>(
        &self,
        root: &std::path::Path,
        parent_roots: &[std::path::PathBuf],
        files: impl IntoIterator<Item = &'a str>,
    ) {
        let shadow = cwtools_driver::base_game_shadow(root, parent_roots, files);
        self.state.vanilla_state.lock().shadow = Arc::new(shadow);
    }

    #[cfg(test)]
    pub(crate) fn stage_vanilla_payload(&self, data: VanillaCacheData) -> usize {
        let shadow = Arc::clone(&self.state.vanilla_state.lock().shadow);
        self.stage_vanilla_payload_transaction(data, None, &shadow)
    }

    /// Stage what the mod leaves of `base_game`. `rules_shape` is of the rules it was built
    /// under, so a later scan can tell a reload made it stale.
    fn stage_base_game(&self, base_game: BaseGameFiles, rules_shape: Option<&str>) -> usize {
        let shadow = Arc::clone(&self.state.vanilla_state.lock().shadow);
        let data = base_game.visible(|game_path| shadow.hides(game_path));
        self.stage_vanilla_payload_transaction(data, rules_shape, &shadow)
    }

    /// Stage the index and its auxiliary payload together so concurrent cache
    /// loads cannot interleave their two halves (#283).
    fn stage_vanilla_payload_transaction(
        &self,
        data: VanillaCacheData,
        rules_shape: Option<&str>,
        shadow: &LayerShadow,
    ) -> usize {
        let VanillaCacheData { per_type, aux } = data;
        let VanillaCacheAux {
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
        vanilla.loc_keys = Some(loc_keys);
        vanilla.file_paths = Some(Arc::new(file_paths));
        vanilla.var_names = Some(Arc::new(var_names));
        vanilla.scripted_loc_names = Some(Arc::new(scripted_loc_names));
        vanilla.scripted_gui_names = Some(Arc::new(scripted_gui_names));
        #[cfg(test)]
        self.hold(crate::state::HoldPoint::VanillaStageAfterPayload);
        vanilla.rules_shape = rules_shape.map(str::to_owned);
        vanilla.view = vanilla.view_under(shadow);
        self.merge_vanilla_dynamic_values(complex_enum_values, value_set_values);
        drop(vanilla);
        total
    }

    /// Whether the held base-game data exists, was not built under another ruleset shape, and
    /// lacks just the files that the mod replaces now.
    fn base_game_is_current(&self, ruleset: Option<&RuleSet>) -> bool {
        let built_shape = {
            let vanilla = self.state.vanilla_state.lock();
            if vanilla.index.is_none() && !self.state.vanilla_merged.load(Ordering::SeqCst)
                || vanilla.view != vanilla.view_under(&vanilla.shadow)
            {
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
            let root = vanilla_dir.as_deref();
            let root = root.and_then(|root| std::fs::canonicalize(root).ok());
            resolve_source_uris(&sources.iter().collect(), root.as_deref())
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
        if let (Some(per_type), Some(uri_cache)) = (per_type, resolved) {
            // Convert raw source paths to `file://` URIs, as workspace files are keyed, so goto
            // lands in the real base-game file; paths outside the install root are dropped. The
            // old "<vanilla-cache>" sentinel silently fell back to the open document (#62).
            let mut converted: HashMap<String, Vec<(Arc<str>, cwtools_info::TypeInstance)>> =
                HashMap::with_capacity(per_type.len());
            for (type_name, instances) in per_type {
                let mut out = Vec::with_capacity(instances.len());
                for (path, inst) in instances {
                    if let Some(Some(uri)) = uri_cache.get(&path) {
                        out.push((Arc::clone(uri), inst));
                    }
                }
                converted.insert(type_name, out);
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

    /// Stage the base game, unless what is held still fits. Nothing gets staged without a base
    /// game, or without rules to read it by.
    pub(crate) async fn ensure_vanilla_index(
        &self,
        progress: Option<&CommandProgress>,
        force_rebuild: bool,
        quiet: bool,
    ) -> Result<(), FileError> {
        loop {
            let configured = self.state.config.read().vanilla_dir.is_some();
            let loaded = self
                .load_vanilla_index(progress, force_rebuild, quiet)
                .await;
            let Err(FileError::MissingRoot(dir) | FileError::NoGameFiles(dir)) = loaded else {
                return loaded;
            };
            // Without this folder, one that is found on its own can still do.
            self.reject_vanilla_dir(&dir, configured).await;
            if !configured {
                return Ok(());
            }
        }
    }

    /// Go on as if `dir`, which does not hold the game, were not set.
    async fn reject_vanilla_dir(&self, dir: &std::path::Path, configured: bool) {
        let setting = {
            let mut config = self.state.config.write();
            config.vanilla_dir = None;
            config.refresh_roots();
            format!("cwtools.cache.{}", config.language)
        };
        let message = cwtools_i18n::format(
            cwtools_i18n::Key::NoticeWrongBaseGameFolder,
            &[&dir.display().to_string(), &setting],
        );
        if configured {
            self.client
                .show_message(MessageType::WARNING, message.clone())
                .await;
        }
        self.client.log_message(MessageType::WARNING, message).await;
    }

    async fn load_vanilla_index(
        &self,
        progress: Option<&CommandProgress>,
        force_rebuild: bool,
        quiet: bool,
    ) -> Result<(), FileError> {
        let ruleset_opt = self.state.rules.read().ruleset.clone();
        if !force_rebuild {
            if self.base_game_is_current(ruleset_opt.as_deref()) {
                return Ok(());
            }
            if self.stage_supplied_vanilla_cache().await {
                return Ok(());
            }
        }
        let (explicit_dir, game, replacement_shadow) = {
            let cfg = self.state.config.read();
            (
                cfg.vanilla_dir.clone(),
                cfg.language.clone(),
                cfg.replacement_shadow(),
            )
        };
        let was_explicit = explicit_dir.is_some();
        let Some(dir) = explicit_dir.or_else(|| discover_vanilla_dir(&game)) else {
            return Ok(());
        };
        if !dir.is_dir() {
            return Err(FileError::MissingRoot(dir));
        }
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
        let fingerprint = cwtools_driver::replacement_aware_vanilla_fingerprint(
            &dir,
            &ruleset,
            &replacement_shadow,
        );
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
                Ok((cache_game, cache_fp, base_game))
                    if cache_game == game && cache_fp == fingerprint =>
                {
                    let total = self.stage_base_game(base_game, Some(&rules_shape));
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
        #[cfg(not(test))]
        let index = index_base_game;
        #[cfg(test)]
        let index = (*self.state.vanilla_loader_override.lock()).unwrap_or(index_base_game);
        let join_result = tokio::task::spawn_blocking(move || {
            let parse_cache = parse_cache_dir.as_deref().map(|dir| (dir, &*cache_game));
            index(
                &index_dir,
                &ruleset,
                &table,
                parse_cache,
                &replacement_shadow,
            )
        })
        .await;
        let base_game = match join_result {
            Ok(result) => result?,
            Err(error) => {
                tracing::error!("spawn_blocking vanilla index failed: {}", error);
                return Err(FileError::Io(std::io::Error::other(format!(
                    "base-game indexing task failed: {error}"
                ))));
            }
        };

        if let Some(cp) = &cache_path {
            match cwtools_info::vanilla_cache::save(&base_game, &game, &fingerprint, cp) {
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

        let total = self.stage_base_game(base_game, Some(&rules_shape));
        self.client
            .log_message(
                MessageType::INFO,
                format!("Indexed {} base-game instances.", total),
            )
            .await;
        Ok(())
    }

    /// Stage the cache file that the client names in `vanillaCache`. The rules it was made with
    /// are not known, so a rules reload keeps it.
    async fn stage_supplied_vanilla_cache(&self) -> bool {
        let Some(path) = self.state.config.read().vanilla_cache.clone() else {
            return false;
        };
        let (kind, message) = match cwtools_info::vanilla_cache::load(&path) {
            Ok((game, _, base_game)) => (
                MessageType::INFO,
                format!(
                    "Loaded {} base-game instances from vanilla cache {} (game {game})",
                    self.stage_base_game(base_game, None),
                    path.display(),
                ),
            ),
            Err(error) => {
                self.state.config.write().vanilla_cache = None;
                (
                    MessageType::WARNING,
                    format!("Could not load vanilla cache {}: {error}", path.display()),
                )
            }
        };
        self.client.log_message(kind, message).await;
        kind == MessageType::INFO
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
