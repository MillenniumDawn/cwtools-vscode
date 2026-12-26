//! The editor's provinces. Each scan reads the `map/definition.csv` in effect, and a change
//! of that file makes the next pass a full one. It also takes a snapshot of the strategic
//! region and state folders. After that, edits to their files keep the reports current.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use cwtools_file_manager::file_manager::{ScanBudget, read_text_capped};
use cwtools_info::{ProvinceGroup, ProvinceSnapshot};
use cwtools_validation::inline_ignore::{InlineIgnoreMap, extract_inline_ignored_codes};
use cwtools_validation::per_game::hoi4::check_province_coverage;
use tower_lsp::lsp_types::{Diagnostic, Url};

use super::stat_signature_for_paths;
use crate::Backend;
use crate::lines::DocLines;
use crate::paths::{logical_path_from_uri, path_to_uri, uri_to_path_str};
use crate::validate::{
    NameTokens, drop_inline_suppressed, name_tokens, validation_error_to_diagnostic,
};

/// The diagnostics of the workspace's `definition.csv`, shaped like a row of a scan's
/// results: URI, diagnostics, content hash and inline directives.
pub(super) type MapReport = (String, Vec<Diagnostic>, Option<u64>, InlineIgnoreMap);

/// The workspace folder, parent mods and base game, as the settings have them.
struct Layers {
    workspace: PathBuf,
    parent_roots: Vec<PathBuf>,
    vanilla: Option<PathBuf>,
}

impl Backend {
    /// `None` without a workspace, or when the rules do not take provinces from the map.
    fn province_layers(&self) -> Option<Layers> {
        let ruleset = self.state.rules.read().ruleset.clone()?;
        let config = self.state.config.read();
        if !cwtools_driver::uses_province_map(config.game()?, &ruleset) {
            return None;
        }
        Some(Layers {
            workspace: PathBuf::from(uri_to_path_str(config.workspace_uri.as_deref()?)),
            parent_roots: config.parent_roots.clone(),
            vanilla: config.vanilla_dir.clone(),
        })
    }

    /// The `map/definition.csv` in effect under the current rules and settings.
    fn province_map_file(&self, layers: &Layers) -> Option<PathBuf> {
        let (ignore_files, ignore_dirs) = {
            let config = self.state.config.read();
            (
                config.ignore_file_patterns.clone(),
                config.ignore_dir_patterns.clone(),
            )
        };
        cwtools_driver::province_map_file(
            &layers.workspace,
            &layers.parent_roots,
            layers.vanilla.as_deref(),
            &ignore_files,
            &ignore_dirs,
        )
    }

    fn current_province_map_file(&self) -> Option<PathBuf> {
        self.province_map_file(&self.province_layers()?)
    }

    /// Whether the file in effect differs from the one the last scan read. False before the
    /// first scan, which reads it anyway.
    pub(super) fn province_map_moved(&self) -> bool {
        let read = *self.state.province_map_stamp.lock();
        read.is_some_and(|stamp| {
            stamp != stat_signature_for_paths(self.current_province_map_file().as_deref())
        })
    }

    /// Read the province map in effect into the index.
    pub(super) fn reload_province_map(&self) {
        let file = self.current_province_map_file();
        // Stamped before the read, so a write during it still counts as a change.
        let stamp = stat_signature_for_paths(file.as_deref());
        let provinces = file.as_deref().and_then(cwtools_driver::read_province_map);
        *self.state.province_map_stamp.lock() = Some(stamp);
        let changed = {
            let mut info = self.state.info_service.write();
            let changed = info.type_index.provinces != provinces;
            if changed {
                Arc::make_mut(&mut info.type_index).provinces = provinces;
            }
            changed
        };
        if changed {
            // Closed files still hold diagnostics from the old map. Should this scan not
            // finish, the next quiet pass must not skip.
            *self.state.last_scan_fingerprint.lock() = None;
            self.bump_info_revision();
        }
    }

    /// List the region and state folders again and judge the lists against what is there.
    pub(super) fn reload_province_snapshot(&self) {
        let snapshot = self.province_layers().and_then(|layers| {
            self.state
                .info_service
                .read()
                .type_index
                .provinces
                .as_ref()?;
            cwtools_driver::province_snapshot(
                &layers.workspace,
                &layers.parent_roots,
                layers.vanilla.as_deref(),
                &self.province_map_file(&layers)?,
                &self.state.string_table,
            )
        });
        self.set_province_snapshot(snapshot);
    }

    /// With no snapshot nothing is judged missing, as while a scan is part way through.
    /// Returns whether the snapshot changed.
    pub(super) fn set_province_snapshot(&self, snapshot: Option<ProvinceSnapshot>) -> bool {
        let mut info = self.state.info_service.write();
        let changed = info.type_index.province_lists.snapshot() != snapshot.as_ref();
        if changed {
            Arc::make_mut(&mut info.type_index)
                .province_lists
                .set_snapshot(snapshot);
        }
        changed
    }

