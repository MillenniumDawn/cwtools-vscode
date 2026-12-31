//! The server's shared state: settings, rules, the base game, open documents and the caches
//! built from them. Lock order is noted at the types that take part in it.

#[cfg(test)]
use parking_lot::Condvar;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tower_lsp::Client;
use tower_lsp::lsp_types::*;
use tracing::Instrument as _;

use cwtools_file_manager::file_manager::LayerShadow;
use cwtools_info::{IndexedUseSite, TypeInstance, UseSite};
use cwtools_parser::ast::ParsedFile;
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::StringTable;
use cwtools_validation::{CancelFlag, InlineScripts, references};

use crate::scan::ScanSummary;
use crate::validate::NameTokens;

pub(crate) use crate::loc_locations::LocLocations;
pub(crate) use crate::loc_text::LocText;

/// Where a test may park a background pipeline mid-flight so it can observe
/// the state in between. Pass 2 of the workspace scan has three points; the
/// watched batch has one at the top of every per-file iteration, outside the
/// validation permit (#477). Validation has one inside its synchronous phase.
/// The open-buffer uses of a scan have one inside their rayon region (#1152), and its
/// type-uses merge has one before it takes the `type_uses` write guard (#1163).
/// A scan has one before it merges parsed files into the index, and one right after it
/// releases its type index snapshot (#1321).
/// The base-game merge has one after its filesystem work, before its locks. Staging
/// has one after its payload is in place and clearing one before its index cleanup,
/// both inside the publication fence.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoldPoint {
    ScanBeforeMerge,
    ScanAfterVanilla,
    VanillaMergeIo,
    VanillaStageAfterPayload,
    VanillaClearBeforeInfo,
    Pass2Before,
    Pass2Mid,
    Pass2After,
    OpenUses,
    Pass2SnapshotDropped,
    TypeUsesMerge,
    DependentSnapshot,
    WatchedFile,
    ValidatePrepared,
    ValidateBeforeAcceptance,
    LocParsed,
    DependentUsesPrepared,
    ColorWalk,
    InlayWalk,
    HighlightWalk,
    WorkspaceSymbolWalk,
    NestedSymbolWalk,
    FlatSymbolWalk,
    LocSymbolWalk,
    PrepareRenameWalk,
    GotoWalk,
    ReferencesWalk,
    LocCursorTextWalk,
    LocCursorRuleWalk,
    ReferencesResultWalk,
    LocRenameScanWalk,
    LocDefinitionsWalk,
    LocDefinitionsResultWalk,
    CwtCursorWalk,
    NavigationSnapshotWalk,
    NavigationTextSnapshotWalk,
    ExportSweepSnapshot,
    LoadingBarActiveChecked,
}

/// A one-shot condvar gate: the first `hold` at the configured point blocks
/// until `release`; later holds pass through.
#[cfg(test)]
pub(crate) struct HoldGate {
    hold_at: HoldPoint,
    state: Mutex<HoldGateState>,
    cv: Condvar,
}

#[cfg(test)]
struct HoldGateState {
    arrived: bool,
    released: bool,
}

#[cfg(test)]
impl HoldGate {
    pub(crate) fn new(hold_at: HoldPoint) -> Arc<Self> {
        Arc::new(Self {
            hold_at,
            state: Mutex::new(HoldGateState {
                arrived: false,
                released: false,
            }),
            cv: Condvar::new(),
        })
    }

    pub(crate) fn hold(&self, point: HoldPoint) {
        if self.hold_at != point {
            return;
        }
        let mut st = self.state.lock();
        if st.arrived {
            return;
        }
        st.arrived = true;
        self.cv.notify_all();
        while !st.released {
            self.cv.wait(&mut st);
        }
    }

    pub(crate) fn has_arrived(&self) -> bool {
        self.state.lock().arrived
    }

    pub(crate) fn release(&self) {
        let mut st = self.state.lock();
        st.released = true;
        self.cv.notify_all();
    }
}

pub(crate) struct Config {
    pub(crate) language: String,
    pub(crate) workspace_uri: Option<Arc<str>>,
    pub(crate) workspace_prefix: Option<Arc<str>>,
    pub(crate) workspace_roots: Vec<std::path::PathBuf>,
    pub(crate) authorized_roots: Arc<[std::path::PathBuf]>,
    pub(crate) editable_roots: Arc<[std::path::PathBuf]>,
    pub(crate) vanilla_dir: Option<std::path::PathBuf>,
    /// The base-game cache that the client supplies, used before `vanilla_dir`.
    pub(crate) vanilla_cache: Option<std::path::PathBuf>,
    /// Parent mods in load order (#786): indexed between the base game and
    /// the workspace, readable but never edited or diagnosed.
    pub(crate) parent_roots: Vec<std::path::PathBuf>,
    pub(crate) cache_dir: Option<std::path::PathBuf>,
    pub(crate) loc_languages: Option<Vec<cwtools_localization::Lang>>,
    pub(crate) ignore_file_patterns: Vec<String>,
    pub(crate) ignore_dir_patterns: Vec<String>,
    pub(crate) ignored_error_codes: Vec<String>,
    pub(crate) rules_dir: Option<std::path::PathBuf>,
    /// The client downloaded `rules_dir`, so the user cannot correct a mistake in it.
    pub(crate) rules_managed: bool,
    pub(crate) defer_initial_scan: bool,
    pub(crate) scope_checks: bool,
    pub(crate) var_checks: bool,
    pub(crate) background_reindex_interval_minutes: u64,
    pub(crate) background_reindex_idle_seconds: u64,
    pub(crate) workspace_wide_diagnostics: bool,
    /// Position encoding negotiated with the client. LSP defaults to UTF-16.
    pub(crate) position_encoding: tower_lsp::lsp_types::PositionEncodingKind,
    pub(crate) formatting: cwtools_parser::format::FormatOptions,
}

impl Config {
    pub(crate) fn new() -> Self {
        let (scope_checks, var_checks) = cwtools_validation::checks_from_env();
        Self {
            language: "paradox".to_string(),
            workspace_uri: None,
            workspace_prefix: None,
            workspace_roots: Vec::new(),
            authorized_roots: Arc::from([]),
            editable_roots: Arc::from([]),
            vanilla_dir: None,
            vanilla_cache: None,
            parent_roots: Vec::new(),
            cache_dir: None,
            loc_languages: None,
            ignore_file_patterns: Vec::new(),
            ignore_dir_patterns: Vec::new(),
            ignored_error_codes: Vec::new(),
            rules_dir: None,
            rules_managed: false,
            defer_initial_scan: false,
            scope_checks,
            var_checks,
            background_reindex_interval_minutes: 0,
            background_reindex_idle_seconds: 15,
            workspace_wide_diagnostics: true,
            position_encoding: tower_lsp::lsp_types::PositionEncodingKind::UTF16,
            formatting: cwtools_parser::format::FormatOptions::default(),
        }
    }

    pub(crate) fn game(&self) -> Option<cwtools_game::constants::Game> {
        cwtools_game::constants::Game::from_str(&self.language)
    }

    /// What the `replace_path`s of the mod and its parents hide of the base game.
    pub(crate) fn replacement_shadow(&self) -> LayerShadow {
        let primary = self.workspace_roots.first();
        primary.map_or_else(LayerShadow::default, |primary| {
            cwtools_driver::vanilla_replacement_shadow(primary, &self.parent_roots)
        })
    }

    pub(crate) fn refresh_roots(&mut self) {
        let editable: Vec<std::path::PathBuf> = self
            .workspace_roots
            .iter()
            .filter_map(|root| std::fs::canonicalize(root).ok())
            .collect();
        let vanilla = self
            .vanilla_dir
            .iter()
            .filter_map(|root| std::fs::canonicalize(root).ok());
        let parents = self
            .parent_roots
            .iter()
            .filter_map(|root| std::fs::canonicalize(root).ok());
        let rules = self
            .rules_dir
            .iter()
            .filter_map(|root| std::fs::canonicalize(root).ok())
            .filter(|root| !editable.iter().any(|workspace| workspace.starts_with(root)));
        self.authorized_roots = editable
            .iter()
            .cloned()
            .chain(vanilla)
            .chain(parents)
            .chain(rules)
            .collect();
        self.editable_roots = editable.into();
    }
}

/// What completion needs to offer an expanded modifier key.
pub struct Modifier {
    /// The key as it is defined, when that is not all lowercase.
    pub(crate) spelling: Option<Box<str>>,
    /// One immutable list per category, shared by its keys.
    pub(crate) scopes: Arc<[String]>,
}

/// Every expanded modifier key, in lowercase.
pub(crate) type ModifierScopes = HashMap<String, Modifier>;

pub(crate) struct RuleData {
    pub(crate) ruleset: Option<Arc<RuleSet>>,
    pub(crate) scope_registry: Option<Arc<cwtools_game::scope_registry::ScopeRegistry>>,
    /// Cached modifier-key set; rebuilt after ruleset load and after each full workspace
    /// scan when the type index is complete. `Arc` so the workspace scan snapshots it with a
    /// cheap refcount bump instead of deep-copying the whole set (#78).
    pub(crate) modifier_keys: Arc<HashSet<String>>,
    pub(crate) modifier_scopes: Arc<ModifierScopes>,
}

impl RuleData {
    pub(crate) fn new() -> Self {
        Self {
            ruleset: None,
            scope_registry: None,
            modifier_keys: Arc::new(HashSet::new()),
            modifier_scopes: Arc::new(HashMap::new()),
        }
    }

    /// Store modifier data built from `snapshot`, unless the ruleset was replaced since.
    pub(crate) fn store_modifier_data(
        &mut self,
        snapshot: Option<&Arc<RuleSet>>,
        keys: HashSet<String>,
        scopes: ModifierScopes,
    ) {
        if self.ruleset.as_ref().map(Arc::as_ptr) == snapshot.map(Arc::as_ptr) {
            self.modifier_keys = Arc::new(keys);
            self.modifier_scopes = Arc::new(scopes);
        }
    }
}

/// Mutable base-game payload. Its pieces are staged and consumed at different
/// times, so a merge takes only the pending index while retaining the auxiliary
/// data for later workspace and localization rebuilds. Retained payloads are
/// shared through `Arc` so merges consume them without deep clones (#1154).
///
/// LOCK ORDER: vanilla publication nests vanilla_state -> info_service -> config; rule
/// updates nest vanilla_state -> rules -> info_service. Release them before doing I/O:
/// do the filesystem work first, then re-check `publication_revision` under the locks.
/// Other multi-lock paths document their order at their use sites.
#[derive(Default)]
pub(crate) struct VanillaState {
    #[allow(clippy::type_complexity)]
    pub(crate) index: Option<HashMap<String, Vec<(Arc<str>, TypeInstance)>>>,
    /// URIs from the most recent merge. Kept through clear/reload so the next
    /// merge can remove their previous provenance from the type index.
    pub(crate) merged_uris: HashSet<Arc<str>>,
    #[allow(clippy::type_complexity)]
    pub(crate) loc_keys: Option<Vec<(String, Vec<String>)>>,
    pub(crate) file_paths: Option<Arc<Vec<String>>>,
    pub(crate) var_names: Option<Arc<Vec<String>>>,
    pub(crate) scripted_loc_names: Option<Arc<Vec<String>>>,
    pub(crate) scripted_gui_names: Option<Arc<Vec<String>>>,
    /// Shape hash of the ruleset this payload was built under. `None` for a payload of unknown
    /// origin (a client-supplied cache), which a rules reload keeps.
    pub(crate) rules_shape: Option<String>,
    /// What hides base-game files: the `replace_path`s and the files of the mod and its
    /// parents, as the last scan found them.
    pub(crate) shadow: Arc<LayerShadow>,
    /// [`Self::view_under`] the shadow this payload was put together for.
    pub(crate) view: u64,
    /// Revisions protected by `vanilla_state`, to order overlapping walks of the
    /// same retained payload, including an attempted walk that later fails.
    pub(crate) merge_attempt_revision: u64,
    pub(crate) publication_revision: u64,
}

