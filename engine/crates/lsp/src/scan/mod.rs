use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tower_lsp::Client;
use tower_lsp::lsp_types::*;

use cwtools_validation::build_modifier_keys;

use crate::command_progress::{CommandProgress, ScanOutcome};
use crate::{Backend, DocumentState, LoadingBar, UpdateFileList};

#[cfg(test)]
mod index_parity;
mod loc;
mod provinces;
mod reindex;
mod vanilla;
mod watched;
mod workspace;

pub(crate) use loc::ParentLocKey;
pub(crate) use loc::{collect_loc_display, collect_loc_display_with};
#[cfg(test)]
pub(crate) use vanilla::{FileIndexBuilder, VanillaLoader, test_capped_vanilla_loader};
pub(crate) use vanilla::{VanillaLoc, VanillaLocKey, vanilla_fingerprint};
pub use vanilla::{resolve_source_uris, source_uri};

#[derive(Debug, Clone, Default)]
pub(crate) struct ScanSummary {
    pub total_files: usize,
    pub validated_files: usize,
    pub files_with_errors: usize,
    pub total_errors: usize,
    pub total_warnings: usize,
    pub total_infos: usize,
    pub total_hints: usize,
}

impl ScanSummary {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "totalFiles": self.total_files,
            "validatedFiles": self.validated_files,
            "filesWithErrors": self.files_with_errors,
            "totalErrors": self.total_errors,
            "totalWarnings": self.total_warnings,
            "totalInfos": self.total_infos,
            "totalHints": self.total_hints,
        })
    }
}

const WATCHED_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(500);
const WATCHED_BULK_CAP: usize = 200;
const SCAN_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

fn retry_duration(raw: Option<&str>, default: std::time::Duration) -> std::time::Duration {
    raw.and_then(|value| value.parse::<u64>().ok())
        .map_or(default, std::time::Duration::from_millis)
}

pub(crate) fn retry_deadline(default: std::time::Duration) -> std::time::Instant {
    std::time::Instant::now()
        + retry_duration(
            std::env::var("CWTOOLS_RETRY_DEADLINE_MS").ok().as_deref(),
            default,
        )
}

pub(crate) fn watched_debounce() -> std::time::Duration {
    retry_duration(
        std::env::var("CWTOOLS_WATCHED_DEBOUNCE_MS").ok().as_deref(),
        WATCHED_DEBOUNCE,
    )
}

/// Test-only one-shot panic switch for `CWTOOLS_WATCHED_BATCH_PANIC_ONCE` (#155): fires at
/// most once per server process, so the e2e suite can exercise a background task's panic
/// recovery without leaving the injected panic armed for every later pass.
static WATCHED_BATCH_PANIC_ONCE: AtomicBool = AtomicBool::new(true);

pub(crate) fn env_flag(name: &str) -> bool {
    matches!(
        std::env::var(name).ok().as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

type OpenDocSnapshot = (
    String,
    Arc<str>,
    i32,
    Option<Arc<cwtools_parser::ast::ParsedFile>>,
);

struct ScannedFile {
    path: std::path::PathBuf,
    uri: String,
    /// Set for a parent mod's file (#786): its path relative to its own mod
    /// root. Parent files are indexed but never validated.
    parent_logical_path: Option<String>,
}

/// RAII guard for the loading indicator and, for a full scan, the `scan_in_progress` flag.
/// `Drop` runs on a panic or a dropped future, so a scan can't wedge later scans or leave the
/// bar spinning. A client cancelling a `workspace/executeCommand` drops the handler (#204).
pub(crate) struct ScanGuard {
    client: Client,
    state: Arc<DocumentState>,
    owns_scan: bool,
    quiet: bool,
    finished: bool,
    #[cfg(test)]
    drop_completion: Option<tokio::sync::oneshot::Sender<()>>,
}

impl ScanGuard {
    fn for_scan(backend: &Backend, quiet: bool) -> Self {
        Self {
            client: backend.client.clone(),
            state: backend.state.clone(),
            owns_scan: true,
            quiet,
            finished: false,
            #[cfg(test)]
            drop_completion: None,
        }
    }

    pub(crate) fn for_command(backend: &Backend) -> Self {
        Self {
            client: backend.client.clone(),
            state: backend.state.clone(),
            owns_scan: false,
            quiet: false,
            finished: false,
            #[cfg(test)]
            drop_completion: None,
        }
    }

    #[cfg(test)]
    fn with_drop_completion(mut self, completion: tokio::sync::oneshot::Sender<()>) -> Self {
        self.drop_completion = Some(completion);
        self
    }

    pub(crate) async fn finish(mut self) {
        // Keep Drop armed across this await: cancelling the send still releases the scan flag.
        if !self.quiet {
            Backend {
                client: self.client.clone(),
                state: self.state.clone(),
            }
            .send_loading_bar(false, "")
            .await;
        }
        self.finished = true;
        if self.owns_scan {
            self.state.scan_in_progress.store(false, Ordering::SeqCst);
            self.state.workspace_scan_finished.notify_one();
            signal_scan_release_for_tests();
        }
    }
}

fn signal_scan_release_for_tests() {
    if let Ok(path) = std::env::var("CWTOOLS_SCAN_RELEASE_FILE") {
        let _ = std::fs::write(path, b"released");
    }
}

impl Drop for ScanGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if !self.quiet => {
                let backend = Backend {
                    client: self.client.clone(),
                    state: self.state.clone(),
                };
                let owns_scan = self.owns_scan;
                #[cfg(test)]
                let drop_completion = self.drop_completion.take();
                handle.spawn(async move {
                    backend.send_loading_bar(false, "").await;
                    if owns_scan {
                        backend
                            .state
                            .scan_in_progress
                            .store(false, Ordering::SeqCst);
                        backend.state.workspace_scan_finished.notify_one();
                        signal_scan_release_for_tests();
                    }
                    #[cfg(test)]
                    if let Some(completion) = drop_completion {
                        let _ = completion.send(());
                    }
                });
            }
            _ => {
                if self.owns_scan {
                    self.state.scan_in_progress.store(false, Ordering::SeqCst);
                    self.state.workspace_scan_finished.notify_one();
                    signal_scan_release_for_tests();
                }
                #[cfg(test)]
                if let Some(completion) = self.drop_completion.take() {
                    let _ = completion.send(());
                }
            }
        }
    }
}

const SCAN_PROGRESS_TOKEN: &str = "cwtools/scan";

impl Backend {
    /// Parks the caller at `point` while a test holds the gate there. Callers
    /// are inside `block_in_place` or a blocking mapper, never on a bare
    /// async worker.
    #[cfg(test)]
    pub(crate) fn hold(&self, point: crate::state::HoldPoint) {
        let gate = self.state.hold_gate.lock().clone();
        if let Some(gate) = gate {
            gate.hold(point);
        }
    }

