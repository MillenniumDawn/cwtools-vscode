use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tower_lsp::lsp_types::*;

use cwtools_file_manager::file_manager::{
    DiscoveredPath, DiscoveryReport, FileError, FileManagerConfig, ScanBudget,
};
use cwtools_game::constants::Game;
use cwtools_localization::Lang;

use crate::lines::DocLines;
use crate::paths::{base_game_uri, loc_entry_display, path_to_uri};
use crate::validate::{loc_diag_to_validation_error, validation_error_to_diagnostic};
use crate::{Backend, LocLocations, LocText};

use super::vanilla::VanillaLocKey;
use super::{VanillaLoc, stat_signature_for, stat_signature_for_paths};

/// Discovery may return files alongside a walk failure. None of that partial
/// result is safe to use for a signature, cached layer or published index.
fn complete_localisation_files(report: DiscoveryReport) -> Result<Vec<DiscoveredPath>, FileError> {
    if let Some(failure) = report
        .failures
        .iter()
        .find(|failure| failure.is_file_count_budget())
    {
        return Err(FileError::FileCountBudget(failure.path.clone()));
    }
    if let Some(failure) = report.failures.first() {
        return Err(FileError::Io(std::io::Error::other(format!(
            "localisation discovery failed at {}: {}",
            failure.path.display(),
            failure.error,
        ))));
    }
    Ok(report
        .files
        .into_iter()
        .filter(|file| file.kind == cwtools_file_manager::FileKind::Localisation)
        .collect())
}

fn localisation_files(
    roots: &[std::path::PathBuf],
    ignore_files: &[String],
    ignore_dirs: &[String],
    policy: cwtools_driver::DiscoveryPolicy,
    budget: ScanBudget,
) -> Result<Vec<DiscoveredPath>, FileError> {
    let mut config = FileManagerConfig {
        scan_budget: budget,
        ..Default::default()
    };
    if policy == cwtools_driver::DiscoveryPolicy::Workspace {
        config.exclude_patterns.extend(ignore_files.iter().cloned());
        config
            .exclude_dir_patterns
            .extend(ignore_dirs.iter().cloned());
    }
    complete_localisation_files(cwtools_driver::discover_workspace(
        cwtools_driver::WorkspaceDiscoveryRequest {
            roots: roots.to_vec(),
            kinds: vec![cwtools_file_manager::FileKind::Localisation],
            config,
            policy,
        },
    )?)
}

fn localisation_paths(
    roots: &[std::path::PathBuf],
    ignore_files: &[String],
    ignore_dirs: &[String],
    policy: cwtools_driver::DiscoveryPolicy,
    budget: ScanBudget,
) -> Result<Vec<std::path::PathBuf>, FileError> {
    Ok(
        localisation_files(roots, ignore_files, ignore_dirs, policy, budget)?
            .into_iter()
            .map(|file| file.path)
            .collect(),
    )
}

/// Parent-mod loc files the workspace does not shadow (#786), in load order.
fn parent_localisation_paths(
    parent_roots: &[std::path::PathBuf],
    root_path: &std::path::Path,
    primary: &[DiscoveredPath],
    ignore_files: &[String],
    ignore_dirs: &[String],
    budget: ScanBudget,
) -> Result<Vec<std::path::PathBuf>, FileError> {
    if parent_roots.is_empty() {
        return Ok(Vec::new());
    }
    Ok(
        cwtools_driver::discover_parent_localisation_files_with_budget(
            parent_roots,
            root_path,
            primary,
            ignore_files,
            ignore_dirs,
            budget,
        )?
        .into_iter()
        .map(|file| file.path)
        .collect(),
    )
}

/// Complete discovery snapshot for one workspace scan, including parent shadowing.
pub(crate) struct LocDiscovery {
    workspace_paths: Vec<std::path::PathBuf>,
    parent_paths: Vec<std::path::PathBuf>,
    parent_roots: Vec<std::path::PathBuf>,
}

impl LocDiscovery {
    pub(crate) fn signature(&self) -> u64 {
        stat_signature_for_paths(
            self.workspace_paths
                .iter()
                .chain(&self.parent_paths)
                .map(|path| path.as_path()),
        )
    }
}

pub(crate) type ParentLocKey = (
    Vec<std::path::PathBuf>,
    Option<Vec<Lang>>,
    Lang,
    bool,
    u64,
    Option<Game>,
);

type LocCache<K> = Option<(K, Arc<VanillaLoc>)>;