impl VanillaState {
    /// Tells apart what `shadow` leaves of the base game: a number that changes when the mod
    /// replaces another base-game file, and not with every new file of the mod.
    pub(crate) fn view_under(&self, shadow: &LayerShadow) -> u64 {
        use std::hash::{Hash, Hasher};

        let mut view = std::hash::DefaultHasher::new();
        shadow.replacement_fingerprint().hash(&mut view);
        let paths = self.file_paths.iter().flat_map(|paths| paths.iter());
        for hidden in paths.filter(|path| shadow.hides(path)) {
            hidden.hash(&mut view);
        }
        view.finish()
    }
}

#[derive(Default)]
pub(crate) struct PendingExportSweep {
    pub(crate) revision: u64,
    pub(crate) pending: bool,
    pub(crate) full: bool,
    pub(crate) names: NameTokens,
}

impl PendingExportSweep {
    /// Queue the open files that use one of `names`, or all of them when it is empty.
    pub(crate) fn add(&mut self, names: NameTokens) {
        self.revision = self.revision.wrapping_add(1);
        self.pending = true;
        self.full |= names.is_empty();
        self.names.extend(names);
    }
}

/// One write to the inline-script registry from an open-buffer refresh or a watched
/// delete, kept so a full scan can replay it over the registry snapshot it built
/// earlier (#1239).
pub(crate) enum InlineScriptMutation {
    Changed {
        logical_path: String,
        ast: Arc<ParsedFile>,
    },
    Removed {
        logical_path: String,
    },
}

/// Registry writes to replay over one scan's inline-script snapshot, in arrival order
/// and only while that snapshot is in flight (#1239). The log keys nothing of its own:
/// the replay runs through `InlineScripts`, whose canonical call names collapse path
/// spellings, and arrival order is what makes the newest write per script win.
#[derive(Default)]
pub(crate) struct InlineScriptMutationLog {
    capturing: bool,
    mutations: Vec<InlineScriptMutation>,
}

impl InlineScriptMutationLog {
    /// Keep `mutation` for the scan whose snapshot window is open. Outside one nothing
    /// is retained: the live registry already holds the write and the next snapshot
    /// reads the same state (#1239).
    pub(crate) fn record(&mut self, mutation: InlineScriptMutation) {
        if self.capturing {
            self.mutations.push(mutation);
        }
    }

    fn close(&mut self) -> Vec<InlineScriptMutation> {
        self.capturing = false;
        std::mem::take(&mut self.mutations)
    }

    /// How many writes the open window holds, so a test can see that nothing is
    /// retained between scans or after a cancelled one (#1239).
    #[cfg(test)]
    pub(crate) fn captured_len(&self) -> usize {
        self.mutations.len()
    }
}

/// One scan's capture window over [`InlineScriptMutationLog`]. Opened just before the
/// scan builds its registry snapshot and consumed by its install, so every write that
/// can beat the snapshot is replayed over it. Dropping it unconsumed — a cancelled or
/// failed pass — closes the window and clears the writes, so nothing outlives the
/// snapshot it belonged to (#1239).
pub(crate) struct InlineScriptMutationWindow<'a> {
    log: &'a parking_lot::Mutex<InlineScriptMutationLog>,
    consumed: bool,
}

impl<'a> InlineScriptMutationWindow<'a> {
    pub(crate) fn open(log: &'a parking_lot::Mutex<InlineScriptMutationLog>) -> Self {
        let mut state = log.lock();
        state.capturing = true;
        state.mutations.clear();
        Self {
            log,
            consumed: false,
        }
    }

    /// The writes recorded since [`open`](Self::open), in arrival order.
    pub(crate) fn take(mut self) -> Vec<InlineScriptMutation> {
        self.consumed = true;
        self.log.lock().close()
    }
}

impl Drop for InlineScriptMutationWindow<'_> {
    fn drop(&mut self) {
        if !self.consumed {
            self.log.lock().close();
        }
    }
}

pub(crate) struct DocumentState {
    /// Orders versioned diagnostic sends against document version changes. A
    /// validation may finish while didChange is queued, so the version check
    /// and its client send must be one serialized operation.
    pub(crate) diagnostic_publication_lock: tokio::sync::Mutex<()>,
    pub(crate) loading_bar_publication_lock: tokio::sync::Mutex<()>,
    pub(crate) baseline: Mutex<crate::baseline_runtime::State>,
    pub(crate) documents: Mutex<DocumentStore>,
    pub(crate) config: parking_lot::RwLock<Config>,
    pub(crate) workspace_roots_generation: AtomicU64,
    pub(crate) workspace_scan_finished: tokio::sync::Notify,
    pub(crate) rules: parking_lot::RwLock<RuleData>,
    /// Held across a whole `rebuild_modifier_keys` so rebuilds store in the order they start.
    /// Only that function takes it, outside every other lock.
    pub(crate) modifier_rebuild_lock: parking_lot::Mutex<()>,
    pub(crate) string_table: StringTable,
    pub(crate) info_service: parking_lot::RwLock<cwtools_info::InfoService>,
    pub(crate) vanilla_state: Mutex<VanillaState>,
    /// The base-game install's loc maps, reused for the session (#89): vanilla loc cannot
    /// change while the editor runs. Dropped by `cacheVanilla` / `clearAllCaches`, which is
    /// how a user who updated the game picks up the new files.
    #[allow(clippy::type_complexity)]
    pub(crate) vanilla_loc:
        Mutex<Option<(crate::scan::VanillaLocKey, Arc<crate::scan::VanillaLoc>)>>,
    /// Parent-mod loc (#786), rebuilt only when the parent files themselves
    /// change, not on every workspace loc edit.
    #[allow(clippy::type_complexity)]
    pub(crate) parent_loc: Mutex<Option<(crate::scan::ParentLocKey, Arc<crate::scan::VanillaLoc>)>>,
    pub(crate) loc_index: parking_lot::RwLock<Option<Arc<cwtools_localization::LocIndex>>>,
    /// The mod's `common/inline_scripts` bodies, so an `inline_script` call site expands and
    /// validates against them instead of standing unchecked (#259). The editor's counterpart
    /// of the batch driver's `Session::inline_scripts`, rebuilt wholesale on each full scan.
    pub(crate) inline_scripts: parking_lot::RwLock<InlineScripts>,
    /// Registry writes from open-buffer refreshes and watched deletes, captured only
    /// while a scan's registry snapshot is in flight and replayed over it at install
    /// (#1239).
    pub(crate) inline_script_mutations: parking_lot::Mutex<InlineScriptMutationLog>,
    pub(crate) loc_key_index: parking_lot::RwLock<Option<Arc<crate::completion::LocKeyIndex>>>,
    pub(crate) loc_text: parking_lot::RwLock<LocText>,
    pub(crate) loc_locations: parking_lot::RwLock<LocLocations>,
    /// Live loc keys (lowercased) of currently-open loc files, keyed by URI. Overlays the
    /// scanned `loc_index` so a key added to an open `.yml` resolves in `$ref$` checks
    /// without a full rescan (#36). It only adds keys, never subtracts from the baseline.
    pub(crate) loc_live_overlay: parking_lot::RwLock<HashMap<String, HashSet<String>>>,
    pub(crate) loc_watched_overlay: parking_lot::RwLock<HashMap<String, HashSet<String>>>,
    pub(crate) loc_overlay_revision: AtomicU64,
    /// Word filters of closed script files, so a loc key lookup reads only files that can hold it (#1432).
    pub(crate) script_word_filters: parking_lot::Mutex<crate::navigation::ScriptWordFilters>,
    pub(crate) loc_overlay_keys_cache: parking_lot::Mutex<Option<(u64, Arc<HashSet<String>>)>>,
    pub(crate) loc_ref_names_cache: parking_lot::Mutex<Option<(u64, Arc<HashSet<String>>)>>,
    pub(crate) hover_show_all_languages: std::sync::atomic::AtomicBool,
    pub(crate) hover_debug: std::sync::atomic::AtomicBool,
    /// When `true` (the `hover.scopeDisplay = "resolved"` setting), hover adds a `Resolves to`
    /// line showing the scope the hovered link/keyword evaluates to, alongside the ambient
    /// current scope. Off by default, where the ambient scope is shown alone (#37).
    pub(crate) hover_resolved_scope: std::sync::atomic::AtomicBool,
    pub(crate) inlay_hints_loc_titles: std::sync::atomic::AtomicBool,
    pub(crate) inlay_hints_scopes: std::sync::atomic::AtomicBool,
    pub(crate) hierarchical_symbols: std::sync::atomic::AtomicBool,
    pub(crate) workspace_edit_document_changes: std::sync::atomic::AtomicBool,
    pub(crate) completion_label_details: std::sync::atomic::AtomicBool,
    pub(crate) client_work_done_progress: std::sync::atomic::AtomicBool,
    pub(crate) semantic_tokens_refresh_support: std::sync::atomic::AtomicBool,
    pub(crate) code_lens_refresh_support: std::sync::atomic::AtomicBool,
    pub(crate) watched_files_dynamic_registration: std::sync::atomic::AtomicBool,
    pub(crate) scan_progress_active: std::sync::atomic::AtomicBool,
    pub(crate) command_cancels: parking_lot::Mutex<HashMap<String, Arc<AtomicBool>>>,
    pub(crate) loading_bar_active: std::sync::atomic::AtomicBool,
    pub(crate) index_ready: std::sync::atomic::AtomicBool,
    pub(crate) handshake_complete: std::sync::atomic::AtomicBool,
    /// Broken-`.cwt` diagnostics, parked because the rules load runs inside `initialize`
    /// where the gate above would swallow them (#98).
    pub(crate) deferred_rule_diagnostics: parking_lot::Mutex<Vec<(String, Vec<Diagnostic>)>>,
    /// The rules load's user-visible messages (per-error log lines, the error toast), parked
    /// the same way as the diagnostics above (#98).
    pub(crate) deferred_rules_messages: parking_lot::Mutex<Vec<DeferredRulesMessage>>,
    pub(crate) last_rules_toast: parking_lot::Mutex<Option<String>>,
    /// Unclosed-quote format refusals already shown, so format on save does not repeat the toast.
    pub(crate) format_refusal_toasts: parking_lot::Mutex<HashSet<(String, u32)>>,
    /// Document open/change refusals already warned about, keyed by URI and reason, so one
    /// refusal toasts once (#1137). An entry is dropped when the URI is admitted or closed.
    pub(crate) document_refusal_toasts: parking_lot::Mutex<HashSet<(String, &'static str)>>,
    /// What the last rules load found wrong, by file. An open file shows its live lint instead,
    /// and gets these back when it closes.
    pub(crate) rule_diagnostics: parking_lot::Mutex<HashMap<String, Vec<Diagnostic>>>,
    pub(crate) published_loc_uris: parking_lot::Mutex<HashSet<String>>,
    pub(crate) edit_generation: AtomicU64,
    /// Case-folded content hashes, not `StringId`s: a token interned into a
    /// document's mid-edit overlay and the same name interned into the base table
    /// are different ids, so the dependent sweep would silently skip the document
    /// (#475).
    pub(crate) doc_tokens: parking_lot::RwLock<HashMap<String, HashSet<u64>>>,
    /// Tokens of names whose open dependents still need a sweep: queued by paths that do
    /// not sweep themselves, re-queued when a sweep is superseded.
    pub(crate) pending_changed_names: Mutex<NameTokens>,
    pub(crate) pending_export_sweep: Mutex<PendingExportSweep>,
    pub(crate) type_uses: parking_lot::RwLock<HashMap<String, references::UsedInstances>>,
    #[allow(clippy::type_complexity)]
    pub(crate) type_uses_merged: parking_lot::Mutex<Option<(u64, Arc<references::UsedInstances>)>>,
    pub(crate) type_uses_revision: AtomicU64,
    pub(crate) vanilla_merged: std::sync::atomic::AtomicBool,
    pub(crate) scan_in_progress: AtomicBool,
    /// Set by `shutdown` (#1146); the watch also wakes the reindex loop's sleeps.
    pub(crate) shutdown: tokio::sync::watch::Sender<bool>,
    pub(crate) debounce_handles: Mutex<HashMap<String, DebounceTask>>,
    pub(crate) next_debounce_id: AtomicU64,
    pub(crate) validation_permits: tokio::sync::Semaphore,
    pub(crate) info_revision: AtomicU64,
    pub(crate) fallback_cache: parking_lot::Mutex<Option<CompletionCacheEntry>>,
    pub(crate) fresh_ast_cache: parking_lot::Mutex<Option<FreshAst>>,
    pub(crate) completion_generation: parking_lot::Mutex<HashMap<String, u64>>,
    pub(crate) next_completion_id: AtomicU64,
    pub(crate) last_loc_signature: parking_lot::Mutex<Option<u64>>,
    #[allow(clippy::type_complexity)]
    pub(crate) loc_discovery_cache:
        parking_lot::Mutex<Option<(std::path::PathBuf, Vec<std::path::PathBuf>, Option<u64>)>>,
    pub(crate) last_scan_fingerprint: parking_lot::Mutex<Option<(u64, u64)>>,
    #[cfg(test)]
    pub(crate) hold_gate: parking_lot::Mutex<Option<Arc<HoldGate>>>,
    #[cfg(test)]
    pub(crate) navigation_snapshot_budget_override: parking_lot::Mutex<Option<usize>>,
    #[cfg(test)]
    pub(crate) workspace_scan_budget_override: parking_lot::Mutex<Option<u64>>,
    #[cfg(test)]
    pub(crate) loc_scan_budget_override:
        parking_lot::Mutex<Option<cwtools_file_manager::file_manager::ScanBudget>>,
    #[cfg(test)]
    pub(crate) vanilla_loader_override: parking_lot::Mutex<Option<crate::scan::VanillaLoader>>,
    #[cfg(test)]
    pub(crate) file_index_builder_override:
        parking_lot::Mutex<Option<crate::scan::FileIndexBuilder>>,
    #[cfg(test)]
    pub(crate) scan_source_reads: std::sync::atomic::AtomicUsize,
    pub(crate) settings_generation: AtomicU64,
    pub(crate) start: std::time::Instant,
    pub(crate) last_activity_ms: AtomicU64,
    /// URIs of non-open watched files (create/modify) waiting for the next coalescing window,
    /// so a burst of `didChangeWatchedFiles` events collapses into one drain (#90).
    pub(crate) watched_pending: Mutex<HashSet<String>>,
    /// The `watched_pending` URIs that arrived as CREATED. Only these can be a moved-in
    /// folder to expand; a folder reported CHANGED is not walked.
    pub(crate) watched_created: Mutex<HashSet<String>>,
    pub(crate) watched_deleted: Mutex<HashSet<String>>,
    pub(crate) watched_debounce: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(crate) watched_signatures: Mutex<HashMap<String, (u64, u128)>>,
    /// Stat signature of the `map/definition.csv` the last scan read, or of there being none.
    pub(crate) province_map_stamp: Mutex<Option<u64>>,
    /// The province list revision the reports were last brought up to date with. Held while
    /// publishing, so an older report cannot follow a newer one.
    pub(crate) province_report_revision: tokio::sync::Mutex<u64>,
    /// Per-URI cached semantic tokens for `full/delta` support. `None` when never requested
    /// or after invalidation (file change, rename, encoding switch, rules reload). Bounded by
    /// distinct URIs that requested tokens.
    pub(crate) semantic_tokens_cache: Mutex<SemanticCache>,
    pub(crate) semantic_tokens_seq: AtomicU64,
    pub(crate) fixable_edits: Mutex<HashMap<String, FixableEdits>>,
    pub(crate) last_scan_summary: Mutex<Option<ScanSummary>>,
    pub(crate) published_workspace_uris: Mutex<HashSet<String>>,
    /// Document and workspace notifications run here rather than on the message
    /// pump, in the order the client sent them (#470).
    pub(crate) notifications: NotificationQueue,
}

pub(crate) struct LocOverlayWrite<'a> {
    pub(crate) guard: parking_lot::RwLockWriteGuard<'a, HashMap<String, HashSet<String>>>,
    pub(crate) revision: &'a AtomicU64,
}