    /// `hold` for an async caller. Skips the runtime hop when no gate is set,
    /// so tests on a `current_thread` runtime never reach `block_in_place`.
    #[cfg(test)]
    pub(crate) fn hold_from_async(&self, point: crate::state::HoldPoint) {
        if self.state.hold_gate.lock().is_none() {
            return;
        }
        tokio::task::block_in_place(|| self.hold(point));
    }

    pub(crate) async fn wait_for_scan(
        &self,
        deadline: std::time::Instant,
        progress: Option<&CommandProgress>,
    ) -> ScanOutcome {
        let mut outcome = self
            .validate_entire_workspace_tracked(false, progress)
            .await;
        while outcome == ScanOutcome::Busy && std::time::Instant::now() < deadline {
            tokio::time::sleep(SCAN_RETRY_INTERVAL).await;
            if progress.is_some_and(CommandProgress::is_cancelled) {
                return ScanOutcome::Cancelled;
            }
            outcome = self
                .validate_entire_workspace_tracked(false, progress)
                .await;
        }
        outcome
    }

    pub(crate) async fn send_loading_bar(&self, enable: bool, value: &str) {
        self.send_loading_bar_pct(None, enable, value, None).await;
    }

    pub(crate) async fn send_loading_bar_pct(
        &self,
        owner: Option<&CommandProgress>,
        enable: bool,
        value: &str,
        percentage: Option<u32>,
    ) {
        let _publication = self.state.loading_bar_publication_lock.lock().await;
        let was_active = self.state.loading_bar_active.swap(enable, Ordering::SeqCst);
        if !enable && !was_active {
            return;
        }
        self.emit_loading_bar(
            owner.and_then(CommandProgress::token).cloned(),
            enable,
            value,
            percentage,
            true,
        )
        .await;
    }

    pub(crate) async fn report_loading_bar_pct(
        &self,
        token: Option<&ProgressToken>,
        value: &str,
        percentage: u32,
    ) {
        let _publication = self.state.loading_bar_publication_lock.lock().await;
        if !self.state.loading_bar_active.load(Ordering::SeqCst) {
            return;
        }
        #[cfg(test)]
        self.hold_from_async(crate::state::HoldPoint::LoadingBarActiveChecked);
        self.emit_loading_bar(token.cloned(), true, value, Some(percentage), false)
            .await;
    }

    async fn emit_loading_bar(
        &self,
        command_token: Option<ProgressToken>,
        enable: bool,
        value: &str,
        percentage: Option<u32>,
        open_stream: bool,
    ) {
        let payload = match percentage {
            Some(pct) => {
                serde_json::json!({ "enable": enable, "value": value, "percentage": pct })
            }
            None => serde_json::json!({ "enable": enable, "value": value }),
        };
        self.client.send_notification::<LoadingBar>(payload).await;
        self.send_work_done_progress(command_token, enable, value, percentage, open_stream)
            .await;
    }

    async fn send_work_done_progress(
        &self,
        command_token: Option<ProgressToken>,
        enable: bool,
        value: &str,
        percentage: Option<u32>,
        open_stream: bool,
    ) {
        use tower_lsp::lsp_types::request::WorkDoneProgressCreate;
        if let Some(token) = command_token
            && enable
        {
            self.client
                .send_notification::<tower_lsp::lsp_types::notification::Progress>(ProgressParams {
                    token,
                    value: ProgressParamsValue::WorkDone(WorkDoneProgress::Report(
                        WorkDoneProgressReport {
                            cancellable: None,
                            message: Some(value.to_string()),
                            percentage,
                        },
                    )),
                })
                .await;
            return;
        }
        if !self.state.client_work_done_progress.load(Ordering::Relaxed) {
            return;
        }
        let token = ProgressToken::String(SCAN_PROGRESS_TOKEN.to_string());
        let was_active = self.state.scan_progress_active.load(Ordering::SeqCst);
        let progress = match (enable, was_active) {
            (false, false) => return, // nothing live to end
            (false, true) => WorkDoneProgress::End(WorkDoneProgressEnd { message: None }),
            (true, true) => WorkDoneProgress::Report(WorkDoneProgressReport {
                cancellable: Some(false),
                message: Some(value.to_string()),
                percentage,
            }),
            (true, false) => {
                if !open_stream {
                    return;
                }
                let client = self.client.clone();
                let create_token = token.clone();
                let created = detached_client_request(async move {
                    client
                        .send_request::<WorkDoneProgressCreate>(WorkDoneProgressCreateParams {
                            token: create_token,
                        })
                        .await
                })
                .await;
                if !matches!(created, Some(Ok(()))) {
                    return;
                }
                WorkDoneProgress::Begin(WorkDoneProgressBegin {
                    title: "CWTools".to_string(),
                    cancellable: Some(false),
                    message: Some(value.to_string()),
                    percentage,
                })
            }
        };
        self.client
            .send_notification::<tower_lsp::lsp_types::notification::Progress>(ProgressParams {
                token,
                value: ProgressParamsValue::WorkDone(progress),
            })
            .await;
        self.state
            .scan_progress_active
            .store(enable, Ordering::SeqCst);
    }

    async fn send_update_file_list(&self, file_list: Vec<serde_json::Value>) {
        // Discovery has already written the install back into config. Share
        // that result so the client does not duplicate Steam path discovery.
        let (vanilla_dir, parent_dirs) = {
            let config = self.state.config.read();
            (config.vanilla_dir.clone(), config.parent_roots.clone())
        };
        let root_uris = |dirs: Vec<std::path::PathBuf>| {
            let mut uris = Vec::new();
            for dir in dirs {
                // Definitions use canonical paths, while open documents may
                // retain an alias (for example, a symlinked mod directory).
                for root in [
                    std::path::absolute(&dir).ok(),
                    std::fs::canonicalize(&dir).ok(),
                ]
                .into_iter()
                .flatten()
                {
                    let uri = crate::paths::path_to_uri(&root);
                    if !uris.contains(&uri) {
                        uris.push(uri);
                    }
                }
            }
            uris
        };
        let parent_roots = root_uris(parent_dirs);
        let vanilla_roots = root_uris(vanilla_dir.into_iter().collect());
        let payload = serde_json::json!({
            "fileList": file_list,
            "parentRoots": parent_roots,
            "vanillaRoots": vanilla_roots,
        });
        self.client
            .send_notification::<UpdateFileList>(payload)
            .await;
    }

