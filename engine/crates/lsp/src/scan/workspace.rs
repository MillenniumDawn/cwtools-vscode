//! The full workspace scan: find the files, parse and index them, load the base game and
//! localisation, validate, publish. `validate_entire_workspace_inner` runs the phases in order.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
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

use super::loc::LocDiscovery;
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

/// What a scan phase hands on. `Break` ends the scan there and carries whether it completed.
type PhaseResult<T> = ControlFlow<bool, T>;

/// What every phase of one scan needs.
struct ScanRun<'a> {
    quiet: bool,
    progress: Option<&'a CommandProgress>,
    cancel: CancelFlag,
    /// One ticker at a time, handed from phase to phase. It owns the bar between the
    /// boundary reports, so the percentage keeps moving inside a phase (the startup scan
    /// used to sit on "Validating workspace… 70%" for the whole of pass 2, #221).
    ticker: PhaseTicker,
}

impl<'a> ScanRun<'a> {
    fn new(quiet: bool, progress: Option<&'a CommandProgress>) -> Self {
        Self {
            quiet,
            progress,
            cancel: cancel_flag_of(progress),
            ticker: PhaseTicker::inert(),
        }
    }

    fn stop_if_cancelled(&self) -> PhaseResult<()> {
        if self.cancel.is_cancelled() {
            ControlFlow::Break(false)
        } else {
            ControlFlow::Continue(())
        }
    }
}

/// The scan's file set, and what the later phases need to know about how it was found.
struct Discovery {
    /// The mod's own `primary_len` files, then those of its parent mods.
    files: Vec<ScannedFile>,
    primary_len: usize,
    extra_file_globs: Vec<String>,
    extra_dir_globs: Vec<String>,
    loc: Option<LocDiscovery>,
    loc_signature: Option<u64>,
    /// Files were skipped or the base game is missing, so no later pass may take this scan
    /// for a complete picture.
    scripts_incomplete: bool,
    /// File signature and settings generation, stored when the scan completes.
    fingerprint: (u64, u64),
    /// Parse cache directory and settings fingerprint, `None` when there is no usable cache.
    cache: Option<(std::path::PathBuf, u64)>,
}

/// What the parse phase keeps of each file. The four vectors are parallel to
/// [`Discovery::files`].
struct ParsedScan {
    files: Vec<Option<Arc<cwtools_parser::ast::ParsedFile>>>,
    source_hashes: Vec<Option<u64>>,
    source_keys: Vec<Option<workspace_cache::SourceCacheKey>>,
    inline_ignores: Vec<InlineIgnoreMap>,
    /// The buffers open when the phase began. Their disk files were not read.
    open_uris: HashSet<String>,
    workspace_prefix: Option<Arc<str>>,
}

impl ParsedScan {
    fn truncate(&mut self, len: usize) {
        self.files.truncate(len);
        self.source_hashes.truncate(len);
        self.source_keys.truncate(len);
        self.inline_ignores.truncate(len);
    }
}

/// One validated file, ready to publish.
type FileReport = (String, Vec<Diagnostic>, Option<u64>, InlineIgnoreMap);