impl std::ops::Deref for LocOverlayWrite<'_> {
    type Target = HashMap<String, HashSet<String>>;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl std::ops::DerefMut for LocOverlayWrite<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for LocOverlayWrite<'_> {
    fn drop(&mut self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
}

pub(crate) struct CompletionCacheEntry {
    pub(crate) revision: u64,
    pub(crate) items: Vec<CompletionItem>,
}

pub(crate) const MAX_DOCUMENT_URI_BYTES: usize = 8 * 1024;
pub(crate) const MAX_DOCUMENT_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_OPEN_DOCUMENTS: usize = 128;
pub(crate) const MAX_RETAINED_DOCUMENT_BYTES: usize = 128 * 1024 * 1024;
/// Refusal records kept at once; past this a refusal is only logged (#1137).
pub(crate) const MAX_DOCUMENT_REFUSAL_TOASTS: usize = 128;
/// Slots in `validation_permits`, each held for one file's parse+validate plus
/// the sweep it triggers (`Backend::validation_permit`). Two is enough to keep
/// one keystroke validation moving while a bulk path works through its files.
const MAX_CONCURRENT_VALIDATIONS: usize = 2;

pub(crate) struct DocumentStore {
    documents: HashMap<String, ParsedDoc>,
    content_hashes: HashMap<String, u64>,
    validated: HashSet<String>,
    open_use_sites: OpenUseSiteIndex,
    line_indices: HashMap<String, Arc<LineIndex>>,
    pub(crate) retained_text_bytes: usize,
}

#[derive(Default)]
struct OpenUseSiteIndex {
    by_key: HashMap<(String, String), HashMap<String, Vec<OpenUseSite>>>,
    file_keys: HashMap<String, Vec<(String, String)>>,
    file_bytes: HashMap<String, usize>,
    capacity_bytes: usize,
}

#[derive(Clone)]
struct OpenUseSite {
    name: String,
    case_insensitive: bool,
    site: UseSite,
}

/// One file's use sites grouped by `(type, lowercased name)`, so each name is
/// lowercased once and the key is moved into the index.
type GroupedSites = HashMap<(String, String), Vec<OpenUseSite>>;

impl OpenUseSiteIndex {
    fn string_arc_bytes(len: usize) -> usize {
        let alignment = std::mem::align_of::<usize>();
        let size = std::mem::size_of::<usize>() * 2 + len;
        size.saturating_add(alignment - 1) / alignment * alignment
    }

    fn hash_bytes<K, V>(capacity: usize) -> usize {
        capacity
            .saturating_mul(4)
            .saturating_mul(std::mem::size_of::<(K, V)>())
    }

    fn vec_bytes<T>(capacity: usize) -> usize {
        capacity
            .saturating_mul(4)
            .saturating_mul(std::mem::size_of::<T>())
    }

    fn shrink_hash<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>) {
        if map.capacity() > map.len().saturating_mul(3) {
            map.shrink_to_fit();
        }
    }

    fn shrink_vec<T>(values: &mut Vec<T>) {
        if values.capacity() > values.len().saturating_mul(3) {
            values.shrink_to_fit();
        }
    }

    fn group(sites: Vec<IndexedUseSite>) -> GroupedSites {
        let mut grouped = GroupedSites::new();
        for IndexedUseSite {
            type_name,
            name,
            case_insensitive,
            site,
        } in sites
        {
            let key = (type_name, name.to_ascii_lowercase());
            grouped.entry(key).or_default().push(OpenUseSite {
                name,
                case_insensitive,
                site,
            });
        }
        grouped
    }

    fn retained_bytes_for_sites(uri: &str, sites: &GroupedSites) -> usize {
        if sites.is_empty() {
            return 0;
        }
        let mut bytes = uri.len().saturating_mul(2);
        for ((type_name, lower), group) in sites {
            bytes = bytes
                .saturating_add(type_name.capacity())
                .saturating_add(type_name.len())
                .saturating_add(lower.capacity())
                .saturating_add(lower.len())
                .saturating_add(uri.len());
            for site in group {
                bytes = bytes
                    .saturating_add(site.name.capacity())
                    .saturating_add(Self::string_arc_bytes(uri.len()));
            }
        }
        bytes
    }

    fn capacity_bound(key_count: usize, site_count: usize) -> usize {
        let buckets = key_count.saturating_mul(4);
        let sites = site_count.saturating_mul(4);
        Self::hash_bytes::<String, usize>(4)
            .saturating_add(Self::hash_bytes::<String, Vec<(String, String)>>(4))
            .saturating_add(Self::hash_bytes::<
                (String, String),
                HashMap<String, Vec<OpenUseSite>>,
            >(buckets))
            .saturating_add(Self::hash_bytes::<String, Vec<OpenUseSite>>(buckets))
            .saturating_add(Self::vec_bytes::<(String, String)>(buckets))
            .saturating_add(Self::vec_bytes::<OpenUseSite>(sites))
    }

    fn capacity_bound_for_sites(sites: &GroupedSites) -> usize {
        Self::capacity_bound(sites.len(), sites.values().map(Vec::len).sum())
    }

    fn capacity_bound_for_file(&self, uri: &str) -> usize {
        let Some(keys) = self.file_keys.get(uri) else {
            return 0;
        };
        let site_count = keys
            .iter()
            .filter_map(|key| self.by_key.get(key).and_then(|files| files.get(uri)))
            .map(Vec::len)
            .sum();
        Self::capacity_bound(keys.len(), site_count)
    }

    fn replacement_capacity_bound(&self, uri: &str, sites: &GroupedSites) -> usize {
        self.capacity_bytes.saturating_add(
            Self::capacity_bound_for_sites(sites).saturating_sub(self.capacity_bound_for_file(uri)),
        )
    }

    fn file_bytes(&self, uri: &str) -> usize {
        self.file_bytes.get(uri).copied().unwrap_or(0)
    }

    fn capacity_bytes(&self) -> usize {
        self.capacity_bytes
    }

    fn touched_keys(&self, uri: &str) -> HashSet<(String, String)> {
        self.file_keys
            .get(uri)
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    }

    fn touched_capacity(&self, uri: &str, keys: &HashSet<(String, String)>) -> usize {
        let mut bytes = Self::hash_bytes::<String, usize>(self.file_bytes.capacity())
            .saturating_add(Self::hash_bytes::<String, Vec<(String, String)>>(
                self.file_keys.capacity(),
            ))
            .saturating_add(Self::hash_bytes::<
                (String, String),
                HashMap<String, Vec<OpenUseSite>>,
            >(self.by_key.capacity()));
        if let Some(file_keys) = self.file_keys.get(uri) {
            bytes = bytes.saturating_add(Self::vec_bytes::<(String, String)>(file_keys.capacity()));
        }
        for key in keys {
            if let Some(files) = self.by_key.get(key) {
                bytes = bytes.saturating_add(Self::hash_bytes::<String, Vec<OpenUseSite>>(
                    files.capacity(),
                ));
                for sites in files.values() {
                    bytes = bytes.saturating_add(Self::vec_bytes::<OpenUseSite>(sites.capacity()));
                }
            }
        }
        bytes
    }

    fn shrink_touched(&mut self, uri: &str, keys: &HashSet<(String, String)>) {
        if let Some(file_keys) = self.file_keys.get_mut(uri) {
            Self::shrink_vec(file_keys);
        }
        for key in keys {
            if let Some(files) = self.by_key.get_mut(key) {
                for sites in files.values_mut() {
                    Self::shrink_vec(sites);
                }
                Self::shrink_hash(files);
            }
        }
        Self::shrink_hash(&mut self.by_key);
        Self::shrink_hash(&mut self.file_keys);
        Self::shrink_hash(&mut self.file_bytes);
    }

    fn replace_file(&mut self, uri: &str, sites: GroupedSites) {
        self.remove_file(uri);
        let keys = sites.keys().cloned().collect();
        let before = self.touched_capacity(uri, &keys);
        let retained_bytes = Self::retained_bytes_for_sites(uri, &sites);
        let mut file_keys = Vec::new();
        for (key, group) in sites {
            file_keys.push(key.clone());
            self.by_key
                .entry(key)
                .or_default()
                .insert(uri.to_string(), group);
        }
        if !file_keys.is_empty() {
            self.file_keys.insert(uri.to_string(), file_keys);
        }
        if retained_bytes > 0 {
            self.file_bytes.insert(uri.to_string(), retained_bytes);
        }
        self.shrink_touched(uri, &keys);
        let after = self.touched_capacity(uri, &keys);
        self.capacity_bytes = self
            .capacity_bytes
            .saturating_sub(before)
            .saturating_add(after);
    }

    fn remove_file(&mut self, uri: &str) {
        let keys = self.touched_keys(uri);
        if keys.is_empty() && !self.file_keys.contains_key(uri) {
            return;
        }
        let before = self.touched_capacity(uri, &keys);
        self.file_keys.remove(uri);
        self.file_bytes.remove(uri);
        for key in &keys {
            if let Some(files) = self.by_key.get_mut(key) {
                files.remove(uri);
                if files.is_empty() {
                    self.by_key.remove(key);
                }
            }
        }
        self.shrink_touched(uri, &keys);
        let after = self.touched_capacity(uri, &keys);
        self.capacity_bytes = self
            .capacity_bytes
            .saturating_sub(before)
            .saturating_add(after);
    }

    fn references(&self, type_name: &str, name: &str) -> Vec<UseSite> {
        let key = (type_name.to_string(), name.to_ascii_lowercase());
        self.by_key
            .get(&key)
            .into_iter()
            .flat_map(HashMap::values)
            .flatten()
            .filter(|site| site.case_insensitive || site.name == name)
            .map(|site| site.site.clone())
            .collect()
    }
}