    pub(crate) fn rebuild_modifier_keys(&self) {
        // Lock order: rebuild lock -> rules -> info_service. The build holds no `rules`
        // guard; the store skips a ruleset that was replaced mid-build.
        let _rebuild = self.state.modifier_rebuild_lock.lock();
        let snapshot = self.state.rules.read().ruleset.clone();
        let (keys, scopes) = match snapshot.as_deref() {
            Some(rs) => {
                let info_guard = self.state.info_service.read();
                (
                    build_modifier_keys(rs, &info_guard.type_index),
                    crate::completion::expanded_modifier_scopes(rs, &info_guard.type_index),
                )
            }
            None => Default::default(),
        };
        self.state
            .rules
            .write()
            .store_modifier_data(snapshot.as_ref(), keys, scopes);
        self.bump_info_revision();
    }
}

/// tower-lsp 0.20 keeps a pending slot per server→client request and `expect`s
/// the oneshot receiver to still be alive when the reply lands
/// (`service/client/pending.rs`). Dropping the future that awaits the reply
/// leaves the slot behind, so the client's answer panics the whole process
/// (#675) — and `spawn_debounced_validate` aborts the previous validation on
/// every keystroke. Running the request on its own task moves the receiver out
/// of the abortable future: dropping a `JoinHandle` detaches, it does not
/// cancel, so the reply still finds a live receiver. Awaiting the handle keeps
/// the caller's ordering and return value; `None` means the task panicked.
pub(crate) async fn detached_client_request<T, F>(fut: F) -> Option<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    tokio::spawn(fut).await.ok()
}

/// Spawn `fut` on its own task and await it, logging a panic instead of letting it vanish
/// with a dropped `JoinHandle` (#155). Returns whether `fut` completed without panicking.
pub(crate) async fn spawn_logging_panics<F>(context: &str, fut: F) -> bool
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    match tokio::spawn(fut).await {
        Ok(()) => true,
        Err(e) => {
            tracing::error!("{context} panicked: {e}");
            false
        }
    }
}

/// Hold an in-flight scan open while the file named by `CWTOOLS_SCAN_HOLD_FILE` exists, so a
/// test ends the hold on a signal it owns rather than betting on a wall-clock window that
/// parallel load can blow through (#198). Unset, which is every real run, it is a no-op.
pub(crate) async fn hold_scan_for_tests() {
    hold_for_tests(
        "CWTOOLS_SCAN_HOLD_FILE",
        Some("CWTOOLS_SCAN_HOLD_READY_FILE"),
    )
    .await;
}

/// [`hold_scan_for_tests`], but placed at the start of Parse instead of Discover. Discover
/// has no per-item counter, so a test that needs a sampled phase's ticker demonstrably
/// alive (#434) has nothing to hold at in Discover.
pub(crate) async fn hold_parse_for_tests() {
    hold_for_tests("CWTOOLS_PARSE_HOLD_FILE", None).await;
}

/// The blocking sibling of [`hold_parse_for_tests`], for #470.
///
/// Every other hold here is an `.await`, which yields — and yielding is exactly
/// what the pump-blocking bug does *not* do, so no async hold can reproduce it.
/// This one parks the thread from inside pass 1's `block_in_place`, which is how
/// a test can make a message arrive while the scan owns its thread rather than
/// in the gap before the scan starts.
///
/// `CWTOOLS_PARSE_BLOCKING_HOLD_READY_FILE` is written just before the thread is
/// parked, so the test knows the hold has actually begun instead of guessing at
/// it with a sleep — the difference between a test that fails on this bug and
/// one that races it. Unset, which is every real run, both are a no-op.
pub(crate) fn hold_parse_blocking_for_tests() {
    if let Ok(ready) = std::env::var("CWTOOLS_PARSE_BLOCKING_HOLD_READY_FILE") {
        let _ = std::fs::write(ready, b"held");
    }
    if let Ok(gate) = std::env::var("CWTOOLS_PARSE_BLOCKING_HOLD_FILE") {
        let gate = std::path::PathBuf::from(gate);
        while gate.exists() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

pub(crate) async fn hold_for_tests(file_var: &str, ready_var: Option<&str>) {
    let Ok(gate) = std::env::var(file_var) else {
        return;
    };
    let gate = std::path::PathBuf::from(gate);
    if tokio::fs::try_exists(&gate).await.unwrap_or(false)
        && let Some(Ok(ready)) = ready_var.map(std::env::var)
    {
        let _ = tokio::fs::write(ready, b"held").await;
    }
    while tokio::fs::try_exists(&gate).await.unwrap_or(false) {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// Below this many files the serial fold wins; the `stat_signature` bench sweeps it (#1153).
const PARALLEL_STAT_MIN_FILES: usize = 512;

/// The per-file stat snapshot [`stat_signature_for`] hashes. `Missing` keeps
/// the failed-metadata behavior: the file contributes only its path string.
enum StatEntry {
    Missing,
    Stat { len: u64, mtime_nanos: Option<u128> },
}

fn stat_entry(path: &std::path::Path) -> StatEntry {
    let Ok(meta) = std::fs::metadata(path) else {
        return StatEntry::Missing;
    };
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since_epoch| since_epoch.as_nanos());
    StatEntry::Stat {
        len: meta.len(),
        mtime_nanos,
    }
}

fn hash_stat_entry(hasher: &mut std::collections::hash_map::DefaultHasher, entry: StatEntry) {
    match entry {
        StatEntry::Missing => {}
        StatEntry::Stat { len, mtime_nanos } => {
            len.hash(hasher);
            if let Some(nanos) = mtime_nanos {
                nanos.hash(hasher);
            }
        }
    }
}

pub fn stat_signature_for(files: &[std::path::PathBuf]) -> u64 {
    stat_signature_for_paths(files.iter().map(|path| path.as_path()))
}

pub(super) fn stat_signature_for_paths<'a>(
    files: impl IntoIterator<Item = &'a std::path::Path>,
) -> u64 {
    let mut sorted: Vec<_> = files.into_iter().collect();
    sorted.sort_unstable();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    if sorted.len() >= PARALLEL_STAT_MIN_FILES {
        use rayon::prelude::*;
        // Rayon's `collect` keeps input order, so the digest fold is unchanged.
        let entries: Vec<StatEntry> = sorted.par_iter().map(|path| stat_entry(path)).collect();
        for (path, entry) in sorted.iter().zip(entries) {
            path.to_string_lossy().hash(&mut hasher);
            hash_stat_entry(&mut hasher, entry);
        }
    } else {
        for path in sorted {
            path.to_string_lossy().hash(&mut hasher);
            hash_stat_entry(&mut hasher, stat_entry(path));
        }
    }
    hasher.finish()
}

/// Whether `state.watched_debounce` holds a live (unfinished) handle. `true` means "safe to
/// overwrite with a retry"; `false` means something else already moved on (#155).
pub(crate) fn watched_batch_slot_is_ours(state: &DocumentState) -> bool {
    state
        .watched_debounce
        .lock()
        .as_ref()
        .is_some_and(|h| !h.is_finished())
}

pub(crate) fn resolve_watched_deletes(
    changes: &HashSet<String>,
    deletes: impl Iterator<Item = String>,
) -> Vec<String> {
    deletes.filter(|uri| !changes.contains(uri)).collect()
}

pub(crate) fn watched_batch_over_cap(changes: usize, deletes: usize) -> bool {
    changes.saturating_add(deletes) > WATCHED_BULK_CAP
}

pub(crate) fn quiet_pass_can_skip(
    quiet: bool,
    files_empty: bool,
    current: (u64, u64),
    stored: Option<(u64, u64)>,
) -> bool {
    quiet && !files_empty && stored == Some(current)
}

pub(crate) fn watched_stat_sig(path: &std::path::Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), mtime))
}