/// `all_sites` keeps every definition of a key in `locations` (the workspace,
/// whose find-references lists them); off, one site per key (the base game,
/// where only the goto target is ever asked for) (#474).
pub(crate) fn collect_loc_display(
    service: &cwtools_localization::LocService,
    index: &cwtools_localization::LocIndex,
    primary_lang: Lang,
    hover_all: bool,
    all_sites: bool,
    text: &mut LocText,
    locations: &mut LocLocations,
) {
    text.reserve(index.union().len());
    locations.reserve(index.union().len());
    let mut lower = String::new();
    collect_loc_display_with(
        service,
        |key| index.key_reusing(key, &mut lower),
        primary_lang,
        hover_all,
        all_sites,
        text,
        locations,
    );
}

pub(crate) fn collect_loc_display_with(
    service: &cwtools_localization::LocService,
    mut lookup: impl FnMut(&str) -> Option<Arc<str>>,
    primary_lang: Lang,
    hover_all: bool,
    all_sites: bool,
    text: &mut LocText,
    locations: &mut LocLocations,
) {
    for file in service.files() {
        let lang = file.lang.unwrap_or(Lang::English);
        let lang_included = hover_all || lang == primary_lang;
        let file_uri: Arc<str> = base_game_uri(std::path::Path::new(&file.path)).into();
        for entry in &file.entries {
            let key = lookup(&entry.key).unwrap_or_else(|| Arc::from(entry.key.to_lowercase()));
            let line0 = entry.line.saturating_sub(1);
            if all_sites {
                locations.insert(Arc::clone(&key), &file_uri, line0, lang == primary_lang);
            } else {
                locations.insert_single(Arc::clone(&key), &file_uri, line0, lang == primary_lang);
            }
            if !lang_included {
                continue;
            }
            let display = loc_entry_display(file, entry);
            if !display.is_empty() {
                text.insert(key, &file_uri, lang, display);
            }
        }
    }
}

impl Backend {
    pub(crate) fn discover_loc(
        &self,
        root_path: &std::path::Path,
        budget: ScanBudget,
    ) -> Result<LocDiscovery, FileError> {
        let (parent_roots, ignore_files, ignore_dirs) = {
            let config = self.state.config.read();
            (
                config.parent_roots.clone(),
                config.ignore_file_patterns.clone(),
                config.ignore_dir_patterns.clone(),
            )
        };
        let primary = localisation_files(
            &[root_path.to_path_buf()],
            &ignore_files,
            &ignore_dirs,
            cwtools_driver::DiscoveryPolicy::Workspace,
            budget,
        )?;
        let parent_paths = parent_localisation_paths(
            &parent_roots,
            root_path,
            &primary,
            &ignore_files,
            &ignore_dirs,
            budget,
        )?;
        Ok(LocDiscovery {
            workspace_paths: primary.into_iter().map(|file| file.path).collect(),
            parent_paths,
            parent_roots,
        })
    }

    #[cfg(test)]
    pub(crate) fn compute_loc_signature(
        &self,
        root_path: &std::path::Path,
    ) -> Result<u64, FileError> {
        Ok(self
            .discover_loc(root_path, ScanBudget::default())?
            .signature())
    }

    /// The parent mods' loc, layered under the workspace and over the base
    /// game (#786). Kept until a parent loc file changes. Cache updates are
    /// staged by the caller until all localisation discovery succeeds.
    fn parent_loc(
        &self,
        discovery: &LocDiscovery,
        loc_languages: Option<&[Lang]>,
        primary_lang: Lang,
        hover_all: bool,
        game: Option<Game>,
        cached: &mut LocCache<ParentLocKey>,
    ) -> Result<Option<Arc<VanillaLoc>>, FileError> {
        let parent_roots = discovery.parent_roots.clone();
        let paths = &discovery.parent_paths;
        if paths.is_empty() {
            *cached = None;
            return Ok(None);
        }
        let key = (
            parent_roots,
            loc_languages.map(<[_]>::to_vec),
            primary_lang,
            hover_all,
            stat_signature_for(paths),
            game,
        );
        if let Some((cached_key, loc)) = cached.as_ref()
            && *cached_key == key
        {
            return Ok(Some(Arc::clone(loc)));
        }
        let service = cwtools_localization::LocService::from_paths_for_game(
            paths.to_vec(),
            cwtools_file_manager::file_manager::ScanBudget::default(),
            loc_languages,
            game,
        );
        let index = cwtools_localization::LocIndex::build(&service);
        let built = Arc::new(VanillaLoc::build(&service, index, primary_lang, hover_all));
        tracing::info!(
            "[loc] indexed parent-mod loc: {} files, {} keys",
            service.files().len(),
            built.index.union().len(),
        );
        *cached = Some((key, Arc::clone(&built)));
        Ok(Some(built))
    }