/// Byte starts for each physical source line. Kept with the open document so
/// range semantic-token requests can jump directly to their first line.
#[derive(Debug)]
pub struct LineIndex {
    starts: Vec<u32>,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let mut starts = Vec::new();
        starts.push(0);
        for (byte, value) in text.bytes().enumerate() {
            if value == b'\n' {
                starts.push((byte + 1) as u32);
            }
        }
        Self { starts }
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.starts.capacity() * std::mem::size_of::<u32>()
    }

    pub(crate) fn line_count(&self) -> u32 {
        self.starts.len() as u32
    }

    pub(crate) fn line<'a>(&self, text: &'a str, line: u32) -> &'a str {
        let Some(&start) = self.starts.get(line as usize) else {
            return "";
        };
        let end = self
            .starts
            .get(line as usize + 1)
            .copied()
            .unwrap_or(text.len() as u32) as usize;
        let mut end = if end > start as usize && text.as_bytes()[end - 1] == b'\n' {
            end - 1
        } else {
            end
        };
        if end > start as usize && text.as_bytes()[end - 1] == b'\r' {
            end -= 1;
        }
        &text[start as usize..end]
    }

    /// `text.lines().nth(line)` without the walk from the start of the text. Unlike
    /// [`Self::line`], a `\r` goes only with its `\n`, so a lone `\r` ending the text stays.
    pub(crate) fn line_as_lines<'a>(&self, text: &'a str, line: u32) -> Option<&'a str> {
        let line = line as usize;
        let start = *self.starts.get(line)? as usize;
        match self.starts.get(line + 1) {
            Some(&next) => {
                let body = &text[start..next as usize - 1];
                Some(body.strip_suffix('\r').unwrap_or(body))
            }
            None => (start < text.len()).then(|| &text[start..]),
        }
    }
}

/// A document, or its new text, with the [`LineIndex`] built from it. Build one
/// before taking the `documents` lock, so the walk over the text stays outside it.
pub(crate) struct Indexed<T> {
    source: T,
    line_index: Arc<LineIndex>,
}

impl<T: AsRef<str>> Indexed<T> {
    pub(crate) fn new(source: T) -> Self {
        let line_index = Arc::new(LineIndex::new(source.as_ref()));
        Self { source, line_index }
    }
}

impl DocumentStore {
    pub(crate) fn new() -> Self {
        Self {
            documents: HashMap::new(),
            content_hashes: HashMap::new(),
            validated: HashSet::new(),
            open_use_sites: OpenUseSiteIndex::default(),
            line_indices: HashMap::new(),
            retained_text_bytes: 0,
        }
    }

    pub(crate) fn content_hash(&self, uri: &str) -> Option<u64> {
        self.content_hashes.get(uri).copied()
    }

    pub(crate) fn is_validated(&self, uri: &str) -> bool {
        self.validated.contains(uri)
    }

    pub(crate) fn mark_validated(&mut self, uri: &str, version: i32, text: &Arc<str>) -> bool {
        if !self.documents.get(uri).is_some_and(|document| {
            document.version == version && Arc::ptr_eq(&document.text, text)
        }) {
            return false;
        }
        self.validated.insert(uri.to_string());
        true
    }

    /// The open buffer's text as a refcount clone. `ParsedDoc.text` is an
    /// `Arc<str>` precisely so a reader that only looks at the text does not
    /// copy the document; every such read goes through here.
    pub(crate) fn text_of(&self, uri: &str) -> Option<Arc<str>> {
        self.documents
            .get(uri)
            .map(|document| document.text.clone())
    }

    /// The open buffer shared by reference with its stored hash, so a reader
    /// neither copies nor rehashes the text. Text and hash are only ever
    /// written together (`open_indexed`, `change_indexed`).
    pub(crate) fn text_snapshot(&self, uri: &str) -> Option<FileTextSnapshot> {
        let document = self.documents.get(uri)?;
        Some(FileTextSnapshot {
            text: document.text.clone(),
            version: Some(document.version),
            content_hash: self.content_hash(uri)?,
        })
    }

    #[cfg(test)]
    pub(crate) fn line_index_of(&self, uri: &str) -> Option<Arc<LineIndex>> {
        self.line_indices.get(uri).cloned()
    }

    fn line_index_bytes(&self, uri: &str) -> usize {
        self.line_indices
            .get(uri)
            .map_or(0, |index| index.retained_bytes())
    }

    /// Return the cached line index only when it belongs to the exact text
    /// snapshot supplied by the caller. The document and index are checked
    /// under the same store lock so concurrent changes cannot pair snapshots.
    pub(crate) fn line_index_for_text(&self, uri: &str, text: &Arc<str>) -> Option<Arc<LineIndex>> {
        let document = self.documents.get(uri)?;
        if !Arc::ptr_eq(&document.text, text) {
            return None;
        }
        self.line_indices.get(uri).cloned()
    }

    #[cfg(test)]
    pub(crate) fn open(
        &mut self,
        uri: String,
        document: ParsedDoc,
    ) -> std::result::Result<(), DocumentRejection> {
        let content_hash = cwtools_cache::workspace::content_hash(&document.text);
        self.open_with_hash(uri, document, content_hash)
    }

    /// Builds the line index under the lock. A `didOpen` goes through
    /// [`DocumentState::open_workspace_document`], which builds it first.
    pub(crate) fn open_with_hash(
        &mut self,
        uri: String,
        document: ParsedDoc,
        content_hash: u64,
    ) -> std::result::Result<(), DocumentRejection> {
        self.open_indexed(uri, Indexed::new(document), content_hash)
    }

