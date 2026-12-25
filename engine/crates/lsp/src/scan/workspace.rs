//! The full workspace scan: find the files, parse and index them, load the base game and
//! localisation, validate, publish. `validate_entire_workspace_inner` runs the phases in order.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tower_lsp::lsp_types::*;

use cwtools_cache::workspace as workspace_cache;
use cwtools_parser::parser::parse_string_without_comments;
use cwtools_rules::rules_types::RuleSet;
use cwtools_validation::inline_ignore::{InlineIgnoreMap, extract_inline_ignored_codes};
use cwtools_validation::references::{UsedInstances, check_unused_instances, needs_use_tracking};
use cwtools_validation::{FilePaths, validate_prepared_tracking_uses};

use crate::Backend;
use crate::command_progress::{
    CancelFlag, CommandProgress, Phase, PhaseTicker, ScanOutcome, cancel_flag_of, phase_percentage,
    start_phase,
};
use crate::lines::DocLines;
use crate::paths::{logical_path_from_uri, path_to_uri, uri_to_path_str};
use crate::state::{InlineScriptMutation, InlineScriptMutationWindow};
use crate::validate::{
    make_prepared, parse_errors_to_diagnostics, validate_parsed_with_indexes,
    validation_error_to_diagnostic,
};

use super::vanilla::is_publication_retry;
use super::{
    OpenDocSnapshot, ScanGuard, ScanSummary, ScannedFile, hold_parse_blocking_for_tests,
    hold_parse_for_tests, hold_scan_for_tests, quiet_pass_can_skip, spawn_logging_panics,
    stat_signature_for_paths,
};

#[cfg(not(test))]
const PASS2_CHUNK_SIZE: usize = 256;
#[cfg(test)]
const PASS2_CHUNK_SIZE: usize = 2;

const WORKSPACE_PUBLISH_BATCH_SIZE: usize = 50;

#[derive(Clone)]
struct WorkspacePublishThrottle {
    interval: std::time::Duration,
    #[cfg(test)]
    wait_count: Option<Arc<std::sync::atomic::AtomicUsize>>,
}

impl WorkspacePublishThrottle {
    const fn new(interval: std::time::Duration) -> Self {
        Self {
            interval,
            #[cfg(test)]
            wait_count: None,
        }
    }

    #[cfg(test)]
    fn with_wait_count(
        interval: std::time::Duration,
        wait_count: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Self {
        Self {
            interval,
            wait_count: Some(wait_count),
        }
    }

    const fn should_wait_after(&self, entry_index: usize) -> bool {
        entry_index % WORKSPACE_PUBLISH_BATCH_SIZE == WORKSPACE_PUBLISH_BATCH_SIZE - 1
    }

    async fn wait(&self) {
        #[cfg(test)]
        if let Some(wait_count) = &self.wait_count {
            wait_count.fetch_add(1, Ordering::Relaxed);
        }
        if !self.interval.is_zero() {
            tokio::time::sleep(self.interval).await;
        }
    }
}

const PRODUCTION_WORKSPACE_PUBLISH_THROTTLE: WorkspacePublishThrottle =
    WorkspacePublishThrottle::new(std::time::Duration::from_millis(1));
#[cfg(not(test))]
const DEFAULT_WORKSPACE_PUBLISH_THROTTLE: WorkspacePublishThrottle =
    PRODUCTION_WORKSPACE_PUBLISH_THROTTLE;
#[cfg(test)]
const DEFAULT_WORKSPACE_PUBLISH_THROTTLE: WorkspacePublishThrottle =
    WorkspacePublishThrottle::new(std::time::Duration::ZERO);

struct ChunkMapper<F, Before, After> {
    map: F,
    before_chunk: Before,
    after_chunk: After,
}

/// Map four lock-step slices in parallel, `chunk` at a time, yielding between chunks so a long
/// scan stays cancellable. The result is identical for every `chunk` size (#328). `None`
/// means `cancel` latched: a partial `Vec` would publish empty diagnostics over unvalidated files.
/// Needs the multi-threaded runtime, because each chunk runs under `block_in_place`.
async fn chunked_par_filter_map<A, B, C, D, R, F, Before, After>(
    first: &[A],
    second: &[B],
    third: &[C],
    fourth: &[D],
    chunk: usize,
    cancel: &CancelFlag,
    mapper: ChunkMapper<F, Before, After>,
) -> Option<Vec<R>>
where
    A: Sync,
    B: Sync,
    C: Sync,
    D: Sync,
    R: Send,
    F: Fn(&A, &B, &C, &D) -> Option<R> + Send + Sync,
    Before: Fn(),
    After: Fn(),
{
    use rayon::prelude::*;

    let ChunkMapper {
        map,
        before_chunk,
        after_chunk,
    } = mapper;
    // `chunks().zip()` truncates to the shortest, so assert instead of silently dropping the
    // tail when a lock-step bug upstream breaks the lengths.
    assert_eq!(first.len(), second.len());
    assert_eq!(first.len(), third.len());
    assert_eq!(first.len(), fourth.len());
    let mut out: Vec<R> = Vec::with_capacity(first.len());
    for (((a, b), c), d) in first
        .chunks(chunk)
        .zip(second.chunks(chunk))
        .zip(third.chunks(chunk))
        .zip(fourth.chunks(chunk))
    {
        before_chunk();
        if cancel.is_cancelled() {
            return None;
        }
        // Rayon on an async worker blocks its siblings: fence like pass 1 (#1152).
        let mapped: Vec<R> = tokio::task::block_in_place(|| {
            a.par_iter()
                .zip(b.par_iter())
                .zip(c.par_iter())
                .zip(d.par_iter())
                .filter_map(|(((a, b), c), d)| map(a, b, c, d))
                .collect()
        });
        out.extend(mapped);
        after_chunk();
        tokio::task::yield_now().await;
        if cancel.is_cancelled() {
            return None;
        }
    }
    Some(out)
}

/// What pass 1 of a scan hands the serial merge for one file.
struct ParseOutcome {
    cache_hit: bool,
    parsed: cwtools_parser::ast::ParsedFile,
    source_hash: Option<u64>,
    source_key: Option<workspace_cache::SourceCacheKey>,
    inline_ignored: InlineIgnoreMap,
    /// An ignore pattern matches the file, so its index entry is cleared.
    ignored: bool,
    /// The file's index entry, built on the rayon pool and merged in scan order
    /// so the index comes out as a serial pass would leave it. `None` when the
    /// file is ignored or no ruleset is loaded.
    collected: Option<cwtools_info::CollectedFile>,
}

/// The ruleset state that collecting a file's entry reads, snapshotted before
/// the parallel pass so nothing inside it takes a lock.
struct IndexCollector {
    ruleset: Arc<RuleSet>,
    collector: Arc<cwtools_info::FileCollector>,
}

impl IndexCollector {
    fn collect(
        &self,
        uri: &str,
        parsed: &cwtools_parser::ast::ParsedFile,
        logical_path: &str,
        table: &cwtools_string_table::string_table::StringTable,
    ) -> cwtools_info::CollectedFile {
        let types = cwtools_info::collect_type_instances_with_subtypes(
            &self.ruleset,
            parsed,
            logical_path,
            table,
            cwtools_validation::subtype_membership_for_instance,
        );
        self.collector
            .collect(uri, parsed, table, &self.ruleset, logical_path, types)
    }
}

/// One line for a walk's failures: how many it skipped, and the first.
fn summarize_failures(
    failures: &[cwtools_file_manager::file_manager::DiscoveryFailure],
) -> Option<String> {
    let first = failures.first()?;
    Some(format!(
        "{} skipped, first {}: {}",
        failures.len(),
        first.path.display(),
        first.error
    ))
}

/// A scanned file's path relative to its own mod root.
fn scan_logical_path<'a>(
    file: &'a ScannedFile,
    workspace_prefix: &Option<Arc<str>>,
) -> Cow<'a, str> {
    match &file.parent_logical_path {
        Some(logical) => Cow::Borrowed(logical.as_str()),
        None => Cow::Owned(logical_path_from_uri(&file.uri, workspace_prefix)),
    }
}

impl Backend {
    /// `None` while no ruleset is loaded. Holds `rules` across the collector
    /// lookup (lock order: rules -> info_service), so a `set_ruleset` cannot
    /// slip between the two and leave the old ruleset's collector cached.
    fn index_collector(&self) -> Option<IndexCollector> {
        let rules = self.state.rules.read();
        let ruleset = rules.ruleset.clone()?;
        let collector = self.state.info_service.read().file_collector(&ruleset);
        Some(IndexCollector { ruleset, collector })
    }

    /// Merge one scanned file's collected entry. Pass 1 collected against the
    /// ruleset the scan began with, so a file is indexed again against the
    /// current one when `set_ruleset` ran since, or when none was loaded then.
    /// Open-buffer reference sites refresh only in the scan's final rebuild (#1671).
    fn merge_scanned_file(
        &self,
        file: &ScannedFile,
        workspace_prefix: &Option<Arc<str>>,
        parsed: &cwtools_parser::ast::ParsedFile,
        collected: Option<cwtools_info::CollectedFile>,
    ) {
        let base_game = file.parent_logical_path.is_some();
        let mut merged = false;
        if let Some(collected) = collected {
            self.replace_indexed_file(&file.uri, None, |info| {
                merged = info.merge_collected_file(collected, base_game);
            });
        }
        if !merged {
            let logical_path = scan_logical_path(file, workspace_prefix);
            self.index_parsed_file_as(&file.uri, parsed, None, &logical_path, base_game);
        }
    }

    pub(crate) async fn validate_entire_workspace(&self, quiet: bool) -> bool {
        matches!(
            self.validate_entire_workspace_tracked(quiet, None).await,
            ScanOutcome::Ran
        )
    }