#[cfg(test)]
mod tests {
    use super::vanilla::index_vanilla_dir;
    use super::*;
    use crate::paths::discover_vanilla_dir;
    use crate::state::{HoldGate, HoldPoint};
    use crate::testing::test_backend;
    use cwtools_rules::rules_types::{PathOptions, RuleSet, TypeDefinition};
    use cwtools_string_table::string_table::StringTable;

    #[tokio::test(flavor = "multi_thread")]
    async fn loading_bar_tick_cannot_publish_after_close() {
        use futures_util::StreamExt;
        use tower::Service;
        use tower_lsp::jsonrpc;

        let (mut service, mut socket) = tower_lsp::LspService::new(|client| Backend {
            client,
            state: Arc::new(DocumentState::new()),
        });
        let backend = service.inner().clone();
        let (messages, mut notifications) = tokio::sync::mpsc::unbounded_channel();
        let mut drains = tokio::task::JoinSet::new();
        drains.spawn(async move {
            while let Some(message) = socket.next().await {
                if message.method() == "loadingBar" {
                    messages.send(message.params().unwrap().clone()).unwrap();
                }
            }
        });
        std::future::poll_fn(|cx| service.poll_ready(cx))
            .await
            .unwrap();
        let handshake = service
            .call(
                jsonrpc::Request::build("initialize")
                    .params(serde_json::json!({ "capabilities": {} }))
                    .id(1_i64)
                    .finish(),
            )
            .await
            .unwrap();
        assert!(handshake.is_some_and(|response| response.is_ok()));
        backend
            .state
            .loading_bar_active
            .store(true, Ordering::SeqCst);
        let deadline = std::time::Duration::from_secs(5);

        let gate = HoldGate::new(HoldPoint::LoadingBarActiveChecked);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let reporter = backend.clone();
        let report = tokio::spawn(async move {
            reporter
                .report_loading_bar_pct(None, "Indexing workspace", 3)
                .await;
        });
        let arrived = tokio::time::timeout(deadline, async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("progress report did not reach the publication gate");
        }

        let close = backend.send_loading_bar(false, "Indexing workspace");
        tokio::pin!(close);
        let pending = futures_util::poll!(&mut close).is_pending();
        gate.release();
        if pending {
            tokio::time::timeout(deadline, close).await.unwrap();
        }
        tokio::time::timeout(deadline, report)
            .await
            .unwrap()
            .unwrap();

        let first = tokio::time::timeout(deadline, notifications.recv())
            .await
            .unwrap()
            .unwrap();
        let last = tokio::time::timeout(deadline, notifications.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first["enable"], true);
        assert_eq!(last["enable"], false);
    }

    #[test]
    fn retry_duration_preserves_deadline_parse_behavior() {
        let default = std::time::Duration::from_secs(60);
        assert_eq!(
            retry_duration(Some("1250"), default),
            std::time::Duration::from_millis(1250)
        );
        assert_eq!(
            retry_duration(Some("0"), default),
            std::time::Duration::ZERO
        );
        for raw in [None, Some(""), Some("-1"), Some("not-a-duration")] {
            assert_eq!(retry_duration(raw, default), default);
        }
    }

    #[test]
    fn watched_debounce_default_is_500_ms() {
        assert_eq!(WATCHED_DEBOUNCE, std::time::Duration::from_millis(500));
    }

    #[test]
    fn test_discover_vanilla_dir_unknown_game_is_none() {
        assert!(discover_vanilla_dir("not_a_real_game").is_none());
        assert!(discover_vanilla_dir("").is_none());
    }

    // ── spawn_logging_panics (#155 shared background-task wrapper) ──────────

    #[tokio::test]
    async fn test_spawn_logging_panics_survives_a_panicking_task() {
        let ok = spawn_logging_panics("test task", async {
            panic!("boom");
        })
        .await;
        assert!(!ok, "a panicking task must report false, not propagate");
    }

    #[tokio::test]
    async fn test_spawn_logging_panics_reports_true_on_success() {
        let ok = spawn_logging_panics("test task", async {}).await;
        assert!(ok, "a task that returns normally must report true");
    }

    // ── watched_batch_slot_is_ours (#155 fix-round-2 MINOR-4 regression) ────

    #[tokio::test]
    async fn test_watched_batch_slot_is_ours_while_handle_unfinished() {
        let state = DocumentState::new();
        let handle = tokio::spawn(async {
            std::future::pending::<()>().await;
        });
        *state.watched_debounce.lock() = Some(handle);
        assert!(
            watched_batch_slot_is_ours(&state),
            "a live handle in the slot must read as ours"
        );
    }