    fn open_indexed(
        &mut self,
        uri: String,
        document: Indexed<ParsedDoc>,
        content_hash: u64,
    ) -> std::result::Result<(), DocumentRejection> {
        let Indexed {
            source: document,
            line_index,
        } = document;
        let old_document_bytes = self
            .documents
            .get(&uri)
            .map_or(0, ParsedDoc::retained_bytes)
            .saturating_add(self.line_index_bytes(&uri));
        let old_index_bytes = self
            .open_use_sites
            .file_bytes(&uri)
            .saturating_add(self.open_use_sites.capacity_bytes());
        if !self.documents.contains_key(&uri) && self.documents.len() >= MAX_OPEN_DOCUMENTS {
            return Err(DocumentRejection::TooManyOpen);
        }
        let new_document_bytes = document
            .retained_bytes()
            .saturating_add(line_index.retained_bytes());
        self.replacement_total(
            old_document_bytes.saturating_add(old_index_bytes),
            new_document_bytes.saturating_add(self.open_use_sites.capacity_bytes()),
        )?;
        self.open_use_sites.remove_file(&uri);
        let new_index_bytes = self.open_use_sites.capacity_bytes();
        self.validated.remove(&uri);
        self.documents.insert(uri.clone(), document);
        self.line_indices.insert(uri.clone(), line_index);
        self.content_hashes.insert(uri, content_hash);
        self.retained_text_bytes = self
            .retained_text_bytes
            .saturating_sub(old_document_bytes.saturating_add(old_index_bytes))
            .saturating_add(new_document_bytes.saturating_add(new_index_bytes));
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn change(
        &mut self,
        uri: &str,
        version: i32,
        text: Arc<str>,
    ) -> std::result::Result<(), DocumentRejection> {
        let content_hash = cwtools_cache::workspace::content_hash(&text);
        self.change_with_hash(uri, version, text, content_hash)
    }

    #[cfg(test)]
    pub(crate) fn change_with_hash(
        &mut self,
        uri: &str,
        version: i32,
        text: Arc<str>,
        content_hash: u64,
    ) -> std::result::Result<(), DocumentRejection> {
        self.change_indexed(uri, version, Indexed::new(text), content_hash)
    }

    pub(crate) fn change_indexed(
        &mut self,
        uri: &str,
        version: i32,
        text: Indexed<Arc<str>>,
        content_hash: u64,
    ) -> std::result::Result<(), DocumentRejection> {
        let Indexed {
            source: text,
            line_index,
        } = text;
        let Some(document) = self.documents.get(uri) else {
            return Err(DocumentRejection::NotOpen);
        };
        let index_bytes = self
            .open_use_sites
            .file_bytes(uri)
            .saturating_add(self.open_use_sites.capacity_bytes());
        let old_len = document
            .retained_bytes()
            .saturating_add(self.line_index_bytes(uri))
            .saturating_add(index_bytes);
        let new_len = text
            .len()
            .max(document.ast_source_bytes)
            .saturating_add(line_index.retained_bytes())
            .saturating_add(index_bytes);
        self.replacement_total(old_len, new_len)?;
        let Some(document) = self.documents.get_mut(uri) else {
            return Err(DocumentRejection::NotOpen);
        };
        document.version = version;
        document.text = text;
        document.loc_cache = None;
        self.validated.remove(uri);
        self.line_indices.insert(uri.to_string(), line_index);
        self.content_hashes.insert(uri.to_string(), content_hash);
        self.retained_text_bytes = self
            .retained_text_bytes
            .saturating_sub(old_len)
            .saturating_add(new_len);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_ast(&mut self, uri: &str, version: i32, ast: Arc<ParsedFile>) -> bool {
        self.set_ast_with_use_sites(uri, version, ast, Vec::new())
    }

    pub(crate) fn set_ast_with_use_sites(
        &mut self,
        uri: &str,
        version: i32,
        ast: Arc<ParsedFile>,
        use_sites: Vec<IndexedUseSite>,
    ) -> bool {
        let Some(document) = self.documents.get(uri) else {
            return false;
        };
        if document.version != version {
            return false;
        }
        let line_index_bytes = self.line_index_bytes(uri);
        let old_document_bytes = document.retained_bytes().saturating_add(line_index_bytes);
        let old_file_bytes = self.open_use_sites.file_bytes(uri);
        let old_index_bytes = old_file_bytes.saturating_add(self.open_use_sites.capacity_bytes());
        let new_document_bytes = document
            .text
            .len()
            .saturating_add(
                document
                    .loc_cache
                    .as_ref()
                    .map_or(0, |cache| cache.retained_bytes),
            )
            .saturating_add(line_index_bytes);
        let use_sites = OpenUseSiteIndex::group(use_sites);
        let new_file_bytes = OpenUseSiteIndex::retained_bytes_for_sites(uri, &use_sites);
        let new_capacity_bytes = self
            .open_use_sites
            .replacement_capacity_bound(uri, &use_sites);
        if self
            .replacement_total_with_capacity(
                old_document_bytes.saturating_add(old_index_bytes),
                new_document_bytes
                    .saturating_add(new_file_bytes)
                    .saturating_add(new_capacity_bytes),
                new_capacity_bytes,
            )
            .is_err()
        {
            return false;
        }
        let Some(document) = self.documents.get_mut(uri) else {
            return false;
        };
        document.ast = Some(ast);
        document.ast_version = Some(version);
        document.ast_source_bytes = document.text.len();
        self.open_use_sites.replace_file(uri, use_sites);
        let new_index_bytes = self
            .open_use_sites
            .file_bytes(uri)
            .saturating_add(self.open_use_sites.capacity_bytes());
        self.retained_text_bytes = self
            .retained_text_bytes
            .saturating_sub(old_document_bytes.saturating_add(old_index_bytes))
            .saturating_add(new_document_bytes.saturating_add(new_index_bytes));
        true
    }

    pub(crate) fn replace_reference_sites(
        &mut self,
        uri: &str,
        version: i32,
        use_sites: Vec<IndexedUseSite>,
    ) -> bool {
        let Some(document) = self.documents.get(uri) else {
            return false;
        };
        if document.version != version || document.ast_version != Some(version) {
            return false;
        }
        let document_bytes = document
            .retained_bytes()
            .saturating_add(self.line_index_bytes(uri));
        let old_file_bytes = self.open_use_sites.file_bytes(uri);
        let old_index_bytes = old_file_bytes.saturating_add(self.open_use_sites.capacity_bytes());
        let use_sites = OpenUseSiteIndex::group(use_sites);
        let new_file_bytes = OpenUseSiteIndex::retained_bytes_for_sites(uri, &use_sites);
        let new_capacity_bytes = self
            .open_use_sites
            .replacement_capacity_bound(uri, &use_sites);
        if self
            .replacement_total_with_capacity(
                document_bytes.saturating_add(old_index_bytes),
                document_bytes
                    .saturating_add(new_file_bytes)
                    .saturating_add(new_capacity_bytes),
                new_capacity_bytes,
            )
            .is_err()
        {
            return false;
        }
        self.open_use_sites.replace_file(uri, use_sites);
        let new_index_bytes = self
            .open_use_sites
            .file_bytes(uri)
            .saturating_add(self.open_use_sites.capacity_bytes());
        self.retained_text_bytes = self
            .retained_text_bytes
            .saturating_sub(document_bytes.saturating_add(old_index_bytes))
            .saturating_add(document_bytes.saturating_add(new_index_bytes));
        true
    }

    pub(crate) fn reference_sites(&self, type_name: &str, name: &str) -> Vec<UseSite> {
        self.open_use_sites.references(type_name, name)
    }

    pub(crate) fn set_loc_cache(
        &mut self,
        uri: &str,
        version: i32,
        source_hash: u64,
        cache: Arc<LocDocumentCache>,
    ) -> std::result::Result<bool, DocumentRejection> {
        let Some(document) = self.documents.get(uri) else {
            return Ok(false);
        };
        // Versions may be reused after close/reopen. Check the parsed source
        // under the same store lock as installation, not only before parsing.
        if document.version != version
            || cache.version != version
            || self.content_hash(uri) != Some(source_hash)
        {
            return Ok(false);
        }
        let index_bytes = self
            .open_use_sites
            .file_bytes(uri)
            .saturating_add(self.open_use_sites.capacity_bytes())
            .saturating_add(self.line_index_bytes(uri));
        let old_len = document.retained_bytes().saturating_add(index_bytes);
        let new_len = document
            .text
            .len()
            .max(document.ast_source_bytes)
            .saturating_add(cache.retained_bytes)
            .saturating_add(index_bytes);
        self.replacement_total(old_len, new_len)?;
        let Some(document) = self.documents.get_mut(uri) else {
            return Ok(false);
        };
        document.loc_cache = Some(cache);
        self.retained_text_bytes = self
            .retained_text_bytes
            .saturating_sub(old_len)
            .saturating_add(new_len);
        Ok(true)
    }

    pub(crate) fn remove(&mut self, uri: &str) -> Option<ParsedDoc> {
        let document = self.documents.remove(uri)?;
        let old_index_bytes = self
            .open_use_sites
            .file_bytes(uri)
            .saturating_add(self.open_use_sites.capacity_bytes());
        self.open_use_sites.remove_file(uri);
        let new_index_bytes = self.open_use_sites.capacity_bytes();
        self.content_hashes.remove(uri);
        self.validated.remove(uri);
        let line_index_bytes = self
            .line_indices
            .remove(uri)
            .map_or(0, |index| index.retained_bytes());
        self.retained_text_bytes = self
            .retained_text_bytes
            .saturating_sub(
                document
                    .retained_bytes()
                    .saturating_add(old_index_bytes)
                    .saturating_add(line_index_bytes),
            )
            .saturating_add(new_index_bytes);
        Some(document)
    }

    pub(crate) fn replacement_total(
        &self,
        old_len: usize,
        new_len: usize,
    ) -> std::result::Result<usize, DocumentRejection> {
        self.replacement_total_with_capacity(old_len, new_len, self.open_use_sites.capacity_bytes())
    }

    fn replacement_total_with_capacity(
        &self,
        old_len: usize,
        new_len: usize,
        capacity_bytes: usize,
    ) -> std::result::Result<usize, DocumentRejection> {
        let document_bytes = new_len
            .checked_sub(capacity_bytes)
            .ok_or(DocumentRejection::RetainedTextLimit)?;
        if document_bytes > MAX_DOCUMENT_BYTES {
            return Err(DocumentRejection::TooLarge);
        }
        let retained = self
            .retained_text_bytes
            .checked_sub(old_len)
            .and_then(|bytes| bytes.checked_add(new_len))
            .ok_or(DocumentRejection::RetainedTextLimit)?;
        if retained > MAX_RETAINED_DOCUMENT_BYTES {
            return Err(DocumentRejection::RetainedTextLimit);
        }
        Ok(retained)
    }
}

impl std::ops::Deref for DocumentStore {
    type Target = HashMap<String, ParsedDoc>;

    fn deref(&self) -> &Self::Target {
        &self.documents
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DocumentRejection {
    NotOpen,
    OutsideWorkspace,
    TooLarge,
    TooManyOpen,
    RetainedTextLimit,
}

impl DocumentRejection {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::NotOpen => "the document is not open",
            Self::OutsideWorkspace => "the document is outside the workspace folders",
            Self::TooLarge => "the document exceeds the per-document byte limit",
            Self::TooManyOpen => "the open-document count limit was reached",
            Self::RetainedTextLimit => "the retained open-document byte limit was reached",
        }
    }

    /// Opening a base-game or parent-mod file is routine (go-to-definition), and a
    /// change to a document that is not open follows a refusal already reported,
    /// so those two are only logged (#1137).
    pub(crate) fn warns_user(self) -> bool {
        !matches!(self, Self::NotOpen | Self::OutsideWorkspace)
    }
}

#[cfg(test)]
mod semantic_line_index_tests {
    use super::*;

    fn document(text: &str) -> ParsedDoc {
        ParsedDoc {
            version: 1,
            text: Arc::from(text),
            ast: None,
            ast_version: None,
            ast_source_bytes: 0,
            loc_cache: None,
        }
    }

    #[test]
    fn line_index_matches_source_lines_for_empty_newline_crlf_and_unicode_text() {
        for text in ["", "one line", "one line\n", "a\r\nβ😀\r\nlast"] {
            let index = LineIndex::new(text);
            for (line, expected) in text.lines().enumerate() {
                assert_eq!(
                    index.line(text, line as u32),
                    expected,
                    "{text:?} line {line}"
                );
            }
            if text.ends_with('\n') {
                assert_eq!(index.line(text, text.lines().count() as u32), "");
            }
        }
    }

    /// Every string up to five characters over the characters that decide a line break,
    /// so each `\r` and `\n` placement (lone, `\r\n`, `\r\r\n`, trailing) is covered.
    #[test]
    fn line_as_lines_matches_str_lines_for_every_short_text() {
        const ALPHABET: [char; 7] = ['a', '_', '=', ' ', '\r', '\n', '😀'];
        let mut texts = vec![String::new()];
        let mut layer = texts.clone();
        for _ in 0..5 {
            layer = layer
                .iter()
                .flat_map(|text| ALPHABET.iter().map(move |ch| format!("{text}{ch}")))
                .collect();
            texts.extend(layer.iter().cloned());
        }
        for text in &texts {
            let index = LineIndex::new(text);
            for line in 0..index.line_count() + 2 {
                assert_eq!(
                    index.line_as_lines(text, line),
                    text.lines().nth(line as usize),
                    "{text:?} line {line}"
                );
            }
        }
    }

    #[test]
    fn line_as_lines_keeps_the_lone_carriage_return_that_line_drops() {
        let text = "a\nb\r";
        let index = LineIndex::new(text);
        assert_eq!(index.line(text, 1), "b");
        assert_eq!(index.line_as_lines(text, 1), Some("b\r"));
    }

    #[test]
    fn validation_marker_belongs_to_one_open_buffer_snapshot() {
        let mut docs = DocumentStore::new();
        let uri = "file:///workspace/test.txt";
        docs.open(uri.into(), document("same text")).unwrap();
        let first = docs.text_of(uri).unwrap();
        assert!(!docs.is_validated(uri));
        assert!(!docs.mark_validated(uri, 2, &first));
        assert!(docs.mark_validated(uri, 1, &first));
        assert!(docs.is_validated(uri));

        docs.change(uri, 2, Arc::from("new text")).unwrap();
        assert!(!docs.is_validated(uri));
        assert!(!docs.mark_validated(uri, 1, &first));
        let changed = docs.text_of(uri).unwrap();
        assert!(docs.mark_validated(uri, 2, &changed));
        docs.remove(uri).unwrap();
        assert!(!docs.is_validated(uri));
        assert!(!docs.mark_validated(uri, 2, &changed));

        docs.open(uri.into(), document("same text")).unwrap();
        assert!(!docs.mark_validated(uri, 1, &first));
        let reopened = docs.text_of(uri).unwrap();
        assert!(docs.mark_validated(uri, 1, &reopened));
        docs.open(uri.into(), document("same text")).unwrap();
        assert!(!docs.is_validated(uri));
        assert!(!docs.mark_validated(uri, 1, &reopened));
    }

    #[test]
    fn document_store_accounts_for_line_and_reference_indexes_together() {
        let mut docs = DocumentStore::new();
        let uri = "file:///workspace/test.txt";
        let table = StringTable::new();
        let location = cwtools_info::SourceLocation {
            line: 0,
            col: 0,
            end: (0, 1),
        };
        let site = IndexedUseSite {
            type_name: "focus".to_string(),
            name: "first".to_string(),
            case_insensitive: false,
            site: UseSite {
                file: Arc::from(uri),
                key: location,
                value: location,
            },
        };
        let assert_retained = |docs: &DocumentStore| {
            let expected = docs
                .documents
                .values()
                .map(ParsedDoc::retained_bytes)
                .sum::<usize>()
                + docs
                    .line_indices
                    .values()
                    .map(|index| index.retained_bytes())
                    .sum::<usize>()
                + docs.open_use_sites.file_bytes.values().sum::<usize>()
                + docs.open_use_sites.capacity_bytes();
            assert_eq!(docs.retained_text_bytes, expected);
        };
        docs.open(uri.to_string(), document("root = first\n"))
            .unwrap();
        assert!(docs.set_ast_with_use_sites(
            uri,
            1,
            Arc::new(cwtools_parser::parser::parse_string(
                "root = first\n",
                &table
            )),
            vec![site.clone()],
        ));
        assert_retained(&docs);
        let reference_snapshot = |docs: &DocumentStore| {
            docs.reference_sites("focus", "first")
                .into_iter()
                .map(|site| {
                    (
                        site.file,
                        site.key.line,
                        site.key.col,
                        site.key.end,
                        site.value.line,
                        site.value.col,
                        site.value.end,
                    )
                })
                .collect::<Vec<_>>()
        };
        let references = reference_snapshot(&docs);
        docs.change(uri, 2, Arc::from("\n\nroot = first\n"))
            .unwrap();
        assert_eq!(reference_snapshot(&docs), references);
        assert_retained(&docs);
        assert!(docs.set_ast_with_use_sites(
            uri,
            2,
            Arc::new(cwtools_parser::parser::parse_string(
                "\n\nroot = first\n",
                &table
            )),
            vec![site.clone()],
        ));
        assert_retained(&docs);
        assert!(docs.replace_reference_sites(uri, 2, vec![site]));
        assert_retained(&docs);
        docs.set_loc_cache(
            uri,
            2,
            cwtools_cache::workspace::content_hash("\n\nroot = first\n"),
            Arc::new(LocDocumentCache {
                version: 2,
                retained_bytes: 10,
                file: cwtools_localization::parse_loc_text("l_english:\n", "a_l_english.yml")
                    .unwrap(),
                references: HashSet::new(),
            }),
        )
        .unwrap();
        assert_retained(&docs);
        docs.open(uri.to_string(), document("reopened\n")).unwrap();
        assert!(docs.reference_sites("focus", "first").is_empty());
        assert_retained(&docs);
        docs.remove(uri).unwrap();
        assert_retained(&docs);
        assert_eq!(docs.retained_text_bytes, 0);
    }

    #[test]
    fn document_store_replaces_and_releases_line_index_with_memory_accounting() {
        let mut docs = DocumentStore::new();
        let uri = "file:///workspace/test.txt";
        docs.open_with_hash(uri.to_string(), document("a\nb\n"), 1)
            .unwrap();
        let old_index = docs.line_index_of(uri).unwrap();
        assert_eq!(old_index.line("a\nb\n", 1), "b");
        assert_eq!(
            docs.retained_text_bytes,
            docs.get(uri).unwrap().retained_bytes() + old_index.retained_bytes()
        );

        docs.change_with_hash(uri, 2, Arc::from("new text\r\n"), 2)
            .unwrap();
        let new_index = docs.line_index_of(uri).unwrap();
        assert_eq!(new_index.line("new text\r\n", 0), "new text");
        assert_eq!(new_index.line("new text\r\n", 1), "");
        assert_eq!(
            docs.retained_text_bytes,
            docs.get(uri).unwrap().retained_bytes() + new_index.retained_bytes()
        );

        docs.remove(uri).unwrap();
        assert_eq!(docs.retained_text_bytes, 0);
        assert!(docs.line_index_of(uri).is_none());
    }

    #[test]
    fn line_index_lookup_rejects_a_different_text_snapshot() {
        let mut docs = DocumentStore::new();
        let uri = "file:///workspace/test.txt";
        docs.open_with_hash(uri.to_string(), document("new\ntext\nwith\nlines"), 1)
            .unwrap();

        // This old snapshot is shorter than several starts in the current
        // index. Returning that index would make `line()` slice out of bounds.
        let old_text: Arc<str> = Arc::from("x");
        assert!(docs.line_index_for_text(uri, &old_text).is_none());

        let safe_index = docs
            .line_index_for_text(uri, &old_text)
            .unwrap_or_else(|| Arc::new(LineIndex::new(&old_text)));
        assert_eq!(safe_index.line(&old_text, 0), "x");
        assert_eq!(safe_index.line(&old_text, 1), "");
    }
}

pub(crate) struct DebounceTask {
    pub(crate) id: u64,
    pub(crate) abort: tokio::task::AbortHandle,
    pub(crate) finished: tokio::sync::oneshot::Receiver<()>,
    /// The sync traversal's cancel signal, which the task abort cannot reach
    /// inside `block_in_place` (#1196).
    pub(crate) cancel_flag: Arc<CancelFlag>,
}

impl DebounceTask {
    /// Stops the rule traversal at its next block boundary and aborts the task (#1196).
    pub(crate) fn cancel(&self) {
        self.cancel_flag.cancel();
        self.abort.abort();
    }
}

pub(crate) fn remove_debounce_task(
    tasks: &mut HashMap<String, DebounceTask>,
    uri: &str,
    completed_id: u64,
) {
    if tasks.get(uri).is_some_and(|task| task.id == completed_id) {
        tasks.remove(uri);
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SemanticCacheEntry {
    pub(crate) result_id: String,
    pub(crate) data: Vec<SemanticToken>,
    pub(crate) hash: u64,
}

/// Budget for token vector capacities across open documents, not their source text.
pub(crate) const SEMANTIC_CACHE_BUDGET_BYTES: usize = 16 * 1024 * 1024;

/// Per-file token streams behind `full` and `full/delta`, bounded by a total byte budget.
/// An evicted entry behaves like an unknown result id: the next request answers in full.
#[derive(Debug)]
pub(crate) struct SemanticCache {
    entries: HashMap<String, SemanticSlot>,
    budget: usize,
    bytes: usize,
    tick: u64,
}

#[derive(Debug)]
struct SemanticSlot {
    entry: SemanticCacheEntry,
    used: u64,
}

impl Default for SemanticCache {
    fn default() -> Self {
        Self::with_budget(SEMANTIC_CACHE_BUDGET_BYTES)
    }
}

impl SemanticCache {
    pub(crate) fn with_budget(budget: usize) -> Self {
        Self {
            entries: HashMap::new(),
            budget,
            bytes: 0,
            tick: 0,
        }
    }

    /// Bytes of token data currently retained.
    pub(crate) fn retained_bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn contains_key(&self, uri: &str) -> bool {
        self.entries.contains_key(uri)
    }

    pub(crate) fn get(&self, uri: &str) -> Option<&SemanticCacheEntry> {
        self.entries.get(uri).map(|slot| &slot.entry)
    }

    /// Stores `entry` as the most recently used and evicts the least recently used others
    /// until the budget holds. An entry over the budget on its own is dropped, evicting nothing.
    pub(crate) fn insert(&mut self, uri: String, entry: SemanticCacheEntry) {
        self.remove(&uri);
        let size = entry_bytes(&entry);
        if size > self.budget {
            return;
        }
        self.bytes += size;
        self.tick += 1;
        let used = self.tick;
        self.entries.insert(uri, SemanticSlot { entry, used });
        while self.bytes > self.budget {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, slot)| slot.used)
                .map(|(key, _)| key.clone())
            else {
                return;
            };
            self.remove(&oldest);
        }
    }

    pub(crate) fn remove(&mut self, uri: &str) -> Option<SemanticCacheEntry> {
        let slot = self.entries.remove(uri)?;
        self.bytes -= entry_bytes(&slot.entry);
        Some(slot.entry)
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    /// Marks the entry used and gives it `next_id` when its hash is `hash` and, if given, its
    /// result id is `previous_id`. Returns the entry on a hit; token data is never changed here.
    pub(crate) fn refresh(
        &mut self,
        uri: &str,
        hash: u64,
        previous_id: Option<&str>,
        next_id: impl FnOnce() -> String,
    ) -> Option<&SemanticCacheEntry> {
        let slot = self.entries.get_mut(uri)?;
        if slot.entry.hash != hash || previous_id.is_some_and(|id| slot.entry.result_id != id) {
            return None;
        }
        self.tick += 1;
        slot.used = self.tick;
        slot.entry.result_id = next_id();
        Some(&slot.entry)
    }
}

impl std::ops::Index<&String> for SemanticCache {
    type Output = SemanticCacheEntry;

    fn index(&self, uri: &String) -> &SemanticCacheEntry {
        &self.entries[uri].entry
    }
}

fn entry_bytes(entry: &SemanticCacheEntry) -> usize {
    entry.data.capacity() * std::mem::size_of::<SemanticToken>()
}

pub(crate) struct LocDocumentCache {
    pub(crate) version: i32,
    pub(crate) retained_bytes: usize,
    pub(crate) file: cwtools_localization::LocFile,
    pub(crate) references: HashSet<String>,
}

pub(crate) struct ParsedDoc {
    pub(crate) version: i32,
    pub(crate) text: Arc<str>,
    pub(crate) ast: Option<Arc<ParsedFile>>,
    pub(crate) ast_version: Option<i32>,
    pub(crate) ast_source_bytes: usize,
    pub(crate) loc_cache: Option<Arc<LocDocumentCache>>,
}

impl ParsedDoc {
    pub(crate) fn retained_bytes(&self) -> usize {
        self.text.len().max(self.ast_source_bytes).saturating_add(
            self.loc_cache
                .as_ref()
                .map_or(0, |cache| cache.retained_bytes),
        )
    }
}

impl AsRef<str> for ParsedDoc {
    fn as_ref(&self) -> &str {
        &self.text
    }
}

pub(crate) struct FileTextSnapshot {
    pub(crate) text: Arc<str>,
    pub(crate) version: Option<i32>,
    pub(crate) content_hash: u64,
}

#[derive(Clone, PartialEq)]
pub(crate) struct FixableEdits {
    pub(crate) entries: Vec<(String, cwtools_parser::fix::SpanEdit)>,
    pub(crate) version: Option<i32>,
    pub(crate) content_hash: Option<u64>,
}

/// The one memoized parse of an open document's current text. The version alone
/// does not identify the text: a document closed and reopened starts its
/// versions again, so the text the tree was parsed from is part of the key.
pub(crate) struct FreshAst {
    pub(crate) uri: String,
    pub(crate) version: i32,
    pub(crate) text: Arc<str>,
    pub(crate) ast: Arc<ParsedFile>,
}

impl FreshAst {
    pub(crate) fn matches(&self, uri: &str, version: i32, text: &str) -> bool {
        self.uri == uri && self.version == version && same_text(&self.text, text)
    }
}

/// Text equality with a pointer check first, since the usual caller holds the
/// same buffer the entry was stored with.
pub(crate) fn same_text(a: &str, b: &str) -> bool {
    (a.len() == b.len() && std::ptr::eq(a.as_ptr(), b.as_ptr())) || a == b
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AstSource {
    StoredCurrent,
    FreshParse,
    None,
}

impl AstSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            AstSource::StoredCurrent => "stored_current",
            AstSource::FreshParse => "fresh_parse",
            AstSource::None => "none",
        }
    }
}

pub(crate) struct AstSnapshot {
    pub(crate) ast: Arc<ParsedFile>,
    pub(crate) source: AstSource,
}

/// A user-visible rules-load message parked until `initialized` (#98): `Log`
pub(crate) enum DeferredRulesMessage {
    Log(MessageType, String),
    Toast(String),
}

/// What kicked off a `parse_and_validate` call. Threaded through so the `[validate]` log
/// names its trigger, which makes a validate storm's source legible in the server log
/// (issue #90) instead of a wall of identical lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValidateTrigger {
    DidOpen,
    DidSave,
    DidClose,
    Watched,
    DidChange,
    Reindex,
}