    /// The base-game install's loc maps, built on first use and kept for the session: vanilla
    /// loc is ~2000 files that cannot change while the editor runs (#89). `None` when no
    /// base-game dir is set or it yielded no loc. Blocking; call inside `block_in_place`.
    fn vanilla_loc(
        &self,
        loc_languages: Option<&[Lang]>,
        primary_lang: Lang,
        hover_all: bool,
        game: Option<Game>,
        cached: &mut LocCache<VanillaLocKey>,
        budget: ScanBudget,
    ) -> Result<Option<Arc<VanillaLoc>>, FileError> {
        let (dir, replacement_shadow) = {
            let config = self.state.config.read();
            let dir = config.vanilla_dir.clone();
            let shadow = config.workspace_roots.first().map(|primary| {
                cwtools_driver::vanilla_replacement_shadow(primary, &config.parent_roots)
            });
            (dir, shadow)
        };
        let Some(dir) = dir else {
            *cached = None;
            return Ok(None);
        };
        let key = (
            dir,
            replacement_shadow
                .as_ref()
                .map_or_else(String::new, |shadow| shadow.replacement_fingerprint()),
            loc_languages.map(<[_]>::to_vec),
            primary_lang,
            hover_all,
            game,
        );
        if let Some((cached_key, loc)) = cached.as_ref()
            && *cached_key == key
        {
            return Ok(Some(Arc::clone(loc)));
        }
        let vanilla_paths = localisation_paths(
            std::slice::from_ref(&key.0),
            &[],
            &[],
            cwtools_driver::DiscoveryPolicy::Vanilla,
            budget,
        )?
        .into_iter()
        .filter(|path| {
            !replacement_shadow
                .as_ref()
                .is_some_and(|shadow| shadow.hides_file_under(&key.0, path))
        })
        .collect();
        let service = cwtools_localization::LocService::from_paths_for_game(
            vanilla_paths,
            cwtools_file_manager::file_manager::ScanBudget::default(),
            key.2.as_deref(),
            game,
        );
        if service.files().is_empty() {
            tracing::warn!(dir = %key.0.display(), "base-game dir holds no localisation files");
            *cached = None;
            return Ok(None);
        }
        let index = cwtools_localization::LocIndex::build_keys(&service);
        let built = Arc::new(VanillaLoc::build(&service, index, primary_lang, hover_all));
        tracing::info!(
            "[loc] indexed base-game loc: {} files, {} keys, {} hover entries (kept for the session)",
            service.files().len(),
            built.index.union().len(),
            built.text.len(),
        );
        *cached = Some((key, Arc::clone(&built)));
        Ok(Some(built))
    }