    #[tokio::test]
    async fn test_watched_batch_slot_is_not_ours_once_finished() {
        let state = DocumentState::new();
        let handle = tokio::spawn(async {});
        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }
        *state.watched_debounce.lock() = Some(handle);
        assert!(
            !watched_batch_slot_is_ours(&state),
            "a finished handle must not read as ours"
        );
    }

    #[test]
    fn test_watched_batch_slot_is_not_ours_when_empty() {
        let state = DocumentState::new();
        assert!(
            !watched_batch_slot_is_ours(&state),
            "an empty slot must not read as ours"
        );
    }

    #[test]
    fn test_stat_signature_stable_for_unchanged_files() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a.yml");
        let b = tmp.path().join("b.yml");
        std::fs::write(&a, "l_english:\n key:0 \"value\"\n").unwrap();
        std::fs::write(&b, "l_english:\n other:0 \"value\"\n").unwrap();

        let sig1 = stat_signature_for(&[a.clone(), b.clone()]);
        let sig2 = stat_signature_for(&[b, a]);
        assert_eq!(sig1, sig2, "signature must not depend on discovery order");
    }

    #[test]
    fn test_stat_signature_changes_when_a_file_is_touched() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a.yml");
        std::fs::write(&a, "l_english:\n key:0 \"value\"\n").unwrap();

        let before = stat_signature_for(std::slice::from_ref(&a));
        std::fs::write(&a, "l_english:\n key:0 \"a different, longer value\"\n").unwrap();
        let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        filetime_set(&a, newer);

        let after = stat_signature_for(&[a]);
        assert_ne!(
            before, after,
            "touching a file's size/mtime should change the signature"
        );
    }

    #[test]
    fn test_stat_signature_changes_when_file_set_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a.yml");
        std::fs::write(&a, "l_english:\n key:0 \"value\"\n").unwrap();
        let one_file = stat_signature_for(std::slice::from_ref(&a));

        let b = tmp.path().join("b.yml");
        std::fs::write(&b, "l_english:\n other:0 \"value\"\n").unwrap();
        let two_files = stat_signature_for(&[a, b]);

        assert_ne!(
            one_file, two_files,
            "adding a file to the set should change the signature"
        );
    }

    /// The pre-#1153 serial algorithm, kept beside the tests so every signature
    /// scenario can be checked against the code the parallel collection
    /// replaced. Deliberately independent of [`stat_entry`]: it is the spec.
    fn serial_reference_signature(files: &[std::path::PathBuf]) -> u64 {
        let mut sorted: Vec<&std::path::Path> = files.iter().map(|p| p.as_path()).collect();
        sorted.sort_unstable();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for &path in &sorted {
            path.to_string_lossy().hash(&mut hasher);
            if let Ok(meta) = std::fs::metadata(path) {
                meta.len().hash(&mut hasher);
                if let Ok(modified) = meta.modified()
                    && let Ok(since_epoch) = modified.duration_since(std::time::UNIX_EPOCH)
                {
                    since_epoch.as_nanos().hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }

    #[test]
    fn test_stat_signature_borrowed_layers_match_reference_with_shared_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let present = tmp.path().join("present.yml");
        std::fs::write(&present, "l_english:").unwrap();
        let missing = tmp.path().join("missing.yml");
        let primary = [missing.clone(), present.clone()];

        for count in [1, PARALLEL_STAT_MIN_FILES] {
            let parent = vec![present.clone(); count];
            let owned: Vec<_> = primary.iter().chain(&parent).cloned().collect();
            let borrowed =
                stat_signature_for_paths(primary.iter().chain(&parent).map(|path| path.as_path()));
            assert_eq!(borrowed, serial_reference_signature(&owned));
        }
    }

    #[test]
    fn test_stat_signature_matches_the_serial_reference_across_set_mutations() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a.yml");
        let b = tmp.path().join("b.yml");
        std::fs::write(&a, "l_english:\n key:0 \"value\"\n").unwrap();
        std::fs::write(&b, "l_english:\n other:0 \"value\"\n").unwrap();
        let missing = tmp.path().join("never-created.yml");
        let other_missing = tmp.path().join("also-never-created.yml");

        for files in [
            vec![a.clone(), b.clone()],
            vec![b.clone(), a.clone()],
            vec![a.clone()],
            vec![a.clone(), a.clone(), b.clone()],
            vec![a.clone(), missing.clone(), b.clone()],
            vec![missing.clone()],
            vec![],
        ] {
            assert_eq!(
                stat_signature_for(&files),
                serial_reference_signature(&files),
                "signature diverged from the serial reference for {files:?}"
            );
        }

        // A failed stat contributes only its path string, so two missing files
        // with different names still differ, and the same missing name is
        // stable across calls.
        let left = vec![missing.clone()];
        let right = vec![other_missing];
        assert_ne!(stat_signature_for(&left), stat_signature_for(&right));
        assert_eq!(stat_signature_for(&left), stat_signature_for(&left));
    }

    #[test]
    fn test_stat_signature_parallel_path_matches_the_serial_reference() {
        let tmp = tempfile::tempdir().unwrap();
        // Past the parallel threshold, so Rayon collects the stats while the
        // reference stays serial; the digest must not be able to tell.
        let count = PARALLEL_STAT_MIN_FILES + 8;
        let mut files: Vec<std::path::PathBuf> = (0..count)
            .map(|i| tmp.path().join(format!("f_{i:05}.yml")))
            .collect();
        for file in &files {
            std::fs::write(file, format!("l_english:\n key_{file:?}:0 \"value\"\n")).unwrap();
        }
        // A touched file (both size and mtime move) plus a missing path and a
        // duplicate, all through the parallel path.
        std::fs::write(
            &files[3],
            "l_english:\n key:0 \"a different, longer value\"\n",
        )
        .unwrap();
        let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        filetime_set(&files[3], newer);
        files.push(tmp.path().join("missing.yml"));
        files.push(files[7].clone());

        let reference = serial_reference_signature(&files);
        assert_eq!(
            stat_signature_for(&files),
            reference,
            "the parallel collection changed the digest"
        );
        assert_eq!(
            stat_signature_for(&files),
            reference,
            "must be deterministic"
        );

        let reversed: Vec<_> = files.iter().rev().cloned().collect();
        assert_eq!(stat_signature_for(&reversed), reference);
    }

    #[test]
    fn test_quiet_pass_skips_on_matching_fingerprint() {
        assert!(
            quiet_pass_can_skip(true, false, (7, 1), Some((7, 1))),
            "a quiet pass with an unchanged fingerprint + generation must skip"
        );
    }

    #[test]
    fn test_quiet_pass_runs_when_file_fingerprint_differs() {
        assert!(
            !quiet_pass_can_skip(true, false, (8, 1), Some((7, 1))),
            "a changed file fingerprint must run the pass"
        );
    }

    #[test]
    fn test_quiet_pass_runs_when_generation_differs() {
        assert!(
            !quiet_pass_can_skip(true, false, (7, 2), Some((7, 1))),
            "a bumped settings generation must run the pass"
        );
    }

    #[test]
    fn test_quiet_pass_runs_on_first_pass_with_no_stored_fingerprint() {
        assert!(
            !quiet_pass_can_skip(true, false, (7, 1), None),
            "the first pass has nothing to compare against and must run"
        );
    }

    #[test]
    fn test_foreground_pass_never_skips() {
        assert!(
            !quiet_pass_can_skip(false, false, (7, 1), Some((7, 1))),
            "a foreground pass must always run"
        );
    }

    #[test]
    fn test_quiet_pass_does_not_skip_empty_walk() {
        assert!(
            !quiet_pass_can_skip(true, true, (7, 1), Some((7, 1))),
            "an empty walk must not short-circuit"
        );
    }

    fn filetime_set(path: &std::path::Path, time: std::time::SystemTime) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    #[test]
    fn test_watched_stat_sig_stable_for_unchanged_file() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("a.txt");
        std::fs::write(&f, "foo = { }\n").unwrap();
        let s1 = watched_stat_sig(&f);
        let s2 = watched_stat_sig(&f);
        assert!(s1.is_some(), "an existing file must have a signature");
        assert_eq!(s1, s2, "unchanged file must produce a stable signature");
    }

    #[test]
    fn test_watched_stat_sig_changes_on_size() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("a.txt");
        std::fs::write(&f, "foo = { }\n").unwrap();
        let before = watched_stat_sig(&f);
        std::fs::write(&f, "foo = { }\nbar = { }\n").unwrap();
        let after = watched_stat_sig(&f);
        assert_ne!(before, after, "a size change must change the signature");
    }

    #[test]
    fn test_watched_stat_sig_changes_on_mtime() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("a.txt");
        std::fs::write(&f, "foo = { }\n").unwrap();
        let before = watched_stat_sig(&f);
        let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        filetime_set(&f, newer);
        let after = watched_stat_sig(&f);
        assert_ne!(before, after, "an mtime bump must change the signature");
    }

    #[test]
    fn test_watched_stat_sig_none_for_missing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("does_not_exist.txt");
        assert!(
            watched_stat_sig(&f).is_none(),
            "a missing file has no signature, so the caller can't skip it"
        );
    }

    #[test]
    fn test_resolve_watched_deletes_excludes_changed_uris() {
        let changes: HashSet<String> = ["a".to_string()].into_iter().collect();
        let deletes: HashSet<String> = ["a".to_string(), "b".to_string()].into_iter().collect();
        let out = resolve_watched_deletes(&changes, deletes.into_iter());
        assert_eq!(
            out,
            vec!["b".to_string()],
            "a URI both deleted and changed in one window is a change, not a delete"
        );
    }

    #[test]
    fn test_resolve_watched_deletes_passes_through_pure_deletes() {
        let changes: HashSet<String> = HashSet::new();
        let deletes: HashSet<String> = ["a".to_string(), "b".to_string()].into_iter().collect();
        let mut out = resolve_watched_deletes(&changes, deletes.into_iter());
        out.sort();
        assert_eq!(
            out,
            vec!["a".to_string(), "b".to_string()],
            "deletes with no coincident change pass through unchanged"
        );
    }

    #[test]
    fn test_watched_batch_over_cap_counts_deletes_and_changes() {
        assert!(!watched_batch_over_cap(WATCHED_BULK_CAP, 0));
        assert!(watched_batch_over_cap(WATCHED_BULK_CAP, 1));
        assert!(watched_batch_over_cap(0, WATCHED_BULK_CAP + 1));
        assert!(watched_batch_over_cap(
            WATCHED_BULK_CAP / 2 + 1,
            WATCHED_BULK_CAP / 2 + 1
        ));
        assert!(!watched_batch_over_cap(
            WATCHED_BULK_CAP / 2,
            WATCHED_BULK_CAP / 2
        ));
    }

    /// An over-cap batch that loses the scan flag to a running scan requeues every
    /// delete, resource deletes included, instead of dropping them (#1067).
    #[tokio::test]
    async fn test_over_cap_batch_requeues_resource_deletes_when_a_scan_runs() {
        let backend = test_backend();
        backend.state.scan_in_progress.store(true, Ordering::SeqCst);
        let uri_of = |tail: String| {
            tower_lsp::lsp_types::Url::from_file_path(cwtools_test_support::abs_path(&tail))
                .unwrap()
                .to_string()
        };
        let changes: HashSet<String> = (0..=WATCHED_BULK_CAP)
            .map(|i| uri_of(format!("ws/common/f{i}.txt")))
            .collect();
        let texture = uri_of("ws/gfx/gone.dds".to_string());

        backend
            .process_watched_batch(changes.clone(), vec![texture.clone()])
            .await;

        assert_eq!(*backend.state.watched_pending.lock(), changes);
        assert_eq!(
            *backend.state.watched_deleted.lock(),
            HashSet::from([texture]),
            "the resource delete must wait for the next batch"
        );
    }

    /// An over-cap batch whose rescan fails is not a lost race: requeueing it would
    /// re-arm the window for a failure that repeats.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_over_cap_batch_drops_events_when_the_scan_fails() {
        let backend = test_backend();
        let tmp = tempfile::tempdir().unwrap();
        let uri = tower_lsp::lsp_types::Url::from_file_path(tmp.path().join("missing")).unwrap();
        {
            let mut config = backend.state.config.write();
            config.workspace_uri = Some(uri.as_str().into());
            config.workspace_prefix = Some(crate::paths::workspace_prefix_of(uri.as_str()));
        }
        let uri_of = |name: String| {
            tower_lsp::lsp_types::Url::from_file_path(tmp.path().join("ws").join(name))
                .unwrap()
                .to_string()
        };
        let changes: HashSet<String> = (0..=WATCHED_BULK_CAP)
            .map(|i| uri_of(format!("common/f{i}.txt")))
            .collect();

        backend
            .process_watched_batch(changes, vec![uri_of("gfx/gone.dds".to_string())])
            .await;

        assert!(backend.state.watched_pending.lock().is_empty());
        assert!(backend.state.watched_deleted.lock().is_empty());
        assert!(
            backend.state.watched_debounce.lock().is_none(),
            "a failed scan must not re-arm the batch window"
        );
    }

    async fn wait_for_clear(flag: &AtomicBool) -> bool {
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while flag.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .is_ok()
    }

    #[tokio::test]
    async fn test_scan_guard_releases_flag_on_finish() {
        let backend = test_backend();
        assert!(
            backend
                .state
                .scan_in_progress
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        );
        let guard = ScanGuard::for_scan(&backend, false);
        assert!(backend.state.scan_in_progress.load(Ordering::SeqCst));
        guard.finish().await;
        assert!(
            !backend.state.scan_in_progress.load(Ordering::SeqCst),
            "finish must release the flag"
        );
    }

    /// #204: a cancelled `workspace/executeCommand` drops the scanning future
    /// without ever reaching `finish`.
    #[tokio::test]
    async fn test_scan_guard_releases_flag_when_dropped_unfinished() {
        let backend = test_backend();
        assert!(
            backend
                .state
                .scan_in_progress
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        );
        drop(ScanGuard::for_scan(&backend, false));
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            backend.state.workspace_scan_finished.notified(),
        )
        .await
        .expect("a dropped guard must wake final-root cleanup");
        assert!(
            wait_for_clear(&backend.state.scan_in_progress).await,
            "a dropped guard must release the flag"
        );
    }

    #[tokio::test]
    async fn dropped_scan_keeps_admission_closed_until_loading_bar_publication_finishes() {
        let backend = test_backend();
        backend.state.scan_in_progress.store(true, Ordering::SeqCst);
        let state = backend.state.clone();
        let (locked, locked_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let lock_holder = tokio::spawn(async move {
            let _publication = state.loading_bar_publication_lock.lock().await;
            let _ = locked.send(());
            let _ = release_rx.await;
        });
        locked_rx.await.unwrap();

        drop(ScanGuard::for_scan(&backend, false));
        assert!(
            backend.state.scan_in_progress.load(Ordering::SeqCst),
            "a dropped scan must keep admission closed while its bar close is blocked"
        );
        let _ = release.send(());
        assert!(wait_for_clear(&backend.state.scan_in_progress).await);
        lock_holder.await.unwrap();
    }

    #[tokio::test]
    async fn test_quiet_scan_guard_releases_flag_inline_on_drop() {
        let backend = test_backend();
        assert!(
            backend
                .state
                .scan_in_progress
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        );
        drop(ScanGuard::for_scan(&backend, true));
        assert!(
            !backend.state.scan_in_progress.load(Ordering::SeqCst),
            "a quiet scan's guard must release the flag without a spawn"
        );
    }

    #[tokio::test]
    async fn test_command_guard_leaves_the_scan_flag_alone() {
        let backend = test_backend();
        backend.state.scan_in_progress.store(true, Ordering::SeqCst);
        let (completion, completed) = tokio::sync::oneshot::channel();
        drop(ScanGuard::for_command(&backend).with_drop_completion(completion));
        tokio::time::timeout(std::time::Duration::from_secs(1), completed)
            .await
            .expect("the command guard's drop task did not complete")
            .expect("the command guard's drop task was cancelled");
        assert!(
            backend.state.scan_in_progress.load(Ordering::SeqCst),
            "a command guard must not release a scan it never took"
        );
    }

    #[test]
    fn test_scan_guard_cas_rejects_second_entrant_while_held() {
        let flag = AtomicBool::new(false);
        assert!(
            flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok(),
            "first scan should win the CAS"
        );
        assert!(
            flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err(),
            "overlapping scan should lose the CAS while the first is in progress"
        );
    }

    #[tokio::test]
    async fn test_scan_guard_drop_then_reacquire_succeeds() {
        let backend = test_backend();
        assert!(
            backend
                .state
                .scan_in_progress
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        );
        drop(ScanGuard::for_scan(&backend, false));
        assert!(wait_for_clear(&backend.state.scan_in_progress).await);
        assert!(
            backend
                .state
                .scan_in_progress
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok(),
            "flag should be free again once the guard is dropped"
        );
    }

    fn ruleset_with_type(name: &str, path: &str, name_field: Option<&str>) -> RuleSet {
        let mut rs = RuleSet::new();
        rs.types.push(TypeDefinition {
            name: name.to_string(),
            name_field: name_field.map(|s| s.to_string()),
            path_options: PathOptions {
                paths: vec![path.to_string()],
                path_strict: false,
                path_file: None,
                path_extension: None,
                paths_lower: Vec::new(),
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
        rs.reindex();
        rs
    }

    fn vanilla_root() -> std::path::PathBuf {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.keep();
        path.join("vanilla")
    }

    #[test]
    fn test_index_vanilla_dir_collects_instances() {
        let rs = ruleset_with_type("foo", "common/foos", None);

        let root = vanilla_root();
        let foos = root.join("common").join("foos");
        std::fs::create_dir_all(&foos).unwrap();
        std::fs::write(foos.join("a.txt"), "foo_one = { }\nfoo_two = { }\n").unwrap();

        let table = StringTable::new();
        let (per_type, _aux) = index_vanilla_dir(&root, &rs, &table, None, "hoi4").unwrap();

        let names: Vec<&str> = per_type
            .get("foo")
            .map(|v| v.iter().map(|(_, i)| i.name.as_str()).collect())
            .unwrap_or_default();
        assert!(names.contains(&"foo_one"), "got: {:?}", names);
        assert!(names.contains(&"foo_two"), "got: {:?}", names);
    }

    #[test]
    fn test_index_vanilla_dir_writes_parse_cache() {
        let rs = ruleset_with_type("foo", "common/foos", None);
        let root = vanilla_root();
        let foos = root.join("common").join("foos");
        std::fs::create_dir_all(&foos).unwrap();
        std::fs::write(foos.join("a.txt"), "foo_one = { }\n").unwrap();
        let cache = tempfile::tempdir().unwrap();
        let table = StringTable::new();

        let (first, _) = index_vanilla_dir(&root, &rs, &table, Some(cache.path()), "hoi4").unwrap();
        assert!(first.get("foo").is_some_and(|entries| !entries.is_empty()));

        let namespace = std::fs::read_dir(cache.path().join("parse-cache"))
            .unwrap()
            .flatten()
            .next()
            .unwrap()
            .path();
        assert!(
            std::fs::read_dir(namespace)
                .unwrap()
                .flatten()
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "cwb"))
        );

        let (second, _) =
            index_vanilla_dir(&root, &rs, &table, Some(cache.path()), "hoi4").unwrap();
        assert!(second.get("foo").is_some_and(|entries| !entries.is_empty()));
    }

    #[test]
    fn test_index_vanilla_dir_uses_name_field() {
        let rs = ruleset_with_type("foo", "common/foos", Some("name"));

        let root = vanilla_root();
        let foos = root.join("common").join("foos");
        std::fs::create_dir_all(&foos).unwrap();
        std::fs::write(
            foos.join("a.txt"),
            "foo_one = { name = real_name_a }\nfoo_two = { name = real_name_b }\n",
        )
        .unwrap();

        let table = StringTable::new();
        let (per_type, _aux) = index_vanilla_dir(&root, &rs, &table, None, "hoi4").unwrap();

        let names: Vec<&str> = per_type
            .get("foo")
            .map(|v| v.iter().map(|(_, i)| i.name.as_str()).collect())
            .unwrap_or_default();
        assert!(
            names.contains(&"real_name_a"),
            "name_field instance not extracted: {:?}",
            names
        );
        assert!(
            names.contains(&"real_name_b"),
            "name_field instance not extracted: {:?}",
            names
        );
        assert!(
            !names.contains(&"foo_one"),
            "node key should not be used when name_field is set: {:?}",
            names
        );
    }

    #[test]
    fn test_index_vanilla_dir_no_matching_path_is_empty() {
        let rs = ruleset_with_type("foo", "common/foos", None);

        let root = vanilla_root();
        std::fs::create_dir_all(root.join("other")).unwrap();

        let table = StringTable::new();
        let (per_type, _aux) = index_vanilla_dir(&root, &rs, &table, None, "hoi4").unwrap();
        assert!(
            per_type.is_empty(),
            "no matching path should yield an empty index, got: {:?}",
            per_type
        );
    }

    #[test]
    fn test_index_vanilla_dir_skips_unparseable_files() {
        let rs = ruleset_with_type("foo", "common/foos", None);

        let root = vanilla_root();
        let foos = root.join("common").join("foos");
        std::fs::create_dir_all(&foos).unwrap();
        std::fs::write(foos.join("good.txt"), "foo_one = { }\n").unwrap();
        std::fs::write(foos.join("bad.txt"), "}\n").unwrap();

        let table = StringTable::new();
        let (per_type, _aux) = index_vanilla_dir(&root, &rs, &table, None, "hoi4").unwrap();

        let entries = per_type.get("foo").cloned().unwrap_or_default();
        let names: Vec<&str> = entries.iter().map(|(_, i)| i.name.as_str()).collect();
        assert!(
            names.contains(&"foo_one"),
            "valid instance should still be collected despite a bad file: {:?}",
            names
        );
        assert!(
            entries
                .iter()
                .any(|(uri, _)| uri.replace('\\', "/").ends_with("common/foos/good.txt")),
            "instance should carry its source path, got: {:?}",
            entries.iter().map(|(u, _)| u.as_ref()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_index_vanilla_dir_aux_contains_file_paths() {
        let rs = ruleset_with_type("foo", "common/foos", None);

        let root = vanilla_root();
        let foos = root.join("common").join("foos");
        std::fs::create_dir_all(&foos).unwrap();
        std::fs::write(foos.join("a.txt"), "foo_one = { }\n").unwrap();

        let table = StringTable::new();
        let (_per_type, aux) = index_vanilla_dir(&root, &rs, &table, None, "hoi4").unwrap();
        let logical = aux
            .file_paths
            .iter()
            .map(|p| p.replace('\\', "/"))
            .find(|p| p.ends_with("common/foos/a.txt"));
        assert!(
            logical.is_some(),
            "aux should contain the logical file path, got: {:?}",
            aux.file_paths
        );
    }

    #[tokio::test]
    async fn test_vanilla_merge_populates_the_file_index() {
        // CW113 is gated on a non-empty file index, which stayed empty in the editor (#283).
        // Both halves have to be there; vanilla alone would flag every reference to a mod file.
        let backend = test_backend();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("mod");
        std::fs::create_dir_all(root.join("gfx")).unwrap();
        std::fs::write(root.join("gfx").join("mod_icon.dds"), b"").unwrap();
        {
            let mut config = backend.state.config.write();
            config.language = "hoi4".into();
            config.workspace_roots = vec![root];
        }

        backend.stage_vanilla_payload(cwtools_info::vanilla_cache::VanillaCacheData {
            per_type: std::collections::HashMap::new(),
            aux: cwtools_info::vanilla_cache::VanillaCacheAux {
                file_paths: vec![
                    "gfx/vanilla_icon.dds".into(),
                    "integrated_dlc/pack/sound/cze/idle.wav".into(),
                ],
                ..Default::default()
            },
        });
        backend.merge_pending_vanilla_index().unwrap();

        let info = backend.state.info_service.read();
        assert!(info.type_index.file_index.contains("sound/cze/idle.wav"));
        assert!(
            info.type_index.file_index.contains("gfx/vanilla_icon.dds"),
            "cached base-game paths must reach the file index"
        );
        assert!(
            info.type_index.file_index.contains("gfx/mod_icon.dds"),
            "the workspace's own files must reach the file index"
        );
    }

    #[test]
    fn test_index_vanilla_dir_respects_path_strict() {
        let mut rs = ruleset_with_type("foo", "common/foos", None);
        rs.types[0].path_options.path_strict = true;
        rs.reindex();

        let root = vanilla_root();
        let foos = root.join("common").join("foos");
        let sibling = root.join("common").join("bars");
        std::fs::create_dir_all(&foos).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(foos.join("a.txt"), "foo_one = { }\n").unwrap();
        std::fs::write(sibling.join("b.txt"), "foo_two = { }\n").unwrap();

        let table = StringTable::new();
        let (per_type, _aux) = index_vanilla_dir(&root, &rs, &table, None, "hoi4").unwrap();

        let names: Vec<&str> = per_type
            .get("foo")
            .map(|v| v.iter().map(|(_, i)| i.name.as_str()).collect())
            .unwrap_or_default();
        assert!(names.contains(&"foo_one"), "got: {:?}", names);
        assert!(
            !names.contains(&"foo_two"),
            "path_strict must not match sibling path, got: {:?}",
            names
        );
    }

    #[test]
    fn test_discover_vanilla_dir_known_game_maps_folder() {
        for game in ["hoi4", "stellaris", "eu4", "ck3", "vic3", "eu5"] {
            let _ = discover_vanilla_dir(game);
        }
        assert!(discover_vanilla_dir("nexus_games").is_none());
    }

    fn modifier_ruleset(name: &str) -> Arc<RuleSet> {
        let mut rs = RuleSet::new();
        rs.modifiers.push((name.to_string(), "country".to_string()));
        Arc::new(rs)
    }

    fn keys_of(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn test_store_modifier_data_skips_keys_from_a_replaced_ruleset() {
        let old = modifier_ruleset("old_modifier");
        let new = modifier_ruleset("new_modifier");
        let mut rules = crate::state::RuleData::new();
        rules.ruleset = Some(new.clone());

        rules.store_modifier_data(
            Some(&old),
            keys_of(&["old_modifier"]),
            std::collections::HashMap::new(),
        );
        assert!(
            rules.modifier_keys.is_empty(),
            "keys built from a replaced ruleset must not be stored"
        );

        rules.store_modifier_data(
            Some(&new),
            keys_of(&["new_modifier"]),
            std::collections::HashMap::new(),
        );
        assert_eq!(*rules.modifier_keys, keys_of(&["new_modifier"]));
    }

    #[test]
    fn test_store_modifier_data_skips_when_only_one_side_has_a_ruleset() {
        let rs = modifier_ruleset("a_modifier");
        let mut rules = crate::state::RuleData::new();

        rules.store_modifier_data(
            Some(&rs),
            keys_of(&["a_modifier"]),
            std::collections::HashMap::new(),
        );
        assert!(rules.modifier_keys.is_empty(), "ruleset was cleared");

        rules.ruleset = Some(rs);
        rules.store_modifier_data(None, keys_of(&["stale"]), std::collections::HashMap::new());
        assert!(rules.modifier_keys.is_empty(), "ruleset appeared mid-build");

        rules.ruleset = None;
        rules.store_modifier_data(None, keys_of(&["kept"]), std::collections::HashMap::new());
        assert_eq!(*rules.modifier_keys, keys_of(&["kept"]));
    }

    #[test]
    fn test_rebuild_modifier_keys_follows_a_replaced_ruleset() {
        let backend = test_backend();
        backend.state.rules.write().ruleset = Some(modifier_ruleset("old_modifier"));
        backend.rebuild_modifier_keys();
        assert_eq!(
            *backend.state.rules.read().modifier_keys,
            keys_of(&["old_modifier"])
        );

        backend.state.rules.write().ruleset = Some(modifier_ruleset("new_modifier"));
        backend.rebuild_modifier_keys();
        let rules = backend.state.rules.read();
        assert_eq!(*rules.modifier_keys, keys_of(&["new_modifier"]));
        assert_eq!(
            rules.modifier_scopes.keys().collect::<Vec<_>>(),
            vec!["new_modifier"]
        );
    }
}