impl ValidateTrigger {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ValidateTrigger::DidOpen => "didOpen",
            ValidateTrigger::DidSave => "didSave",
            ValidateTrigger::DidClose => "didClose",
            ValidateTrigger::Watched => "watched",
            ValidateTrigger::DidChange => "didChange",
            ValidateTrigger::Reindex => "reindex",
        }
    }
}

pub(crate) enum DiskState {
    Parsed {
        parsed: ParsedFile,
        discarded_edits: bool,
        text: String,
    },
    Absent,
}

pub(crate) type NotificationJob = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

/// Deep enough that no realistic burst of edits blocks on it, small enough that
/// a client which stops being answered cannot grow the queue without bound.
const NOTIFICATION_QUEUE_CAPACITY: usize = 1024;

/// A completion point in the notification stream. `Notify` alone is not enough:
/// a waiter can be created just after the completion signal. The atomic flag
/// closes that race while keeping the common already-complete path lock-free.
pub(crate) struct NotificationCompletion {
    done: AtomicBool,
    notify: tokio::sync::Notify,
    skipped_to: parking_lot::Mutex<Option<Arc<NotificationCompletion>>>,
}

impl NotificationCompletion {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            done: AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
            skipped_to: parking_lot::Mutex::new(None),
        })
    }

    fn completed() -> Arc<Self> {
        let completion = Self::new();
        completion.complete();
        completion
    }

    fn complete(&self) {
        if !self.done.swap(true, Ordering::Release) {
            self.notify.notify_waiters();
        }
    }

    fn skip_to(&self, previous: Arc<Self>) {
        if self.done.load(Ordering::Acquire) {
            return;
        }
        let mut skipped_to = self.skipped_to.lock();
        if self.done.load(Ordering::Acquire) || skipped_to.is_some() {
            return;
        }
        *skipped_to = Some(previous);
        self.notify.notify_waiters();
    }

    pub(crate) async fn wait(self: Arc<Self>) {
        enum Step {
            Done,
            Next(Arc<NotificationCompletion>),
            Wake,
        }

        let mut current = self;
        loop {
            let step = {
                let notified = current.notify.notified();
                tokio::pin!(notified);
                // Register before checking the state. Without `enable`,
                // completion could signal between the load and the first poll
                // of `notified`, losing the wake-up and stranding the request.
                notified.as_mut().enable();
                if current.done.load(Ordering::Acquire) {
                    Step::Done
                } else if let Some(previous) = { current.skipped_to.lock().clone() } {
                    Step::Next(previous)
                } else {
                    notified.await;
                    Step::Wake
                }
            };
            match step {
                Step::Done => return,
                Step::Next(previous) => current = previous,
                Step::Wake => {}
            }
        }
    }
}