    #[cfg(test)]
    pub(crate) async fn rebuild_and_publish_loc(&self, root_path: &std::path::Path) -> bool {
        let budget = (*self.state.loc_scan_budget_override.lock()).unwrap_or_default();
        let discovery = match tokio::task::block_in_place(|| self.discover_loc(root_path, budget)) {
            Ok(discovery) => discovery,
            Err(error) => {
                self.warn_incomplete(
                    "localisation discovery",
                    &format!("{error}; keeping the previous localisation index and diagnostics"),
                )
                .await;
                return false;
            }
        };
        self.rebuild_and_publish_discovered_loc(&discovery, budget)
            .await
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn rebuild_and_publish_discovered_loc(
        &self,
        discovery: &LocDiscovery,
        budget: ScanBudget,
    ) -> bool {
        let (loc_languages, game) = {
            let config = self.state.config.read();
            (config.loc_languages.clone(), config.game())
        };

        let hover_all = self
            .state
            .hover_show_all_languages
            .load(std::sync::atomic::Ordering::Relaxed);
        let primary_lang = loc_languages
            .as_deref()
            .and_then(|l| l.first().copied())
            .unwrap_or(cwtools_localization::Lang::English);
        let parsed_languages = if hover_all {
            None
        } else {
            loc_languages.as_deref()
        };

        let extra_valid_refs: HashSet<String> = {
            // Lock order: rules -> info_service.
            let modifier_keys = self.state.rules.read().modifier_keys.clone();
            let info = self.state.info_service.read();
            crate::validate::loc_extra_valid_refs(&modifier_keys, &info.type_index)
        };

        let baseline_files: HashSet<_> = self
            .state
            .baseline
            .lock()
            .metadata_files()
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        let rebuilt = tokio::task::block_in_place(|| {
            // Stage both layer caches: failure in a later layer must not
            // replace an earlier cache or consume the cached vanilla keys.
            let mut parent_cache = self.state.parent_loc.lock().clone();
            let mut vanilla_cache = self.state.vanilla_loc.lock().clone();
            let parent = self.parent_loc(
                discovery,
                parsed_languages,
                primary_lang,
                hover_all,
                game,
                &mut parent_cache,
            )?;
            let vanilla = self.vanilla_loc(
                parsed_languages,
                primary_lang,
                hover_all,
                game,
                &mut vanilla_cache,
                budget,
            )?;
            let cached_vanilla_loc = {
                let mut cached = self.state.vanilla_state.lock();
                if vanilla.is_some() {
                    cached.loc_keys.take()
                } else {
                    cached.loc_keys.clone()
                }
            };
            let (service, source_metadata) =
                cwtools_localization::LocService::from_paths_with_source(
                    discovery
                        .workspace_paths
                        .iter()
                        .filter(|&path| !baseline_files.contains(path))
                        .cloned()
                        .collect(),
                    cwtools_file_manager::file_manager::ScanBudget::default(),
                    parsed_languages,
                    game,
                    |_, text, bytes| {
                        // Match the cap formerly used for each closed-file reread.
                        (bytes <= crate::access::MAX_URI_READ_BYTES).then(|| {
                            (
                                cwtools_cache::workspace::content_hash(text),
                                cwtools_validation::inline_ignore::extract_inline_ignored_codes(
                                    text,
                                ),
                            )
                        })
                    },
                );
            let mut idx =
                cwtools_localization::LocIndex::build_scoped(&service, loc_languages.as_deref());
            for layer in parent.iter().chain(&vanilla) {
                idx.merge_from(&layer.index, loc_languages.as_deref());
            }
            if let Some(cached) = cached_vanilla_loc {
                let typed: Vec<(cwtools_localization::Lang, Vec<String>)> = cached
                    .into_iter()
                    .filter_map(|(name, ks)| {
                        cwtools_localization::Lang::from_name(&name).map(|l| (l, ks))
                    })
                    .collect();
                idx.merge_cached_keys(typed, loc_languages.as_deref());
            }
            let mut by_file: HashMap<String, Vec<Diagnostic>> = HashMap::new();
            for d in cwtools_localization::validate_loc_project_with_union(
                &service,
                loc_languages.as_deref(),
                idx.union(),
                &extra_valid_refs,
            ) {
                let ve = loc_diag_to_validation_error(&d);
                by_file
                    .entry(d.file.clone())
                    .or_default()
                    .push(validation_error_to_diagnostic(&ve, &DocLines::none()));
            }
            let mut lt = LocText::default();
            let mut ll = LocLocations::default();
            for file in service.files() {
                by_file.entry(file.path.clone()).or_default();
            }
            cwtools_profiling::log_rss("loc_display_start");
            let display_started =
                cwtools_profiling::profile_enabled().then(std::time::Instant::now);
            collect_loc_display(
                &service,
                &idx,
                primary_lang,
                hover_all,
                true,
                &mut lt,
                &mut ll,
            );
            if let Some(started) = display_started {
                let elapsed_ms = started.elapsed().as_millis();
                tracing::info!(target: "cwtools::profile", elapsed_ms = %elapsed_ms, "localisation display collected");
            }
            cwtools_profiling::log_rss("loc_display_done");
            for layer in parent.iter().chain(&vanilla) {
                for (key, lang, text) in layer.text.entries() {
                    lt.insert_fallback(key, lang, text.clone());
                }
                for (key, (uri, line0)) in layer.locations.iter() {
                    ll.insert_fallback(key, uri, line0);
                }
            }
            *self.state.parent_loc.lock() = parent_cache;
            *self.state.vanilla_loc.lock() = vanilla_cache;
            Ok::<_, FileError>((idx, by_file, lt, ll, source_metadata))
        });
        let (loc_index, mut by_file, loc_text_map, loc_loc_map, source_metadata) = match rebuilt {
            Ok(rebuilt) => rebuilt,
            Err(error) => {
                self.warn_incomplete(
                    "localisation discovery",
                    &format!("{error}; keeping the previous localisation index and diagnostics"),
                )
                .await;
                return false;
            }
        };
        let loc_key_index = tokio::task::block_in_place(|| {
            Arc::new(crate::completion::LocKeyIndex::build(
                loc_index.union().iter().map(AsRef::as_ref),
            ))
        });
        *self.state.loc_index.write() = Some(Arc::new(loc_index));
        *self.state.loc_key_index.write() = Some(loc_key_index);
        *self.state.loc_text.write() = loc_text_map;
        *self.state.loc_locations.write() = loc_loc_map;

        let open_uris: HashSet<String> = self.state.documents.lock().keys().cloned().collect();
        let current_uris: HashSet<String> = by_file
            .keys()
            .map(|file| path_to_uri(std::path::Path::new(file)))
            .filter(|uri| !open_uris.contains(uri))
            .collect();
        let stale_uris = {
            let mut previous = self.state.published_loc_uris.lock();
            let stale = previous
                .difference(&current_uris)
                .cloned()
                .collect::<Vec<_>>();
            *previous = current_uris;
            stale
        };
        for uri in stale_uris {
            if let Ok(uri) = Url::parse(&uri) {
                self.publish_if_closed(uri, Vec::new(), None).await;
            }
        }
        for (file, mut diags) in by_file.drain() {
            let uri = path_to_uri(std::path::Path::new(&file));
            if open_uris.contains(&uri) {
                continue;
            }
            if let Ok(uri_obj) = Url::parse(&uri) {
                let metadata = source_metadata.get(&file);
                if !diags.is_empty()
                    && let Some((_, inline_ignored)) = metadata
                {
                    crate::validate::drop_inline_suppressed(&mut diags, inline_ignored);
                }
                let source_hash = metadata.and_then(|(hash, _)| {
                    diags
                        .iter()
                        .any(|d| !crate::code_action::fixable_span_edits(d).is_empty())
                        .then_some(*hash)
                });
                self.publish_if_closed(uri_obj, diags, source_hash).await;
            }
        }
        cwtools_profiling::log_rss("loc_rebuild_done");
        true
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use cwtools_file_manager::file_manager::ScanBudget;
    use cwtools_info::vanilla_cache::{VanillaCacheAux, VanillaCacheData};
    use cwtools_localization::{Lang, LocIndex, LocService};

    use crate::testing::test_backend;

    fn write_loc(root: &std::path::Path, name: &str, key: &str) -> std::path::PathBuf {
        let path = root
            .join("localisation")
            .join(format!("{name}_l_english.yml"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("l_english:\n {key}:0 \"Hello\"\n")).unwrap();
        path
    }

    #[test]
    fn localisation_discovery_rejects_partial_reports_and_accepts_empty_results() {
        use cwtools_file_manager::file_manager::DiscoveryFailure;

        let root = tempfile::tempdir().unwrap();
        let path = write_loc(root.path(), "first", "first_key");
        let report = DiscoveryReport {
            files: vec![DiscoveredPath {
                path: path.clone(),
                root_relative_path: "localisation/first_l_english.yml".into(),
                kind: cwtools_file_manager::FileKind::Localisation,
            }],
            failures: vec![DiscoveryFailure {
                path: path.clone(),
                error: "walk failed".into(),
            }],
            examined: 1,
        };
        let error = complete_localisation_files(report).unwrap_err();
        assert!(error.to_string().contains("walk failed"));
        assert!(error.to_string().contains(&path.display().to_string()));
        assert!(
            complete_localisation_files(DiscoveryReport::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn localisation_count_budget_rejects_partial_paths_but_allows_the_exact_limit() {
        let root = tempfile::tempdir().unwrap();
        write_loc(root.path(), "first", "first_key");
        write_loc(root.path(), "second", "second_key");
        let discover = |max_files| {
            localisation_paths(
                &[root.path().to_path_buf()],
                &[],
                &[],
                cwtools_driver::DiscoveryPolicy::Workspace,
                ScanBudget {
                    max_files,
                    ..Default::default()
                },
            )
        };
        assert!(matches!(discover(1), Err(FileError::FileCountBudget(_))));
        assert_eq!(discover(2).unwrap().len(), 2);
        assert_eq!(discover(0).unwrap().len(), 2);
    }

    #[test]
    fn parent_localisation_rejects_incomplete_primary_and_parent_discovery() {
        let primary = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        write_loc(primary.path(), "first", "first_key");
        write_loc(primary.path(), "second", "second_key");
        write_loc(parent.path(), "parent", "parent_key");
        let backend = test_backend();
        backend.state.config.write().parent_roots = vec![parent.path().to_path_buf()];
        assert!(matches!(
            backend.discover_loc(
                primary.path(),
                ScanBudget {
                    max_files: 1,
                    ..Default::default()
                }
            ),
            Err(FileError::FileCountBudget(_))
        ));
        backend.state.config.write().parent_roots = vec![parent.path().join("missing")];
        assert!(
            backend
                .discover_loc(primary.path(), ScanBudget::default())
                .is_err()
        );
    }

    #[test]
    fn loc_signature_distinguishes_failed_discovery_from_empty_workspace() {
        let backend = test_backend();
        let root = tempfile::tempdir().unwrap();
        assert!(backend.compute_loc_signature(root.path()).is_ok());
        assert!(
            backend
                .compute_loc_signature(&root.path().join("missing"))
                .is_err()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_loc_rebuild_preserves_indexes_diagnostics_and_layer_caches() {
        for failed_layer in ["workspace", "parent", "vanilla"] {
            let backend = test_backend();
            let workspace = tempfile::tempdir().unwrap();
            let parent = tempfile::tempdir().unwrap();
            let vanilla = tempfile::tempdir().unwrap();
            let replacement_vanilla = tempfile::tempdir().unwrap();
            write_loc(workspace.path(), "workspace", "workspace_key");
            write_loc(parent.path(), "parent", "parent_key");
            write_loc(vanilla.path(), "vanilla", "vanilla_key");
            {
                let mut config = backend.state.config.write();
                config.workspace_roots = vec![workspace.path().to_path_buf()];
                config.parent_roots = vec![parent.path().to_path_buf()];
                config.vanilla_dir = Some(vanilla.path().to_path_buf());
            }
            assert!(backend.rebuild_and_publish_loc(workspace.path()).await);
            let previous_index = backend.state.loc_index.read().clone().unwrap();
            let previous_completions = backend.state.loc_key_index.read().clone().unwrap();
            let previous_parent = backend.state.parent_loc.lock().clone().unwrap();
            let previous_vanilla = backend.state.vanilla_loc.lock().clone().unwrap();
            let previous_uris = backend.state.published_loc_uris.lock().clone();
            let cached_keys = vec![("english".into(), vec!["cached_key".into()])];
            backend.state.vanilla_state.lock().loc_keys = Some(cached_keys.clone());

            // A later vanilla failure must discard the newly built parent layer too.
            write_loc(workspace.path(), "workspace", "replacement_workspace_key");
            write_loc(parent.path(), "parent", "replacement_parent_key");
            match failed_layer {
                "workspace" => {
                    write_loc(workspace.path(), "extra", "extra_key");
                }
                "parent" => {
                    write_loc(parent.path(), "extra", "extra_key");
                }
                "vanilla" => {
                    write_loc(replacement_vanilla.path(), "first", "first_key");
                    write_loc(replacement_vanilla.path(), "second", "second_key");
                    backend.state.config.write().vanilla_dir =
                        Some(replacement_vanilla.path().to_path_buf());
                }
                _ => unreachable!(),
            }
            *backend.state.loc_scan_budget_override.lock() = Some(ScanBudget {
                max_files: 1,
                ..Default::default()
            });
            assert!(
                !backend.rebuild_and_publish_loc(workspace.path()).await,
                "{failed_layer} discovery should fail"
            );
            *backend.state.loc_scan_budget_override.lock() = None;
            assert!(Arc::ptr_eq(
                backend.state.loc_index.read().as_ref().unwrap(),
                &previous_index,
            ));
            assert!(Arc::ptr_eq(
                backend.state.loc_key_index.read().as_ref().unwrap(),
                &previous_completions,
            ));
            let current_parent = backend.state.parent_loc.lock().clone().unwrap();
            assert_eq!(current_parent.0, previous_parent.0);
            assert!(Arc::ptr_eq(&current_parent.1, &previous_parent.1));
            let current_vanilla = backend.state.vanilla_loc.lock().clone().unwrap();
            assert_eq!(current_vanilla.0, previous_vanilla.0);
            assert!(Arc::ptr_eq(&current_vanilla.1, &previous_vanilla.1));
            assert_eq!(*backend.state.published_loc_uris.lock(), previous_uris);
            assert_eq!(
                backend.state.vanilla_state.lock().loc_keys,
                Some(cached_keys)
            );
            let key: Arc<str> = "workspace_key".into();
            assert!(backend.state.loc_text.read().get(&key).is_some());
            assert!(backend.state.loc_locations.read().contains_key(&key));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rebuild_uses_discovered_workspace_and_parent_paths() {
        let backend = test_backend();
        let primary = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        write_loc(primary.path(), "workspace", "workspace_key");
        write_loc(parent.path(), "parent", "parent_key");
        {
            let mut config = backend.state.config.write();
            config.workspace_roots = vec![primary.path().to_path_buf()];
            config.parent_roots = vec![parent.path().to_path_buf()];
        }
        let discovery = backend
            .discover_loc(primary.path(), ScanBudget::default())
            .unwrap();
        let signature = discovery.signature();
        // New paths after discovery are not read in this scan. The next scan will
        // see them; the current rebuild must use the same set as its signature.
        write_loc(primary.path(), "late", "late_workspace_key");
        write_loc(parent.path(), "late_parent", "late_parent_key");
        assert!(
            backend
                .rebuild_and_publish_discovered_loc(&discovery, ScanBudget::default())
                .await
        );
        let index = backend.state.loc_index.read();
        let keys = index.as_ref().unwrap().union();
        assert!(keys.contains("workspace_key"));
        assert!(keys.contains("parent_key"));
        assert!(!keys.contains("late_workspace_key"));
        assert!(!keys.contains("late_parent_key"));
        drop(index);
        assert_ne!(
            signature,
            backend
                .discover_loc(primary.path(), ScanBudget::default())
                .unwrap()
                .signature()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn successful_empty_loc_rebuild_clears_previous_state() {
        let backend = test_backend();
        let workspace = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let vanilla = tempfile::tempdir().unwrap();
        let path = write_loc(workspace.path(), "workspace", "workspace_key");
        write_loc(parent.path(), "parent", "parent_key");
        write_loc(vanilla.path(), "vanilla", "vanilla_key");
        {
            let mut config = backend.state.config.write();
            config.workspace_roots = vec![workspace.path().to_path_buf()];
            config.parent_roots = vec![parent.path().to_path_buf()];
            config.vanilla_dir = Some(vanilla.path().to_path_buf());
        }
        assert!(backend.rebuild_and_publish_loc(workspace.path()).await);
        std::fs::remove_file(path).unwrap();
        {
            let mut config = backend.state.config.write();
            config.parent_roots.clear();
            config.vanilla_dir = Some(workspace.path().to_path_buf());
        }
        assert!(backend.rebuild_and_publish_loc(workspace.path()).await);
        assert!(
            backend
                .state
                .loc_index
                .read()
                .as_ref()
                .unwrap()
                .union()
                .is_empty()
        );
        assert!(backend.state.parent_loc.lock().is_none());
        assert!(backend.state.vanilla_loc.lock().is_none());
        assert!(backend.state.published_loc_uris.lock().is_empty());
    }

    #[test]
    fn collect_loc_display_respects_primary_and_hover_all() {
        let tmp = tempfile::tempdir().unwrap();
        let loc_dir = tmp.path().join("localisation");
        std::fs::create_dir_all(&loc_dir).unwrap();
        std::fs::write(
            loc_dir.join("a_l_english.yml"),
            "l_english:\n my_key:0 \"Hello\"\n",
        )
        .unwrap();
        std::fs::write(
            loc_dir.join("a_l_french.yml"),
            "l_french:\n my_key:0 \"Bonjour\"\n",
        )
        .unwrap();
        let svc = LocService::from_paths(
            vec![
                loc_dir.join("a_l_english.yml"),
                loc_dir.join("a_l_french.yml"),
            ],
            ScanBudget::default(),
            None,
        );
        assert_eq!(svc.files().len(), 2);
        let idx = LocIndex::build(&svc);
        let mut text = LocText::default();
        let mut locs = LocLocations::default();
        collect_loc_display(&svc, &idx, Lang::English, false, true, &mut text, &mut locs);
        let key: std::sync::Arc<str> = "my_key".into();
        let entries: Vec<_> = text.get(&key).expect("my_key hover").collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, Lang::English);
        assert_eq!(entries[0].1, "Hello");
        let mut text_all = LocText::default();
        let mut locs_all = LocLocations::default();
        collect_loc_display(
            &svc,
            &idx,
            Lang::English,
            true,
            true,
            &mut text_all,
            &mut locs_all,
        );
        assert_eq!(text_all.get(&key).unwrap().count(), 2);
        assert!(locs.contains_key(&key));
        assert!(locs_all.contains_key(&key));
        // Both definitions are kept, the English one as the goto target; the
        // one-per-key mode keeps only that target (#474).
        let sites: Vec<String> = locs
            .workspace_sites(&key)
            .map(|(uri, _)| uri.to_string())
            .collect();
        assert_eq!(sites.len(), 2, "{sites:?}");
        assert!(sites[0].contains("a_l_english"), "{sites:?}");
        assert!(sites[1].contains("a_l_french"), "{sites:?}");
        let mut single = LocLocations::default();
        let mut text_single = LocText::default();
        collect_loc_display(
            &svc,
            &idx,
            Lang::English,
            false,
            false,
            &mut text_single,
            &mut single,
        );
        assert_eq!(single.workspace_sites(&key).count(), 1);
        assert!(single.get(&key).unwrap().0.contains("a_l_english"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cached_loc_keys_survive_vanilla_merge_until_the_loc_rebuild_consumes_them() {
        let backend = test_backend();
        let workspace = tempfile::tempdir().unwrap();
        let vanilla = tempfile::tempdir().unwrap();
        let loc_dir = vanilla.path().join("localisation");
        std::fs::create_dir_all(&loc_dir).unwrap();
        std::fs::write(
            loc_dir.join("base_l_english.yml"),
            "l_english:\n base_key:0 \"Base\"\n",
        )
        .unwrap();
        backend.state.config.write().vanilla_dir = Some(vanilla.path().to_path_buf());
        backend.stage_vanilla_payload(VanillaCacheData {
            per_type: HashMap::new(),
            aux: VanillaCacheAux {
                loc_keys: vec![("english".into(), vec!["cached_base_game_key".into()])],
                file_paths: Vec::new(),
                var_names: Vec::new(),
                complex_enum_values: Vec::new(),
                value_set_values: Vec::new(),
                scripted_loc_names: Vec::new(),
                scripted_gui_names: Vec::new(),
            },
        });
        backend.merge_pending_vanilla_index().unwrap();

        assert!(backend.rebuild_and_publish_loc(workspace.path()).await);

        let index = backend.state.loc_index.read();
        assert!(
            index
                .as_ref()
                .expect("loc rebuild installs an index")
                .union()
                .contains("cached_base_game_key")
        );
        assert!(
            backend.state.vanilla_state.lock().loc_keys.is_none(),
            "the full base-game loc index may consume the cached fallback after merging it"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn vanilla_loc_rebuild_filters_replace_path_files() {
        let backend = test_backend();
        let primary = tempfile::tempdir().unwrap();
        let vanilla = tempfile::tempdir().unwrap();
        std::fs::write(
            primary.path().join("descriptor.mod"),
            r#"replace_path = "localisation/replaced""#,
        )
        .unwrap();
        let hidden = vanilla
            .path()
            .join("localisation/replaced/hidden_l_english.yml");
        let nested = vanilla
            .path()
            .join("localisation/replaced/nested/kept_l_english.yml");
        let kept = vanilla.path().join("localisation/kept_l_english.yml");
        for path in [&hidden, &nested, &kept] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        std::fs::write(&hidden, "l_english:\n hidden_key:0 \"Hidden\"\n").unwrap();
        std::fs::write(&nested, "l_english:\n nested_key:0 \"Nested\"\n").unwrap();
        std::fs::write(&kept, "l_english:\n kept_key:0 \"Kept\"\n").unwrap();
        {
            let mut config = backend.state.config.write();
            config.workspace_roots = vec![primary.path().to_path_buf()];
            config.vanilla_dir = Some(vanilla.path().to_path_buf());
            config.refresh_roots();
        }

        assert!(backend.rebuild_and_publish_loc(primary.path()).await);

        let index = backend.state.loc_index.read();
        let keys = index
            .as_ref()
            .expect("loc rebuild installs an index")
            .union();
        assert!(!keys.contains("hidden_key"));
        assert!(keys.contains("kept_key"));
        assert!(keys.contains("nested_key"));
    }

    #[test]
    fn collect_loc_display_prefers_primary_definition_over_first_scanned() {
        let tmp = tempfile::tempdir().unwrap();
        let loc_dir = tmp.path().join("localisation");
        std::fs::create_dir_all(&loc_dir).unwrap();
        std::fs::write(
            loc_dir.join("a_l_french.yml"),
            "l_french:\n dup_key:0 \"Bonjour\"\n",
        )
        .unwrap();
        std::fs::write(
            loc_dir.join("b_l_english.yml"),
            "l_english:\n dup_key:0 \"Hello\"\n",
        )
        .unwrap();
        let svc = LocService::from_paths(
            vec![
                loc_dir.join("a_l_french.yml"),
                loc_dir.join("b_l_english.yml"),
            ],
            ScanBudget::default(),
            None,
        );
        let idx = LocIndex::build(&svc);
        let mut text = LocText::default();
        let mut locs = LocLocations::default();
        collect_loc_display(&svc, &idx, Lang::English, false, true, &mut text, &mut locs);
        let key: std::sync::Arc<str> = "dup_key".into();
        let loc = locs.get(&key).unwrap();
        assert!(
            loc.0.to_string().contains("b_l_english"),
            "primary English file should be the goto target, got {}",
            loc.0
        );
    }
}