    pub(crate) async fn validate_entire_workspace_tracked(
        &self,
        quiet: bool,
        progress: Option<&CommandProgress>,
    ) -> ScanOutcome {
        if self.is_shutting_down() {
            return ScanOutcome::Cancelled;
        }
        if self
            .state
            .scan_in_progress
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            tracing::debug!("workspace scan already in progress; skipping");
            return ScanOutcome::Busy;
        }
        let guard = ScanGuard::for_scan(self, quiet);
        let completed = self
            .validate_entire_workspace_inner(quiet, progress, DEFAULT_WORKSPACE_PUBLISH_THROTTLE)
            .await;
        guard.finish().await;
        // Edits made while the scan held the report back.
        self.refresh_province_report("").await;
        let requeued_pending = !self.state.watched_pending.lock().is_empty();
        let requeued_deleted = !self.state.watched_deleted.lock().is_empty();
        if requeued_pending || requeued_deleted {
            self.arm_watched_batch();
        }
        if completed {
            ScanOutcome::Ran
        } else {
            ScanOutcome::Cancelled
        }
    }

    async fn enter_phase(
        &self,
        ticker: &mut PhaseTicker,
        progress: Option<&CommandProgress>,
        quiet: bool,
        phase: Phase,
        total: usize,
    ) {
        self.end_phase(ticker).await;
        let token = progress.and_then(CommandProgress::token);
        if quiet && token.is_none() {
            return;
        }
        if quiet {
            if let Some(cp) = progress {
                cp.report_phase(phase).await;
            }
        } else {
            self.send_loading_bar_pct(
                progress,
                true,
                phase.label(),
                Some(phase_percentage(phase, 0, total)),
            )
            .await;
        }
        *ticker = start_phase(self, progress, quiet, phase, total);
    }

    /// End a scan that failed rather than was cancelled. The first scan's failure
    /// must not leave `index_ready` unset, or the background reindex never retries it.
    fn fail_scan(&self) -> bool {
        self.state.index_ready.store(true, Ordering::Relaxed);
        false
    }

    pub(super) async fn warn_incomplete(&self, what: &str, problem: &str) {
        tracing::warn!(%problem, "{what} incomplete");
        self.client
            .log_message(
                MessageType::WARNING,
                format!("warning: {what} incomplete: {problem}"),
            )
            .await;
    }

    /// Make `type_index.complete` match what the scan found: the base game is merged
    /// and every walk saw all of its files. Holds `vanilla_state` against a concurrent
    /// clear or publication.
    fn settle_index_completeness(&self, scripts_incomplete: bool) {
        let changed = {
            let vanilla = self.state.vanilla_state.lock();
            let complete = self.state.vanilla_merged.load(Ordering::SeqCst) && !scripts_incomplete;
            let mut info = self.state.info_service.write();
            let changed = info.type_index.complete != complete;
            if changed {
                Arc::make_mut(&mut info.type_index).complete = complete;
            }
            drop(info);
            drop(vanilla);
            changed
        };
        if changed {
            self.bump_info_revision();
        }
    }

    // Invalidate before polling the notification: a blocked client or a dropped
    // scan must not leave an earlier successful fingerprint eligible to skip.
    pub(crate) fn invalidate_vanilla_scan(&self) {
        let mut vanilla = self.state.vanilla_state.lock();
        vanilla.publication_revision = vanilla.publication_revision.wrapping_add(1);
        *self.state.last_scan_fingerprint.lock() = None;
    }

    /// Drop a stale quiet-scan fingerprint while holding `vanilla_state`.
    fn publication_moved(&self, revision: u64) -> bool {
        let vanilla = self.state.vanilla_state.lock();
        if vanilla.publication_revision == revision {
            return false;
        }
        *self.state.last_scan_fingerprint.lock() = None;
        true
    }

    async fn report_file_index_failure<F: std::future::Future<Output = ()>>(
        &self,
        notification: F,
    ) {
        self.invalidate_vanilla_scan();
        notification.await;
    }

    async fn end_phase(&self, ticker: &mut PhaseTicker) {
        if let Some(summary) = std::mem::replace(ticker, PhaseTicker::inert()).stop() {
            self.client.log_message(MessageType::INFO, summary).await;
        }
    }

    pub(crate) fn spawn_deferred_revalidation(&self, context: &'static str) {
        tracing::info!("{context}: queued deferred revalidation");
        let client = self.client.clone();
        let state = self.state.clone();
        tokio::spawn(async move {
            spawn_logging_panics("deferred revalidation", async move {
                let backend = Backend { client, state };
                let outcome = backend
                    .wait_for_scan(
                        std::time::Instant::now() + std::time::Duration::from_secs(180),
                        None,
                    )
                    .await;
                let reason = match outcome {
                    ScanOutcome::Ran => return,
                    ScanOutcome::Busy => "a scan held the workspace the whole time",
                    ScanOutcome::Cancelled => "the scan failed or was cancelled; see the log",
                };
                backend
                    .client
                    .log_message(
                        MessageType::WARNING,
                        format!("{context}: deferred re-validation gave up; {reason}"),
                    )
                    .await;
            })
            .await;
        });
    }

    /// Run one scan, phase by phase in the order of [`Phase`]. `quiet` is the background rescan:
    /// it shows no progress and skips work whose inputs have not changed. Returns `false` when the
    /// scan was cancelled or its result went stale and has to run again.
    #[tracing::instrument(skip_all)]
    async fn validate_entire_workspace_inner(
        &self,
        quiet: bool,
        progress: Option<&CommandProgress>,
        publish_throttle: WorkspacePublishThrottle,
    ) -> bool {
        let cancel = cancel_flag_of(progress);
        cwtools_profiling::log_rss("workspace_scan_start");
        // One ticker at a time, handed from phase to phase. It owns the bar between the
        // boundary reports, so the percentage keeps moving inside a phase (the startup scan
        // used to sit on "Validating workspace… 70%" for the whole of pass 2, #221).
        let mut phase = PhaseTicker::inert();
        self.enter_phase(&mut phase, progress, quiet, Phase::Discover, 0)
            .await;
        hold_scan_for_tests().await;

        let workspace_uri = self.state.config.read().workspace_uri.clone();

        let root_path = match workspace_uri {
            Some(ref uri) => std::path::PathBuf::from(uri_to_path_str(uri)),
            None => {
                self.client
                    .log_message(
                        MessageType::WARNING,
                        "No workspace folder; skipping full-workspace validation.",
                    )
                    .await;
                self.state
                    .index_ready
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                return true;
            }
        };

        let (extra_file_globs, extra_dir_globs) = {
            let cfg = self.state.config.read();
            (
                cfg.ignore_file_patterns.clone(),
                cfg.ignore_dir_patterns.clone(),
            )
        };
        let ruleset = self.state.rules.read().ruleset.clone();
        let parent_roots = self.state.config.read().parent_roots.clone();

        // Discovery goes through the shared driver primitive so `cwtools validate` and the
        // editor see the same file set, narrowed to the ruleset's `folders` with multi-mod
        // layering handled in one place (#284).
        let discovery = tokio::task::block_in_place(|| {
            let mut fm_config =
                cwtools_driver::workspace_discovery_config(&root_path, ruleset.as_deref());
            fm_config
                .exclude_patterns
                .extend(extra_file_globs.iter().cloned());
            fm_config
                .exclude_dir_patterns
                .extend(extra_dir_globs.iter().cloned());
            let scan_budget = fm_config.scan_budget;
            // A walk that skipped something still returns the files it found.
            cwtools_driver::discover_workspace(cwtools_driver::WorkspaceDiscoveryRequest {
                roots: vec![root_path.clone()],
                kinds: vec![cwtools_file_manager::FileKind::Script],
                config: fm_config,
                policy: cwtools_driver::DiscoveryPolicy::Workspace,
            })
            .map(|report| (report, scan_budget))
        });
        let (primary_report, scan_budget) = match discovery {
            Ok(found) => found,
            Err(error) => {
                tracing::error!(path = %root_path.display(), error = %error, "workspace discovery failed");
                self.client
                    .log_message(
                        MessageType::ERROR,
                        format!(
                            "error: discovery failed for {}: {}",
                            root_path.display(),
                            error
                        ),
                    )
                    .await;
                return self.fail_scan();
            }
        };
        // Discovery that skips files or hits a cap is reported and the scan goes on with what
        // it found, but no later pass may take this one for a complete picture of the mod.
        let mut scripts_incomplete = false;
        let mut loc_incomplete = false;
        if let Some(problem) = summarize_failures(&primary_report.failures) {
            scripts_incomplete = true;
            self.warn_incomplete("script discovery", &problem).await;
        }
        let primary_examined = primary_report.examined;
        let primary_files: Vec<cwtools_file_manager::file_manager::DiscoveredFile> = primary_report
            .files
            .into_iter()
            .map(|file| cwtools_file_manager::file_manager::DiscoveredFile {
                path: file.path,
                logical_path: file.root_relative_path,
            })
            .collect();
        let parent_files = if parent_roots.is_empty() {
            Vec::new()
        } else {
            match tokio::task::block_in_place(|| {
                cwtools_driver::discover_parent_script_files_sharing(
                    &parent_roots,
                    &root_path,
                    &primary_files,
                    ruleset.as_deref(),
                    &extra_file_globs,
                    &extra_dir_globs,
                    cwtools_driver::ContinuedScan {
                        budget: scan_budget,
                        examined: primary_examined,
                    },
                )
            }) {
                Ok(files) => files,
                Err(error) => {
                    // The driver keeps no partial parent list, so the parent layer is left out.
                    scripts_incomplete = true;
                    self.warn_incomplete("parent mod discovery", &error.to_string())
                        .await;
                    Vec::new()
                }
            }
        };
        let (loc_discovery, loc_signature) = match tokio::task::block_in_place(|| {
            self.discover_loc(
                &root_path,
                cwtools_file_manager::file_manager::ScanBudget::default(),
            )
            .map(|discovery| {
                let signature = discovery.signature();
                (discovery, signature)
            })
        }) {
            Ok((discovery, signature)) => (Some(discovery), Some(signature)),
            Err(error) => {
                // A partial discovery may not replace the last good localisation index.
                loc_incomplete = true;
                self.warn_incomplete("localisation discovery", &error.to_string())
                    .await;
                (None, None)
            }
        };
        let files_to_validate: Vec<std::path::PathBuf> =
            primary_files.into_iter().map(|f| f.path).collect();
        let primary_len = files_to_validate.len();

        let scan_fingerprint = tokio::task::block_in_place(|| {
            stat_signature_for_paths(
                files_to_validate
                    .iter()
                    .map(|path| path.as_path())
                    .chain(parent_files.iter().map(|file| file.path.as_path())),
            )
        });
        let scan_generation = self
            .state
            .settings_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        if quiet_pass_can_skip(
            quiet,
            files_to_validate.is_empty(),
            (scan_fingerprint, scan_generation),
            *self.state.last_scan_fingerprint.lock(),
        ) && !tokio::task::block_in_place(|| self.province_map_moved())
        {
            tracing::info!(
                files = files_to_validate.len(),
                "quiet scan: workspace fingerprint unchanged, skipping reindex"
            );
            return true;
        }

        if cancel.is_cancelled() {
            return false;
        }
        // Lists are replaced one by one below, so nothing is judged missing until all are in.
        // Should this scan not finish, the next quiet pass must not skip.
        if self.set_province_snapshot(None) {
            *self.state.last_scan_fingerprint.lock() = None;
        }

        let parent_count = parent_files.len();
        let mut scan_files: Vec<ScannedFile> = files_to_validate
            .into_iter()
            .map(|path| ScannedFile {
                uri: path_to_uri(&path),
                path,
                parent_logical_path: None,
            })
            .chain(parent_files.into_iter().map(|file| ScannedFile {
                uri: path_to_uri(&file.path),
                path: file.path,
                parent_logical_path: Some(file.logical_path),
            }))
            .collect();

        self.client
            .log_message(
                MessageType::INFO,
                format!(
                    "Validating {} workspace files under {:?} ...",
                    primary_len, root_path
                ),
            )
            .await;
        if !parent_roots.is_empty() {
            self.client
                .log_message(
                    MessageType::INFO,
                    format!(
                        "Indexing {} parent-mod files not overridden by the workspace",
                        parent_count
                    ),
                )
                .await;
        }

        let (cache_info, cache_status) = {
            let (cache_dir, language) = {
                let cfg = self.state.config.read();
                (cfg.cache_dir.clone(), cfg.language.clone())
            };
            match cache_dir {
                Some(cd) => {
                    let fp = workspace_cache::settings_fingerprint(&language, &root_path);
                    match workspace_cache::validate_or_clear(&cd, fp) {
                        Ok(true) => (Some((cd, fp)), "Parse cache: hit (settings match)"),
                        Ok(false) => (Some((cd, fp)), "Parse cache: settings changed, cleared"),
                        Err(error) => {
                            tracing::warn!(dir = %cd.display(), error = %error, "parse cache unavailable");
                            (None, "Parse cache: unavailable")
                        }
                    }
                }
                None => (None, "Parse cache: disabled"),
            }
        };
        self.client
            .log_message(MessageType::INFO, cache_status)
            .await;

        self.enter_phase(&mut phase, progress, quiet, Phase::Parse, scan_files.len())
            .await;
        hold_parse_for_tests().await;
        cwtools_profiling::log_rss("parse_collect_start");
        let open_uris: HashSet<String> = {
            let docs = self.state.documents.lock();
            docs.keys().cloned().collect()
        };

        let mut cache_hits = 0u64;
        let mut cache_misses = 0u64;
        use rayon::prelude::*;
        type LoadedFile = (
            bool,
            cwtools_parser::ast::ParsedFile,
            Option<u64>,
            InlineIgnoreMap,
            Option<workspace_cache::SourceCacheKey>,
        );
        // Nothing inside the parallel pass may take a `Backend` lock: the locks
        // are fair, so a queued writer would stall every worker that reads.
        let index_collector = self.index_collector();
        let workspace_prefix = self.state.config.read().workspace_prefix.clone();
        let baseline_files: HashSet<_> = self
            .state
            .baseline
            .lock()
            .metadata_files()
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        let finish =
            |file: &ScannedFile,
             (cache_hit, parsed, source_hash, inline_ignored, source_key): LoadedFile| {
                let logical_path = scan_logical_path(file, &workspace_prefix);
                let ignored = baseline_files.contains(&file.path)
                    || cwtools_file_manager::file_manager::is_ignored_path(
                        &logical_path,
                        &extra_file_globs,
                        &extra_dir_globs,
                    );
                let collected = index_collector
                    .as_ref()
                    .filter(|_| !ignored)
                    .map(|collector| {
                        collector.collect(
                            &file.uri,
                            &parsed,
                            &logical_path,
                            &self.state.string_table,
                        )
                    });
                Some(ParseOutcome {
                    cache_hit,
                    parsed,
                    source_hash,
                    source_key,
                    inline_ignored,
                    ignored,
                    collected,
                })
            };
        let scan_bytes = cwtools_file_manager::file_manager::ScanBytes::new();
        let max_scan_bytes = cwtools_file_manager::file_manager::ScanBudget::default().max_bytes;
        #[cfg(test)]
        let max_scan_bytes = self
            .state
            .workspace_scan_budget_override
            .lock()
            .unwrap_or(max_scan_bytes);
        let outcomes: Vec<Option<ParseOutcome>> = tokio::task::block_in_place(|| {
            hold_parse_blocking_for_tests();
            scan_files
                .par_iter()
                .map(|file| {
                    if cancel.is_cancelled() {
                        return None;
                    }
                    phase.tick();
                    if open_uris.contains(&file.uri) {
                        return None;
                    }
                    let metadata = match std::fs::metadata(&file.path) {
                        Ok(metadata) if metadata.is_file() => metadata,
                        Ok(_) => {
                            tracing::warn!(
                                path = %file.path.display(),
                                "scan: skipping non-regular file"
                            );
                            return None;
                        }
                        Err(error) => {
                            tracing::warn!(
                                path = %file.path.display(),
                                error = %error,
                                "scan: skipping unreadable file"
                            );
                            return None;
                        }
                    };
                    let source_size = metadata.len();
                    let source_key = workspace_cache::PATH_METADATA_CACHE_SUPPORTED.then(|| {
                        workspace_cache::source_cache_key_from_metadata(&file.path, &metadata)
                    });
                    let use_content_cache = source_key.is_none();
                    if source_size > crate::access::MAX_URI_READ_BYTES {
                        tracing::warn!(
                            path = %file.path.display(),
                            "scan: skipping file, read cap exceeded"
                        );
                        return None;
                    }
                    if !scan_bytes.try_reserve(source_size, max_scan_bytes) {
                        tracing::warn!(
                            path = %file.path.display(),
                            "scan: skipping file, byte budget exceeded"
                        );
                        return None;
                    }
                    if let Some((cd, fp)) = cache_info.as_ref()
                        && let Some(key) = source_key.as_ref()
                        && let Some((parsed, source)) = workspace_cache::load_path_with_key(
                            cd,
                            *fp,
                            &file.path,
                            key,
                            &self.state.string_table,
                        )
                    {
                        return finish(
                            file,
                            (
                                true,
                                parsed,
                                Some(source.content_hash),
                                source.inline_ignored,
                                source_key.clone(),
                            ),
                        );
                    }
                    let text = match self.read_scan_source(&file.path) {
                        Ok((t, n)) => {
                            if n > source_size
                                && !scan_bytes.try_reserve(n - source_size, max_scan_bytes)
                            {
                                tracing::warn!(
                                    path = %file.path.display(),
                                    "scan: skipping file, byte budget exceeded"
                                );
                                return None;
                            }
                            t
                        }
                        Err(e) => {
                            tracing::warn!(path = %file.path.display(), error = %e, "scan: skipping unreadable file");
                            return None;
                        }
                    };
                    if use_content_cache
                        && let Some((cd, fp)) = cache_info.as_ref()
                        && let Some(parsed) = workspace_cache::load(
                            cd,
                            *fp,
                            &text,
                            &self.state.string_table,
                        )
                    {
                        return finish(
                            file,
                            (
                                true,
                                parsed,
                                Some(cwtools_cache::workspace::content_hash(&text)),
                                extract_inline_ignored_codes(&text),
                                None,
                            ),
                        );
                    }
                    let parsed = parse_string_without_comments(&text, &self.state.string_table);
                    let source = workspace_cache::SourceMeta::new(
                        &text,
                        extract_inline_ignored_codes(&text),
                    );
                    if let Some((cd, fp)) = cache_info.as_ref() {
                        if let Some(source_key) = source_key.as_ref() {
                            workspace_cache::store_path(
                                cd,
                                *fp,
                                &file.path,
                                source_key,
                                &parsed,
                                &source,
                                &self.state.string_table,
                            );
                        } else {
                            workspace_cache::store(
                                cd,
                                *fp,
                                &text,
                                &parsed,
                                &self.state.string_table,
                            );
                        }
                    }
                    finish(
                        file,
                        (
                            false,
                            parsed,
                            Some(source.content_hash),
                            source.inline_ignored,
                            source_key,
                        ),
                    )
                })
                .collect()
        });
        cwtools_profiling::log_rss("parse_collect_done");
        // Before the cancel check, so a cancelled scan still prunes what it wrote.
        let wrote_cache = outcomes
            .iter()
            .any(|outcome| outcome.as_ref().is_some_and(|outcome| !outcome.cache_hit));
        if wrote_cache && let Some((cache_dir, fingerprint)) = cache_info.as_ref() {
            workspace_cache::prune(cache_dir, *fingerprint);
        }
        if cancel.is_cancelled() {
            return false;
        }

        #[cfg(test)]
        self.hold_from_async(crate::state::HoldPoint::ScanBeforeMerge);
        let mut parsed_files: Vec<Option<Arc<cwtools_parser::ast::ParsedFile>>> =
            Vec::with_capacity(scan_files.len());
        let mut source_hashes: Vec<Option<u64>> = Vec::with_capacity(scan_files.len());
        let mut source_keys = Vec::with_capacity(scan_files.len());
        let mut inline_ignores: Vec<InlineIgnoreMap> = Vec::with_capacity(scan_files.len());
        for (i, (file, outcome)) in scan_files.iter().zip(outcomes).enumerate() {
            let parsed = match outcome {
                Some(ParseOutcome {
                    cache_hit,
                    parsed,
                    source_hash,
                    source_key,
                    inline_ignored,
                    ignored,
                    collected,
                }) => {
                    if ignored {
                        self.clear_ignored_file_state(&file.uri);
                    } else {
                        self.merge_scanned_file(file, &workspace_prefix, &parsed, collected);
                    }
                    if cache_hit {
                        cache_hits += 1;
                    } else {
                        cache_misses += 1;
                    }
                    source_hashes.push(source_hash);
                    source_keys.push(source_key);
                    inline_ignores.push(inline_ignored);
                    Some(Arc::new(parsed))
                }
                None => {
                    if !open_uris.contains(&file.uri) {
                        self.forget_province_list(&file.uri);
                    }
                    source_hashes.push(None);
                    source_keys.push(None);
                    inline_ignores.push(InlineIgnoreMap::new());
                    None
                }
            };
            parsed_files.push(parsed);
            if quiet && i % 64 == 63 {
                tokio::task::yield_now().await;
            }
            if i % 64 == 63 && cancel.is_cancelled() {
                return false;
            }
        }
        // A file opened since `open_uris` was read was merged from disk. Put its buffer
        // back, so the alias-key cache knows its unsaved sites (#1674).
        tokio::task::block_in_place(|| self.reindex_open_scripts(&open_uris));
        cwtools_profiling::log_rss("index_merge_done");

        self.client
            .log_message(
                MessageType::INFO,
                format!(
                    "Indexing pass: {} cache hits, {} misses",
                    cache_hits, cache_misses
                ),
            )
            .await;

        let discovered_uris: HashSet<String> =
            scan_files.iter().map(|file| file.uri.clone()).collect();
        // A walk that skipped files cannot say which indexed files are gone, so nothing is pruned.
        let removed_uris: Vec<String> = if scan_files.is_empty() || scripts_incomplete {
            Vec::new()
        } else {
            let mut info = self.state.info_service.write();
            let stale: Vec<String> = info
                .files
                .keys()
                .filter(|&uri| {
                    uri.starts_with("file://")
                        && !discovered_uris.contains(uri)
                        && !open_uris.contains(uri)
                })
                .cloned()
                .collect();
            for uri in &stale {
                info.clear_file(uri);
            }
            stale
        };
        if !removed_uris.is_empty() {
            {
                let mut overlay = self.loc_live_overlay_mut();
                for uri in &removed_uris {
                    overlay.remove(uri);
                }
            }
            {
                let mut watched = self.loc_watched_overlay_mut();
                for uri in &removed_uris {
                    watched.remove(uri);
                }
            }
            self.bump_info_revision();
            self.client
                .log_message(
                    MessageType::INFO,
                    format!(
                        "Pruned {} file(s) no longer on disk from the index",
                        removed_uris.len()
                    ),
                )
                .await;
            for uri in &removed_uris {
                if let Ok(uri_obj) = Url::parse(uri) {
                    self.publish_if_closed(uri_obj, vec![], None).await;
                }
            }
        }

        if cancel.is_cancelled() {
            return false;
        }

        self.enter_phase(&mut phase, progress, quiet, Phase::Vanilla, 0)
            .await;
        if let Err(error) = self.ensure_vanilla_index(progress, false, quiet).await {
            // Without the base game the scan still validates the mod, against an index that
            // says it is incomplete. The next pass retries the base-game load.
            tracing::warn!(error = %error, "base-game indexing failed");
            scripts_incomplete = true;
            self.report_file_index_failure(self.client.log_message(
                MessageType::WARNING,
                format!("warning: base-game indexing incomplete: {error}"),
            ))
            .await;
        }
        if cancel.is_cancelled() {
            return false;
        }

        let vanilla_revision =
            match tokio::task::block_in_place(|| self.merge_pending_vanilla_index_versioned()) {
                Ok(revision) => revision,
                Err(error) if is_publication_retry(&error) => {
                    tracing::error!(error = %error, "base-game merge lost a publication race");
                    self.report_file_index_failure(self.client.log_message(
                        MessageType::ERROR,
                        format!("error: file index discovery failed: {error}"),
                    ))
                    .await;
                    return self.fail_scan();
                }
                Err(error) => {
                    // The staged payload is kept for the next pass, which retries the merge.
                    tracing::warn!(error = %error, "file index discovery failed");
                    scripts_incomplete = true;
                    self.report_file_index_failure(self.client.log_message(
                        MessageType::WARNING,
                        format!("warning: file index discovery incomplete: {error}"),
                    ))
                    .await;
                    self.state.vanilla_state.lock().publication_revision
                }
            };
        self.settle_index_completeness(scripts_incomplete);
        // After the base game, whose directory the load above may have discovered.
        tokio::task::block_in_place(|| self.reload_province_map());
        tokio::task::block_in_place(|| self.reload_province_snapshot());
        #[cfg(test)]
        self.hold_from_async(crate::state::HoldPoint::ScanAfterVanilla);
        tokio::task::block_in_place(|| self.rebuild_alias_key_index());

        self.rebuild_modifier_keys();
        cwtools_profiling::log_rss("vanilla_done");

        self.enter_phase(&mut phase, progress, quiet, Phase::Localisation, 0)
            .await;
        let loc_unchanged =
            loc_signature.is_some() && *self.state.last_loc_signature.lock() == loc_signature;
        if quiet && loc_unchanged {
            tracing::info!("quiet scan: loc signature unchanged, skipping loc rebuild");
        } else if let Some(discovery) = &loc_discovery
            && !self
                .rebuild_and_publish_discovered_loc(
                    discovery,
                    cwtools_file_manager::file_manager::ScanBudget::default(),
                )
                .await
        {
            // The rebuild keeps the previous localisation index and diagnostics.
            loc_incomplete = true;
        }
        if cancel.is_cancelled() {
            return false;
        }
        *self.state.last_loc_signature.lock() = if loc_incomplete { None } else { loc_signature };
        // Taken even when a quiet scan skipped the rebuild, so every scan has the same samples.
        cwtools_profiling::log_rss("localisation_done");

        // Rebuild the inline-script registry from this scan (#259), so a script changed outside
        // a watched event is picked up. A full rebuild is the only way a deleted one drops out.
        // Buffer refreshes and watched deletes keep landing while it builds and while pass 2
        // runs, so this window captures them and the install below replays them over the
        // snapshot instead of clobbering them (#1239). Dropping the window before the install
        // — a cancelled or failed pass — clears them with the snapshot they belonged to.
        let inline_mutations =
            InlineScriptMutationWindow::open(&self.state.inline_script_mutations);
        let fresh_inline_scripts = if scan_files.is_empty() {
            None
        } else {
            Some(tokio::task::block_in_place(|| {
                self.rebuild_inline_scripts(
                    &scan_files,
                    &parsed_files,
                    &source_keys,
                    &source_hashes,
                    cache_info.as_ref(),
                )
            }))
        };

        // Parent-mod files were only needed for the index and inline scripts;
        // they are never validated or listed as workspace files (#786).
        scan_files.truncate(primary_len);
        parsed_files.truncate(primary_len);
        source_hashes.truncate(primary_len);
        inline_ignores.truncate(primary_len);

        self.state
            .index_ready
            .store(true, std::sync::atomic::Ordering::Relaxed);

        self.enter_phase(
            &mut phase,
            progress,
            quiet,
            Phase::Validate,
            scan_files.len(),
        )
        .await;
        let mut total_errors = 0usize;
        let mut total_warnings = 0usize;
        let mut total_infos = 0usize;
        let mut total_hints = 0usize;
        let mut files_with_errors = 0usize;
        let total_files = scan_files.len();
        let scan_game = self.state.config.read().game();
        let (scan_ruleset, scan_registry, modifier_keys_snap): (
            Option<Arc<RuleSet>>,
            _,
            Arc<HashSet<String>>,
        ) = {
            let rules = self.state.rules.read();
            (
                rules.ruleset.clone(),
                rules.scope_registry.clone(),
                rules.modifier_keys.clone(),
            )
        };

        let (scope_checks, var_checks) = {
            let cfg = self.state.config.read();
            (cfg.scope_checks, cfg.var_checks)
        };
        let track_uses = scan_ruleset
            .as_ref()
            .is_some_and(|rs| needs_use_tracking(rs, scan_game));
        // Snapshot open-doc ASTs BEFORE the info guard: request handlers lock `documents`
        // first, so the other order here would be an ABBA deadlock. Their `<type>` uses still
        // count, or a definition referenced only from an open buffer would scan up as unused.
        let open_doc_asts: Vec<(String, Arc<cwtools_parser::ast::ParsedFile>)> = if track_uses {
            let docs = self.state.documents.lock();
            docs.iter()
                .filter_map(|(u, d)| d.ast.clone().map(|ast| (u.clone(), ast)))
                .collect()
        } else {
            Vec::new()
        };
        type ValidationOutcome = (
            String,
            Vec<Diagnostic>,
            Option<UsedInstances>,
            Option<u64>,
            InlineIgnoreMap,
        );
        let type_index_snap = Arc::clone(&self.state.info_service.read().type_index);
        let loc_index_snap = self.state.loc_index.read().clone();
        // Parallel vectors built lock-step in the index phase; `chunks().zip()` truncates to
        // the shortest on mismatch, so fail fast and let a length bug surface instead of
        // silently dropping diagnostics.
        assert_eq!(scan_files.len(), parsed_files.len());
        assert_eq!(scan_files.len(), source_hashes.len());
        assert_eq!(scan_files.len(), inline_ignores.len());
        let registry = scan_registry.as_ref();
        let prepared = scan_ruleset.as_ref().map(|ruleset| {
            make_prepared(
                ruleset,
                &self.state.string_table,
                scan_game,
                &type_index_snap,
                &modifier_keys_snap,
                loc_index_snap.as_deref(),
                None,
                fresh_inline_scripts.as_ref(),
                registry,
                scope_checks,
                var_checks,
            )
        });
        let Some(mut results): Option<Vec<ValidationOutcome>> = chunked_par_filter_map(
            &scan_files,
            &parsed_files,
            &source_hashes,
            &inline_ignores,
            PASS2_CHUNK_SIZE,
            &cancel,
            ChunkMapper {
                map: |file: &ScannedFile,
                      parsed_opt: &Option<Arc<cwtools_parser::ast::ParsedFile>>,
                      source_hash: &Option<u64>,
                      inline_ignored: &InlineIgnoreMap| {
                    #[cfg(test)]
                    self.hold(crate::state::HoldPoint::Pass2Mid);
                    if cancel.is_cancelled() {
                        return None;
                    }
                    phase.tick();
                    let parsed = parsed_opt.as_ref()?;
                    if open_uris.contains(&file.uri) {
                        return None;
                    }
                    let no_lines = DocLines::none();
                    let (diagnostics, used) = match &prepared {
                        Some(prepared) => validate_parsed_with_indexes(
                            FilePaths {
                                identity: &file.uri,
                                logical: &scan_logical_path(file, &workspace_prefix),
                            },
                            parsed,
                            prepared,
                            &no_lines,
                            track_uses,
                        ),
                        None => (parse_errors_to_diagnostics(&parsed.errors, &no_lines), None),
                    };
                    Some((
                        file.uri.clone(),
                        diagnostics,
                        used,
                        *source_hash,
                        inline_ignored.clone(),
                    ))
                },
                before_chunk: || {
                    #[cfg(test)]
                    self.hold(crate::state::HoldPoint::Pass2Before);
                },
                after_chunk: || {
                    #[cfg(test)]
                    self.hold(crate::state::HoldPoint::Pass2After);
                },
            },
        )
        .await
        else {
            return false;
        };
        if track_uses
            && !cancel.is_cancelled()
            && let Some(prepared) = &prepared
        {
            let unrecorded: Vec<(String, Arc<cwtools_parser::ast::ParsedFile>)> = {
                let store = self.state.type_uses.read();
                open_doc_asts
                    .iter()
                    .filter(|(u, _)| !store.contains_key(u))
                    .cloned()
                    .collect()
            };
            // Rayon on an async worker blocks its siblings: fence like pass 1 (#1152).
            let open_uses: Vec<(String, UsedInstances)> = tokio::task::block_in_place(|| {
                unrecorded
                    .par_iter()
                    .map(|(u, ast)| {
                        #[cfg(test)]
                        self.hold(crate::state::HoldPoint::OpenUses);
                        let logical = logical_path_from_uri(u, &workspace_prefix);
                        let paths = FilePaths {
                            identity: u,
                            logical: &logical,
                        };
                        let (_, used) = validate_prepared_tracking_uses(ast, paths, prepared);
                        (u.clone(), used)
                    })
                    .collect()
            });
            // Later entries win: a buffer opened mid-scan replaces its disk entry.
            let mut owned: HashMap<String, UsedInstances> =
                HashMap::with_capacity(results.len() + open_uses.len());
            owned.extend(
                results
                    .iter_mut()
                    .map(|(uri, _, used, _, _)| (uri.clone(), used.take().unwrap_or_default())),
            );
            owned.extend(open_uses);
            #[cfg(test)]
            self.hold_from_async(crate::state::HoldPoint::TypeUsesMerge);
            let mut merged = UsedInstances::default();
            for uses in owned.values() {
                merged.merge_from(uses);
            }
            let (merged, revision) = {
                let mut store = self.state.type_uses.write();
                store.retain(|uri, _| open_uris.contains(uri));
                for (uri, uses) in &*store {
                    if !owned.contains_key(uri) {
                        merged.merge_from(uses);
                    }
                }
                store.extend(owned);
                // Bumped under the guard, so the seeded revision is exactly this store.
                let previous = self
                    .state
                    .type_uses_revision
                    .fetch_add(1, Ordering::Release);
                (merged, previous + 1)
            };
            let merged = Arc::new(merged);
            *self.state.type_uses_merged.lock() = Some((revision, Arc::clone(&merged)));
            let no_lines = DocLines::none();
            for (uri, diagnostics, _, _, _) in &mut results {
                let file: cwtools_validation::FilePath = uri.as_str().into();
                for err in check_unused_instances(
                    prepared.ruleset,
                    scan_game,
                    &type_index_snap.instances_in_file(uri),
                    &merged,
                    &file,
                ) {
                    diagnostics.push(validation_error_to_diagnostic(&err, &no_lines));
                }
            }
        }
        // Last reader. A held snapshot makes the next index write deep-clone the index.
        drop(type_index_snap);
        #[cfg(test)]
        self.hold_from_async(crate::state::HoldPoint::Pass2SnapshotDropped);
        if let Some(inline_scripts) = fresh_inline_scripts {
            self.install_inline_scripts(inline_scripts, inline_mutations);
        } else {
            drop(inline_mutations);
        }
        let mut results: Vec<(String, Vec<Diagnostic>, Option<u64>, InlineIgnoreMap)> = results
            .into_iter()
            .map(|(uri, diagnostics, _, source_hash, inline_ignored)| {
                (uri, diagnostics, source_hash, inline_ignored)
            })
            .collect();
        cwtools_profiling::log_rss("validation_done");
        if cancel.is_cancelled() {
            return false;
        }
        let validated_files = results.len();
        // Provinces in no region or state are reported on the map, which is not a scanned file.
        let province_revision = self.province_revision();
        results.extend(
            tokio::task::block_in_place(|| self.province_map_report())
                .filter(|(_, diagnostics, ..)| !diagnostics.is_empty()),
        );
        let publish_total = results.len();

        let (workspace_wide, ignored_codes) = {
            let cfg = self.state.config.read();
            (
                cfg.workspace_wide_diagnostics,
                cfg.ignored_error_codes.clone(),
            )
        };
        let capture_baseline = self.state.baseline.lock().capturing();
        let mut published_this_scan = std::collections::HashSet::with_capacity(publish_total);

        self.enter_phase(&mut phase, progress, quiet, Phase::Publish, publish_total)
            .await;
        for (i, (uri, mut diagnostics, source_hash, inline_ignored)) in
            results.into_iter().enumerate()
        {
            phase.tick();
            crate::validate::drop_inline_suppressed(&mut diagnostics, &inline_ignored);
            // Before the count, so the summary matches what Problems lists.
            diagnostics
                .retain(|d| !crate::validate::code_is_suppressed(d.code.as_ref(), &ignored_codes));

            let mut file_has_error = false;
            for d in &diagnostics {
                match d.severity {
                    Some(DiagnosticSeverity::ERROR) => {
                        total_errors += 1;
                        file_has_error = true;
                    }
                    Some(DiagnosticSeverity::WARNING) => total_warnings += 1,
                    Some(DiagnosticSeverity::INFORMATION) => total_infos += 1,
                    Some(DiagnosticSeverity::HINT) => total_hints += 1,
                    _ => {}
                }
            }
            if file_has_error {
                files_with_errors += 1;
            }

            // No per-scan cap: publish every closed file (#1070). With
            // workspace-wide off, the stale sweep below clears earlier ones.
            if workspace_wide && !open_uris.contains(&uri) {
                if let Ok(uri_obj) = Url::parse(&uri) {
                    self.publish_if_closed(uri_obj, diagnostics, source_hash)
                        .await;
                }
                self.state
                    .published_workspace_uris
                    .lock()
                    .insert(uri.clone());
                published_this_scan.insert(uri);
            } else if capture_baseline && !open_uris.contains(&uri) {
                self.capture_baseline_only(&uri, diagnostics, source_hash)
                    .await;
            }

            if publish_throttle.should_wait_after(i) {
                publish_throttle.wait().await;
                tokio::task::yield_now().await;
                if cancel.is_cancelled() {
                    return false;
                }
            }
        }

        *self.state.province_report_revision.lock().await = province_revision;
        let stale_uris: Vec<String> = {
            let set = self.state.published_workspace_uris.lock();
            set.iter()
                .filter(|u| !published_this_scan.contains(u.as_str()))
                .cloned()
                .collect()
        };
        for (i, uri) in stale_uris.into_iter().enumerate() {
            self.state.published_workspace_uris.lock().remove(&uri);
            if let Ok(uri_obj) = Url::parse(&uri) {
                self.publish_if_closed(uri_obj, Vec::new(), None).await;
            }
            if publish_throttle.should_wait_after(i) {
                publish_throttle.wait().await;
                tokio::task::yield_now().await;
                if cancel.is_cancelled() {
                    return false;
                }
            }
        }

        let summary = ScanSummary {
            total_files,
            validated_files,
            files_with_errors,
            total_errors,
            total_warnings,
            total_infos,
            total_hints,
        };

        // Sampled on both sides of the drop; the first also closes publication.
        cwtools_profiling::log_rss("publication_done");
        drop(parsed_files);
        cwtools_profiling::log_rss("parsed_files_dropped");

        self.end_phase(&mut phase).await;
        if self.publication_moved(vanilla_revision) {
            return false;
        }
        self.client
            .log_message(
                MessageType::INFO,
                format!(
                    "Workspace validation complete: {} errors across {} files",
                    total_errors, total_files
                ),
            )
            .await;

        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let file_list: Vec<serde_json::Value> = scan_files
            .iter()
            .map(|file| {
                let logical_path = logical_path_from_uri(&file.uri, &ws_prefix);
                let scope = logical_path
                    .split('/')
                    .next()
                    .unwrap_or("unknown")
                    .to_string();
                serde_json::json!({
                    "scope": scope,
                    "uri": file.uri.clone(),
                    "logicalpath": logical_path
                })
            })
            .collect();
        self.send_update_file_list(file_list).await;

        if cwtools_profiling::profile_enabled() {
            let st = self.state.string_table.stats();
            let info_summary = self.state.info_service.read().profile_summary();
            let vanilla = self
                .state
                .vanilla_state
                .lock()
                .index
                .as_ref()
                .map(|m| m.values().map(|v| v.len()).sum::<usize>())
                .unwrap_or(0);
            let loc_keys = self
                .state
                .loc_index
                .read()
                .as_deref()
                .map(|i| i.union().len())
                .unwrap_or(0);
            tracing::info!(target: "cwtools::profile", "{}", info_summary);
            tracing::info!(target: "cwtools::profile",
                "string_table {} MiB ({} entries, {} overlay entries in {} regions) | vanilla_index {} instances | loc union {} keys",
                st.total_bytes() / (1024 * 1024), st.entries, st.overlay_entries,
                st.overlay_regions, vanilla, loc_keys);
        }
        cwtools_profiling::log_rss("workspace_scan_done");
        cwtools_profiling::trim_memory();
        cwtools_profiling::log_rss("after_trim");

        self.revalidate_all_open_docs(crate::ValidateTrigger::Reindex)
            .await;
        // The type index changed globally, so semantic tokens cached under the old ruleset
        // are stale and would patch incorrectly via delta. Invalidate and ask the client to
        // re-request visible files (#184).
        self.invalidate_all_semantic_tokens();
        self.request_semantic_refresh().await;
        self.request_code_lens_refresh().await;
        // Commit the summary and fingerprint under the same fence used by
        // vanilla invalidation. There are no awaits after this check.
        let vanilla = self.state.vanilla_state.lock();
        if vanilla.publication_revision != vanilla_revision {
            *self.state.last_scan_fingerprint.lock() = None;
            return false;
        }
        *self.state.last_scan_summary.lock() = Some(summary);
        if scripts_incomplete || loc_incomplete {
            // An earlier fingerprint must not let a quiet pass skip the retry.
            *self.state.last_scan_fingerprint.lock() = None;
        } else if !scan_files.is_empty() {
            *self.state.last_scan_fingerprint.lock() = Some((scan_fingerprint, scan_generation));
        }
        true
    }

    /// Build a fresh inline registry. Open buffers take precedence; otherwise share the
    /// indexed tree while its metadata still matches, falling back to a fresh load if not.
    /// Synchronous: call inside `block_in_place`.
    fn rebuild_inline_scripts(
        &self,
        scan_files: &[ScannedFile],
        parsed_files: &[Option<Arc<cwtools_parser::ast::ParsedFile>>],
        source_keys: &[Option<workspace_cache::SourceCacheKey>],
        source_hashes: &[Option<u64>],
        cache: Option<&(std::path::PathBuf, u64)>,
    ) -> cwtools_validation::InlineScripts {
        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let mut registry = cwtools_validation::InlineScripts::default();
        assert_eq!(scan_files.len(), parsed_files.len());
        assert_eq!(scan_files.len(), source_keys.len());
        assert_eq!(scan_files.len(), source_hashes.len());
        for (((file, indexed), source_key), source_hash) in scan_files
            .iter()
            .zip(parsed_files)
            .zip(source_keys)
            .zip(source_hashes)
        {
            let logical_path = match &file.parent_logical_path {
                Some(logical) => logical.clone(),
                None => logical_path_from_uri(&file.uri, &ws_prefix),
            };
            if !cwtools_validation::InlineScripts::is_script_path(&logical_path) {
                continue;
            }
            let open_text = self
                .state
                .documents
                .lock()
                .get(&file.uri)
                .map(|doc| doc.text.to_string());
            if open_text.is_none()
                && let (Some(parsed), Some(expected)) = (indexed, source_key)
                && workspace_cache::source_cache_key(&file.path).as_ref() == Some(expected)
            {
                registry.insert_shared(&logical_path, Arc::clone(parsed));
                continue;
            }
            // Metadata is unavailable or changed. Compare bounded source text to the
            // content captured by the index pass before using its tree. This retains
            // the stronger content check on platforms without trusted metadata keys.
            if open_text.is_none()
                && let (Some(indexed), Some(hash)) = (indexed, source_hash)
            {
                match self.read_scan_source(&file.path) {
                    Ok((text, _)) if workspace_cache::content_hash(&text) == *hash => {
                        registry.insert_shared(&logical_path, Arc::clone(indexed));
                    }
                    Ok((text, _)) => {
                        registry.insert(
                            &logical_path,
                            parse_string_without_comments(&text, &self.state.string_table),
                        );
                    }
                    Err(error) => {
                        tracing::warn!(path = %file.path.display(), error = %error, "scan: skipping unreadable inline script")
                    }
                }
                continue;
            }
            let parsed = match open_text {
                Some(text) => parse_string_without_comments(&text, &self.state.string_table),
                None => match cache.and_then(|(dir, fingerprint)| {
                    workspace_cache::load_path_for_index(
                        dir,
                        *fingerprint,
                        &file.path,
                        &self.state.string_table,
                    )
                }) {
                    Some((parsed, _)) => parsed,
                    None => match self.read_scan_source(&file.path) {
                        Ok((text, _)) => {
                            parse_string_without_comments(&text, &self.state.string_table)
                        }
                        Err(error) => {
                            tracing::warn!(
                                path = %file.path.display(),
                                error = %error,
                                "scan: skipping unreadable inline script"
                            );
                            continue;
                        }
                    },
                },
            };
            registry.insert(&logical_path, parsed);
        }
        registry
    }

    /// Install the scan-built registry over the live one (#259), replaying the buffer
    /// refreshes and watched deletes the window captured so a newer body or a deletion
    /// wins over the snapshot this scan built before they landed (#1239). The replay runs
    /// through `InlineScripts` in arrival order, so its canonical call names collapse
    /// path spellings and the newest write per script wins deterministically. The
    /// registry guard also freezes the captured list: a mutator records under the same
    /// guard, so no write can slip between the list and this install. The filesystem
    /// reads that built `fresh` already happened outside every lock.
    fn install_inline_scripts(
        &self,
        mut fresh: cwtools_validation::InlineScripts,
        window: InlineScriptMutationWindow<'_>,
    ) {
        let mut registry = self.state.inline_scripts.write();
        for mutation in window.take() {
            match mutation {
                InlineScriptMutation::Changed { logical_path, ast } => {
                    fresh.insert_shared(&logical_path, ast);
                }
                InlineScriptMutation::Removed { logical_path } => {
                    fresh.remove(&logical_path);
                }
            }
        }
        *registry = fresh;
    }

    pub(super) fn read_scan_source(
        &self,
        path: &std::path::Path,
    ) -> Result<(String, u64), cwtools_file_manager::file_manager::FileError> {
        #[cfg(test)]
        self.state.scan_source_reads.fetch_add(1, Ordering::Relaxed);
        cwtools_file_manager::file_manager::read_text_capped(
            path,
            crate::access::MAX_URI_READ_BYTES,
        )
    }

    pub(crate) async fn revalidate_all_open_docs(&self, trigger: crate::ValidateTrigger) {
        let open_docs: Vec<OpenDocSnapshot> = {
            let docs = self.state.documents.lock();
            docs.iter()
                .map(|(uri, doc)| {
                    let current_ast = match &doc.ast {
                        Some(ast) if doc.ast_version == Some(doc.version) => Some(ast.clone()),
                        _ => None,
                    };
                    (uri.clone(), doc.text.clone(), doc.version, current_ast)
                })
                .collect()
        };
        let (game, encoding) = {
            let cfg = self.state.config.read();
            (cfg.game(), cfg.position_encoding.clone())
        };
        let (ruleset_snap, registry_snap, modifier_keys_snap) = {
            let rules = self.state.rules.read();
            (
                rules.ruleset.clone(),
                rules.scope_registry.clone(),
                rules.modifier_keys.clone(),
            )
        };
        for (uri, text, version, current_ast) in open_docs {
            if self.is_ignored_uri(&uri) {
                self.clear_ignored_file_state(&uri);
                self.update_doc_tokens(&uri, None);
                let still_current = {
                    let docs = self.state.documents.lock();
                    docs.get(&uri)
                        .map(|d| d.version == version)
                        .unwrap_or(false)
                };
                if !still_current {
                    continue;
                }
                if let Ok(uri_obj) = Url::parse(&uri) {
                    self.publish_filtered(
                        uri_obj,
                        Vec::new(),
                        Some(version),
                        Some(cwtools_cache::workspace::content_hash(&text)),
                    )
                    .await;
                }
                continue;
            }
            // One slot per document, not per sweep, so a keystroke validation
            // queued behind this loop waits for one document (#477).
            let Some(_permit) = self.validation_permit().await else {
                return;
            };
            let diagnostics = match current_ast {
                Some(ast) => {
                    let lines = DocLines::new(&text, encoding.clone());
                    // A whole-file validation: keep it off the async workers. The
                    // inline ignores match what an edit publishes, so a rescan
                    // cannot bring back a suppressed diagnostic. The validation
                    // has already capped its own output.
                    let diags = tokio::task::block_in_place(|| {
                        let mut diags = match ruleset_snap.as_ref() {
                            Some(ruleset) => {
                                self.validate_parsed_prebuilt(
                                    &uri,
                                    &ast,
                                    &modifier_keys_snap,
                                    ruleset,
                                    game,
                                    registry_snap.as_ref(),
                                    &lines,
                                    true,
                                )
                                .0
                            }
                            None => parse_errors_to_diagnostics(&ast.errors, &lines),
                        };
                        let inline_ignored = extract_inline_ignored_codes(&text);
                        crate::validate::drop_inline_suppressed(&mut diags, &inline_ignored);
                        diags
                    });
                    tracing::info!(
                        target: "cwtools::profile",
                        "[validate] ({}) {} diagnostics (prebuilt, no reparse)",
                        trigger.as_str(),
                        diags.len()
                    );
                    diags
                }
                None => {
                    self.parse_and_validate(&uri, &text, trigger, Some(version))
                        .await
                        .0
                }
            };
            let still_current = {
                let docs = self.state.documents.lock();
                docs.get(&uri)
                    .map(|d| d.version == version)
                    .unwrap_or(false)
            };
            if !still_current {
                continue;
            }
            if let Ok(uri_obj) = Url::parse(&uri) {
                self.publish_filtered(
                    uri_obj,
                    diagnostics,
                    Some(version),
                    Some(cwtools_cache::workspace::content_hash(&text)),
                )
                .await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    use tower_lsp::lsp_types::Url;

    use cwtools_rules::rules_types::{PathOptions, RuleSet, TypeDefinition};
    use cwtools_validation::references::UsedInstances;

    use crate::command_progress::CommandProgress;
    use crate::state::{DocumentState, HoldGate, HoldPoint, ParsedDoc};
    use crate::testing::{test_backend, test_backend_with_socket};

    const SENTINEL_URI: &str = "sentinel://uses";
    const SENTINEL_FP: (u64, u64) = (1, 1);
    const SENTINEL_REV: u64 = 7;

    fn clone_backend(backend: &Backend) -> Backend {
        Backend {
            client: backend.client.clone(),
            state: backend.state.clone(),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn workspace_scan_applies_injected_publish_throttle_at_batch_boundary() {
        assert_eq!(
            DEFAULT_WORKSPACE_PUBLISH_THROTTLE.interval,
            std::time::Duration::ZERO,
            "normal unit tests must not wait for the production throttle"
        );
        assert_eq!(
            PRODUCTION_WORKSPACE_PUBLISH_THROTTLE.interval,
            std::time::Duration::from_millis(1)
        );
        assert!(!PRODUCTION_WORKSPACE_PUBLISH_THROTTLE.should_wait_after(48));
        assert!(PRODUCTION_WORKSPACE_PUBLISH_THROTTLE.should_wait_after(49));
        assert!(!PRODUCTION_WORKSPACE_PUBLISH_THROTTLE.should_wait_after(50));

        let (backend, _tmp) = setup_error_workspace(WORKSPACE_PUBLISH_BATCH_SIZE + 1);
        let wait_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let throttle = WorkspacePublishThrottle::with_wait_count(
            PRODUCTION_WORKSPACE_PUBLISH_THROTTLE.interval,
            wait_count.clone(),
        );
        let progress =
            CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
        assert!(
            backend
                .validate_entire_workspace_inner(false, Some(&progress), throttle)
                .await
        );
        assert_eq!(
            backend
                .state
                .last_scan_summary
                .lock()
                .as_ref()
                .expect("completed scan must record a summary")
                .validated_files,
            WORKSPACE_PUBLISH_BATCH_SIZE + 1,
            "the scan must validate the deterministic file count"
        );
        assert_eq!(
            wait_count.load(Ordering::Relaxed),
            1,
            "a 51-file scan must throttle once after its 50th publish entry"
        );
    }

    fn setup_workspace(gate: Option<Arc<HoldGate>>) -> (Backend, tempfile::TempDir) {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let things = tmp.path().join("common/things");
        std::fs::create_dir_all(&things).unwrap();
        for (i, name) in ["a.txt", "b.txt", "c.txt"].iter().enumerate() {
            std::fs::write(things.join(name), format!("thing_{i} = {{ }}\n")).unwrap();
        }
        let ws_uri = Url::from_file_path(tmp.path()).unwrap();
        let backend = test_backend();
        {
            let mut cfg = backend.state.config.write();
            cfg.workspace_uri = Some(ws_uri.as_str().into());
            cfg.workspace_prefix = Some(crate::paths::workspace_prefix_of(ws_uri.as_str()));
        }
        let mut ruleset = RuleSet::new();
        ruleset.types.push(TypeDefinition {
            name: "thing".to_string(),
            name_field: None,
            path_options: PathOptions {
                paths: vec!["common/things".to_string()],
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
            should_be_referenced: true,
            localisation: Vec::new(),
            graph_related_types: Vec::new(),
            modifiers: Vec::new(),
        });
        ruleset.reindex();
        backend.state.rules.write().ruleset = Some(Arc::new(ruleset));
        let mut uses = UsedInstances::default();
        uses.mark("sentinel_type", "sentinel_instance");
        backend
            .state
            .type_uses
            .write()
            .insert(SENTINEL_URI.to_string(), uses);
        backend
            .state
            .type_uses_revision
            .store(SENTINEL_REV, Ordering::Release);
        *backend.state.last_scan_fingerprint.lock() = Some(SENTINEL_FP);
        if let Some(gate) = gate {
            *backend.state.hold_gate.lock() = Some(gate);
        }
        (backend, tmp)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn final_root_removal_clears_state_published_by_an_in_flight_scan() {
        let (backend, workspace) = setup_workspace(None);
        let asset = workspace.path().join("gfx/workspace_only.dds");
        std::fs::create_dir_all(asset.parent().unwrap()).unwrap();
        std::fs::write(&asset, "asset").unwrap();
        {
            let mut cfg = backend.state.config.write();
            cfg.workspace_roots = vec![workspace.path().to_path_buf()];
            cfg.refresh_roots();
        }
        assert!(backend.validate_entire_workspace(false).await);
        let symbols = backend
            .symbol_impl(WorkspaceSymbolParams {
                query: "thing_0".to_string(),
                ..WorkspaceSymbolParams::default()
            })
            .unwrap();
        assert!(
            symbols.is_some(),
            "initial workspace scan must publish symbols"
        );
        {
            let mut info = backend.state.info_service.write();
            Arc::make_mut(&mut info.type_index)
                .file_index
                .claim_workspace("gfx/workspace_only.dds");
        }
        assert!(
            backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("gfx/workspace_only.dds")
        );

        let gate = HoldGate::new(HoldPoint::ScanAfterVanilla);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let scan_backend = clone_backend(&backend);
        let scan = tokio::spawn(async move {
            scan_backend
                .validate_entire_workspace_tracked(false, None)
                .await
        });
        wait_arrived(&gate, HoldPoint::ScanAfterVanilla).await;
        assert!(backend.state.scan_in_progress.load(Ordering::Acquire));

        let root_uri = Url::from_file_path(workspace.path()).unwrap();
        let removal_backend = clone_backend(&backend);
        let removal = tokio::spawn(async move {
            removal_backend
                .did_change_workspace_folders_impl(DidChangeWorkspaceFoldersParams {
                    event: WorkspaceFoldersChangeEvent {
                        added: Vec::new(),
                        removed: vec![WorkspaceFolder {
                            uri: root_uri,
                            name: "root".to_string(),
                        }],
                    },
                })
                .await;
        });
        let removal_updated_roots =
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while backend.state.config.read().workspace_uri.is_some() {
                    tokio::task::yield_now().await;
                }
            })
            .await;
        if removal_updated_roots.is_err() {
            gate.release();
            panic!("workspace-folder removal did not update roots while the scan was held");
        }
        assert!(backend.state.scan_in_progress.load(Ordering::Acquire));
        assert!(
            !removal.is_finished(),
            "last-root cleanup must wait for the held scan to finish publishing"
        );

        gate.release();
        assert_eq!(scan.await.unwrap(), ScanOutcome::Ran);
        removal.await.unwrap();

        let symbols = backend
            .symbol_impl(WorkspaceSymbolParams {
                query: "thing_0".to_string(),
                ..WorkspaceSymbolParams::default()
            })
            .unwrap();
        assert!(
            symbols.is_none(),
            "the stale scan must not reinstall symbols"
        );
        let info = backend.state.info_service.read();
        assert!(
            !info
                .type_index
                .file_index
                .contains("gfx/workspace_only.dds")
        );
        assert!(!info.type_index.file_index.contains("common/things/a.txt"));
        assert!(backend.state.last_scan_summary.lock().is_none());
    }

    fn assert_stores_unchanged(backend: &Backend) {
        assert!(
            backend.state.type_uses.read().contains_key(SENTINEL_URI),
            "cancelled pass 2 must not merge type_uses"
        );
        assert_eq!(
            backend.state.type_uses_revision.load(Ordering::Acquire),
            SENTINEL_REV,
            "type_uses_revision must be unchanged on cancel"
        );
        assert_eq!(
            *backend.state.last_scan_fingerprint.lock(),
            Some(SENTINEL_FP),
            "last_scan_fingerprint must be unchanged on cancel"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn file_index_failure_invalidates_before_a_blocked_notification() {
        let (backend, _tmp) = setup_workspace(None);
        assert_eq!(
            *backend.state.last_scan_fingerprint.lock(),
            Some(SENTINEL_FP)
        );
        let notification = async {
            assert!(backend.state.last_scan_fingerprint.lock().is_none());
            std::future::pending::<()>().await;
        };
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                backend.report_file_index_failure(notification),
            )
            .await
            .is_err()
        );
        assert!(backend.state.last_scan_fingerprint.lock().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_rebuild_after_vanilla_merge_fences_scan_success() {
        let (backend, workspace) = setup_workspace(None);
        let vanilla = tempfile::tempdir().unwrap();
        let resources = vanilla.path().join("gfx");
        std::fs::create_dir_all(&resources).unwrap();
        for name in ["one.dds", "two.dds"] {
            std::fs::write(resources.join(name), b"").unwrap();
        }
        {
            let mut config = backend.state.config.write();
            config.workspace_roots = vec![workspace.path().to_path_buf()];
            config.vanilla_dir = Some(vanilla.path().to_path_buf());
            config.cache_dir = Some(workspace.path().join("cache"));
        }
        assert!(backend.validate_entire_workspace(false).await);
        assert!(backend.state.last_scan_fingerprint.lock().is_some());
        let gate = HoldGate::new(HoldPoint::ScanAfterVanilla);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let scan_backend = clone_backend(&backend);
        let scan = tokio::spawn(async move {
            scan_backend
                .validate_entire_workspace_tracked(false, None)
                .await
        });
        wait_arrived(&gate, HoldPoint::ScanAfterVanilla).await;
        *backend.state.vanilla_loader_override.lock() =
            Some(crate::scan::test_capped_vanilla_loader);
        let command = backend.cache_vanilla_command(None).await;
        let fingerprint_during_failure = *backend.state.last_scan_fingerprint.lock();
        gate.release();
        let outcome = scan.await.expect("scan panicked");
        assert!(
            matches!(command.unwrap(), Some(serde_json::Value::String(message))
            if message.starts_with("Vanilla cache rebuild failed:"))
        );
        assert!(fingerprint_during_failure.is_none());
        assert_eq!(outcome, ScanOutcome::Cancelled);
        assert!(backend.state.last_scan_fingerprint.lock().is_none());
        assert!(!backend.state.vanilla_merged.load(Ordering::SeqCst));
        assert!(!backend.state.info_service.read().type_index.complete);
        assert!(backend.state.vanilla_state.lock().index.is_none());

        // Force a cold retry through the same loader rather than an older disk cache.
        std::fs::remove_dir_all(workspace.path().join("cache")).unwrap();
        std::fs::remove_file(resources.join("two.dds")).unwrap();
        assert!(
            backend
                .validate_entire_workspace_inner(true, None, DEFAULT_WORKSPACE_PUBLISH_THROTTLE)
                .await
        );
        assert!(backend.state.last_scan_fingerprint.lock().is_some());
        assert!(backend.state.vanilla_merged.load(Ordering::SeqCst));
        assert!(backend.state.info_service.read().type_index.complete);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stale_vanilla_publication_clears_the_quiet_scan_fingerprint() {
        let gate = HoldGate::new(HoldPoint::ScanAfterVanilla);
        let (backend, _workspace) = setup_workspace(Some(gate.clone()));
        let scan_backend = clone_backend(&backend);
        let scan = tokio::spawn(async move {
            scan_backend
                .validate_entire_workspace_tracked(false, None)
                .await
        });
        wait_arrived(&gate, HoldPoint::ScanAfterVanilla).await;
        {
            let mut vanilla = backend.state.vanilla_state.lock();
            vanilla.publication_revision = vanilla.publication_revision.wrapping_add(1);
        }
        gate.release();
        let outcome = scan.await.expect("scan panicked");
        assert_eq!(outcome, ScanOutcome::Cancelled);
        assert!(
            backend.state.last_scan_fingerprint.lock().is_none(),
            "a fenced abort must not leave a fingerprint a quiet scan can skip"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cold_vanilla_loader_failure_retries_quiet_scan() {
        let (backend, workspace) = setup_workspace(None);
        let vanilla = tempfile::tempdir().unwrap();
        let resources = vanilla.path().join("gfx");
        std::fs::create_dir_all(&resources).unwrap();
        std::fs::create_dir_all(vanilla.path().join("common/things")).unwrap();
        for name in ["one.dds", "two.dds"] {
            std::fs::write(resources.join(name), b"").unwrap();
        }
        {
            let mut config = backend.state.config.write();
            config.workspace_roots = vec![workspace.path().to_path_buf()];
            config.vanilla_dir = Some(vanilla.path().to_path_buf());
            config.cache_dir = Some(workspace.path().join("cache"));
        }
        *backend.state.vanilla_loader_override.lock() =
            Some(crate::scan::test_capped_vanilla_loader);
        assert!(
            backend
                .validate_entire_workspace_inner(false, None, DEFAULT_WORKSPACE_PUBLISH_THROTTLE)
                .await,
            "a cold loader failure must not abort the mod's own scan"
        );
        assert!(backend.state.last_scan_fingerprint.lock().is_none());
        assert!(backend.state.vanilla_state.lock().index.is_none());
        assert!(!backend.state.vanilla_merged.load(Ordering::SeqCst));
        assert!(!backend.state.info_service.read().type_index.complete);
        assert!(
            backend
                .validate_entire_workspace_inner(true, None, DEFAULT_WORKSPACE_PUBLISH_THROTTLE)
                .await,
            "the same cap still fails the base-game load while both resources exist"
        );
        assert!(
            backend.state.last_scan_fingerprint.lock().is_none(),
            "an incomplete pass must stay retryable"
        );
        std::fs::remove_file(resources.join("two.dds")).unwrap();
        assert!(
            backend
                .validate_entire_workspace_inner(true, None, DEFAULT_WORKSPACE_PUBLISH_THROTTLE)
                .await,
            "quiet scan must retry the cold loader"
        );
        assert!(backend.state.last_scan_fingerprint.lock().is_some());
        let info = backend.state.info_service.read();
        assert!(info.type_index.complete);
        assert!(info.type_index.file_index.contains("gfx/one.dds"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn file_index_budget_failure_retries_quiet_scan_after_resources_removed() {
        use cwtools_file_manager::file_manager::{
            FileError, FileKind, FileManagerConfig, ScanBudget,
        };
        use cwtools_info::vanilla_cache::{VanillaCacheAux, VanillaCacheData};

        let (backend, tmp) = setup_workspace(None);
        backend.state.config.write().workspace_roots = vec![tmp.path().to_path_buf()];
        let stage = || {
            backend.stage_vanilla_payload(VanillaCacheData {
                per_type: HashMap::new(),
                aux: VanillaCacheAux {
                    loc_keys: Vec::new(),
                    file_paths: vec!["gfx/vanilla_kept.dds".into()],
                    var_names: Vec::new(),
                    complex_enum_values: Vec::new(),
                    value_set_values: Vec::new(),
                    scripted_loc_names: Vec::new(),
                    scripted_gui_names: Vec::new(),
                },
            })
        };
        stage();
        assert!(backend.validate_entire_workspace(false).await);
        let prior = *backend.state.last_scan_fingerprint.lock();
        assert!(prior.is_some());

        // Resources are indexed for file references, but do not change the script fingerprint.
        let resources = tmp.path().join("gfx");
        std::fs::create_dir_all(&resources).unwrap();
        for name in ["one.dds", "two.dds"] {
            std::fs::write(resources.join(name), b"").unwrap();
        }
        stage();
        fn capped_file_index(
            root: &std::path::Path,
            parents: &[std::path::PathBuf],
            ignore_files: &[String],
            ignore_dirs: &[String],
            vanilla_paths: &[String],
            shadow: Option<&cwtools_file_manager::file_manager::LayerShadow>,
        ) -> Result<cwtools_info::FileIndex, FileError> {
            let config = FileManagerConfig {
                include_dirs: vec![".".into()],
                scan_budget: ScanBudget {
                    max_files: 4,
                    ..ScanBudget::default()
                },
                ..Default::default()
            };
            let report =
                cwtools_driver::discover_workspace(cwtools_driver::WorkspaceDiscoveryRequest {
                    roots: vec![root.to_path_buf()],
                    kinds: vec![FileKind::Script, FileKind::Localisation, FileKind::Resource],
                    config,
                    policy: cwtools_driver::DiscoveryPolicy::Workspace,
                })?;
            if let Some(failure) = report.failures.iter().find(|f| f.is_file_count_budget()) {
                return Err(FileError::FileCountBudget(failure.path.clone()));
            }
            cwtools_driver::build_file_index_with_vanilla_shadow(
                root,
                parents,
                ignore_files,
                ignore_dirs,
                cwtools_driver::VanillaFiles::Cached(
                    cwtools_game::constants::Game::Hoi4,
                    Cow::Borrowed(vanilla_paths),
                ),
                false,
                shadow,
            )
        }
        *backend.state.file_index_builder_override.lock() = Some(capped_file_index);
        let completed = backend
            .validate_entire_workspace_inner(false, None, DEFAULT_WORKSPACE_PUBLISH_THROTTLE)
            .await;
        assert!(
            completed,
            "an incomplete auxiliary walk must not abort the scan"
        );
        assert!(backend.state.last_scan_fingerprint.lock().is_none());
        assert!(!backend.state.info_service.read().type_index.complete);
        assert!(
            backend.state.vanilla_state.lock().index.is_some(),
            "retain the staged payload"
        );

        // The same cap still fails on a quiet retry until the resource files are removed.
        assert!(
            backend
                .validate_entire_workspace_inner(true, None, DEFAULT_WORKSPACE_PUBLISH_THROTTLE)
                .await
        );
        assert!(backend.state.last_scan_fingerprint.lock().is_none());
        std::fs::remove_dir_all(resources).unwrap();
        assert!(
            backend
                .validate_entire_workspace_inner(true, None, DEFAULT_WORKSPACE_PUBLISH_THROTTLE)
                .await
        );
        let info = backend.state.info_service.read();
        assert!(info.type_index.complete, "quiet scan must retry the merge");
        assert!(info.type_index.file_index.contains("gfx/vanilla_kept.dds"));
        drop(info);
        assert_eq!(*backend.state.last_scan_fingerprint.lock(), prior);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_first_scan_preserves_state_and_leaves_background_reindex_free_to_retry() {
        let (backend, tmp) = setup_workspace(None);
        let uri = Url::from_file_path(tmp.path().join("missing")).unwrap();
        {
            let mut config = backend.state.config.write();
            config.workspace_uri = Some(uri.as_str().into());
            config.workspace_prefix = Some(crate::paths::workspace_prefix_of(uri.as_str()));
        }
        assert!(!backend.should_run_background_pass(0));
        assert!(!backend.validate_entire_workspace(false).await);
        assert_stores_unchanged(&backend);
        assert!(
            backend.should_run_background_pass(0),
            "a failed first scan must not block the background reindex that retries it"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn missing_parent_mod_does_not_abort_the_scan() {
        let (backend, tmp) = setup_workspace(None);
        backend.state.config.write().parent_roots = vec![tmp.path().join("missing")];
        assert!(
            backend.validate_entire_workspace(false).await,
            "the mod's own files are still scanned"
        );
        assert!(
            backend.state.last_scan_fingerprint.lock().is_none(),
            "a scan that skipped a parent layer must stay retryable"
        );
        assert!(backend.should_run_background_pass(0));
    }

    async fn wait_arrived(gate: &HoldGate, point: HoldPoint) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            if gate.has_arrived() {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "pass 2 never reached {point:?}"
            );
            tokio::task::yield_now().await;
        }
    }

    async fn run_cancelled_at(point: HoldPoint) {
        let gate = HoldGate::new(point);
        let cancel = Arc::new(AtomicBool::new(false));
        let (backend, _tmp) = setup_workspace(Some(gate.clone()));
        let scan_backend = clone_backend(&backend);
        let scan_cancel = cancel.clone();
        let handle = tokio::spawn(async move {
            let progress = CommandProgress::for_tests(scan_backend.state.clone(), scan_cancel);
            scan_backend
                .validate_entire_workspace_tracked(false, Some(&progress))
                .await
        });
        wait_arrived(&gate, point).await;
        cancel.store(true, Ordering::Relaxed);
        gate.release();
        let outcome = handle.await.expect("scan panicked");
        assert_eq!(outcome, ScanOutcome::Cancelled);
        assert_stores_unchanged(&backend);
    }

    async fn assert_pass2_allows_write(
        lock_name: &str,
        point: HoldPoint,
        write: impl FnOnce(&DocumentState) + Send + 'static,
    ) -> Backend {
        let gate = HoldGate::new(point);
        let (backend, _tmp) = setup_workspace(Some(gate.clone()));
        let scan_backend = clone_backend(&backend);
        let handle = tokio::spawn(async move {
            let progress = CommandProgress::for_tests(
                scan_backend.state.clone(),
                Arc::new(AtomicBool::new(false)),
            );
            scan_backend
                .validate_entire_workspace_inner(
                    false,
                    Some(&progress),
                    DEFAULT_WORKSPACE_PUBLISH_THROTTLE,
                )
                .await
        });
        wait_arrived(&gate, point).await;

        let state = backend.state.clone();
        let mut writer = tokio::task::spawn_blocking(move || write(&state));
        let acquired = tokio::time::timeout(std::time::Duration::from_secs(5), &mut writer).await;
        let acquired_before_release = acquired.is_ok();
        gate.release();
        let writer_result = match acquired {
            Ok(result) => result,
            Err(_) => writer.await,
        };
        let scan_result = match handle.await {
            Ok(result) => result,
            Err(error) => panic!("scan panicked: {error}"),
        };

        if let Err(error) = writer_result {
            panic!("writer panicked: {error}");
        }
        assert!(scan_result, "scan must complete");
        assert!(
            acquired_before_release,
            "pass 2 blocked concurrent {lock_name}.write()"
        );
        backend
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_pass2_snapshot_preserves_concurrent_info_service_mutation() {
        let backend = assert_pass2_allows_write("info_service", HoldPoint::Pass2Before, |state| {
            let mut info = state.info_service.write();
            Arc::make_mut(&mut info.type_index)
                .file_index
                .insert("concurrent.txt");
        })
        .await;

        assert!(
            backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("concurrent.txt"),
            "pass 2 must not discard the live copy-on-write mutation"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_pass2_snapshot_allows_loc_index_write() {
        assert_pass2_allows_write("loc_index", HoldPoint::Pass2Before, |state| {
            drop(state.loc_index.write());
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_pass2_type_uses_merge_allows_type_uses_write() {
        assert_pass2_allows_write("type_uses", HoldPoint::TypeUsesMerge, |state| {
            drop(state.type_uses.write());
        })
        .await;
    }

    fn spawn_scan(backend: &Backend) -> tokio::task::JoinHandle<bool> {
        let scan_backend = clone_backend(backend);
        tokio::spawn(async move {
            let progress = CommandProgress::for_tests(
                scan_backend.state.clone(),
                Arc::new(AtomicBool::new(false)),
            );
            scan_backend
                .validate_entire_workspace_inner(
                    false,
                    Some(&progress),
                    DEFAULT_WORKSPACE_PUBLISH_THROTTLE,
                )
                .await
        })
    }

    fn index_edited_thing(backend: &Backend, tmp: &tempfile::TempDir) {
        let uri = Url::from_file_path(tmp.path().join("common/things/edited.txt"))
            .unwrap()
            .to_string();
        let parsed = cwtools_parser::parser::parse_string(
            "thing_edited = { }\n",
            &backend.state.string_table,
        );
        backend.index_parsed_file(&uri, &parsed, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_pass2_releases_type_index_snapshot_before_publishing() {
        let gate = HoldGate::new(HoldPoint::Pass2SnapshotDropped);
        let (backend, tmp) = setup_workspace(Some(gate.clone()));
        let scan = spawn_scan(&backend);
        wait_arrived(&gate, HoldPoint::Pass2SnapshotDropped).await;

        let holders = Arc::strong_count(&backend.state.info_service.read().type_index);
        let before = Arc::as_ptr(&backend.state.info_service.read().type_index);
        index_edited_thing(&backend, &tmp);
        let after = Arc::as_ptr(&backend.state.info_service.read().type_index);
        gate.release();
        assert!(scan.await.expect("scan panicked"), "scan must complete");

        assert_eq!(holders, 1, "the scan kept its type index snapshot");
        assert_eq!(
            before, after,
            "an index write after pass 2 copied the index"
        );
        assert!(
            backend
                .state
                .info_service
                .read()
                .type_index
                .contains("thing", "thing_edited")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_pass2_edit_during_snapshot_window_reaches_final_index() {
        let gate = HoldGate::new(HoldPoint::Pass2Before);
        let (backend, tmp) = setup_workspace(Some(gate.clone()));
        let scan = spawn_scan(&backend);
        wait_arrived(&gate, HoldPoint::Pass2Before).await;

        index_edited_thing(&backend, &tmp);
        gate.release();
        assert!(scan.await.expect("scan panicked"), "scan must complete");

        let info = backend.state.info_service.read();
        for name in ["thing_edited", "thing_0", "thing_1", "thing_2"] {
            assert!(info.type_index.contains("thing", name), "lost {name}");
        }
    }

    fn open_buffer(backend: &Backend, tmp: &tempfile::TempDir, name: &str, parsed: bool) -> String {
        let uri = Url::from_file_path(tmp.path().join(name))
            .unwrap()
            .to_string();
        let text = "thing_open = { }\n";
        let ast = parsed.then(|| {
            Arc::new(cwtools_parser::parser::parse_string(
                text,
                &backend.state.string_table,
            ))
        });
        let ast_version = ast.as_ref().map(|_| 0);
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                ParsedDoc {
                    version: 0,
                    text: Arc::from(text),
                    ast,
                    ast_version,
                    ast_source_bytes: text.len(),
                    loc_cache: None,
                },
            )
            .expect("open the buffer");
        uri
    }

    /// The scan is parked in the reparse of the retained buffer, which runs after the merge and
    /// before that buffer's uses are re-recorded, so the seed is still what the scan published.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_pass2_seeds_merged_type_uses_with_the_stores_union() {
        let gate = HoldGate::new(HoldPoint::ValidatePrepared);
        let (backend, tmp) = setup_workspace(Some(gate.clone()));
        let retained_uri = open_buffer(&backend, &tmp, "retained_buffer.txt", false);
        let fresh_uri = open_buffer(&backend, &tmp, "fresh_buffer.txt", true);
        let mut retained = UsedInstances::default();
        retained.mark("thing", "retained_only");
        backend
            .state
            .type_uses
            .write()
            .insert(retained_uri.clone(), retained);
        let scan_backend = clone_backend(&backend);
        let scan = tokio::spawn(async move {
            let progress = CommandProgress::for_tests(
                scan_backend.state.clone(),
                Arc::new(AtomicBool::new(false)),
            );
            scan_backend
                .validate_entire_workspace_tracked(false, Some(&progress))
                .await
        });
        wait_arrived(&gate, HoldPoint::ValidatePrepared).await;

        let seeded = backend.state.type_uses_merged.lock().clone();
        let revision = backend.state.type_uses_revision.load(Ordering::Acquire);
        let (has_retained, has_fresh, union) = {
            let store = backend.state.type_uses.read();
            let mut union = UsedInstances::default();
            for uses in store.values() {
                union.merge_from(uses);
            }
            (
                store.contains_key(&retained_uri),
                store.contains_key(&fresh_uri),
                union,
            )
        };
        gate.release();
        assert_eq!(scan.await.expect("scan panicked"), ScanOutcome::Ran);

        let (seeded_revision, seeded) = seeded.expect("a finished pass must seed the merged uses");
        assert_eq!(
            seeded_revision, revision,
            "the seed must carry the revision the scan published"
        );
        assert!(has_retained && has_fresh, "both buffers must be recorded");
        assert_eq!(*seeded, union, "the seed must be the store's union");
        let names = seeded.changed_names(&UsedInstances::default());
        assert!(
            names.contains("retained_only"),
            "a retained open-buffer entry must stay in the merge"
        );
        assert!(
            !names.contains("sentinel_instance"),
            "an entry the pass dropped must not reach the merge"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_pass2_completed_scan_merges_type_uses() {
        let (backend, _tmp) = setup_workspace(None);
        let progress =
            CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
        let outcome = backend
            .validate_entire_workspace_tracked(false, Some(&progress))
            .await;
        assert_eq!(outcome, ScanOutcome::Ran);
        assert!(
            !backend.state.type_uses.read().contains_key(SENTINEL_URI),
            "a finished pass must merge type_uses and drop the sentinel"
        );
        assert!(
            backend.state.type_uses_revision.load(Ordering::Acquire) > SENTINEL_REV,
            "type_uses_revision must bump on a finished pass"
        );
        assert_ne!(
            *backend.state.last_scan_fingerprint.lock(),
            Some(SENTINEL_FP),
            "last_scan_fingerprint must update on a finished pass"
        );
        assert!(
            backend.state.last_scan_fingerprint.lock().is_some(),
            "finished pass must record a fingerprint"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_pass2_cancel_before_first_chunk_skips_merge() {
        run_cancelled_at(HoldPoint::Pass2Before).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_pass2_cancel_mid_chunk_skips_merge() {
        run_cancelled_at(HoldPoint::Pass2Mid).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_pass2_cancel_between_chunks_skips_merge() {
        run_cancelled_at(HoldPoint::Pass2After).await;
    }

    type Row = (usize, usize, u64, u32);
    type Inputs = (Vec<usize>, Vec<Option<usize>>, Vec<Option<u64>>, Vec<u32>);

    fn inputs(n: usize) -> Inputs {
        (
            (0..n).collect(),
            (0..n).map(|i| (i % 7 != 3).then_some(i * 2)).collect(),
            (0..n).map(|i| Some(i as u64 * 3)).collect(),
            (0..n).map(|i| i as u32 * 7).collect(),
        )
    }

    fn take(a: &usize, b: &Option<usize>, c: &Option<u64>, d: &u32) -> Option<Row> {
        Some((*a, (*b)?, (*c)?, *d))
    }

    fn sequential(a: &[usize], b: &[Option<usize>], c: &[Option<u64>], d: &[u32]) -> Vec<Row> {
        a.iter()
            .zip(b)
            .zip(c)
            .zip(d)
            .filter_map(|(((a, b), c), d)| take(a, b, c, d))
            .collect()
    }

    async fn walk(n: usize, chunk: usize) -> Option<Vec<Row>> {
        let (a, b, c, d) = inputs(n);
        chunked_par_filter_map(
            &a,
            &b,
            &c,
            &d,
            chunk,
            &CancelFlag::inert(),
            ChunkMapper {
                map: take,
                before_chunk: || {},
                after_chunk: || {},
            },
        )
        .await
    }

    const SIZES: [usize; 7] = [0, 1, 255, 256, 257, 300, 512];

    #[tokio::test(flavor = "multi_thread")]
    async fn chunked_walk_matches_unchunked_at_every_boundary() {
        for n in SIZES {
            let (a, b, c, d) = inputs(n);
            let expected = sequential(&a, &b, &c, &d);
            assert_eq!(
                walk(n, PASS2_CHUNK_SIZE).await,
                Some(expected.clone()),
                "chunked walk of {n} elements"
            );
            assert_eq!(
                walk(n, usize::MAX).await,
                Some(expected),
                "single-chunk walk of {n} elements"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn chunked_walk_is_independent_of_chunk_size() {
        let unchunked = walk(300, usize::MAX).await;
        for chunk in [1, 2, 7, 255, 256, 257, 299, 300, 301] {
            assert_eq!(
                walk(300, chunk).await,
                unchunked,
                "300 elements in chunks of {chunk}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancelled_walk_returns_none_not_a_partial_result() {
        let (a, b, c, d) = inputs(300);
        let cancelled = CancelFlag::cancelled_for_tests();
        let out = chunked_par_filter_map(
            &a,
            &b,
            &c,
            &d,
            PASS2_CHUNK_SIZE,
            &cancelled,
            ChunkMapper {
                map: take,
                before_chunk: || {},
                after_chunk: || {},
            },
        )
        .await;
        assert_eq!(out, None);
    }

    /// OS-side wait, so it never depends on a worker being free to poll it.
    fn wait_until(predicate: impl Fn() -> bool, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while !predicate() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        predicate()
    }

    const HOLD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
    const SIBLING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    /// Runs a chunked walk whose mapper parks at `Pass2Mid` until the test releases `gate`,
    /// so a Rayon region stays open while the test inspects the rest of the runtime (#1152).
    fn spawn_chunk_holder(
        rt: &tokio::runtime::Runtime,
        gate: Arc<HoldGate>,
    ) -> tokio::task::JoinHandle<Option<Vec<Row>>> {
        rt.spawn(async move {
            let (a, b, c, d) = inputs(4);
            chunked_par_filter_map(
                &a,
                &b,
                &c,
                &d,
                PASS2_CHUNK_SIZE,
                &CancelFlag::inert(),
                ChunkMapper {
                    map: move |_a: &usize, _b: &Option<usize>, _c: &Option<u64>, _d: &u32| {
                        gate.hold(HoldPoint::Pass2Mid);
                        None
                    },
                    before_chunk: || {},
                    after_chunk: || {},
                },
            )
            .await
        })
    }

    /// While a pass 2 chunk's mapping region is held, an unrelated task on the
    /// same runtime must still progress (#1152). Red before the fence.
    #[test]
    fn held_chunk_region_leaves_the_runtime_for_sibling_tasks() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let gate = HoldGate::new(HoldPoint::Pass2Mid);
        let chunk = spawn_chunk_holder(&rt, gate.clone());
        // The probe starts only once the region holds the only worker.
        let arrived = wait_until(|| gate.has_arrived(), HOLD_TIMEOUT);
        let probe_done = Arc::new(AtomicBool::new(false));
        let probe = {
            let done = probe_done.clone();
            rt.spawn(async move {
                done.store(true, Ordering::Relaxed);
            })
        };
        let progressed = wait_until(|| probe_done.load(Ordering::Relaxed), SIBLING_TIMEOUT);
        // Release before asserting so a failing run cannot wedge the runtime drop.
        gate.release();
        rt.block_on(async {
            probe.await.unwrap();
            assert_eq!(chunk.await.unwrap(), Some(Vec::new()));
        });
        rt.shutdown_timeout(SIBLING_TIMEOUT);
        assert!(
            arrived,
            "the chunk region must be held while the probe starts"
        );
        assert!(
            progressed,
            "sibling async work must progress while the chunked mapping region is held"
        );
    }

    /// While the open-uses mapper for the fixture's buffer is held by a real
    /// scan, an unrelated task on the same runtime must still progress
    /// (#1152). Red before the fence, green after it.
    #[test]
    fn held_open_uses_region_leaves_the_runtime_for_sibling_tasks() {
        // Needs more fixture files than PASS2_CHUNK_SIZE: the per-chunk yield_now puts the scan
        // back on the core-holding worker before the open-uses region.
        let gate = HoldGate::new(HoldPoint::OpenUses);
        let (backend, tmp) = setup_workspace(Some(gate.clone()));
        let open_uri = Url::from_file_path(tmp.path().join("open_buffer.txt"))
            .unwrap()
            .to_string();
        let text = "thing_open = { }\n";
        let ast = Arc::new(cwtools_parser::parser::parse_string(
            text,
            &backend.state.string_table,
        ));
        backend
            .state
            .documents
            .lock()
            .open(
                open_uri.clone(),
                ParsedDoc {
                    version: 0,
                    text: Arc::from(text),
                    ast: Some(ast),
                    ast_version: Some(0),
                    ast_source_bytes: text.len(),
                    loc_cache: None,
                },
            )
            .expect("open the buffer whose uses the scan must record");

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let scan_backend = clone_backend(&backend);
        let scan = rt.spawn(async move {
            let progress = CommandProgress::for_tests(
                scan_backend.state.clone(),
                Arc::new(AtomicBool::new(false)),
            );
            scan_backend
                .validate_entire_workspace_inner(
                    false,
                    Some(&progress),
                    DEFAULT_WORKSPACE_PUBLISH_THROTTLE,
                )
                .await
        });
        let arrived = wait_until(|| gate.has_arrived(), HOLD_TIMEOUT);
        // The probe starts only once the region holds the only worker.
        let probe_done = Arc::new(AtomicBool::new(false));
        let probe = {
            let done = probe_done.clone();
            rt.spawn(async move {
                done.store(true, Ordering::Relaxed);
            })
        };
        let progressed = wait_until(|| probe_done.load(Ordering::Relaxed), SIBLING_TIMEOUT);
        // Release before asserting so a failing run cannot wedge the runtime drop.
        gate.release();
        let completed = rt.block_on(async {
            let completed = scan.await.unwrap();
            probe.await.unwrap();
            completed
        });
        rt.shutdown_timeout(SIBLING_TIMEOUT);
        assert!(completed, "the scan must finish once the gate is released");
        assert!(
            backend.state.type_uses.read().contains_key(&open_uri),
            "the scan must merge the open buffer's uses"
        );
        assert!(
            arrived,
            "the open-uses mapper must be held while the probe starts"
        );
        assert!(
            progressed,
            "sibling async work must progress while the open-uses mapping region is held"
        );
    }

    fn setup_error_workspace(n: usize) -> (Backend, tempfile::TempDir) {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let things = tmp.path().join("common/things");
        std::fs::create_dir_all(&things).unwrap();
        for i in 0..n {
            std::fs::write(things.join(format!("{i}.txt")), "thing = {\n").unwrap();
        }
        let ws_uri = Url::from_file_path(tmp.path()).unwrap();
        let backend = test_backend();
        {
            let mut cfg = backend.state.config.write();
            cfg.workspace_uri = Some(ws_uri.as_str().into());
            cfg.workspace_prefix = Some(crate::paths::workspace_prefix_of(ws_uri.as_str()));
        }
        (backend, tmp)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_scan_summary_counts_errors_and_files() {
        let (backend, _tmp) = setup_error_workspace(3);
        let progress =
            CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
        let outcome = backend
            .validate_entire_workspace_tracked(false, Some(&progress))
            .await;
        assert_eq!(outcome, ScanOutcome::Ran);
        let summary_guard = backend.state.last_scan_summary.lock();
        let summary = summary_guard
            .as_ref()
            .expect("a completed scan must store a summary");
        assert_eq!(
            summary.total_files, 3,
            "summary must count all workspace files"
        );
        assert_eq!(
            summary.validated_files, 3,
            "validated files must equal the result set"
        );
        assert_eq!(
            summary.files_with_errors, 3,
            "every malformed file must carry an error"
        );
        assert!(
            summary.total_errors > 0,
            "summary must record positive error count"
        );
    }

    /// Seeds one path-cached `thing` file per `(key, size)`, scans under a 1 KiB
    /// byte budget, and returns the cache log line, the validated file count,
    /// and whether cache reconstruction interned each key.
    #[cfg(unix)]
    async fn scan_cached_things(files: &[(&str, usize)]) -> (String, usize, Vec<bool>) {
        use futures_util::stream::StreamExt;

        let (backend, socket) = test_backend_with_socket();
        *backend.state.workspace_scan_budget_override.lock() = Some(1024);
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let things = tmp.path().join("common/things");
        std::fs::create_dir_all(&things).unwrap();
        let workspace_uri = Url::from_file_path(tmp.path()).unwrap();
        {
            let mut config = backend.state.config.write();
            config.workspace_uri = Some(workspace_uri.as_str().into());
            config.workspace_prefix =
                Some(crate::paths::workspace_prefix_of(workspace_uri.as_str()));
        }
        let mut ruleset = RuleSet::new();
        ruleset.types.push(TypeDefinition {
            name: "thing".to_string(),
            name_field: None,
            path_options: PathOptions {
                paths: vec!["common/things".to_string()],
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
            should_be_referenced: true,
            localisation: Vec::new(),
            graph_related_types: Vec::new(),
            modifiers: Vec::new(),
        });
        ruleset.reindex();
        backend.state.rules.write().ruleset = Some(Arc::new(ruleset));

        let mut cached_files = Vec::new();
        for &(key, size) in files {
            let mut text = format!("{key} = {{ }}\n#");
            text.push_str(&"x".repeat(size - text.len()));
            let path = things.join(format!("{key}.txt"));
            std::fs::write(&path, &text).unwrap();
            cached_files.push((path, text));
        }

        let cache_dir = tmp.path().join("cache");
        let language = {
            let mut config = backend.state.config.write();
            config.cache_dir = Some(cache_dir.clone());
            config.language.clone()
        };
        let fingerprint = workspace_cache::settings_fingerprint(&language, tmp.path());
        workspace_cache::validate_or_clear(&cache_dir, fingerprint).unwrap();
        let seed_table = cwtools_string_table::string_table::StringTable::new();
        for (path, text) in &cached_files {
            let source_key = workspace_cache::source_cache_key(path).unwrap();
            let parsed = parse_string_without_comments(text, &seed_table);
            let source = workspace_cache::SourceMeta::new(text, Default::default());
            workspace_cache::store_path(
                &cache_dir,
                fingerprint,
                path,
                &source_key,
                &parsed,
                &source,
                &seed_table,
            );
        }

        let (logged_tx, logged_rx) = tokio::sync::oneshot::channel();
        let collector = tokio::spawn(async move {
            let mut socket = socket;
            while let Some(request) = socket.next().await {
                if request.method() != "window/logMessage" {
                    continue;
                }
                let Some(message) = request
                    .params()
                    .and_then(|params| params["message"].as_str())
                else {
                    continue;
                };
                if message.starts_with("Indexing pass:") {
                    let _ = logged_tx.send(message.to_string());
                    break;
                }
            }
        });
        let progress =
            CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
        assert_eq!(
            backend
                .validate_entire_workspace_tracked(false, Some(&progress))
                .await,
            ScanOutcome::Ran
        );
        let log = tokio::time::timeout(std::time::Duration::from_secs(2), logged_rx)
            .await
            .expect("scan must log its cache outcome")
            .expect("cache log collector must receive the message");
        collector.await.expect("cache log collector must finish");

        let validated_files = backend
            .state
            .last_scan_summary
            .lock()
            .as_ref()
            .expect("completed scan must record a summary")
            .validated_files;
        let interned = files
            .iter()
            .map(|(key, _)| {
                let count = backend.state.string_table.len();
                backend.state.string_table.intern(key);
                backend.state.string_table.len() == count
            })
            .collect();
        (log, validated_files, interned)
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn cached_workspace_files_consume_the_scan_byte_budget() {
        // The first two fill the 1 KiB budget exactly; the third never fits.
        let (log, validated_files, interned) = scan_cached_things(&[
            ("cached_unique_small_a", 400),
            ("cached_unique_small_b", 624),
            ("cached_unique_rejected", 1025),
        ])
        .await;
        assert_eq!(log, "Indexing pass: 2 cache hits, 0 misses");
        assert_eq!(validated_files, 2);
        assert_eq!(
            interned,
            [true, true, false],
            "the over-budget file must be rejected before cache reconstruction interns its key"
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn individually_in_budget_cached_files_cannot_exceed_scan_byte_budget() {
        // Each file fits the 1 KiB budget and any two land exactly on it, so
        // the third is refused whichever order the parallel scan takes.
        let (log, validated_files, interned) = scan_cached_things(&[
            ("cumulative_unique_a", 512),
            ("cumulative_unique_b", 512),
            ("cumulative_unique_c", 512),
        ])
        .await;
        assert_eq!(log, "Indexing pass: 2 cache hits, 0 misses");
        assert_eq!(validated_files, 2);
        assert_eq!(
            interned.iter().filter(|&&hit| hit).count(),
            2,
            "the rejected cache entry must not be reconstructed and intern its key"
        );
    }

    /// Runs a full scan and returns the reported diagnostic total, the number of
    /// files validated, and how many source files the scan opened for reading.
    async fn scan_counting_source_reads(backend: &Backend) -> (usize, usize, usize) {
        let progress =
            CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
        let outcome = backend
            .validate_entire_workspace_tracked(false, Some(&progress))
            .await;
        assert_eq!(outcome, ScanOutcome::Ran);
        let summary = backend.state.last_scan_summary.lock();
        let summary = summary.as_ref().expect("a completed scan stores a summary");
        let reported = summary.total_errors
            + summary.total_warnings
            + summary.total_infos
            + summary.total_hints;
        let reads = backend.state.scan_source_reads.load(Ordering::Relaxed);
        (reported, summary.validated_files, reads)
    }

    #[test]
    fn inline_registry_shares_current_tree_but_reloads_changed_files() {
        if !workspace_cache::PATH_METADATA_CACHE_SUPPORTED {
            return; // Other platforms intentionally use the content-safe fallback.
        }
        let (backend, tmp) = setup_workspace(None);
        let dir = tmp.path().join("common/inline_scripts");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("reuse.txt");
        std::fs::write(&path, "first = { }\n").unwrap();
        let file = ScannedFile {
            uri: path_to_uri(&path),
            path: path.clone(),
            parent_logical_path: Some("common/inline_scripts/reuse.txt".into()),
        };
        let key = workspace_cache::source_cache_key(&path).unwrap();
        let tree = Arc::new(parse_string_without_comments(
            "first = { }\n",
            &backend.state.string_table,
        ));
        let files = vec![file];
        let indexed = vec![Some(Arc::clone(&tree))];
        let keys = vec![Some(key)];
        let hashes = vec![Some(workspace_cache::content_hash("first = { }\n"))];
        let before = backend.state.scan_source_reads.load(Ordering::Relaxed);
        let registry = backend.rebuild_inline_scripts(&files, &indexed, &keys, &hashes, None);
        assert_eq!(registry.len(), 1);
        assert_eq!(
            Arc::strong_count(&tree),
            3,
            "registry holds the indexed tree"
        );
        assert_eq!(
            backend.state.scan_source_reads.load(Ordering::Relaxed),
            before
        );
        drop(registry);

        // Platforms without trustworthy metadata must read for a content hash,
        // but can still reuse the indexed tree without a second parse or decode.
        let registry = backend.rebuild_inline_scripts(&files, &indexed, &[None], &hashes, None);
        assert_eq!(Arc::strong_count(&tree), 3);
        assert_eq!(
            backend.state.scan_source_reads.load(Ordering::Relaxed),
            before + 1
        );
        drop(registry);

        std::fs::write(&path, "different_key = { yes = yes }\n").unwrap();
        let registry = backend.rebuild_inline_scripts(&files, &indexed, &keys, &hashes, None);
        assert_eq!(registry.len(), 1);
        assert_eq!(
            Arc::strong_count(&tree),
            2,
            "stale indexed tree was not reused"
        );
        assert_eq!(
            backend.state.scan_source_reads.load(Ordering::Relaxed),
            before + 2
        );
        drop(registry);

        // Even a still-current indexed tree must not override a live editor buffer.
        let current_key = workspace_cache::source_cache_key(&path).unwrap();
        crate::testing::open_document(&backend, &files[0].uri, "open_buffer = { }\n");
        let registry =
            backend.rebuild_inline_scripts(&files, &indexed, &[Some(current_key)], &hashes, None);
        assert_eq!(registry.len(), 1);
        assert_eq!(
            Arc::strong_count(&tree),
            2,
            "open buffer wins over indexed tree"
        );
        assert_eq!(
            backend.state.scan_source_reads.load(Ordering::Relaxed),
            before + 2
        );
    }

    /// A ruleset whose `user` blocks take one `known` leaf, so an inline body's own key
    /// reports at the call site and a body that is gone reports CW274 there (#1239).
    fn inline_caller_ruleset() -> RuleSet {
        let table = cwtools_string_table::string_table::StringTable::new();
        cwtools_rules::rules_converter::ast_to_ruleset(
            &cwtools_parser::parser::parse_string(
                r#"
types = {
    type[user] = { path = "game/common/users" }
}
user = {
    known = int
}
"#,
                &table,
            ),
            &table,
        )
    }

    const INLINE_CALLER: &str = "u = { inline_script = { script = bonus } }\n";

    fn write_inline_body(tmp: &tempfile::TempDir, text: &str) -> String {
        let scripts = tmp.path().join("common/inline_scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        let body = scripts.join("bonus.txt");
        std::fs::write(&body, text).unwrap();
        Url::from_file_path(&body).unwrap().to_string()
    }

    fn write_inline_caller(tmp: &tempfile::TempDir) -> String {
        let caller = tmp.path().join("common/users/u.txt");
        std::fs::create_dir_all(caller.parent().unwrap()).unwrap();
        std::fs::write(&caller, INLINE_CALLER).unwrap();
        Url::from_file_path(&caller).unwrap().to_string()
    }

    /// The caller's diagnostics as an editor validate of it returns them, with no edit
    /// or rescan in between.
    async fn validate_inline_caller(backend: &Backend, caller_uri: &str) -> Vec<Diagnostic> {
        backend
            .parse_and_validate(
                caller_uri,
                INLINE_CALLER,
                crate::ValidateTrigger::DidChange,
                None,
            )
            .await
            .0
    }

    /// Whether `diagnostics` name `key` from a `common/inline_scripts/bonus.txt` body,
    /// the attribution `expand_inline_script_call` gives the body's own errors.
    fn named_inline_body(diagnostics: &[Diagnostic], key: &str) -> bool {
        diagnostics.iter().any(|diagnostic| {
            diagnostic.message.contains(&format!("'{key}'"))
                && diagnostic
                    .message
                    .contains("common/inline_scripts/bonus.txt")
        })
    }

    /// A buffer refreshed while the scan builds its registry snapshot must win over that
    /// snapshot at the install: the next caller validate sees the new body with no
    /// further edit or rescan (#1239).
    #[tokio::test(flavor = "multi_thread")]
    async fn scan_install_replays_an_inline_script_refreshed_in_its_snapshot_window() {
        let gate = HoldGate::new(HoldPoint::Pass2SnapshotDropped);
        let (backend, tmp) = setup_workspace(Some(gate.clone()));
        backend.state.rules.write().ruleset = Some(Arc::new(inline_caller_ruleset()));
        let body_uri = write_inline_body(&tmp, "stale_key = { }\n");
        let caller_uri = write_inline_caller(&tmp);
        crate::testing::open_document(&backend, &body_uri, "stale_key = { }\n");
        backend.state.documents.lock().set_ast(
            &body_uri,
            1,
            Arc::new(cwtools_parser::parser::parse_string(
                "stale_key = { }\n",
                &backend.state.string_table,
            )),
        );

        let scan = spawn_scan(&backend);
        wait_arrived(&gate, HoldPoint::Pass2SnapshotDropped).await;

        // The edit lands after the snapshot build, applied the way did_change applies
        // it: new text with its memoized AST, then the validation that registers it.
        {
            let mut docs = backend.state.documents.lock();
            docs.change(&body_uri, 2, Arc::from("edited_key = { }\n"))
                .unwrap();
            docs.set_ast(
                &body_uri,
                2,
                Arc::new(cwtools_parser::parser::parse_string(
                    "edited_key = { }\n",
                    &backend.state.string_table,
                )),
            );
        }
        assert_eq!(
            backend.refresh_inline_script(&body_uri, "edited_key = { }\n"),
            Some("bonus".to_string())
        );

        gate.release();
        assert!(scan.await.expect("scan panicked"), "scan must complete");

        let diagnostics = validate_inline_caller(&backend, &caller_uri).await;
        assert!(
            named_inline_body(&diagnostics, "edited_key"),
            "the refreshed body must win over the scan snapshot: {diagnostics:?}"
        );
    }

    /// A watched delete in the same window must survive the install too, or the caller
    /// keeps expanding a body that no longer exists (#1239).
    #[tokio::test(flavor = "multi_thread")]
    async fn scan_install_replays_an_inline_script_deleted_in_its_snapshot_window() {
        let gate = HoldGate::new(HoldPoint::Pass2SnapshotDropped);
        let (backend, tmp) = setup_workspace(Some(gate.clone()));
        backend.state.rules.write().ruleset = Some(Arc::new(inline_caller_ruleset()));
        let body_uri = write_inline_body(&tmp, "stale_key = { }\n");
        let caller_uri = write_inline_caller(&tmp);
        assert_eq!(
            backend.refresh_inline_script(&body_uri, "stale_key = { }\n"),
            Some("bonus".to_string())
        );

        let scan = spawn_scan(&backend);
        wait_arrived(&gate, HoldPoint::Pass2SnapshotDropped).await;
        assert_eq!(
            backend.remove_inline_script(&body_uri),
            Some("bonus".to_string())
        );
        gate.release();
        assert!(scan.await.expect("scan panicked"), "scan must complete");

        let diagnostics = validate_inline_caller(&backend, &caller_uri).await;
        assert!(
            diagnostics
                .iter()
                .any(|d| d.code == Some(NumberOrString::String("CW274".to_string()))),
            "the deletion must survive the scan install: {diagnostics:?}"
        );
    }

    /// The wholesale rebuild is still the only thing that drops a script deleted outside
    /// any watched event, and the install must keep that drop (#259, #1239).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_scan_drops_an_inline_script_deleted_without_a_watched_event() {
        let (backend, tmp) = setup_workspace(None);
        backend.state.rules.write().ruleset = Some(Arc::new(inline_caller_ruleset()));
        write_inline_body(&tmp, "body_key = { }\n");
        let caller_uri = write_inline_caller(&tmp);

        assert!(backend.validate_entire_workspace(false).await);
        let before = validate_inline_caller(&backend, &caller_uri).await;
        assert!(
            named_inline_body(&before, "body_key"),
            "the body expands while it exists: {before:?}"
        );

        std::fs::remove_file(tmp.path().join("common/inline_scripts/bonus.txt")).unwrap();
        assert!(backend.validate_entire_workspace(false).await);
        let diagnostics = validate_inline_caller(&backend, &caller_uri).await;
        assert!(
            diagnostics
                .iter()
                .any(|d| d.code == Some(NumberOrString::String("CW274".to_string()))),
            "a rebuild must drop the deleted body: {diagnostics:?}"
        );
    }

    /// Parent-mod bodies enter the registry under their own logical path, and the
    /// install must keep layering them into workspace callers (#786, #1239).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_scan_keeps_parent_mod_inline_scripts_for_workspace_callers() {
        let (backend, tmp) = setup_workspace(None);
        backend.state.rules.write().ruleset = Some(Arc::new(inline_caller_ruleset()));
        let parent = tempfile::TempDir::new().unwrap();
        let parent_scripts = parent.path().join("common/inline_scripts");
        std::fs::create_dir_all(&parent_scripts).unwrap();
        std::fs::write(parent_scripts.join("bonus.txt"), "parent_key = { }\n").unwrap();
        backend.state.config.write().parent_roots = vec![parent.path().to_path_buf()];
        let caller_uri = write_inline_caller(&tmp);

        assert!(backend.validate_entire_workspace(false).await);
        let diagnostics = validate_inline_caller(&backend, &caller_uri).await;
        assert!(
            named_inline_body(&diagnostics, "parent_key"),
            "the parent body must expand at the workspace caller: {diagnostics:?}"
        );
    }

    /// Writes to one script under different path spellings replay in arrival order over
    /// a scan snapshot, so the newest write wins however it is spelled (#1239).
    #[tokio::test(flavor = "multi_thread")]
    async fn scan_install_replays_alias_spelled_inline_script_writes_in_arrival_order() {
        let gate = HoldGate::new(HoldPoint::Pass2SnapshotDropped);
        let (backend, tmp) = setup_workspace(Some(gate.clone()));
        backend.state.rules.write().ruleset = Some(Arc::new(inline_caller_ruleset()));
        let body_uri = write_inline_body(&tmp, "stale_key = { }\n");
        let caller_uri = write_inline_caller(&tmp);
        let alias_uri = body_uri.replace("/bonus.txt", "/Bonus.TXT");

        let scan = spawn_scan(&backend);
        wait_arrived(&gate, HoldPoint::Pass2SnapshotDropped).await;
        assert_eq!(
            backend.refresh_inline_script(&alias_uri, "alias_key = { }\n"),
            Some("bonus".to_string())
        );
        assert_eq!(
            backend.refresh_inline_script(&body_uri, "final_key = { }\n"),
            Some("bonus".to_string())
        );
        gate.release();
        assert!(scan.await.expect("scan panicked"), "scan must complete");

        let diagnostics = validate_inline_caller(&backend, &caller_uri).await;
        assert!(
            named_inline_body(&diagnostics, "final_key"),
            "the newest write must win: {diagnostics:?}"
        );
        assert!(
            !named_inline_body(&diagnostics, "alias_key"),
            "the older alias-spelled write must not replay last: {diagnostics:?}"
        );
    }

    /// A delete is just another write in the window and must win over an earlier
    /// alias-spelled refresh instead of being resurrected by it (#1239).
    #[tokio::test(flavor = "multi_thread")]
    async fn scan_install_replays_a_delete_after_an_alias_spelled_refresh() {
        let gate = HoldGate::new(HoldPoint::Pass2SnapshotDropped);
        let (backend, tmp) = setup_workspace(Some(gate.clone()));
        backend.state.rules.write().ruleset = Some(Arc::new(inline_caller_ruleset()));
        let body_uri = write_inline_body(&tmp, "stale_key = { }\n");
        let caller_uri = write_inline_caller(&tmp);
        let alias_uri = body_uri.replace("/bonus.txt", "/Bonus.TXT");

        let scan = spawn_scan(&backend);
        wait_arrived(&gate, HoldPoint::Pass2SnapshotDropped).await;
        assert_eq!(
            backend.refresh_inline_script(&alias_uri, "alias_key = { }\n"),
            Some("bonus".to_string())
        );
        assert_eq!(
            backend.remove_inline_script(&body_uri),
            Some("bonus".to_string())
        );
        gate.release();
        assert!(scan.await.expect("scan panicked"), "scan must complete");

        let diagnostics = validate_inline_caller(&backend, &caller_uri).await;
        assert!(
            diagnostics
                .iter()
                .any(|d| d.code == Some(NumberOrString::String("CW274".to_string()))),
            "the delete must win over the earlier alias-spelled write: {diagnostics:?}"
        );
        assert!(
            !named_inline_body(&diagnostics, "alias_key"),
            "the delete must not replay before the older write: {diagnostics:?}"
        );
    }

    /// Outside a scan's snapshot window no writes are retained: the live registry
    /// already holds them and the next snapshot reads the same state (#1239).
    #[tokio::test(flavor = "multi_thread")]
    async fn inline_script_writes_outside_a_scan_window_are_not_retained() {
        let (backend, tmp) = setup_workspace(None);
        backend.state.rules.write().ruleset = Some(Arc::new(inline_caller_ruleset()));
        let body_uri = write_inline_body(&tmp, "stale_key = { }\n");
        let caller_uri = write_inline_caller(&tmp);

        assert_eq!(
            backend.refresh_inline_script(&body_uri, "edited_key = { }\n"),
            Some("bonus".to_string())
        );
        assert_eq!(
            backend.remove_inline_script(&body_uri),
            Some("bonus".to_string())
        );
        assert_eq!(
            backend.state.inline_script_mutations.lock().captured_len(),
            0,
            "writes with no snapshot in flight must not be retained"
        );

        let diagnostics = validate_inline_caller(&backend, &caller_uri).await;
        assert!(
            diagnostics
                .iter()
                .any(|d| d.code == Some(NumberOrString::String("CW274".to_string()))),
            "the live registry keeps the last write with no scan: {diagnostics:?}"
        );
    }

    /// A scan that dies before its install clears its window instead of retaining the
    /// bodies, and the writes it saw stay in the live registry (#1239).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_scan_clears_its_inline_script_mutation_window() {
        let gate = HoldGate::new(HoldPoint::Pass2Mid);
        let (backend, tmp) = setup_workspace(Some(gate.clone()));
        backend.state.rules.write().ruleset = Some(Arc::new(inline_caller_ruleset()));
        let body_uri = write_inline_body(&tmp, "stale_key = { }\n");
        let caller_uri = write_inline_caller(&tmp);
        let cancel = Arc::new(AtomicBool::new(false));
        let scan_backend = clone_backend(&backend);
        let scan_cancel = cancel.clone();
        let scan = tokio::spawn(async move {
            let progress = CommandProgress::for_tests(scan_backend.state.clone(), scan_cancel);
            scan_backend
                .validate_entire_workspace_tracked(false, Some(&progress))
                .await
        });
        wait_arrived(&gate, HoldPoint::Pass2Mid).await;

        // The window spans pass 2, so this write is captured for an install that never
        // runs once the cancel lands.
        assert_eq!(
            backend.refresh_inline_script(&body_uri, "edited_key = { }\n"),
            Some("bonus".to_string())
        );
        assert_eq!(
            backend.state.inline_script_mutations.lock().captured_len(),
            1,
            "the open window captures the write"
        );
        cancel.store(true, Ordering::Relaxed);
        gate.release();
        assert_eq!(
            scan.await.expect("scan panicked"),
            ScanOutcome::Cancelled,
            "the cancelled pass must end before its install"
        );

        assert_eq!(
            backend.state.inline_script_mutations.lock().captured_len(),
            0,
            "a cancelled scan must clear its window"
        );
        let diagnostics = validate_inline_caller(&backend, &caller_uri).await;
        assert!(
            named_inline_body(&diagnostics, "edited_key"),
            "the captured write must stay in the live registry: {diagnostics:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_warm_start_opens_no_source_file() {
        let (cold, tmp) = setup_workspace(None);
        // One thing keeps its CW239 off with an inline directive, which a warm
        // start must restore from the cache because it never reads the file.
        std::fs::write(
            tmp.path().join("common/things/a.txt"),
            "thing_0 = { } # cwtools-ignore CW239\n",
        )
        .unwrap();
        let scripts = tmp.path().join("common/inline_scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("s.txt"), "s = { }\n").unwrap();
        cold.state.config.write().cache_dir = Some(tmp.path().join("cache"));

        let (cold_reported, cold_validated, cold_reads) = scan_counting_source_reads(&cold).await;
        assert_eq!(cold_validated, 4);
        assert_eq!(cold_reported, 2, "a.txt's CW239 is ignored inline");
        assert!(cold_reads >= 4, "a cold scan reads every file it parses");

        let warm = test_backend();
        {
            let cold_config = cold.state.config.read();
            let mut warm_config = warm.state.config.write();
            warm_config.workspace_uri = cold_config.workspace_uri.clone();
            warm_config.workspace_prefix = cold_config.workspace_prefix.clone();
            warm_config.cache_dir = cold_config.cache_dir.clone();
        }
        warm.state.rules.write().ruleset = cold.state.rules.read().ruleset.clone();

        let (warm_reported, warm_validated, warm_reads) = scan_counting_source_reads(&warm).await;
        assert_eq!(warm_validated, cold_validated);
        assert_eq!(warm_reported, cold_reported);
        assert_eq!(warm.state.inline_scripts.read().len(), 1);
        // Windows has no metadata key, so there every start reads each file.
        let expected_reads = if workspace_cache::PATH_METADATA_CACHE_SUPPORTED {
            0
        } else {
            cold_reads
        };
        assert_eq!(warm_reads, expected_reads);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_scan_summary_leaves_out_ignored_codes() {
        let (backend, _tmp) = setup_workspace(None);
        let reported = |backend: &Backend| {
            let summary = backend.state.last_scan_summary.lock();
            let summary = summary.as_ref().expect("a completed scan stores a summary");
            summary.total_errors
                + summary.total_warnings
                + summary.total_infos
                + summary.total_hints
        };
        let progress =
            CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
        let outcome = backend
            .validate_entire_workspace_tracked(false, Some(&progress))
            .await;
        assert_eq!(outcome, ScanOutcome::Ran);
        assert!(
            reported(&backend) > 0,
            "the unreferenced things must be counted as CW239"
        );

        backend.state.config.write().ignored_error_codes = vec!["cw239".to_string()];
        let progress =
            CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
        let outcome = backend
            .validate_entire_workspace_tracked(false, Some(&progress))
            .await;
        assert_eq!(outcome, ScanOutcome::Ran);
        assert_eq!(
            reported(&backend),
            0,
            "a code the user ignores never reaches Problems, so the summary must not count it"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_collected_before_a_rules_reload_is_indexed_against_the_new_rules() {
        let (backend, tmp) = setup_workspace(None);
        let path = tmp.path().join("common/things/a.txt");
        let file = ScannedFile {
            uri: path_to_uri(&path),
            path,
            parent_logical_path: None,
        };
        let prefix = backend.state.config.read().workspace_prefix.clone();
        let table = &backend.state.string_table;
        let parsed = parse_string_without_comments("thing_0 = { }\n", table);

        let stale = backend
            .index_collector()
            .expect("the setup loads rules")
            .collect(&file.uri, &parsed, "common/things/a.txt", table);
        let mut reloaded = RuleSet::new();
        let mut renamed = backend
            .state
            .rules
            .read()
            .ruleset
            .as_ref()
            .expect("the setup loads rules")
            .types[0]
            .clone();
        renamed.name = "other_thing".to_string();
        reloaded.types.push(renamed);
        reloaded.reindex();
        backend.set_ruleset(reloaded);

        backend.merge_scanned_file(&file, &prefix, &parsed, Some(stale));

        let info = backend.state.info_service.read();
        assert!(info.type_index.contains("other_thing", "thing_0"));
        assert!(
            !info.type_index.contains("thing", "thing_0"),
            "the entry collected under the old rules must not be merged"
        );
    }

    /// #1671: the scan's final rebuild refreshes open reference sites from the unsaved AST, not disk.
    #[tokio::test(flavor = "multi_thread")]
    async fn post_scan_refresh_reclassifies_open_reference_sites_from_unsaved_content() {
        use cwtools_parser::parser::parse_string;

        use crate::navigation::test_rules::type_ref_ruleset;
        use crate::testing::open_document;

        const DISK_TEXT: &str = "use_type = { base = \"my_instance\" }\n";
        const UNSAVED_TEXT: &str = "use_type = { base = \"unsaved_instance\" }\n";

        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let events = tmp.path().join("events");
        std::fs::create_dir_all(&events).unwrap();
        std::fs::write(events.join("use.txt"), DISK_TEXT).unwrap();
        let ws_uri = Url::from_file_path(tmp.path()).unwrap();
        let backend = test_backend();
        {
            let mut cfg = backend.state.config.write();
            cfg.workspace_uri = Some(ws_uri.as_str().into());
            cfg.workspace_prefix = Some(crate::paths::workspace_prefix_of(ws_uri.as_str()));
        }
        backend.state.rules.write().ruleset = Some(Arc::new(type_ref_ruleset()));

        // The index holds the disk classification before the buffer opens, so a
        // refresh from the index rather than the AST would report my_instance.
        let use_uri = path_to_uri(&events.join("use.txt"));
        let disk_ast = parse_string(DISK_TEXT, &backend.state.string_table);
        backend.index_parsed_file(&use_uri, &disk_ast, None);
        let disk_sites = backend
            .state
            .info_service
            .read()
            .file_reference_sites(&use_uri);
        assert!(disk_sites.iter().any(|site| site.name == "my_instance"));

        open_document(&backend, &use_uri, UNSAVED_TEXT);
        let unsaved = Arc::new(parse_string(UNSAVED_TEXT, &backend.state.string_table));
        assert!(backend.state.documents.lock().set_ast_with_use_sites(
            &use_uri,
            1,
            unsaved,
            Vec::new()
        ));
        assert!(
            backend
                .state
                .documents
                .lock()
                .reference_sites("my_type", "unsaved_instance")
                .is_empty(),
            "the buffer starts with no recorded sites"
        );

        assert!(backend.validate_entire_workspace(false).await);

        let docs = backend.state.documents.lock();
        assert_eq!(
            docs.reference_sites("my_type", "unsaved_instance").len(),
            1,
            "the scan must refresh open reference sites from the unsaved AST"
        );
        assert!(
            docs.reference_sites("my_type", "my_instance").is_empty(),
            "the refresh must not fall back to the on-disk index"
        );
    }

    /// A buffer opened after the scan listed the open files is merged from disk. Its unsaved
    /// alias-key sites must be indexed again, or a new name they use reclassifies nothing (#1674).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_buffer_opened_during_a_scan_keeps_its_unsaved_alias_key_sites() {
        use cwtools_parser::parser::parse_string;
        use cwtools_rules::rules_types::{NewField, Options, RuleType, ValueType};

        use crate::navigation::test_rules::type_ref_ruleset;
        use crate::testing::open_document;

        const UNSAVED_TEXT: &str = "use_type = { use_late_instance_ref = yes }\n";

        let gate = HoldGate::new(HoldPoint::ScanBeforeMerge);
        let (backend, tmp) = setup_workspace(Some(gate.clone()));
        let events = tmp.path().join("events");
        std::fs::create_dir_all(&events).unwrap();
        std::fs::write(events.join("use.txt"), "use_type = { }\n").unwrap();
        let mut ruleset = type_ref_ruleset();
        ruleset.aliases.push((
            "effect:use_<my_type>_ref".into(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("yes".into()),
                    right: NewField::ValueField(ValueType::Bool),
                },
                Options::default(),
            ),
        ));
        ruleset.reindex();
        backend.set_ruleset(ruleset);

        let scanning = clone_backend(&backend);
        let scan = tokio::spawn(async move { scanning.validate_entire_workspace(false).await });
        while !gate.has_arrived() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        let use_uri = path_to_uri(&events.join("use.txt"));
        open_document(&backend, &use_uri, UNSAVED_TEXT);
        let unsaved = Arc::new(parse_string(UNSAVED_TEXT, &backend.state.string_table));
        let sites = backend.index_parsed_file(&use_uri, &unsaved, Some(1));
        assert!(
            backend
                .state
                .documents
                .lock()
                .set_ast_with_use_sites(&use_uri, 1, unsaved, sites)
        );
        gate.release();
        assert!(scan.await.unwrap());

        let definition = "my_type = { id = late_instance }\n";
        let parsed = parse_string(definition, &backend.state.string_table);
        backend.index_parsed_file(&path_to_uri(&events.join("def.txt")), &parsed, None);

        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .reference_sites("my_type", "late_instance")
                .len(),
            1,
            "the unsaved alias key names the instance that was just defined"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_workspace_diagnostics_disabled_clears_previous() {
        let (backend, _tmp) = setup_error_workspace(5);
        let progress =
            CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
        let outcome = backend
            .validate_entire_workspace_tracked(false, Some(&progress))
            .await;
        assert_eq!(outcome, ScanOutcome::Ran);
        assert_eq!(
            backend.state.published_workspace_uris.lock().len(),
            5,
            "closed files should be published when workspace-wide is on"
        );

        backend.state.config.write().workspace_wide_diagnostics = false;
        let progress2 =
            CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
        let outcome2 = backend
            .validate_entire_workspace_tracked(false, Some(&progress2))
            .await;
        assert_eq!(outcome2, ScanOutcome::Ran);
        assert!(
            backend.state.published_workspace_uris.lock().is_empty(),
            "disabled workspace-wide diagnostics must clear closed-file publishes"
        );
        {
            let summary_guard = backend.state.last_scan_summary.lock();
            let summary = summary_guard
                .as_ref()
                .expect("summary is still captured when publishing is disabled");
            assert!(
                summary.total_errors > 0,
                "summary must still count errors even when they are not published"
            );
        }

        backend.state.config.write().workspace_wide_diagnostics = true;
        let progress3 =
            CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
        let outcome3 = backend
            .validate_entire_workspace_tracked(false, Some(&progress3))
            .await;
        assert_eq!(outcome3, ScanOutcome::Ran);
        assert_eq!(
            backend.state.published_workspace_uris.lock().len(),
            5,
            "re-enabling workspace-wide diagnostics must republish closed files"
        );
    }

    /// #1070: closed files publish with no per-scan budget; none is held back.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_workspace_diagnostics_publishes_every_closed_file() {
        let (backend, _tmp) = setup_error_workspace(4);
        let progress =
            CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
        let outcome = backend
            .validate_entire_workspace_tracked(false, Some(&progress))
            .await;
        assert_eq!(outcome, ScanOutcome::Ran);
        let published = backend.state.published_workspace_uris.lock();
        assert_eq!(
            published.len(),
            4,
            "every closed file must be published, no file may be held back by a budget"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_missing_workspace_root_logs_error_to_client() {
        use futures_util::stream::StreamExt;

        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("no_such_workspace");
        let missing_uri = Url::from_file_path(&missing).unwrap();
        let (backend, socket) = test_backend_with_socket();
        {
            let mut cfg = backend.state.config.write();
            cfg.workspace_uri = Some(missing_uri.as_str().into());
            cfg.workspace_prefix = Some(crate::paths::workspace_prefix_of(missing_uri.as_str()));
        }

        let expected_root = missing.to_string_lossy().to_string();
        let expected_root_for_collector = expected_root.clone();
        let (found_tx, found_rx) = tokio::sync::oneshot::channel();
        let collector = tokio::spawn(async move {
            let mut socket = socket;
            let mut found_tx = Some(found_tx);
            while let Some(req) = socket.next().await {
                if req.method() != "window/logMessage" {
                    continue;
                }
                let Some(params) = req.params() else {
                    continue;
                };
                let Some(msg_type) = params["type"].as_i64() else {
                    continue;
                };
                let Some(msg) = params["message"].as_str() else {
                    continue;
                };
                if msg_type == 1
                    && msg.starts_with("error: discovery failed for")
                    && msg.contains(&expected_root_for_collector)
                    && let Some(tx) = found_tx.take()
                {
                    let _ = tx.send(msg.to_string());
                }
            }
        });

        let scan = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            backend.validate_entire_workspace(false),
        )
        .await
        .expect("missing-root workspace validation timed out");
        assert!(!scan);
        let msg = tokio::time::timeout(std::time::Duration::from_secs(2), found_rx)
            .await
            .expect("missing-root log message timed out")
            .expect("missing-root log collector stopped");
        assert!(
            msg.starts_with("error: discovery failed for"),
            "message must match CLI parity prefix, got: {msg}"
        );
        assert!(
            msg.contains(&expected_root),
            "message must name the missing root, got: {msg}"
        );
        collector.abort();
        let _ = collector.await;
    }

    /// #1146: a scan requested after `shutdown` does not start. With no workspace folder an
    /// ungated scan would finish at once and mark the index ready, so that flag stays false.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_scan_starts_after_shutdown() {
        let backend = test_backend();
        backend.state.shutdown.send_replace(true);

        let outcome = backend.validate_entire_workspace_tracked(false, None).await;

        assert_eq!(outcome, ScanOutcome::Cancelled);
        assert!(!backend.state.scan_in_progress.load(Ordering::SeqCst));
        assert!(!backend.state.index_ready.load(Ordering::Relaxed));
    }

    /// #221: the startup scan has no client token, and used to get an inert ticker that sat on
    /// "Validating workspace… 70%" for the whole of pass 2. Only a quiet pass may go unsampled.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_tokenless_phase_is_still_sampled() {
        let backend = test_backend();
        let ticker = start_phase(&backend, None, false, Phase::Validate, 4);
        ticker.tick();
        let summary = ticker
            .stop()
            .expect("a phase with no command token behind it must still be sampled");
        assert!(
            summary.contains(Phase::Validate.label()),
            "the phase summary must name its phase, got {summary}"
        );
    }

    /// #435: `enter_phase`'s `quiet` short-circuit used to drop phase reporting entirely,
    /// even when the scan carried a command `workDoneToken`. `quiet` must suppress only the
    /// server's own `loadingBar`/`$/progress` indicator, not a caller's own token.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_quiet_phase_with_a_token_still_reports_against_it() {
        let backend = test_backend();
        let progress = CommandProgress::begin(
            &backend,
            Some(ProgressToken::String("test/435".to_string())),
            "test",
            false,
        )
        .await;
        let mut ticker = PhaseTicker::inert();
        backend
            .enter_phase(&mut ticker, Some(&progress), true, Phase::Validate, 4)
            .await;
        assert!(
            progress.reports_sent() >= 1,
            "the phase boundary must reach the command token"
        );
        ticker.tick();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while progress.reports_sent() < 2 && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            progress.reports_sent() >= 2,
            "a sampler tick must reach the command token"
        );
        let summary = ticker
            .stop()
            .expect("a quiet phase carrying a command token must still be sampled");
        assert!(
            summary.contains(Phase::Validate.label()),
            "the phase summary must name its phase, got {summary}"
        );
        assert!(
            !backend.state.loading_bar_active.load(Ordering::SeqCst),
            "a quiet pass must never touch the server's own loadingBar indicator"
        );
        progress.finish(None).await;
    }

    /// The mirror case: a quiet pass with no token behind it stays fully
    /// silent, unchanged from before #435.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_quiet_phase_with_no_token_stays_inert() {
        let backend = test_backend();
        let mut ticker = PhaseTicker::inert();
        backend
            .enter_phase(&mut ticker, None, true, Phase::Validate, 4)
            .await;
        ticker.tick();
        assert!(
            ticker.stop().is_none(),
            "a quiet pass with no command token must get an inert ticker"
        );
        assert!(!backend.state.loading_bar_active.load(Ordering::SeqCst));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_running_phase_reports_a_heartbeat() {
        use futures_util::stream::StreamExt;

        let (backend, socket) = test_backend_with_socket();
        let (found_tx, found_rx) = tokio::sync::oneshot::channel();
        let collector = tokio::spawn(async move {
            let mut socket = socket;
            let mut found_tx = Some(found_tx);
            while let Some(req) = socket.next().await {
                if req.method() != "window/logMessage" {
                    continue;
                }
                let Some(params) = req.params() else { continue };
                let Some(msg) = params["message"].as_str() else {
                    continue;
                };
                if msg.starts_with("Scan phase still running:")
                    && let Some(tx) = found_tx.take()
                {
                    let _ = tx.send(msg.to_string());
                }
            }
        });

        let ticker = start_phase(&backend, None, false, Phase::Validate, 4);
        ticker.tick();
        let msg = tokio::time::timeout(std::time::Duration::from_secs(20), found_rx)
            .await
            .expect("a phase past the heartbeat interval must report one")
            .expect("heartbeat collector stopped");
        assert!(
            msg.contains(Phase::Validate.label()),
            "the heartbeat must name its phase, got {msg}"
        );
        assert!(
            msg.contains("1/4"),
            "the heartbeat must say how far the phase got, got {msg}"
        );
        ticker.stop();
        collector.abort();
        let _ = collector.await;
    }

    /// Slices out of lock-step must fail loudly. `chunks().zip()` truncates to the
    /// shortest, so without the assert a length-invariant bug upstream would silently
    /// drop the tail's diagnostics.
    #[tokio::test(flavor = "multi_thread")]
    #[should_panic]
    async fn mismatched_lengths_panic_rather_than_truncate() {
        let (a, b, c, d) = inputs(300);
        let _ = chunked_par_filter_map(
            &a[..299],
            &b,
            &c,
            &d,
            PASS2_CHUNK_SIZE,
            &CancelFlag::inert(),
            ChunkMapper {
                map: take,
                before_chunk: || {},
                after_chunk: || {},
            },
        )
        .await;
    }
}