/// A notification's slot is reserved when the transport sees the notification,
/// before its handler future is polled. This is what lets a request between two
/// notifications capture exactly the first one rather than whichever jobs the
/// executor happened to poll first.
pub(crate) struct NotificationReservation {
    queue: NotificationQueue,
    previous: Arc<NotificationCompletion>,
    completion: Arc<NotificationCompletion>,
    claimed: AtomicBool,
}

impl NotificationReservation {
    pub(crate) fn claim(&self) -> Option<NotificationJobReservation> {
        if self.claimed.swap(true, Ordering::AcqRel) {
            return None;
        }
        Some(NotificationJobReservation {
            queue: self.queue.clone(),
            previous: self.previous.clone(),
            completion: self.completion.clone(),
            armed: true,
        })
    }
}

impl Drop for NotificationReservation {
    fn drop(&mut self) {
        if !self.claimed.swap(true, Ordering::AcqRel) {
            self.completion.skip_to(self.previous.clone());
        }
    }
}

pub(crate) struct NotificationJobReservation {
    queue: NotificationQueue,
    previous: Arc<NotificationCompletion>,
    completion: Arc<NotificationCompletion>,
    armed: bool,
}

impl Drop for NotificationJobReservation {
    fn drop(&mut self) {
        if self.armed {
            self.completion.skip_to(self.previous.clone());
        }
    }
}

impl NotificationJobReservation {
    pub(crate) async fn send(self, job: NotificationJob) {
        self.send_inner(job, None).await;
    }

    pub(crate) async fn send_background(self, job: NotificationJob) {
        let permit = self
            .queue
            .sender_slots
            .clone()
            .acquire_owned()
            .await
            .expect("notification sender slots stay open");
        // The spawned task would otherwise lose the notification's span.
        tokio::spawn(async move { self.send_inner(job, Some(permit)).await }.in_current_span());
    }

    async fn send_inner(
        mut self,
        job: NotificationJob,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) {
        let queue = self.queue.clone();
        let previous = self.previous.clone();
        let completion = self.completion.clone();
        // A detached sender task can be dropped before its future is first
        // polled. Once this method owns the fallback guard, that drop path is
        // covered by the guard instead of this reservation.
        let mut fallback = ReservationDropGuard::new(completion.clone(), previous.clone());
        self.armed = false;
        // Open until the worker first polls the job, so it covers the wait
        // behind earlier notifications and the channel, but not the body.
        let notification = tracing::Span::current();
        let queued = tracing::info_span!(parent: &notification, "notification_queued");
        // Wait before handing the job to the single worker. If a later handler
        // is polled first, its job must not occupy the worker while waiting for
        // an earlier job that is still behind it in the channel.
        previous.clone().wait().await;
        let job = QueuedNotification {
            job,
            completion,
            previous,
            permit,
            finished: false,
            notification,
            queued: Some(queued),
            body: tracing::Span::none(),
        };
        if !queue.is_running() {
            fallback.disarm();
            job.await;
            return;
        }
        if let Err(returned) = queue.sender.send(Box::pin(job)).await {
            tracing::warn!("notification worker is gone; running the handler inline");
            fallback.disarm();
            returned.0.await;
        } else {
            fallback.disarm();
        }
    }
}

struct ReservationDropGuard {
    completion: Option<Arc<NotificationCompletion>>,
    previous: Arc<NotificationCompletion>,
}

impl ReservationDropGuard {
    fn new(completion: Arc<NotificationCompletion>, previous: Arc<NotificationCompletion>) -> Self {
        Self {
            completion: Some(completion),
            previous,
        }
    }

    fn disarm(&mut self) {
        self.completion = None;
    }
}

impl Drop for ReservationDropGuard {
    fn drop(&mut self) {
        if let Some(completion) = self.completion.take() {
            completion.skip_to(self.previous.clone());
        }
    }
}

struct QueuedNotification {
    job: NotificationJob,
    completion: Arc<NotificationCompletion>,
    previous: Arc<NotificationCompletion>,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
    finished: bool,
    // The profiling spans of the transport's notification. `queued` is the wait
    // before the body starts and `body` the time spent running it; the first
    // poll swaps one for the other.
    notification: tracing::Span,
    queued: Option<tracing::Span>,
    body: tracing::Span,
}

impl std::future::Future for QueuedNotification {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let this = &mut *self;
        if this.queued.take().is_some() {
            this.body = tracing::info_span!(parent: &this.notification, "notification_body");
        }
        let result = this.body.in_scope(|| this.job.as_mut().poll(cx));
        if result.is_ready() {
            this.finished = true;
            this.completion.complete();
        }
        result
    }
}

impl Drop for QueuedNotification {
    fn drop(&mut self) {
        if !self.finished {
            self.completion.skip_to(self.previous.clone());
        }
        drop(self.permit.take());
    }
}

/// One worker draining one bounded queue, so document notifications run off
/// tower-lsp's message pump without losing their order (#470).
///
/// Both halves of that matter. `didClose` runs two full-file validations and
/// `didChangeConfiguration` can start a whole workspace scan, and doing that on
/// the pump froze the protocol channel. But spawning each notification
/// separately would let `didOpen` → `didChange` → `didClose` land out of order,
/// which the document store has no way to recover from. A single worker gives
/// both properties at once.
///
/// `enqueue` is backpressured rather than blocking: a full queue makes the pump
/// *yield*, which is exactly the right behaviour, unlike a parked thread.
#[derive(Clone)]
pub(crate) struct NotificationQueue {
    sender: tokio::sync::mpsc::Sender<NotificationJob>,
    receiver: Arc<parking_lot::Mutex<Option<tokio::sync::mpsc::Receiver<NotificationJob>>>>,
    started: Arc<AtomicBool>,
    tail: Arc<parking_lot::Mutex<Option<Arc<NotificationCompletion>>>>,
    sender_slots: Arc<tokio::sync::Semaphore>,
}

impl NotificationQueue {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = tokio::sync::mpsc::channel(NOTIFICATION_QUEUE_CAPACITY);
        Self {
            sender,
            receiver: Arc::new(parking_lot::Mutex::new(Some(receiver))),
            started: Arc::new(AtomicBool::new(false)),
            tail: Arc::new(parking_lot::Mutex::new(None)),
            sender_slots: Arc::new(tokio::sync::Semaphore::new(NOTIFICATION_QUEUE_CAPACITY)),
        }
    }

    /// Hands the draining half to `main`, once. The unit tests build a bare
    /// `DocumentState` and never call this; `Backend::enqueue_notification`
    /// then runs each job inline instead, which is what those tests want and
    /// what keeps a notification from being silently dropped.
    pub(crate) fn take_receiver(&self) -> Option<tokio::sync::mpsc::Receiver<NotificationJob>> {
        let receiver = self.receiver.lock().take();
        if receiver.is_some() {
            self.started.store(true, Ordering::Release);
        }
        receiver
    }

    pub(crate) fn is_running(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    /// Reserve a slot in the order in which the transport received a
    /// notification. Dropping an unclaimed reservation completes it, so a
    /// notification that is shut down before its handler starts cannot strand
    /// every request behind it.
    pub(crate) fn reserve(&self) -> NotificationReservation {
        let completion = NotificationCompletion::new();
        let previous = self
            .tail
            .lock()
            .replace(completion.clone())
            .unwrap_or_else(NotificationCompletion::completed);
        NotificationReservation {
            queue: self.clone(),
            previous,
            completion,
            claimed: AtomicBool::new(false),
        }
    }

    pub(crate) fn barrier(&self) -> Arc<NotificationCompletion> {
        self.tail
            .lock()
            .clone()
            .unwrap_or_else(NotificationCompletion::completed)
    }
}