    /// Whether `uri` is a region or state file of the workspace.
    pub(super) fn is_province_list(&self, uri: &str) -> bool {
        let prefix = self.state.config.read().workspace_prefix.clone();
        ProvinceGroup::of(&logical_path_from_uri(uri, &prefix)).is_some()
    }

    /// Drop what is indexed for a region or state file that can no longer be read, so that
    /// its old list cannot stand in for the new one.
    pub(super) fn forget_province_list(&self, uri: &str) {
        let mut info = self.state.info_service.write();
        if info.type_index.province_lists.get(uri).is_some() {
            Arc::make_mut(&mut info.type_index)
                .province_lists
                .remove_file(uri);
        }
    }

    /// Changes when the province reports may have.
    pub(super) fn province_revision(&self) -> u64 {
        let info = self.state.info_service.read();
        info.type_index.province_lists.revision()
    }

    /// What to publish for the workspace's `definition.csv`. `None` when the map in effect
    /// is not the workspace's.
    pub(super) fn province_map_report(&self) -> Option<MapReport> {
        let (map_file, uri, errors) = {
            let info = self.state.info_service.read();
            let lists = &info.type_index.province_lists;
            let map_file = lists.snapshot()?.workspace_map.clone()?;
            let uri = path_to_uri(&map_file);
            let errors = check_province_coverage(&info.type_index, &uri.as_str().into());
            (map_file, uri, errors)
        };
        if errors.is_empty() {
            return Some((uri, Vec::new(), None, InlineIgnoreMap::new()));
        }
        // The text only matters for directives and the baseline, so only a report reads it.
        let text = read_text_capped(&map_file, ScanBudget::default().read_cap())
            .map(|(text, _)| text)
            .ok();
        let lines = DocLines::none();
        let diagnostics = errors
            .iter()
            .map(|error| validation_error_to_diagnostic(error, &lines))
            .collect();
        Some((
            uri,
            diagnostics,
            text.as_deref().map(cwtools_cache::workspace::content_hash),
            text.as_deref()
                .map(extract_inline_ignored_codes)
                .unwrap_or_default(),
        ))
    }

    /// Bring the reports up to date once the region or state lists have changed: the map's
    /// diagnostics, and the other open files that list provinces, which may hold the other
    /// side of a duplicate, or name one in the block of a state. `changed_uri` has just been
    /// validated itself.
    pub(crate) async fn refresh_province_report(&self, changed_uri: &str) {
        // A scan publishes the report itself, and calls this again once it is done.
        if self.state.scan_in_progress.load(Ordering::SeqCst)
            || !self.state.index_ready.load(Ordering::Relaxed)
        {
            return;
        }
        let mut reported = self.state.province_report_revision.lock().await;
        let revision = self.province_revision();
        if *reported == revision
            || self
                .state
                .info_service
                .read()
                .type_index
                .provinces
                .is_none()
        {
            return;
        }
        let report = tokio::task::block_in_place(|| {
            self.province_map_report().or_else(|| {
                // With no snapshot, what an earlier one reported is cleared: no edit could.
                let uri = path_to_uri(&self.current_province_map_file()?);
                Some((uri, Vec::new(), None, InlineIgnoreMap::new()))
            })
        });
        if let Some((uri, mut diagnostics, source_hash, inline_ignored)) = report {
            drop_inline_suppressed(&mut diagnostics, &inline_ignored);
            self.publish_province_map(uri, diagnostics, source_hash)
                .await;
        }
        let generation = self.state.edit_generation.load(Ordering::Relaxed);
        let fields = ["provinces", "province", "prioritize_location"];
        let using_files: NameTokens = name_tokens(fields).collect();
        if self
            .revalidate_open_dependents(changed_uri, generation, Some(&using_files))
            .await
        {
            *reported = revision;
        }
    }

    async fn publish_province_map(
        &self,
        uri: String,
        diagnostics: Vec<Diagnostic>,
        source_hash: Option<u64>,
    ) {
        let workspace_wide = self.state.config.read().workspace_wide_diagnostics;
        let published = self.state.published_workspace_uris.lock().contains(&uri);
        if !workspace_wide || (diagnostics.is_empty() && !published) {
            return;
        }
        let Ok(url) = Url::parse(&uri) else {
            return;
        };
        {
            let mut published = self.state.published_workspace_uris.lock();
            if diagnostics.is_empty() {
                published.remove(&uri);
            } else {
                published.insert(uri);
            }
        }
        self.publish_if_closed(url, diagnostics, source_hash).await;
    }
}