/// [`FileReport`] while the pass still collects each file's `<type>` uses.
type ValidationOutcome = (
    String,
    Vec<Diagnostic>,
    Option<UsedInstances>,
    Option<u64>,
    InlineIgnoreMap,
);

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

    async fn enter_phase(&self, run: &mut ScanRun<'_>, phase: Phase, total: usize) {
        self.end_phase(&mut run.ticker).await;
        let (quiet, progress) = (run.quiet, run.progress);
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
        run.ticker = start_phase(self, progress, quiet, phase, total);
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
        let mut run = ScanRun::new(quiet, progress);
        cwtools_profiling::log_rss("workspace_scan_start");
        match self.run_scan_phases(&mut run, publish_throttle).await {
            ControlFlow::Continue(()) => true,
            ControlFlow::Break(completed) => completed,
        }
    }

    async fn run_scan_phases(
        &self,
        run: &mut ScanRun<'_>,
        publish_throttle: WorkspacePublishThrottle,
    ) -> PhaseResult<()> {
        let mut discovery = self.discover_phase(run).await?;
        let mut parsed = self.parse_phase(run, &discovery).await?;
        let vanilla_revision = self
            .vanilla_phase(run, &mut discovery.scripts_incomplete)
            .await?;
        let loc_incomplete = self
            .localisation_phase(run, discovery.loc.take(), discovery.loc_signature)
            .await?;

        // Rebuild the inline-script registry from this scan (#259), so a script changed outside
        // a watched event is picked up. A full rebuild is the only way a deleted one drops out.
        // Buffer refreshes and watched deletes keep landing while it builds and while pass 2
        // runs, so this window captures them and the install below replays them over the
        // snapshot instead of clobbering them (#1239). Dropping the window before the install
        // — a cancelled or failed pass — clears them with the snapshot they belonged to.
        let inline_mutations =
            InlineScriptMutationWindow::open(&self.state.inline_script_mutations);
        let inline_scripts = (!discovery.files.is_empty()).then(|| {
            tokio::task::block_in_place(|| {
                self.rebuild_inline_scripts(
                    &discovery.files,
                    &parsed.files,
                    &parsed.source_keys,
                    &parsed.source_hashes,
                    discovery.cache.as_ref(),
                )
            })
        });

        // Parent-mod files were only needed for the index and inline scripts;
        // they are never validated or listed as workspace files (#786).
        discovery.files.truncate(discovery.primary_len);
        parsed.truncate(discovery.primary_len);

        self.state
            .index_ready
            .store(true, std::sync::atomic::Ordering::Relaxed);

        let reports = self
            .validate_phase(run, &discovery.files, &parsed, inline_scripts.as_ref())
            .await?;
        if let Some(inline_scripts) = inline_scripts {
            self.install_inline_scripts(inline_scripts, inline_mutations);
        } else {
            drop(inline_mutations);
        }
        cwtools_profiling::log_rss("validation_done");
        run.stop_if_cancelled()?;

        let summary = self
            .publish_phase(
                run,
                reports,
                discovery.files.len(),
                &parsed.open_uris,
                publish_throttle,
            )
            .await?;
        // Sampled on both sides of the drop; the first also closes publication.
        cwtools_profiling::log_rss("publication_done");
        drop(parsed);
        cwtools_profiling::log_rss("parsed_files_dropped");

        self.finish_scan(run, &discovery, loc_incomplete, vanilla_revision, summary)
            .await
    }

    /// Find the files to scan and open the parse cache.
    async fn discover_phase(&self, run: &mut ScanRun<'_>) -> PhaseResult<Discovery> {
        self.enter_phase(run, Phase::Discover, 0).await;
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
                return ControlFlow::Break(true);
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
                return ControlFlow::Break(self.fail_scan());
            }
        };
        // Discovery that skips files or hits a cap is reported and the scan goes on with what
        // it found, but no later pass may take this one for a complete picture of the mod.
        let mut scripts_incomplete = false;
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
        let (loc, loc_signature) = match tokio::task::block_in_place(|| {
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
                self.warn_incomplete("localisation discovery", &error.to_string())
                    .await;
                (None, None)
            }
        };
        tokio::task::block_in_place(|| {
            let scripts = primary_files.iter().chain(&parent_files);
            let scripts = scripts.map(|file| file.logical_path.as_str());
            let loc_files = loc.iter().flat_map(LocDiscovery::game_paths);
            self.note_replaced_files(&root_path, &parent_roots, scripts.chain(loc_files));
        });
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
            run.quiet,
            files_to_validate.is_empty(),
            (scan_fingerprint, scan_generation),
            *self.state.last_scan_fingerprint.lock(),
        ) && !tokio::task::block_in_place(|| self.province_map_moved())
        {
            tracing::info!(
                files = files_to_validate.len(),
                "quiet scan: workspace fingerprint unchanged, skipping reindex"
            );
            return ControlFlow::Break(true);
        }

        run.stop_if_cancelled()?;
        // Lists are replaced one by one below, so nothing is judged missing until all are in.
        // Should this scan not finish, the next quiet pass must not skip.
        if self.set_province_snapshot(None) {
            *self.state.last_scan_fingerprint.lock() = None;
        }

        let parent_count = parent_files.len();
        let files: Vec<ScannedFile> = files_to_validate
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

        let (cache, cache_status) = {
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

        ControlFlow::Continue(Discovery {
            files,
            primary_len,
            extra_file_globs,
            extra_dir_globs,
            loc,
            loc_signature,
            scripts_incomplete,
            fingerprint: (scan_fingerprint, scan_generation),
            cache,
        })
    }

    /// Parse every file no buffer has open, merge it into the index, and drop from the
    /// index what is no longer on disk.
    async fn parse_phase(
        &self,
        run: &mut ScanRun<'_>,
        discovery: &Discovery,
    ) -> PhaseResult<ParsedScan> {
        let scan_files = &discovery.files;
        self.enter_phase(run, Phase::Parse, scan_files.len()).await;
        hold_parse_for_tests().await;
        cwtools_profiling::log_rss("parse_collect_start");
        let open_uris: HashSet<String> = {
            let docs = self.state.documents.lock();
            docs.keys().cloned().collect()
        };

        let workspace_prefix = self.state.config.read().workspace_prefix.clone();
        let outcomes = self.parse_scan_files(run, discovery, &open_uris, &workspace_prefix);
        cwtools_profiling::log_rss("parse_collect_done");
        // Before the cancel check, so a cancelled scan still prunes what it wrote.
        let wrote_cache = outcomes
            .iter()
            .any(|outcome| outcome.as_ref().is_some_and(|outcome| !outcome.cache_hit));
        if wrote_cache && let Some((cache_dir, fingerprint)) = discovery.cache.as_ref() {
            workspace_cache::prune(cache_dir, *fingerprint);
        }
        run.stop_if_cancelled()?;

        #[cfg(test)]
        self.hold_from_async(crate::state::HoldPoint::ScanBeforeMerge);
        let mut cache_hits = 0u64;
        let mut cache_misses = 0u64;
        let mut files = Vec::with_capacity(scan_files.len());
        let mut source_hashes = Vec::with_capacity(scan_files.len());
        let mut source_keys = Vec::with_capacity(scan_files.len());
        let mut inline_ignores = Vec::with_capacity(scan_files.len());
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
            files.push(parsed);
            if run.quiet && i % 64 == 63 {
                tokio::task::yield_now().await;
            }
            if i % 64 == 63 {
                run.stop_if_cancelled()?;
            }
        }
        // A file opened since `open_uris` was read was merged from disk. Put its buffer
        // back, so the index knows its unsaved uses (#1674).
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

        self.prune_missing_files(scan_files, &open_uris, discovery.scripts_incomplete)
            .await;
        run.stop_if_cancelled()?;

        ControlFlow::Continue(ParsedScan {
            files,
            source_hashes,
            source_keys,
            inline_ignores,
            open_uris,
            workspace_prefix,
        })
    }

    /// Load, or parse and cache, each file in parallel and collect its index entry. `None`
    /// for a file that is open in a buffer, could not be read, or came after a cancel.
    fn parse_scan_files(
        &self,
        run: &ScanRun<'_>,
        discovery: &Discovery,
        open_uris: &HashSet<String>,
        workspace_prefix: &Option<Arc<str>>,
    ) -> Vec<Option<ParseOutcome>> {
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
                let logical_path = scan_logical_path(file, workspace_prefix);
                let ignored = baseline_files.contains(&file.path)
                    || cwtools_file_manager::file_manager::is_ignored_path(
                        &logical_path,
                        &discovery.extra_file_globs,
                        &discovery.extra_dir_globs,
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
        tokio::task::block_in_place(|| {
            hold_parse_blocking_for_tests();
            discovery
                .files
                .par_iter()
                .map(|file| {
                    if run.cancel.is_cancelled() {
                        return None;
                    }
                    run.ticker.tick();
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
                    if let Some((cd, fp)) = discovery.cache.as_ref()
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
                        && let Some((cd, fp)) = discovery.cache.as_ref()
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
                    if let Some((cd, fp)) = discovery.cache.as_ref() {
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
        })
    }

    /// Drop the index entries, overlays and diagnostics of files the walk no longer found.
    async fn prune_missing_files(
        &self,
        scan_files: &[ScannedFile],
        open_uris: &HashSet<String>,
        scripts_incomplete: bool,
    ) {
        let discovered_uris: HashSet<String> =
            scan_files.iter().map(|file| file.uri.clone()).collect();
        // A walk that skipped files cannot say which indexed files are gone, so nothing is pruned.
        let removed_uris: Vec<String> = if scripts_incomplete {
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
    }

    /// Load and merge the base game, then rebuild what is derived from the whole index.
    /// Returns the publication revision the rest of the scan is checked against.
    async fn vanilla_phase(
        &self,
        run: &mut ScanRun<'_>,
        scripts_incomplete: &mut bool,
    ) -> PhaseResult<u64> {
        self.enter_phase(run, Phase::Vanilla, 0).await;
        if let Err(error) = self
            .ensure_vanilla_index(run.progress, false, run.quiet)
            .await
        {
            // Without the base game the scan still validates the mod, against an index that
            // says it is incomplete. The next pass retries the base-game load.
            tracing::warn!(error = %error, "base-game indexing failed");
            *scripts_incomplete = true;
            self.report_file_index_failure(self.client.log_message(
                MessageType::WARNING,
                format!("warning: base-game indexing incomplete: {error}"),
            ))
            .await;
        }
        run.stop_if_cancelled()?;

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
                    return ControlFlow::Break(self.fail_scan());
                }
                Err(error) => {
                    // The staged payload is kept for the next pass, which retries the merge.
                    tracing::warn!(error = %error, "file index discovery failed");
                    *scripts_incomplete = true;
                    self.report_file_index_failure(self.client.log_message(
                        MessageType::WARNING,
                        format!("warning: file index discovery incomplete: {error}"),
                    ))
                    .await;
                    self.state.vanilla_state.lock().publication_revision
                }
            };
        self.settle_index_completeness(*scripts_incomplete);
        // After the base game, whose directory the load above may have discovered.
        tokio::task::block_in_place(|| self.reload_province_map());
        tokio::task::block_in_place(|| self.reload_province_snapshot());
        #[cfg(test)]
        self.hold_from_async(crate::state::HoldPoint::ScanAfterVanilla);
        tokio::task::block_in_place(|| self.refresh_open_reference_sites());

        self.rebuild_modifier_keys();
        cwtools_profiling::log_rss("vanilla_done");

        ControlFlow::Continue(vanilla_revision)
    }

    /// Rebuild the localisation index unless a quiet scan finds it unchanged. Returns
    /// whether it is incomplete; `discovery` is `None` when the walk failed.
    async fn localisation_phase(
        &self,
        run: &mut ScanRun<'_>,
        discovery: Option<LocDiscovery>,
        loc_signature: Option<u64>,
    ) -> PhaseResult<bool> {
        self.enter_phase(run, Phase::Localisation, 0).await;
        let mut loc_incomplete = discovery.is_none();
        let loc_unchanged =
            loc_signature.is_some() && *self.state.last_loc_signature.lock() == loc_signature;
        if run.quiet && loc_unchanged {
            tracing::info!("quiet scan: loc signature unchanged, skipping loc rebuild");
        } else if let Some(discovery) = &discovery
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
        run.stop_if_cancelled()?;
        *self.state.last_loc_signature.lock() = if loc_incomplete { None } else { loc_signature };
        // Taken even when a quiet scan skipped the rebuild, so every scan has the same samples.
        cwtools_profiling::log_rss("localisation_done");
        ControlFlow::Continue(loc_incomplete)
    }

    /// Validate the mod's own files against the finished index.
    async fn validate_phase(
        &self,
        run: &mut ScanRun<'_>,
        scan_files: &[ScannedFile],
        parsed: &ParsedScan,
        inline_scripts: Option<&cwtools_validation::InlineScripts>,
    ) -> PhaseResult<Vec<FileReport>> {
        use rayon::prelude::*;

        self.enter_phase(run, Phase::Validate, scan_files.len())
            .await;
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
        let type_index_snap = Arc::clone(&self.state.info_service.read().type_index);
        let loc_index_snap = self.state.loc_index.read().clone();
        // Parallel vectors built lock-step in the index phase; `chunks().zip()` truncates to
        // the shortest on mismatch, so fail fast and let a length bug surface instead of
        // silently dropping diagnostics.
        assert_eq!(scan_files.len(), parsed.files.len());
        assert_eq!(scan_files.len(), parsed.source_hashes.len());
        assert_eq!(scan_files.len(), parsed.inline_ignores.len());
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
                inline_scripts,
                registry,
                scope_checks,
                var_checks,
            )
        });
        let Some(mut results): Option<Vec<ValidationOutcome>> = chunked_par_filter_map(
            scan_files,
            &parsed.files,
            &parsed.source_hashes,
            &parsed.inline_ignores,
            PASS2_CHUNK_SIZE,
            &run.cancel,
            ChunkMapper {
                map: |file: &ScannedFile,
                      parsed_opt: &Option<Arc<cwtools_parser::ast::ParsedFile>>,
                      source_hash: &Option<u64>,
                      inline_ignored: &InlineIgnoreMap| {
                    #[cfg(test)]
                    self.hold(crate::state::HoldPoint::Pass2Mid);
                    if run.cancel.is_cancelled() {
                        return None;
                    }
                    run.ticker.tick();
                    let parsed_file = parsed_opt.as_ref()?;
                    if parsed.open_uris.contains(&file.uri) {
                        return None;
                    }
                    let no_lines = DocLines::none();
                    let (diagnostics, used) = match &prepared {
                        Some(prepared) => validate_parsed_with_indexes(
                            FilePaths {
                                identity: &file.uri,
                                logical: &scan_logical_path(file, &parsed.workspace_prefix),
                            },
                            parsed_file,
                            prepared,
                            &no_lines,
                            track_uses,
                        ),
                        None => (
                            parse_errors_to_diagnostics(&parsed_file.errors, &no_lines),
                            None,
                        ),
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
            return ControlFlow::Break(false);
        };
        if track_uses
            && !run.cancel.is_cancelled()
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
                        let logical = logical_path_from_uri(u, &parsed.workspace_prefix);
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
                store.retain(|uri, _| parsed.open_uris.contains(uri));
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
        ControlFlow::Continue(
            results
                .into_iter()
                .map(|(uri, diagnostics, _, source_hash, inline_ignored)| {
                    (uri, diagnostics, source_hash, inline_ignored)
                })
                .collect(),
        )
    }

    /// Publish what the scan found, and clear the files that no longer have anything.
    async fn publish_phase(
        &self,
        run: &mut ScanRun<'_>,
        mut results: Vec<FileReport>,
        total_files: usize,
        open_uris: &HashSet<String>,
        publish_throttle: WorkspacePublishThrottle,
    ) -> PhaseResult<ScanSummary> {
        let mut total_errors = 0usize;
        let mut total_warnings = 0usize;
        let mut total_infos = 0usize;
        let mut total_hints = 0usize;
        let mut files_with_errors = 0usize;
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

        self.enter_phase(run, Phase::Publish, publish_total).await;
        for (i, (uri, mut diagnostics, source_hash, inline_ignored)) in
            results.into_iter().enumerate()
        {
            run.ticker.tick();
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
                run.stop_if_cancelled()?;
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
                run.stop_if_cancelled()?;
            }
        }

        ControlFlow::Continue(ScanSummary {
            total_files,
            validated_files,
            files_with_errors,
            total_errors,
            total_warnings,
            total_infos,
            total_hints,
        })
    }

    /// Report the finished scan, refresh the open buffers, and commit its summary and
    /// fingerprint unless a base-game publication overtook it.
    async fn finish_scan(
        &self,
        run: &mut ScanRun<'_>,
        discovery: &Discovery,
        loc_incomplete: bool,
        vanilla_revision: u64,
        summary: ScanSummary,
    ) -> PhaseResult<()> {
        self.end_phase(&mut run.ticker).await;
        if self.publication_moved(vanilla_revision) {
            return ControlFlow::Break(false);
        }
        self.client
            .log_message(
                MessageType::INFO,
                format!(
                    "Workspace validation complete: {} errors across {} files",
                    summary.total_errors, summary.total_files
                ),
            )
            .await;

        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let file_list: Vec<serde_json::Value> = discovery
            .files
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
            return ControlFlow::Break(false);
        }
        *self.state.last_scan_summary.lock() = Some(summary);
        if discovery.scripts_incomplete || loc_incomplete {
            // An earlier fingerprint must not let a quiet pass skip the retry.
            *self.state.last_scan_fingerprint.lock() = None;
        } else if !discovery.files.is_empty() {
            *self.state.last_scan_fingerprint.lock() = Some(discovery.fingerprint);
        }
        ControlFlow::Continue(())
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
mod tests;