impl DocumentState {
    pub(crate) fn new() -> Self {
        let string_table = StringTable::new();
        // Before any document can be parsed into an overlay region, so the ids the
        // per-game validators compare against are always base ids (#475).
        cwtools_validation::per_game::seed_comparison_literals(&string_table);
        Self {
            diagnostic_publication_lock: tokio::sync::Mutex::new(()),
            loading_bar_publication_lock: tokio::sync::Mutex::new(()),
            baseline: Mutex::new(crate::baseline_runtime::State::default()),
            documents: Mutex::new(DocumentStore::new()),
            config: parking_lot::RwLock::new(Config::new()),
            workspace_roots_generation: AtomicU64::new(0),
            workspace_scan_finished: tokio::sync::Notify::new(),
            rules: parking_lot::RwLock::new(RuleData::new()),
            modifier_rebuild_lock: parking_lot::Mutex::new(()),
            string_table,
            info_service: parking_lot::RwLock::new(cwtools_info::InfoService::new()),
            vanilla_state: Mutex::new(VanillaState::default()),
            vanilla_loc: Mutex::new(None),
            parent_loc: Mutex::new(None),
            loc_index: parking_lot::RwLock::new(None),
            inline_scripts: parking_lot::RwLock::new(InlineScripts::default()),
            inline_script_mutations: parking_lot::Mutex::new(InlineScriptMutationLog::default()),
            loc_key_index: parking_lot::RwLock::new(None),
            loc_text: parking_lot::RwLock::new(LocText::default()),
            loc_locations: parking_lot::RwLock::new(LocLocations::default()),
            loc_live_overlay: parking_lot::RwLock::new(HashMap::new()),
            loc_watched_overlay: parking_lot::RwLock::new(HashMap::new()),
            script_word_filters: parking_lot::Mutex::new(Default::default()),
            loc_overlay_revision: AtomicU64::new(0),
            loc_overlay_keys_cache: parking_lot::Mutex::new(None),
            loc_ref_names_cache: parking_lot::Mutex::new(None),
            hover_show_all_languages: std::sync::atomic::AtomicBool::new(false),
            hover_debug: std::sync::atomic::AtomicBool::new(false),
            hover_resolved_scope: std::sync::atomic::AtomicBool::new(false),
            inlay_hints_loc_titles: std::sync::atomic::AtomicBool::new(true),
            inlay_hints_scopes: std::sync::atomic::AtomicBool::new(false),
            hierarchical_symbols: std::sync::atomic::AtomicBool::new(false),
            workspace_edit_document_changes: std::sync::atomic::AtomicBool::new(false),
            completion_label_details: std::sync::atomic::AtomicBool::new(false),
            client_work_done_progress: std::sync::atomic::AtomicBool::new(false),
            semantic_tokens_refresh_support: std::sync::atomic::AtomicBool::new(false),
            code_lens_refresh_support: std::sync::atomic::AtomicBool::new(false),
            watched_files_dynamic_registration: std::sync::atomic::AtomicBool::new(false),
            scan_progress_active: std::sync::atomic::AtomicBool::new(false),
            command_cancels: parking_lot::Mutex::new(HashMap::new()),
            loading_bar_active: std::sync::atomic::AtomicBool::new(false),
            index_ready: std::sync::atomic::AtomicBool::new(false),
            handshake_complete: std::sync::atomic::AtomicBool::new(false),
            deferred_rule_diagnostics: parking_lot::Mutex::new(Vec::new()),
            deferred_rules_messages: parking_lot::Mutex::new(Vec::new()),
            last_rules_toast: parking_lot::Mutex::new(None),
            format_refusal_toasts: parking_lot::Mutex::new(HashSet::new()),
            document_refusal_toasts: parking_lot::Mutex::new(HashSet::new()),
            rule_diagnostics: parking_lot::Mutex::new(HashMap::new()),
            published_loc_uris: parking_lot::Mutex::new(HashSet::new()),
            edit_generation: AtomicU64::new(0),
            doc_tokens: parking_lot::RwLock::new(HashMap::new()),
            pending_changed_names: Mutex::new(NameTokens::default()),
            pending_export_sweep: Mutex::new(PendingExportSweep::default()),
            type_uses: parking_lot::RwLock::new(HashMap::new()),
            type_uses_merged: parking_lot::Mutex::new(None),
            type_uses_revision: AtomicU64::new(0),
            vanilla_merged: std::sync::atomic::AtomicBool::new(false),
            scan_in_progress: AtomicBool::new(false),
            shutdown: tokio::sync::watch::channel(false).0,
            debounce_handles: Mutex::new(HashMap::new()),
            next_debounce_id: AtomicU64::new(0),
            validation_permits: tokio::sync::Semaphore::new(MAX_CONCURRENT_VALIDATIONS),
            info_revision: AtomicU64::new(0),
            fallback_cache: parking_lot::Mutex::new(None),
            fresh_ast_cache: parking_lot::Mutex::new(None),
            completion_generation: parking_lot::Mutex::new(HashMap::new()),
            next_completion_id: AtomicU64::new(0),
            last_loc_signature: parking_lot::Mutex::new(None),
            loc_discovery_cache: parking_lot::Mutex::new(None),
            last_scan_fingerprint: parking_lot::Mutex::new(None),
            #[cfg(test)]
            hold_gate: parking_lot::Mutex::new(None),
            #[cfg(test)]
            navigation_snapshot_budget_override: parking_lot::Mutex::new(None),
            #[cfg(test)]
            workspace_scan_budget_override: parking_lot::Mutex::new(None),
            #[cfg(test)]
            loc_scan_budget_override: parking_lot::Mutex::new(None),
            #[cfg(test)]
            vanilla_loader_override: parking_lot::Mutex::new(None),
            #[cfg(test)]
            file_index_builder_override: parking_lot::Mutex::new(None),
            #[cfg(test)]
            scan_source_reads: std::sync::atomic::AtomicUsize::new(0),
            settings_generation: AtomicU64::new(0),
            start: std::time::Instant::now(),
            last_activity_ms: AtomicU64::new(0),
            watched_pending: Mutex::new(HashSet::new()),
            watched_created: Mutex::new(HashSet::new()),
            watched_deleted: Mutex::new(HashSet::new()),
            watched_debounce: Mutex::new(None),
            watched_signatures: Mutex::new(HashMap::new()),
            province_map_stamp: Mutex::new(None),
            province_report_revision: tokio::sync::Mutex::new(0),
            semantic_tokens_cache: Mutex::new(SemanticCache::default()),
            semantic_tokens_seq: AtomicU64::new(0),
            fixable_edits: Mutex::new(HashMap::new()),
            last_scan_summary: Mutex::new(None),
            published_workspace_uris: Mutex::new(HashSet::new()),
            notifications: NotificationQueue::new(),
        }
    }

    pub(crate) fn open_workspace_document(
        &self,
        uri: String,
        document: ParsedDoc,
        content_hash: u64,
        mut is_workspace_document: impl FnMut() -> bool,
    ) -> std::result::Result<(), DocumentRejection> {
        let document = Indexed::new(document);
        loop {
            let roots_generation = self.workspace_roots_generation.load(Ordering::Acquire);
            if !is_workspace_document() {
                return Err(DocumentRejection::OutsideWorkspace);
            }
            let mut documents = self.documents.lock();
            if roots_generation != self.workspace_roots_generation.load(Ordering::Acquire) {
                continue;
            }
            return documents.open_indexed(uri, document, content_hash);
        }
    }

    /// Record a refusal of `key` for `reason`. False when it is already recorded
    /// or the record is full, so the caller toasts only on true (#1137).
    pub(crate) fn record_document_refusal(&self, key: &str, reason: &'static str) -> bool {
        let mut toasts = self.document_refusal_toasts.lock();
        toasts.len() < MAX_DOCUMENT_REFUSAL_TOASTS && toasts.insert((key.to_string(), reason))
    }

    /// Drop the refusal records for `uri` once it is admitted or closed, so a
    /// later refusal reports anew (#1137).
    pub(crate) fn clear_document_refusal(&self, uri: &str) {
        self.document_refusal_toasts
            .lock()
            .retain(|(reported, _)| reported != uri);
    }
}

/// `Client` is a handle and `state` is an `Arc`, so a clone is two refcount
/// bumps — cheap enough to hand one to every spawned handler.
#[derive(Clone)]
pub(crate) struct Backend {
    pub(crate) client: Client,
    pub(crate) state: Arc<DocumentState>,
}

#[cfg(test)]
mod semantic_cache_tests {
    use super::*;

    const TOKEN_BYTES: usize = std::mem::size_of::<SemanticToken>();

    fn entry(result_id: &str, tokens: usize) -> SemanticCacheEntry {
        SemanticCacheEntry {
            result_id: result_id.to_string(),
            data: vec![SemanticToken::default(); tokens],
            hash: 7,
        }
    }

    #[test]
    fn retained_bytes_track_inserts_replacements_and_removals() {
        let mut cache = SemanticCache::with_budget(usize::MAX);
        cache.insert("a".to_string(), entry("1", 4));
        cache.insert("b".to_string(), entry("2", 6));
        assert_eq!(cache.retained_bytes(), 10 * TOKEN_BYTES);
        cache.insert("a".to_string(), entry("3", 1));
        assert_eq!(cache.retained_bytes(), 7 * TOKEN_BYTES);
        assert!(cache.remove("b").is_some());
        assert_eq!(cache.retained_bytes(), TOKEN_BYTES);
        cache.clear();
        assert_eq!(cache.retained_bytes(), 0);
        assert!(cache.is_empty());
    }

    #[test]
    fn budget_evicts_the_least_recently_used_entry() {
        let mut cache = SemanticCache::with_budget(10 * TOKEN_BYTES);
        cache.insert("a".to_string(), entry("1", 4));
        cache.insert("b".to_string(), entry("2", 4));
        // A hit on `a` makes `b` the oldest.
        assert!(cache.refresh("a", 7, None, || "9".to_string()).is_some());
        cache.insert("c".to_string(), entry("3", 4));
        assert!(cache.get("b").is_none(), "the oldest entry is evicted");
        assert_eq!(cache.get("a").map(|e| e.result_id.as_str()), Some("9"));
        assert!(cache.get("c").is_some());
        assert!(cache.retained_bytes() <= 10 * TOKEN_BYTES);
    }

    #[test]
    fn many_files_never_exceed_the_budget() {
        let budget = 100 * TOKEN_BYTES;
        let mut cache = SemanticCache::with_budget(budget);
        for i in 0..500 {
            cache.insert(format!("file{i}"), entry(&i.to_string(), 7));
            assert!(cache.retained_bytes() <= budget);
        }
        assert_eq!(cache.len(), 14, "the newest files that fit are kept");
        assert!(cache.get("file499").is_some());
        assert!(cache.get("file0").is_none());
    }

    #[test]
    fn an_entry_over_the_budget_is_not_retained() {
        let mut cache = SemanticCache::with_budget(5 * TOKEN_BYTES);
        cache.insert("small".to_string(), entry("1", 2));
        cache.insert("huge".to_string(), entry("2", 6));
        assert!(cache.get("huge").is_none());
        assert!(
            cache.get("small").is_some(),
            "the oversize entry evicts nothing else"
        );
        assert_eq!(cache.retained_bytes(), 2 * TOKEN_BYTES);
    }

    #[test]
    fn refresh_requires_matching_hash_and_result_id() {
        let mut cache = SemanticCache::with_budget(usize::MAX);
        cache.insert("a".to_string(), entry("1", 1));
        assert!(cache.refresh("a", 8, None, || "x".to_string()).is_none());
        assert!(
            cache
                .refresh("a", 7, Some("0"), || "x".to_string())
                .is_none()
        );
        assert!(
            cache
                .refresh("missing", 7, None, || "x".to_string())
                .is_none()
        );
        assert_eq!(cache.get("a").map(|e| e.result_id.as_str()), Some("1"));
        assert!(
            cache
                .refresh("a", 7, Some("1"), || "2".to_string())
                .is_some()
        );
        assert_eq!(cache.get("a").map(|e| e.result_id.as_str()), Some("2"));
    }
}
