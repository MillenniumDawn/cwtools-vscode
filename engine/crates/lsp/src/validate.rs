use std::collections::HashSet;
use std::sync::Arc;

use tower_lsp::lsp_types::*;
use tracing::Instrument;

use cwtools_parser::ast::{ParseError, ParsedFile};
use cwtools_parser::parser::{parse_string, parse_string_without_comments};
use cwtools_rules::rules_types::RuleSet;
use cwtools_rules::ruleset_loader::RuleParseError;
use cwtools_string_table::string_table::StringId;
use cwtools_validation::references::{UsedInstances, check_unused_instances, needs_use_tracking};
use cwtools_validation::{
    CancelFlag, InlineScripts, Prepared, ValidationError, validate_prepared,
    validate_prepared_cancellable, validate_prepared_tracking_uses,
    validate_prepared_tracking_uses_cancellable,
};

use crate::Backend;
use crate::lines::DocLines;
use crate::paths::{logical_path_from_uri, uri_to_path_str};
use crate::state::LocDocumentCache;

pub(crate) struct ValidatedScript {
    pub(crate) ast: Arc<ParsedFile>,
    pub(crate) use_sites: Vec<cwtools_info::IndexedUseSite>,
    pub(crate) tracked_uses: Option<UsedInstances>,
    pub(crate) covered_export_revision: Option<u64>,
}

/// Returns drained changed names to their queue when the sweep that took them
/// is dropped before it finishes.
struct RequeueChangedNames<'a> {
    queue: &'a parking_lot::Mutex<NameTokens>,
    names: &'a NameTokens,
    armed: bool,
}

impl Drop for RequeueChangedNames<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.queue.lock().extend(self.names.iter().copied());
        }
    }
}

pub(crate) fn code_lens_refresh_needed(
    first_accepted_ast: bool,
    exports_changed: bool,
    references_before: u64,
    references_after: u64,
) -> bool {
    first_accepted_ast || exports_changed || references_before != references_after
}

#[cfg(test)]
mod requeue_changed_names_tests {
    use super::{NameTokens, RequeueChangedNames};

    #[test]
    fn an_aborted_sweep_returns_its_names_and_a_finished_one_does_not() {
        let queue = parking_lot::Mutex::new(NameTokens::default());
        let names: NameTokens = [7, 9].into_iter().collect();

        drop(RequeueChangedNames {
            queue: &queue,
            names: &names,
            armed: true,
        });
        assert_eq!(*queue.lock(), names);

        queue.lock().clear();
        drop(RequeueChangedNames {
            queue: &queue,
            names: &names,
            armed: false,
        });
        assert!(queue.lock().is_empty());
    }
}

#[cfg(test)]
mod code_lens_refresh_tests {
    use super::code_lens_refresh_needed;

    #[test]
    fn unchanged_exports_and_references_skip_refresh() {
        assert!(!code_lens_refresh_needed(false, false, 42, 42));
        assert!(code_lens_refresh_needed(false, true, 42, 42));
        assert!(code_lens_refresh_needed(false, false, 42, 43));
        assert!(code_lens_refresh_needed(true, false, 42, 42));
    }
}

#[cfg(test)]
mod loc_sweep_test_hook {
    use super::Backend;
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::sync::{Arc, OnceLock};

    type Hook = Box<dyn FnOnce(&Backend, &str) + Send>;
    static HOOKS: OnceLock<Mutex<HashMap<usize, Hook>>> = OnceLock::new();

    fn key(backend: &Backend) -> usize {
        Arc::as_ptr(&backend.state) as usize
    }

    pub(super) fn set(backend: &Backend, hook: Hook) {
        HOOKS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .insert(key(backend), hook);
    }

    pub(super) fn run(backend: &Backend, uri: &str) {
        let hook = HOOKS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .remove(&key(backend));
        if let Some(hook) = hook {
            hook(backend, uri);
        }
    }
}

#[cfg(test)]
mod diagnostic_publish_test_hook {
    use super::Backend;
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::sync::{Arc, OnceLock};
    use tokio::sync::Notify;

    type Gate = (Arc<Notify>, Arc<Notify>);
    static GATES: OnceLock<Mutex<HashMap<usize, Gate>>> = OnceLock::new();

    fn key(backend: &Backend) -> usize {
        Arc::as_ptr(&backend.state) as usize
    }

    pub(super) fn set(backend: &Backend, entered: Arc<Notify>, release: Arc<Notify>) {
        GATES
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .insert(key(backend), (entered, release));
    }

    pub(super) async fn wait(backend: &Backend) {
        let gate = GATES
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .remove(&key(backend));
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_prepared<'a>(
    ruleset: &'a cwtools_rules::rules_types::RuleSet,
    table: &'a cwtools_string_table::string_table::StringTable,
    game: Option<cwtools_game::constants::Game>,
    type_index: &'a cwtools_info::TypeIndex,
    modifier_keys: &'a std::collections::HashSet<String>,
    loc_index: Option<&'a cwtools_localization::LocIndex>,
    extra_loc_keys: Option<&'a std::collections::HashSet<String>>,
    inline_scripts: Option<&'a cwtools_validation::InlineScripts>,
    registry: Option<&'a std::sync::Arc<cwtools_game::scope_registry::ScopeRegistry>>,
    scope_checks: bool,
    var_checks: bool,
) -> Prepared<'a> {
    Prepared {
        ruleset,
        table,
        game,
        type_index: Some(type_index),
        modifier_keys: Some(modifier_keys),
        loc_index,
        extra_loc_keys,
        inline_scripts,
        registry,
        scope_checks,
        var_checks,
    }
}

pub(crate) const MAX_FILE_ERRORS: usize = 100;

pub(crate) fn loc_diag_to_validation_error(
    d: &cwtools_localization::LocDiagnostic,
) -> ValidationError {
    ValidationError {
        message: d.message.clone(),
        severity: d.severity,
        line: d.line as u32,
        col: d.col.saturating_sub(1) as u16,
        file: d.file.as_str().into(),
        code: Some(d.code),
        fix: d.fix.clone(),
        end: None,
        related: Vec::new(),
    }
}

fn try_parse_loc_buffer(
    text: &str,
    path: &str,
) -> Result<Vec<cwtools_localization::LocFile>, cwtools_localization::LocFileParseError> {
    cwtools_localization::parse_loc_files(path, text, None)
}

pub fn parse_loc_buffer(text: &str, path: &str) -> Vec<cwtools_localization::LocFile> {
    try_parse_loc_buffer(text, path).unwrap_or_default()
}

/// Lowercased loc keys defined in a single loc file's text. A cheap single-file
/// parse used to keep the live overlay current on edit (#36).
pub(crate) fn loc_keys_of(text: &str, path: &str) -> HashSet<String> {
    loc_keys_from(&parse_loc_buffer(text, path))
}

fn loc_keys_from(files: &[cwtools_localization::LocFile]) -> HashSet<String> {
    let mut keys = HashSet::new();
    for file in files {
        for entry in &file.entries {
            keys.insert(entry.key.to_lowercase());
        }
    }
    keys
}

type LocOverlay = parking_lot::RwLock<std::collections::HashMap<String, HashSet<String>>>;

/// One hover translation: the key, its language, and the display text.
type LocTextEntry = (Arc<str>, cwtools_localization::Lang, String);

/// One definition site: the key, its zero-based line, and whether it is in the primary language.
type LocSite = (Arc<str>, u32, bool);

/// A new overlay entry for a file, with the keys that differ from the entry it replaces.
struct LocKeyUpdate {
    keys: HashSet<String>,
    changed: HashSet<String>,
}

/// The overlay update `keys` would make for `uri`, or `None` when the entry already holds
/// exactly these keys. Read from a snapshot, so the caller does this before the document
/// lock and only the insert runs under it.
fn loc_key_update(overlay: &LocOverlay, uri: &str, keys: HashSet<String>) -> Option<LocKeyUpdate> {
    let overlay = overlay.read();
    let prev = overlay.get(uri);
    if prev.is_some_and(|prev| *prev == keys) {
        return None;
    }
    let changed = match prev {
        Some(prev) => prev.symmetric_difference(&keys).cloned().collect(),
        None => keys.clone(),
    };
    Some(LocKeyUpdate { keys, changed })
}

fn loc_cache(
    version: i32,
    source_bytes: usize,
    files: Vec<cwtools_localization::LocFile>,
) -> Arc<LocDocumentCache> {
    let references: HashSet<String> = files
        .iter()
        .flat_map(|file| &file.entries)
        .flat_map(|entry| &entry.refs)
        .map(|reference| reference.to_lowercase())
        .collect();
    let reference_bytes = references.iter().fold(
        references
            .capacity()
            .saturating_mul(std::mem::size_of::<String>()),
        |bytes, reference| bytes.saturating_add(reference.capacity()),
    );
    Arc::new(LocDocumentCache {
        version,
        retained_bytes: source_bytes.saturating_add(reference_bytes),
        files,
        references,
    })
}

fn loc_cache_needs_revalidation(
    cache: Option<&LocDocumentCache>,
    version: i32,
    changed_keys: &HashSet<String>,
) -> bool {
    cache
        .is_none_or(|cache| cache.version != version || !cache.references.is_disjoint(changed_keys))
}

struct OpenLocTarget {
    uri: String,
    version: i32,
    text: Arc<str>,
    cache: Option<Arc<LocDocumentCache>>,
}

fn loc_change_candidate_names(
    ruleset: Option<&RuleSet>,
    changed_keys: &HashSet<String>,
) -> HashSet<String> {
    let mut names = changed_keys.clone();
    let Some(rs) = ruleset else {
        return names;
    };
    let mut affixes: HashSet<(String, String)> = HashSet::new();
    for td in &rs.types {
        let subtype_locs = td.subtypes.iter().flat_map(|st| st.localisation.iter());
        for loc in td.localisation.iter().chain(subtype_locs) {
            if !loc.is_required_name_derived() {
                continue;
            }
            if loc.prefix.is_empty() && loc.suffix.is_empty() {
                continue;
            }
            affixes.insert((loc.prefix.to_lowercase(), loc.suffix.to_lowercase()));
        }
    }
    for (prefix, suffix) in &affixes {
        for key in changed_keys {
            if let Some(mid) = key
                .strip_prefix(prefix.as_str())
                .and_then(|m| m.strip_suffix(suffix.as_str()))
                && !mid.is_empty()
            {
                names.insert(mid.to_string());
            }
        }
    }
    names
}

pub(crate) fn truncate_validation_errors(
    errs: &mut Vec<cwtools_validation::ValidationError>,
    uri: &str,
) -> usize {
    let total = errs.len();
    if total <= MAX_FILE_ERRORS {
        return total;
    }
    let limit = errs
        .iter()
        .position(|e| e.code == Some(cwtools_error_codes::CW277_ALIAS_BRANCH_LIMIT.id))
        .map(|i| errs.remove(i));
    if errs.len() > MAX_FILE_ERRORS {
        let dropped = errs.len() - MAX_FILE_ERRORS;
        errs.truncate(MAX_FILE_ERRORS);
        errs.push(cwtools_validation::ValidationError {
            message: format!("... {dropped} additional errors truncated"),
            severity: cwtools_validation::ErrorSeverity::Information,
            line: 0,
            col: 0,
            file: uri.into(),
            code: None,
            fix: None,
            end: None,
            related: Vec::new(),
        });
    }
    errs.extend(limit);
    total
}

pub fn loc_extra_valid_refs(
    modifier_keys: &HashSet<String>,
    type_index: &cwtools_info::TypeIndex,
) -> HashSet<String> {
    let mut extra = modifier_keys.clone();
    extra.extend(type_index.loc_bindable_names());
    extra
}

pub(crate) fn append_missing_loc_errors(
    uri: &str,
    prepared: &Prepared,
    errs: &mut Vec<cwtools_validation::ValidationError>,
) {
    if let (Some(loc), Some(type_index)) = (prepared.loc_index, prepared.type_index)
        && !loc.union().is_empty()
    {
        let overlay = prepared.extra_loc_keys;
        let instances = type_index.instances_in_file(uri);
        errs.extend(cwtools_validation::missing_loc::check_missing_localisation(
            &instances,
            uri,
            &uri.into(),
            prepared.ruleset,
            |k| loc.exists_any(k) || overlay.is_some_and(|o| o.contains(k)),
        ));
    }
}

pub(crate) fn validate_parsed_with_indexes(
    uri: &str,
    parsed: &ParsedFile,
    prepared: &Prepared,
    lines: &DocLines,
    track_uses: bool,
) -> (Vec<Diagnostic>, Option<UsedInstances>) {
    let mut diagnostics = parse_errors_to_diagnostics(&parsed.errors, lines);
    let (mut errs, used) = if track_uses {
        let (errs, used) = validate_prepared_tracking_uses(parsed, uri, prepared);
        (errs, Some(used))
    } else {
        (validate_prepared(parsed, uri, prepared), None)
    };
    append_missing_loc_errors(uri, prepared, &mut errs);
    truncate_validation_errors(&mut errs, uri);
    for err in &errs {
        diagnostics.push(validation_error_to_diagnostic(err, lines));
    }
    (diagnostics, used)
}

const CODE_TAGS: &[(&str, DiagnosticTag)] = &[
    ("CW121", DiagnosticTag::UNNECESSARY),
    ("CW231", DiagnosticTag::UNNECESSARY),
    ("CW236", DiagnosticTag::DEPRECATED),
    ("CW239", DiagnosticTag::UNNECESSARY),
];

fn code_tags(code: &NumberOrString) -> Option<Vec<DiagnosticTag>> {
    let NumberOrString::String(id) = code else {
        return None;
    };
    CODE_TAGS
        .iter()
        .find(|(c, _)| c.eq_ignore_ascii_case(id))
        .map(|(_, tag)| vec![tag.clone()])
}

fn code_description(code: &NumberOrString) -> Option<CodeDescription> {
    let NumberOrString::String(id) = code else {
        return None;
    };
    let href = Url::parse(&cwtools_error_codes::doc_url(id)).ok()?;
    Some(CodeDescription { href })
}

fn diagnostic_at(
    line: u32,
    col: u32,
    lines: &DocLines,
    severity: DiagnosticSeverity,
    source: &str,
    code: Option<NumberOrString>,
    message: String,
) -> Diagnostic {
    let start = lines.position(line, col);
    let code_description = code.as_ref().and_then(code_description);
    let tags = code.as_ref().and_then(code_tags);
    Diagnostic {
        range: Range {
            end: lines.end_position(line, start.character),
            start,
        },
        severity: Some(severity),
        code,
        code_description,
        source: Some(source.to_string()),
        message,
        related_information: None,
        tags,
        data: None,
    }
}

fn severity_to_lsp(severity: cwtools_validation::ErrorSeverity) -> DiagnosticSeverity {
    match severity {
        cwtools_validation::ErrorSeverity::Error => DiagnosticSeverity::ERROR,
        cwtools_validation::ErrorSeverity::Warning => DiagnosticSeverity::WARNING,
        cwtools_validation::ErrorSeverity::Information => DiagnosticSeverity::INFORMATION,
        cwtools_validation::ErrorSeverity::Hint => DiagnosticSeverity::HINT,
    }
}

pub(crate) fn parse_error_to_diagnostic(e: &ParseError, lines: &DocLines) -> Diagnostic {
    let ParseError::Pos(line, col, msg) = e;
    diagnostic_at(
        line.saturating_sub(1),
        *col as u32,
        lines,
        DiagnosticSeverity::ERROR,
        "cwtools",
        None,
        msg.clone(),
    )
}

pub(crate) fn parse_errors_to_diagnostics(
    errors: &[ParseError],
    lines: &DocLines,
) -> Vec<Diagnostic> {
    let total = errors.len();
    let mut diagnostics: Vec<Diagnostic> = errors
        .iter()
        .take(MAX_FILE_ERRORS)
        .map(|e| parse_error_to_diagnostic(e, lines))
        .collect();
    if total > MAX_FILE_ERRORS {
        let dropped = total - MAX_FILE_ERRORS;
        diagnostics.push(diagnostic_at(
            0,
            0,
            lines,
            DiagnosticSeverity::INFORMATION,
            "cwtools",
            None,
            format!("... {dropped} additional errors truncated"),
        ));
    }
    diagnostics
}

pub(crate) fn truncate_diagnostics(diagnostics: &mut Vec<Diagnostic>, lines: &DocLines) {
    if diagnostics.len() <= MAX_FILE_ERRORS {
        return;
    }
    let dropped = diagnostics.len() - MAX_FILE_ERRORS;
    diagnostics.truncate(MAX_FILE_ERRORS);
    diagnostics.push(diagnostic_at(
        0,
        0,
        lines,
        DiagnosticSeverity::INFORMATION,
        "cwtools",
        None,
        format!("... {dropped} additional errors truncated"),
    ));
}

pub(crate) fn rule_parse_error_to_diagnostic(
    err: &cwtools_rules::ruleset_loader::RuleParseError,
    lines: &DocLines,
) -> Diagnostic {
    let line = err.line.saturating_sub(1);
    let col = err.col as u32;
    let mut diagnostic = diagnostic_at(
        line,
        col,
        lines,
        severity_to_lsp(err.severity),
        "cwtools-rules",
        Some(NumberOrString::String(err.code.to_string())),
        err.message.clone(),
    );
    if err.line == 0 {
        diagnostic.data = Some(serde_json::json!({"baselineLine": 0}));
    }
    diagnostic
}

pub(crate) fn code_is_suppressed(code: Option<&NumberOrString>, ignored: &[String]) -> bool {
    match code {
        Some(NumberOrString::String(c)) => ignored.contains(&c.to_ascii_lowercase()),
        _ => false,
    }
}

pub(crate) fn drop_inline_suppressed(
    diagnostics: &mut Vec<Diagnostic>,
    map: &cwtools_validation::inline_ignore::InlineIgnoreMap,
) {
    if map.is_empty() {
        return;
    }
    diagnostics.retain(|d| {
        let Some(NumberOrString::String(code)) = d.code.as_ref() else {
            return true;
        };
        !cwtools_validation::inline_ignore::inline_suppressed(
            map,
            d.range.start.line.saturating_add(1),
            code,
        )
    });
}

pub(crate) fn validation_error_to_diagnostic(
    err: &ValidationError,
    lines: &DocLines,
) -> Diagnostic {
    let line = err.line.saturating_sub(1);
    let col = err.col as u32;
    let severity = severity_to_lsp(err.severity);
    let mut diag = diagnostic_at(
        line,
        col,
        lines,
        severity,
        "cwtools",
        err.code.map(|c| NumberOrString::String(c.to_string())),
        err.message.clone(),
    );
    if let Some((end_line, end_col)) = err.end
        && lines.has_text()
    {
        diag.range.end = lines.clamped_end_position(
            end_line.saturating_sub(1),
            end_col as u32,
            diag.range.start,
        );
    }
    if !err.related.is_empty()
        && let Ok(uri) = Url::parse(&err.file)
    {
        diag.related_information = Some(
            err.related
                .iter()
                .map(|r| DiagnosticRelatedInformation {
                    location: Location {
                        uri: uri.clone(),
                        range: lines.related_range(r.line, r.col, r.end),
                    },
                    message: r.message.clone(),
                })
                .collect(),
        );
    }
    if let Some(fix) = &err.fix {
        diag.data = Some(crate::code_action::fix_to_data(fix));
    }
    if err.line == 0 {
        diag.data.get_or_insert_with(|| serde_json::json!({}))["baselineLine"] =
            serde_json::json!(0);
    }
    diag
}

/// Hash of a case-folded token, the identity `doc_tokens` is keyed by. Equal text
/// always hashes equal, so the sweep can only ever over-select, never miss.
pub(crate) fn doc_token_hash(lowered: &str) -> u64 {
    use std::hash::Hasher;
    let mut hasher = rustc_hash::FxHasher::default();
    hasher.write(lowered.as_bytes());
    hasher.write_u8(0xff);
    hasher.finish()
}

/// Names whose open dependents need a sweep, as the token hashes `doc_tokens` is keyed by,
/// so the sweep tests membership without resolving or comparing a name (#1182).
pub(crate) type NameTokens = rustc_hash::FxHashSet<u64>;

/// [`doc_token_hash`] of `name` after the case folding the string table applies to the tokens
/// `doc_tokens` is built from. Lowercase ASCII, which is nearly every name, hashes uncopied.
pub(crate) fn name_token_hash(name: &str) -> u64 {
    if name
        .bytes()
        .all(|b| b.is_ascii() && !b.is_ascii_uppercase())
    {
        doc_token_hash(name)
    } else {
        doc_token_hash(&name.to_lowercase())
    }
}

/// [`name_token_hash`] of each of the `names`.
pub(crate) fn name_tokens<S: AsRef<str>>(
    names: impl IntoIterator<Item = S>,
) -> impl Iterator<Item = u64> {
    names.into_iter().map(|name| name_token_hash(name.as_ref()))
}

/// The snapshot `debounced_validate` and `did_close` take around a reindex of `uri`: the token
/// of every name it exports. It holds the names `InfoService::export_names` lists as hashes,
/// so it keeps no strings.
pub fn export_name_tokens(info: &cwtools_info::InfoService, uri: &str) -> NameTokens {
    name_tokens(info.export_names(uri)).collect()
}

pub fn collect_doc_tokens(
    ast: &ParsedFile,
    table: &cwtools_string_table::string_table::StringTable,
) -> HashSet<u64> {
    use cwtools_parser::ast::Value;
    let arena = &ast.arena;
    let mut ids = HashSet::new();
    for leaf in &arena.leaves {
        ids.insert(leaf.key.lower);
        if let Value::String(t) | Value::QString(t) = &leaf.value {
            ids.insert(t.lower);
        }
    }
    for lv in &arena.leaf_values {
        if let Value::String(t) | Value::QString(t) = &lv.value {
            ids.insert(t.lower);
        }
    }
    ids.remove(&StringId(0));
    // Dedupe as ids first, so this resolves once per distinct token. `with_string`
    // takes a single shard guard, not the 64 that `with_read` would.
    ids.iter()
        .filter_map(|&id| table.with_string(id, doc_token_hash))
        .collect()
}

impl Backend {
    /// One slot of the validation CPU throttle. The unit is one file's
    /// parse+validate plus the dependent sweep that file triggers; bulk paths
    /// (watched batch, open-doc revalidation, `didClose`) take a slot per file
    /// rather than per batch so a keystroke queued behind them waits for one
    /// file, not two hundred (#477). `None` only when the semaphore is closed,
    /// i.e. the server is going away; callers just return.
    pub(crate) async fn validation_permit(&self) -> Option<tokio::sync::SemaphorePermit<'_>> {
        self.state.validation_permits.acquire().await.ok()
    }

    /// A handle bound to `ast`'s own overlay region. Validation interns as it goes
    /// — inline-script `$ARG$` substitutions most of all — and those strings are
    /// derived from the document, so they belong in the region that is reclaimed
    /// with it rather than in the base table (#475).
    pub(crate) fn table_for(
        &self,
        ast: &ParsedFile,
    ) -> cwtools_string_table::string_table::StringTable {
        self.state.string_table.rebound(ast.overlay())
    }

    pub(crate) fn update_doc_tokens(&self, uri: &str, ast: Option<&Arc<ParsedFile>>) {
        match ast {
            Some(ast) => {
                let toks = collect_doc_tokens(ast, &self.state.string_table);
                self.state.doc_tokens.write().insert(uri.to_string(), toks);
            }
            None => {
                self.state.doc_tokens.write().remove(uri);
            }
        }
    }

    pub(crate) fn is_ignored_uri(&self, uri: &str) -> bool {
        let metadata = self.state.baseline.lock().has_metadata();
        if metadata
            && crate::access::file_uri_to_path(uri).is_some_and(|path| self.is_baseline_path(&path))
        {
            return true;
        }
        let cfg = self.state.config.read();
        let logical = logical_path_from_uri(uri, &cfg.workspace_prefix);
        cwtools_file_manager::file_manager::is_ignored_path(
            &logical,
            &cfg.ignore_file_patterns,
            &cfg.ignore_dir_patterns,
        )
    }

    pub(crate) fn clear_ignored_file_state(&self, uri: &str) {
        let rel = self.workspace_rel_for_file_index(uri);
        let bump_info = {
            let mut info = self.state.info_service.write();
            let before = info.export_fingerprint(uri);
            info.clear_file(uri);
            if let Some(rel) = rel
                && info.type_index.file_index.is_workspace_owned(&rel)
            {
                // A lower layer may still provide the path behind the ignored file; drop
                // only the workspace's own claim (#1067).
                Arc::make_mut(&mut info.type_index)
                    .file_index
                    .release_workspace(&rel);
            }
            info.export_fingerprint(uri) != before
        };
        self.state.doc_tokens.write().remove(uri);
        let dropped: std::collections::HashSet<String> = {
            let mut store = self.state.type_uses.write();
            store
                .remove(uri)
                .map(|uses| {
                    uses.changed_names(&Default::default())
                        .into_iter()
                        .collect()
                })
                .unwrap_or_default()
        };
        if !dropped.is_empty() {
            self.state
                .type_uses_revision
                .fetch_add(1, std::sync::atomic::Ordering::Release);
            self.state
                .pending_changed_names
                .lock()
                .extend(name_tokens(&dropped));
        }
        if self.state.loc_live_overlay.read().contains_key(uri) {
            self.loc_live_overlay_mut().remove(uri);
        }
        if self.state.loc_watched_overlay.read().contains_key(uri) {
            self.loc_watched_overlay_mut().remove(uri);
        }
        self.state.watched_signatures.lock().remove(uri);
        if bump_info {
            self.bump_info_revision();
        }
    }

    #[cfg(test)]
    pub(crate) fn index_parsed_file(
        &self,
        uri: &str,
        parsed: &ParsedFile,
        parsed_version: Option<i32>,
    ) -> Vec<cwtools_info::IndexedUseSite> {
        self.index_parsed_file_checked(uri, parsed, parsed_version, None)
    }

    fn index_parsed_file_checked(
        &self,
        uri: &str,
        parsed: &ParsedFile,
        parsed_version: Option<i32>,
        source_hash: Option<u64>,
    ) -> Vec<cwtools_info::IndexedUseSite> {
        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let logical_path = logical_path_from_uri(uri, &ws_prefix);
        let (refresh, use_sites) = self.index_parsed_file_as_checked(
            uri,
            parsed,
            parsed_version,
            source_hash,
            &logical_path,
            false,
        );
        if refresh {
            self.refresh_open_reference_sites();
        }
        use_sites
    }

    /// Index a file under an explicit root-relative `logical_path`: a parent
    /// mod's file sits outside the workspace root, and `base_game` keeps its
    /// definitions out of the workspace's own counts (#786).
    /// Returns the overlay-refresh flag and references from this versioned replacement.
    pub(crate) fn index_parsed_file_as(
        &self,
        uri: &str,
        parsed: &ParsedFile,
        parsed_version: Option<i32>,
        logical_path: &str,
        base_game: bool,
    ) -> (bool, Vec<cwtools_info::IndexedUseSite>) {
        self.index_parsed_file_as_checked(
            uri,
            parsed,
            parsed_version,
            None,
            logical_path,
            base_game,
        )
    }

    // The span lives here so an edit's indexing is attributed like a scan's.
    #[tracing::instrument(name = "index_parsed_file", skip_all, fields(uri = %uri))]
    fn index_parsed_file_as_checked(
        &self,
        uri: &str,
        parsed: &ParsedFile,
        parsed_version: Option<i32>,
        source_hash: Option<u64>,
        logical_path: &str,
        base_game: bool,
    ) -> (bool, Vec<cwtools_info::IndexedUseSite>) {
        let ignored = {
            let cfg = self.state.config.read();
            cwtools_file_manager::file_manager::is_ignored_path(
                logical_path,
                &cfg.ignore_file_patterns,
                &cfg.ignore_dir_patterns,
            )
        };
        if ignored {
            self.clear_ignored_file_state(uri);
            return (false, Vec::new());
        }
        let ruleset = self.state.rules.read().ruleset.clone();
        let collected = ruleset.as_ref().map(|ruleset| {
            cwtools_info::collect_type_instances_with_subtypes(
                ruleset,
                parsed,
                logical_path,
                &self.state.string_table,
                cwtools_validation::subtype_membership_for_instance,
            )
        });
        let mut use_sites = Vec::new();
        let refresh = self.replace_indexed_file_checked(uri, parsed_version, source_hash, |info| {
            if let (Some(ruleset), Some(collected)) = (ruleset.as_ref(), collected) {
                info.index_file_with_precomputed_instances(
                    uri,
                    parsed,
                    &self.state.string_table,
                    ruleset,
                    logical_path,
                    collected,
                    base_game,
                );
                if parsed_version.is_some() {
                    use_sites = info.file_reference_sites(uri);
                }
            }
        });
        (refresh, use_sites)
    }

    /// Swap `uri`'s index entry for whatever `index` puts back, under one
    /// `info_service` write lock. Returns whether alias publication requires an
    /// unlocked overlay refresh.
    pub(crate) fn replace_indexed_file(
        &self,
        uri: &str,
        parsed_version: Option<i32>,
        index: impl FnOnce(&mut cwtools_info::InfoService),
    ) -> bool {
        self.replace_indexed_file_checked(uri, parsed_version, None, index)
    }

    fn replace_indexed_file_checked(
        &self,
        uri: &str,
        parsed_version: Option<i32>,
        source_hash: Option<u64>,
        index: impl FnOnce(&mut cwtools_info::InfoService),
    ) -> bool {
        // Never wait for either lock while holding the other: a validation can hold
        // the index read lock for a long traversal while edits need the documents lock.
        let (mut info, documents) = loop {
            let info = self.state.info_service.write();
            if parsed_version.is_none() {
                break (info, None);
            }
            if let Some(docs) = self.state.documents.try_lock() {
                break (info, Some(docs));
            }
            drop(info);
            std::thread::yield_now();
        };
        if let (Some(version), Some(docs)) = (parsed_version, documents.as_ref())
            && (!docs.get(uri).is_some_and(|doc| doc.version == version)
                || source_hash.is_some_and(|hash| docs.content_hash(uri) != Some(hash)))
        {
            return false;
        }
        let exports_before = info.export_fingerprint(uri);
        let names_before = parsed_version.map(|_| export_name_tokens(&info, uri));
        info.begin_file_replacement(uri);
        info.clear_file(uri);
        index(&mut info);
        info.finish_file_replacement(uri);
        let exports_changed = info.export_fingerprint(uri) != exports_before;
        if exports_changed && let Some(mut names) = names_before {
            names.extend(export_name_tokens(&info, uri));
            let mut pending = self.state.pending_export_sweep.lock();
            pending.revision = pending.revision.wrapping_add(1);
            pending.pending = true;
            pending.full |= names.is_empty();
            pending.names.extend(names);
        }
        drop(info);
        drop(documents);
        if exports_changed {
            self.bump_info_revision();
        }
        self.refresh_alias_key_index()
    }

    pub(crate) fn refresh_alias_key_index(&self) -> bool {
        if self
            .state
            .scan_in_progress
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        let Some(ruleset) = self.state.rules.read().ruleset.clone() else {
            return false;
        };
        // Most edits change no instance name; skip the write lock for those.
        if !self
            .state
            .info_service
            .read()
            .type_index
            .has_instance_name_changes()
        {
            return false;
        }
        self.state
            .info_service
            .write()
            .refresh_alias_key_names(&ruleset)
            .is_some()
    }

    pub(crate) fn rebuild_alias_key_index(&self) {
        let Some(ruleset) = self.state.rules.read().ruleset.clone() else {
            return;
        };
        let mut info = self.state.info_service.write();
        info.rebuild_alias_key_index(&ruleset);
        drop(info);
        self.refresh_open_reference_sites();
    }

    /// References from open buffers can be reclassified after a workspace scan
    /// or ruleset reload. Rebuild from each accepted in-memory AST, never the
    /// workspace file index, which may describe the on-disk version of an open
    /// document. The final version check prevents a concurrent edit from
    /// replacing a newer overlay with this snapshot.
    pub(crate) fn reference_sites_for_open_ast(
        &self,
        uri: &str,
        ast: &ParsedFile,
    ) -> Option<Vec<cwtools_info::IndexedUseSite>> {
        let ruleset = self.state.rules.read().ruleset.clone()?;
        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let table = self.state.string_table.rebound(ast.overlay());
        let logical_path = logical_path_from_uri(uri, &ws_prefix);
        Some(self.state.info_service.read().file_reference_sites_for_ast(
            uri,
            ast,
            &table,
            &ruleset,
            &logical_path,
        ))
    }

    pub(crate) fn refresh_open_reference_sites(&self) {
        let open_docs: Vec<(String, i32, Arc<ParsedFile>)> = self
            .state
            .documents
            .lock()
            .iter()
            .filter_map(|(uri, document)| {
                if document.ast_version == Some(document.version) {
                    document
                        .ast
                        .clone()
                        .map(|ast| (uri.clone(), document.version, ast))
                } else {
                    None
                }
            })
            .collect();
        if open_docs.is_empty() {
            return;
        }
        let refreshed: Vec<(String, i32, Vec<cwtools_info::IndexedUseSite>)> = open_docs
            .into_iter()
            .filter_map(|(uri, version, ast)| {
                self.reference_sites_for_open_ast(&uri, &ast)
                    .map(|sites| (uri, version, sites))
            })
            .collect();
        let mut documents = self.state.documents.lock();
        for (uri, version, sites) in refreshed {
            documents.replace_reference_sites(&uri, version, sites);
        }
    }

    /// Re-register `uri`'s text in the inline-script registry when it names a
    /// `common/inline_scripts` body, so callers see the edit without a workspace scan (#259).
    /// Returns the script's call name when the registry changed, for the dependent sweep.
    pub(crate) fn refresh_inline_script(&self, uri: &str, text: &str) -> Option<String> {
        self.refresh_inline_script_checked(uri, text, None)
    }

    fn refresh_inline_script_checked(
        &self,
        uri: &str,
        text: &str,
        parsed_version: Option<i32>,
    ) -> Option<String> {
        if self.is_ignored_uri(uri) {
            return None;
        }
        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let logical_path = logical_path_from_uri(uri, &ws_prefix);
        if !InlineScripts::is_script_path(&logical_path) {
            return None;
        }
        let parsed = parse_string_without_comments(text, &self.state.string_table);
        let (mut registry, documents) = loop {
            let registry = self.state.inline_scripts.write();
            if parsed_version.is_none() {
                break (registry, None);
            }
            if let Some(docs) = self.state.documents.try_lock() {
                break (registry, Some(docs));
            }
            drop(registry);
            std::thread::yield_now();
        };
        if let (Some(version), Some(docs)) = (parsed_version, documents.as_ref())
            && (!docs.get(uri).is_some_and(|doc| doc.version == version)
                || docs.content_hash(uri) != Some(cwtools_cache::workspace::content_hash(text)))
        {
            return None;
        }
        registry.insert(&logical_path, parsed)
    }

    pub(crate) fn remove_inline_script(&self, uri: &str) -> Option<String> {
        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let logical_path = logical_path_from_uri(uri, &ws_prefix);
        self.state.inline_scripts.write().remove(&logical_path)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn validate_parsed_prebuilt(
        &self,
        uri: &str,
        parsed: &ParsedFile,
        modifier_keys: &std::collections::HashSet<String>,
        ruleset: &RuleSet,
        game: Option<cwtools_game::constants::Game>,
        registry: Option<&std::sync::Arc<cwtools_game::scope_registry::ScopeRegistry>>,
        lines: &DocLines,
        install_uses: bool,
    ) -> (Vec<Diagnostic>, Option<UsedInstances>) {
        if self.is_ignored_uri(uri) {
            return (Vec::new(), None);
        }
        let overlay = self.loc_overlay_keys();
        let table = self.table_for(parsed);
        let info_guard = self.state.info_service.read();
        let loc_guard = self.state.loc_index.read();
        let inline_guard = self.state.inline_scripts.read();
        let (scope_checks, var_checks) = {
            let cfg = self.state.config.read();
            (cfg.scope_checks, cfg.var_checks)
        };
        let prepared = make_prepared(
            ruleset,
            &table,
            game,
            &info_guard.type_index,
            modifier_keys,
            loc_guard.as_deref(),
            Some(&overlay),
            Some(&inline_guard),
            registry,
            scope_checks,
            var_checks,
        );
        let track = needs_use_tracking(ruleset, game);
        let (mut diagnostics, used) =
            validate_parsed_with_indexes(uri, parsed, &prepared, lines, track);
        let mut candidate = None;
        if let Some(used) = used {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::DependentUsesPrepared);
            let errors = if install_uses {
                self.unused_instance_errors(uri, used, ruleset, game, &info_guard.type_index)
            } else {
                let errors = self.preview_unused_instance_errors(
                    uri,
                    &used,
                    ruleset,
                    game,
                    &info_guard.type_index,
                );
                candidate = Some(used);
                errors
            };
            for err in &errors {
                diagnostics.push(validation_error_to_diagnostic(err, lines));
            }
        }
        (diagnostics, candidate)
    }

    fn preview_unused_instance_errors(
        &self,
        uri: &str,
        used: &UsedInstances,
        ruleset: &RuleSet,
        game: Option<cwtools_game::constants::Game>,
        type_index: &cwtools_info::TypeIndex,
    ) -> Vec<ValidationError> {
        if !self
            .state
            .index_ready
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Vec::new();
        }
        let mut merged = UsedInstances::default();
        for (other_uri, other) in self.state.type_uses.read().iter() {
            if other_uri != uri {
                merged.merge_from(other);
            }
        }
        merged.merge_from(used);
        check_unused_instances(
            ruleset,
            game,
            &type_index.instances_in_file(uri),
            &merged,
            &uri.into(),
        )
    }

    fn refresh_type_uses(&self, uri: &str, uses: UsedInstances) -> HashSet<String> {
        let mut store = self.state.type_uses.write();
        let changed: HashSet<String> = match store.get(uri) {
            Some(prev) => prev.changed_names(&uses).into_iter().collect(),
            None => uses
                .changed_names(&UsedInstances::default())
                .into_iter()
                .collect(),
        };
        if !changed.is_empty() || !store.contains_key(uri) {
            store.insert(uri.to_string(), uses);
        }
        drop(store);
        if !changed.is_empty() {
            self.state
                .type_uses_revision
                .fetch_add(1, std::sync::atomic::Ordering::Release);
        }
        changed
    }

    /// Re-record `uri`'s `<type>` uses from an AST the caller holds, for a path that replaces
    /// a file's content without validating it (`did_close` restoring the disk AST), where the
    /// stored entry would keep describing text that never reached disk (#133).
    pub(crate) fn refresh_type_uses_from_parsed(&self, uri: &str, parsed: &ParsedFile) {
        let game = self.state.config.read().game();
        let rules_guard = self.state.rules.read();
        let Some(ruleset) = rules_guard.ruleset.as_ref() else {
            return;
        };
        if !needs_use_tracking(ruleset, game) {
            return;
        }
        let table = self.table_for(parsed);
        let info_guard = self.state.info_service.read();
        let loc_guard = self.state.loc_index.read();
        let inline_guard = self.state.inline_scripts.read();
        let (scope_checks, var_checks) = {
            let cfg = self.state.config.read();
            (cfg.scope_checks, cfg.var_checks)
        };
        let prepared = make_prepared(
            ruleset,
            &table,
            game,
            &info_guard.type_index,
            &rules_guard.modifier_keys,
            loc_guard.as_deref(),
            None,
            Some(&inline_guard),
            rules_guard.scope_registry.as_ref(),
            scope_checks,
            var_checks,
        );
        let (_, used) = validate_prepared_tracking_uses(parsed, uri, &prepared);
        drop(inline_guard);
        drop(loc_guard);
        drop(info_guard);
        drop(rules_guard);
        let changed = self.refresh_type_uses(uri, used);
        if !changed.is_empty() {
            self.state
                .pending_changed_names
                .lock()
                .extend(name_tokens(&changed));
        }
    }

    pub(crate) fn merged_type_uses(&self) -> Arc<UsedInstances> {
        let revision = self
            .state
            .type_uses_revision
            .load(std::sync::atomic::Ordering::Acquire);
        let cached = {
            let guard = self.state.type_uses_merged.lock();
            guard
                .as_ref()
                .filter(|(cached_revision, _)| *cached_revision == revision)
                .map(|(_, merged)| Arc::clone(merged))
        };
        if let Some(merged) = cached {
            return merged;
        }
        let mut merged = UsedInstances::default();
        for uses in self.state.type_uses.read().values() {
            merged.merge_from(uses);
        }
        let merged = Arc::new(merged);
        *self.state.type_uses_merged.lock() = Some((revision, Arc::clone(&merged)));
        merged
    }

    pub(crate) fn unused_instance_errors(
        &self,
        uri: &str,
        uses: UsedInstances,
        ruleset: &RuleSet,
        game: Option<cwtools_game::constants::Game>,
        type_index: &cwtools_info::TypeIndex,
    ) -> Vec<ValidationError> {
        let changed = self.refresh_type_uses(uri, uses);
        if !changed.is_empty() {
            self.state
                .pending_changed_names
                .lock()
                .extend(name_tokens(&changed));
        }
        if !self
            .state
            .index_ready
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Vec::new();
        }
        let merged = self.merged_type_uses();
        let instances = type_index.instances_in_file(uri);
        check_unused_instances(ruleset, game, &instances, &merged, &uri.into())
    }

    pub(crate) async fn publish_filtered(
        &self,
        uri: tower_lsp::lsp_types::Url,
        diagnostics: Vec<Diagnostic>,
        version: Option<i32>,
        source_hash: Option<u64>,
    ) {
        self.publish_filtered_with_closed_state(uri, diagnostics, version, source_hash, false)
            .await;
    }

    pub(crate) async fn publish_if_closed(
        &self,
        uri: tower_lsp::lsp_types::Url,
        diagnostics: Vec<Diagnostic>,
        source_hash: Option<u64>,
    ) {
        self.publish_filtered_with_closed_state(uri, diagnostics, None, source_hash, true)
            .await;
    }

    async fn publish_filtered_with_closed_state(
        &self,
        uri: tower_lsp::lsp_types::Url,
        mut diagnostics: Vec<Diagnostic>,
        version: Option<i32>,
        source_hash: Option<u64>,
        require_closed: bool,
    ) {
        let prepared = self
            .prepare_baseline(&uri, &diagnostics, version, source_hash)
            .await;
        let _publication = self.state.diagnostic_publication_lock.lock().await;
        if self.is_shutting_down() {
            return;
        }
        {
            let docs = self.state.documents.lock();
            if require_closed && docs.contains_key(uri.as_str()) {
                return;
            }
            if let Some(version) = version {
                let Some(document) = docs.get(uri.as_str()) else {
                    return;
                };
                let Some(source_hash) = source_hash else {
                    return;
                };
                if document.version != version
                    || docs.content_hash(uri.as_str()) != Some(source_hash)
                {
                    return;
                }
            }
        }
        let codes = self.state.config.read().ignored_error_codes.clone();
        let Some(count) = self.state.baseline.lock().filter(
            uri.as_str(),
            &mut diagnostics,
            prepared,
            &codes,
            true,
        ) else {
            return;
        };
        let entries: Vec<(String, cwtools_parser::fix::SpanEdit)> = diagnostics
            .iter()
            .flat_map(crate::code_action::fixable_span_edits)
            .collect();
        {
            let mut store = self.state.fixable_edits.lock();
            if entries.is_empty() || source_hash.is_none() {
                store.remove(uri.as_str());
            } else {
                store.insert(
                    uri.as_str().to_string(),
                    crate::FixableEdits {
                        entries,
                        version,
                        content_hash: source_hash,
                    },
                );
            }
        }
        #[cfg(test)]
        diagnostic_publish_test_hook::wait(self).await;
        self.client
            .publish_diagnostics(uri, diagnostics, version)
            .await;
        if let Some(count) = count {
            self.client
                .send_notification::<crate::baseline_runtime::StatusNotification>(
                    serde_json::json!({"suppressed": count}),
                )
                .await;
        }
    }

    pub(crate) async fn publish_gated(
        &self,
        uri: tower_lsp::lsp_types::Url,
        diagnostics: Vec<Diagnostic>,
        version: Option<i32>,
        source_hash: Option<u64>,
    ) {
        let ready = self
            .state
            .index_ready
            .load(std::sync::atomic::Ordering::Relaxed);
        let diags = if ready { diagnostics } else { Vec::new() };
        self.publish_filtered(uri, diags, version, source_hash)
            .await;
    }

    pub(crate) async fn publish_gated_if_closed(
        &self,
        uri: tower_lsp::lsp_types::Url,
        diagnostics: Vec<Diagnostic>,
        source_hash: Option<u64>,
    ) {
        let ready = self
            .state
            .index_ready
            .load(std::sync::atomic::Ordering::Relaxed);
        let diags = if ready { diagnostics } else { Vec::new() };
        self.publish_if_closed(uri, diags, source_hash).await;
    }

    #[tracing::instrument(skip_all, fields(uri = %uri, version = expected_version))]
    pub(crate) async fn debounced_validate(
        &self,
        uri: String,
        expected_version: i32,
        generation: u64,
        trigger: crate::ValidateTrigger,
        cancel: &CancelFlag,
    ) {
        let Some(_permit) = self.validation_permit().await else {
            return;
        };
        let text = {
            let docs = self.state.documents.lock();
            match docs.get(&uri) {
                Some(d) if d.version == expected_version => d.text.clone(),
                _ => return,
            }
        };

        let (exports_before, references_before) = {
            let info = self.state.info_service.read();
            (
                info.export_fingerprint(&uri),
                info.reference_fingerprint(&uri),
            )
        };

        let (diagnostics, parsed) = match self
            .parse_and_validate_cancellable(&uri, &text, trigger, Some(expected_version), cancel)
            .await
        {
            Some(outcome) => outcome,
            None => {
                // Superseded or closed: the newer edit's debounce validates instead (#1196).
                tracing::debug!(%uri, "debounced validation cancelled before completion");
                return;
            }
        };
        #[cfg(test)]
        tokio::task::block_in_place(|| {
            self.hold(crate::state::HoldPoint::ValidateBeforeAcceptance)
        });
        let (parsed, open_use_sites, tracked_uses, covered_export_revision) = match parsed {
            Some(script) => (
                Some(script.ast),
                script.use_sites,
                script.tracked_uses,
                script.covered_export_revision,
            ),
            None => (None, Vec::new(), None, None),
        };
        let tokens = parsed
            .as_ref()
            .map(|ast| collect_doc_tokens(ast, &self.state.string_table));
        let mut first_accepted_ast = false;
        {
            // Keep the documented lock order, and commit tokens only after accepting
            // the same document version. A superseded validation must not replace
            // the current version's token set.
            let mut doc_tokens = self.state.doc_tokens.write();
            let mut docs = self.state.documents.lock();
            if !docs.mark_validated(&uri, expected_version, &text) {
                return;
            }
            if let Some(tokens) = tokens {
                doc_tokens.insert(uri.clone(), tokens);
            } else {
                doc_tokens.remove(&uri);
            }
            if let Some(used) = tracked_uses {
                let changed = self.refresh_type_uses(&uri, used);
                self.state
                    .pending_changed_names
                    .lock()
                    .extend(name_tokens(&changed));
            }
            if let Some(ast) = parsed {
                let had_no_ast = docs
                    .get(&uri)
                    .is_some_and(|document| document.ast.is_none());
                let accepted =
                    docs.set_ast_with_use_sites(&uri, expected_version, ast, open_use_sites);
                first_accepted_ast = had_no_ast && accepted;
            }
        }
        let still_open = self.state.documents.lock().contains_key(&uri);
        if still_open && let Ok(uri_obj) = Url::parse(&uri) {
            self.publish_gated(
                uri_obj,
                diagnostics,
                Some(expected_version),
                Some(cwtools_cache::workspace::content_hash(&text)),
            )
            .await;
        }

        let (exports_after, references_after) = {
            let info = self.state.info_service.read();
            (
                info.export_fingerprint(&uri),
                info.reference_fingerprint(&uri),
            )
        };
        let exports_changed = exports_before != exports_after;
        let code_lenses_changed = code_lens_refresh_needed(
            first_accepted_ast,
            exports_changed,
            references_before,
            references_after,
        );
        let changed_names: NameTokens = self.state.pending_changed_names.lock().drain().collect();
        if !changed_names.is_empty() {
            // The next keystroke aborts this task at an await inside the sweep.
            // The drained names then exist only in this future, so the guard
            // puts them back for the validation that replaces it.
            let mut requeue = RequeueChangedNames {
                queue: &self.state.pending_changed_names,
                names: &changed_names,
                armed: true,
            };
            self.revalidate_open_dependents(&uri, generation, Some(&changed_names))
                .await;
            requeue.armed = false;
        } else {
            tracing::debug!(uri = %uri, "exports unchanged; skipping dependent sweep");
        }
        self.sweep_pending_exports_for(
            generation,
            covered_export_revision.map(|revision| (uri.as_str(), revision)),
        )
        .await;
        if code_lenses_changed {
            self.request_code_lens_refresh().await;
        } else {
            tracing::debug!(uri = %uri, "CodeLens exports and references unchanged; skipping refresh");
        }
    }

    /// Keep pending export changes durable across cancellation and concurrent sweeps.
    pub(crate) async fn sweep_pending_exports(&self, generation: u64) {
        self.sweep_pending_exports_for(generation, None).await;
    }

    async fn sweep_pending_exports_for(&self, generation: u64, covered: Option<(&str, u64)>) {
        use std::sync::atomic::Ordering;
        loop {
            let (revision, full, names) = {
                let pending = self.state.pending_export_sweep.lock();
                if !pending.pending {
                    return;
                }
                (pending.revision, pending.full, pending.names.clone())
            };
            #[cfg(test)]
            tokio::task::block_in_place(|| self.hold(crate::state::HoldPoint::ExportSweepSnapshot));
            // Exclude only a document validated against this exact index revision.
            let exclude = covered
                .filter(|(_, covered_revision)| *covered_revision == revision)
                .map_or("", |(uri, _)| uri);
            let complete = self
                .revalidate_open_dependents(exclude, generation, (!full).then_some(&names))
                .await;
            if complete && self.state.edit_generation.load(Ordering::Acquire) == generation {
                // A cancelled indexing pass may have changed exported CodeLens data too.
                self.request_code_lens_refresh().await;
                let mut pending = self.state.pending_export_sweep.lock();
                if pending.revision == revision
                    && self.state.edit_generation.load(Ordering::Acquire) == generation
                {
                    pending.pending = false;
                    pending.full = false;
                    pending.names.clear();
                    return;
                }
            } else {
                return;
            }
        }
    }

    pub(crate) async fn revalidate_open_dependents(
        &self,
        changed_uri: &str,
        generation: u64,
        changed_names: Option<&NameTokens>,
    ) -> bool {
        use std::sync::atomic::Ordering;

        let mut stale_uris = Vec::new();
        let mut others: Vec<(String, i32, Arc<ParsedFile>, Arc<str>)> = {
            let tokens = self.state.doc_tokens.read();
            let docs = self.state.documents.lock();
            docs.iter()
                .filter(|(u, _)| u.as_str() != changed_uri)
                .filter(|(u, d)| {
                    if d.ast_version != Some(d.version) {
                        stale_uris.push(u.to_string());
                        false
                    } else {
                        true
                    }
                })
                .filter(|(u, _)| match changed_names {
                    None => true,
                    Some(ids) => match tokens.get(u.as_str()) {
                        None => true,
                        Some(doc_set) => ids.iter().any(|id| doc_set.contains(id)),
                    },
                })
                .filter_map(|(u, d)| {
                    d.ast
                        .clone()
                        .map(|ast| (u.clone(), d.version, ast, d.text.clone()))
                })
                .collect()
        };
        #[cfg(test)]
        self.hold_from_async(crate::state::HoldPoint::DependentSnapshot);
        let stale_ast = stale_uris.iter().any(|uri| {
            !crate::paths::has_loc_ext(uri)
                && !crate::paths::is_cwt_file(uri)
                && !self.is_ignored_uri(uri)
        });
        others.retain(|(uri, _, _, _)| !self.is_ignored_uri(uri));
        if others.is_empty() {
            return !stale_ast && self.state.edit_generation.load(Ordering::Acquire) == generation;
        }
        tracing::debug!(
            count = others.len(),
            generation,
            "revalidate_open_dependents"
        );
        let (game, encoding) = {
            let cfg = self.state.config.read();
            (cfg.game(), cfg.position_encoding.clone())
        };
        let validated: Vec<(String, i32, Vec<Diagnostic>, u64)> =
            tokio::task::block_in_place(|| {
                let (ruleset, modifier_keys, registry) = {
                    let rules = self.state.rules.read();
                    (
                        rules.ruleset.clone(),
                        rules.modifier_keys.clone(),
                        rules.scope_registry.clone(),
                    )
                };
                let mut out = Vec::with_capacity(others.len());
                for (uri, snapshot_version, ast, text) in others {
                    if self.state.edit_generation.load(Ordering::Relaxed) != generation {
                        tracing::debug!(generation, "revalidate_open_dependents superseded");
                        if let Some(names) = changed_names {
                            let mut pending = self.state.pending_changed_names.lock();
                            pending.extend(names.iter().copied());
                        }
                        break;
                    }
                    let lines = DocLines::new(&text, encoding.clone());
                    let (mut diagnostics, used) = match ruleset.as_ref() {
                        Some(ruleset) => self.validate_parsed_prebuilt(
                            &uri,
                            &ast,
                            &modifier_keys,
                            ruleset,
                            game,
                            registry.as_ref(),
                            &lines,
                            false,
                        ),
                        None => (parse_errors_to_diagnostics(&ast.errors, &lines), None),
                    };
                    if let Some(used) = used {
                        let docs = self.state.documents.lock();
                        if self.state.edit_generation.load(Ordering::Acquire) == generation
                            && docs.get(&uri).is_some_and(|doc| {
                                doc.version == snapshot_version && Arc::ptr_eq(&doc.text, &text)
                            })
                        {
                            let changed = self.refresh_type_uses(&uri, used);
                            if !changed.is_empty() {
                                let mut pending = self.state.pending_export_sweep.lock();
                                pending.revision = pending.revision.wrapping_add(1);
                                pending.pending = true;
                                pending.names.extend(name_tokens(&changed));
                            }
                        }
                    }
                    let inline_ignored =
                        cwtools_validation::inline_ignore::extract_inline_ignored_codes(&text);
                    drop_inline_suppressed(&mut diagnostics, &inline_ignored);
                    truncate_diagnostics(&mut diagnostics, &lines);
                    out.push((
                        uri,
                        snapshot_version,
                        diagnostics,
                        cwtools_cache::workspace::content_hash(&text),
                    ));
                }
                out
            });
        let to_publish: Vec<(String, i32, Vec<Diagnostic>, u64)> = validated
            .into_iter()
            .filter(|(uri, snapshot_version, _, _)| {
                let docs = self.state.documents.lock();
                docs.get(uri.as_str())
                    .map(|d| d.version == *snapshot_version)
                    .unwrap_or(false)
            })
            .collect();
        for (uri, snapshot_version, diagnostics, source_hash) in to_publish {
            if let Ok(uri_obj) = Url::parse(&uri) {
                self.publish_filtered(
                    uri_obj,
                    diagnostics,
                    Some(snapshot_version),
                    Some(source_hash),
                )
                .await;
            }
        }
        !stale_ast && self.state.edit_generation.load(Ordering::Acquire) == generation
    }

    /// Flatten both loc overlays into one set of lowercased keys for the CW100/CW122 checks, so
    /// a key just typed or saved resolves without a full rescan (#36). Cached by
    /// `loc_overlay_revision` and shared by `Arc`, since this ran per validated file (#87).
    pub(crate) fn loc_overlay_keys(&self) -> Arc<HashSet<String>> {
        let revision = self
            .state
            .loc_overlay_revision
            .load(std::sync::atomic::Ordering::Acquire);
        let cached = {
            let guard = self.state.loc_overlay_keys_cache.lock();
            guard
                .as_ref()
                .filter(|(cached_revision, _)| *cached_revision == revision)
                .map(|(_, keys)| Arc::clone(keys))
        };
        if let Some(keys) = cached {
            return keys;
        }
        let mut keys = HashSet::new();
        for set in self.state.loc_live_overlay.read().values() {
            keys.extend(set.iter().cloned());
        }
        for set in self.state.loc_watched_overlay.read().values() {
            keys.extend(set.iter().cloned());
        }
        let keys = Arc::new(keys);
        *self.state.loc_overlay_keys_cache.lock() = Some((revision, Arc::clone(&keys)));
        keys
    }

    /// The hover loc text a file contributes, built apart from `install_loc_text` so the
    /// per-entry work runs before the document lock (#53).
    fn loc_text_entries(&self, files: &[cwtools_localization::LocFile]) -> Vec<LocTextEntry> {
        let hover_all = self
            .state
            .hover_show_all_languages
            .load(std::sync::atomic::Ordering::Relaxed);
        let loc_languages = self.state.config.read().loc_languages.clone();
        let primary_lang = loc_languages
            .as_deref()
            .and_then(|l| l.first().copied())
            .unwrap_or(cwtools_localization::Lang::English);

        let loc_index = self.state.loc_index.read();
        let mut entries = Vec::new();
        for file in files {
            let lang = file.lang.unwrap_or(cwtools_localization::Lang::English);
            let lang_included = hover_all || lang == primary_lang;
            if !lang_included {
                continue;
            }
            for entry in &file.entries {
                let display = crate::paths::loc_display_text(&entry.desc);
                if !display.is_empty() {
                    let key = loc_index
                        .as_deref()
                        .and_then(|index| index.key(&entry.key))
                        .unwrap_or_else(|| Arc::from(entry.key.to_lowercase()));
                    entries.push((key, lang, display.to_string()));
                }
            }
        }
        entries
    }

    /// Update the hover loc text from a single loc file without a full rescan (#53). Replaces
    /// what `uri` contributed before, so a key edited away loses its text at once and another
    /// file's translation of the same key stays (#476).
    fn install_loc_text(&self, uri: &str, entries: Vec<LocTextEntry>) {
        let mut loc_text = self.state.loc_text.write();
        loc_text.remove_file(uri);
        for (key, lang, text) in entries {
            loc_text.insert(key, uri, lang, text);
        }
    }

    /// Where a file defines its keys, built apart from `install_loc_locations` so the
    /// per-entry work runs before the document lock. A language the scan does not parse is
    /// skipped here, so a watched file in it does not become a target the next scan takes
    /// away again.
    fn loc_location_entries(&self, files: &[cwtools_localization::LocFile]) -> Vec<LocSite> {
        let hover_all = self
            .state
            .hover_show_all_languages
            .load(std::sync::atomic::Ordering::Relaxed);
        let loc_languages = self.state.config.read().loc_languages.clone();
        let primary_lang = loc_languages
            .as_deref()
            .and_then(|l| l.first().copied())
            .unwrap_or(cwtools_localization::Lang::English);
        // The scan's `LocService` filter: every language when hovers show
        // them all, else only the configured ones (a file with no language
        // header is kept either way).
        let parsed_languages = if hover_all {
            None
        } else {
            loc_languages.as_deref()
        };
        let loc_index = self.state.loc_index.read();
        let mut sites = Vec::new();
        for file in files {
            if let Some(langs) = parsed_languages
                && let Some(lang) = file.lang
                && !langs.contains(&lang)
            {
                continue;
            }
            let lang = file.lang.unwrap_or(cwtools_localization::Lang::English);
            sites.extend(file.entries.iter().map(|entry| {
                let key = loc_index
                    .as_deref()
                    .and_then(|index| index.key(&entry.key))
                    .unwrap_or_else(|| Arc::from(entry.key.to_lowercase()));
                (
                    key,
                    (entry.position.line.saturating_sub(1)) as u32,
                    lang == primary_lang,
                )
            }));
        }
        sites
    }

    /// Re-records where `uri` defines its keys, from a parse of its on-disk
    /// text, so find-references keeps answering closed files from the index
    /// between workspace scans (#474). Open buffers are not recorded here:
    /// the request reads them fresh, so the sweep is not paid per keystroke.
    fn install_loc_locations(&self, uri: &str, sites: Vec<LocSite>) {
        let uri: Arc<str> = Arc::from(uri);
        let mut locations = self.state.loc_locations.write();
        locations.remove_file(&uri);
        for (key, line0, primary_lang) in sites {
            locations.insert(key, &uri, line0, primary_lang);
        }
    }

    fn loc_ref_names(&self) -> Arc<HashSet<String>> {
        let revision = self
            .state
            .info_revision
            .load(std::sync::atomic::Ordering::Acquire);
        let cached = {
            let guard = self.state.loc_ref_names_cache.lock();
            guard
                .as_ref()
                .filter(|(cached_revision, _)| *cached_revision == revision)
                .map(|(_, names)| Arc::clone(names))
        };
        if let Some(names) = cached {
            return names;
        }
        let extra = {
            let modifier_keys = self.state.rules.read().modifier_keys.clone();
            let info = self.state.info_service.read();
            Arc::new(loc_extra_valid_refs(&modifier_keys, &info.type_index))
        };
        *self.state.loc_ref_names_cache.lock() = Some((revision, Arc::clone(&extra)));
        extra
    }

    fn validate_loc_parsed(
        &self,
        path: &str,
        files: &[cwtools_localization::LocFile],
        lines: &DocLines,
        additional_loc_keys: &HashSet<String>,
        extra: &HashSet<String>,
    ) -> Vec<Diagnostic> {
        let loc_guard = self.state.loc_index.read();
        let empty_union = cwtools_localization::LocKeySet::default();
        let union: &cwtools_localization::LocKeySet = loc_guard
            .as_deref()
            .map(|idx| idx.union())
            .unwrap_or(&empty_union);
        cwtools_localization::pipeline::validate_parsed_loc_files_with_additional_keys(
            files,
            path,
            union,
            additional_loc_keys,
            extra,
        )
        .iter()
        .map(|d| validation_error_to_diagnostic(&loc_diag_to_validation_error(d), lines))
        .collect()
    }

    async fn revalidate_other_open_loc_files(
        &self,
        except_uri: &str,
        changed_keys: &HashSet<String>,
        additional_loc_keys: &HashSet<String>,
        extra: &HashSet<String>,
    ) {
        let mut targets: Vec<OpenLocTarget> = {
            let docs = self.state.documents.lock();
            docs.iter()
                .filter(|(uri, _)| uri.as_str() != except_uri && crate::paths::is_loc_file(uri))
                .filter(|(_, document)| {
                    loc_cache_needs_revalidation(
                        document.loc_cache.as_deref(),
                        document.version,
                        changed_keys,
                    )
                })
                .map(|(uri, document)| OpenLocTarget {
                    uri: uri.clone(),
                    version: document.version,
                    text: Arc::clone(&document.text),
                    cache: document
                        .loc_cache
                        .clone()
                        .filter(|cache| cache.version == document.version),
                })
                .collect()
        };
        targets.retain(|target| !self.is_ignored_uri(&target.uri));
        let encoding = self.state.config.read().position_encoding.clone();
        for target in targets {
            let path = uri_to_path_str(&target.uri);
            let cache = match target.cache {
                Some(cache) => cache,
                None => {
                    let (cache, cacheable) = match try_parse_loc_buffer(&target.text, &path) {
                        Ok(files) => (loc_cache(target.version, target.text.len(), files), true),
                        Err(_) => (
                            loc_cache(target.version, target.text.len(), Vec::new()),
                            false,
                        ),
                    };
                    if cacheable {
                        let source_hash = cwtools_cache::workspace::content_hash(&target.text);
                        match self.state.documents.lock().set_loc_cache(
                            &target.uri,
                            target.version,
                            source_hash,
                            Arc::clone(&cache),
                        ) {
                            Ok(true) => {}
                            Ok(false) => continue,
                            Err(rejection) => {
                                tracing::debug!(
                                    uri = %target.uri,
                                    reason = rejection.reason(),
                                    "localisation cache not retained"
                                );
                            }
                        }
                    }
                    cache
                }
            };
            let lines = DocLines::new(&target.text, encoding.clone());
            let inline_ignored =
                cwtools_validation::inline_ignore::extract_inline_ignored_codes(&target.text);
            let mut diagnostics =
                self.validate_loc_parsed(&path, &cache.files, &lines, additional_loc_keys, extra);
            drop_inline_suppressed(&mut diagnostics, &inline_ignored);
            truncate_diagnostics(&mut diagnostics, &lines);
            #[cfg(test)]
            loc_sweep_test_hook::run(self, &target.uri);
            let still_current = self
                .state
                .documents
                .lock()
                .get(&target.uri)
                .is_some_and(|document| document.version == target.version);
            if still_current && let Ok(obj) = Url::parse(&target.uri) {
                self.publish_gated(
                    obj,
                    diagnostics,
                    Some(target.version),
                    Some(cwtools_cache::workspace::content_hash(&target.text)),
                )
                .await;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn record_watched_loc_keys(
        &self,
        uri: &str,
        path: &str,
        text: &str,
    ) -> HashSet<String> {
        let keys = loc_keys_of(text, path);
        match loc_key_update(&self.state.loc_watched_overlay, uri, keys) {
            Some(LocKeyUpdate { keys, changed }) => {
                self.loc_watched_overlay_mut().insert(uri.to_string(), keys);
                changed
            }
            None => HashSet::new(),
        }
    }

    /// The cross-file refresh an open loc edit runs per file, done ONCE for a whole watched
    /// batch whose loc key sets changed (#90). `changed_keys` is the batch-wide union of
    /// additions and removals.
    pub(crate) async fn refresh_after_watched_loc_changes(&self, changed_keys: &HashSet<String>) {
        let additional_loc_keys = self.loc_overlay_keys();
        let extra = self.loc_ref_names();
        self.revalidate_other_open_loc_files("", changed_keys, &additional_loc_keys, &extra)
            .await;
        let generation = self
            .state
            .edit_generation
            .load(std::sync::atomic::Ordering::Relaxed);
        let scope: NameTokens = {
            let rules_guard = self.state.rules.read();
            name_tokens(loc_change_candidate_names(
                rules_guard.ruleset.as_deref(),
                changed_keys,
            ))
            .collect()
        };
        self.revalidate_open_dependents("", generation, Some(&scope))
            .await;
        self.sweep_pending_exports(generation).await;
    }

    pub(crate) async fn parse_and_validate(
        &self,
        uri: &str,
        text: &str,
        trigger: crate::ValidateTrigger,
        parsed_version: Option<i32>,
    ) -> (Vec<Diagnostic>, Option<ValidatedScript>) {
        // No cancel signal: the traversal always reaches the end of its blocks.
        self.parse_and_validate_inner(uri, text, trigger, parsed_version, None, None)
            .await
            .unwrap_or_default()
    }

    /// Debounced keystroke entry point (#1196): `None` means cancelled mid-run,
    /// distinct from a complete run with no diagnostics.
    pub(crate) async fn parse_and_validate_cancellable(
        &self,
        uri: &str,
        text: &str,
        trigger: crate::ValidateTrigger,
        parsed_version: Option<i32>,
        cancel: &CancelFlag,
    ) -> Option<(Vec<Diagnostic>, Option<ValidatedScript>)> {
        let outcome = self
            .parse_and_validate_inner(uri, text, trigger, parsed_version, Some(cancel), None)
            .await?;
        (!cancel.is_cancelled()).then_some(outcome)
    }

    /// Validate a watched localisation file and return its key changes to the
    /// batch, or reject it if an open buffer took ownership while it was read.
    pub(crate) async fn parse_and_validate_watched_loc(
        &self,
        uri: &str,
        text: &str,
    ) -> Option<(Vec<Diagnostic>, HashSet<String>)> {
        let mut changed = HashSet::new();
        let (diagnostics, _) = self
            .parse_and_validate_inner(
                uri,
                text,
                crate::ValidateTrigger::Watched,
                None,
                None,
                Some(&mut changed),
            )
            .await?;
        Some((diagnostics, changed))
    }

    /// The one span for every validation entry point above, so each run is
    /// attributed once with its trigger and how it ended.
    async fn parse_and_validate_inner(
        &self,
        uri: &str,
        text: &str,
        trigger: crate::ValidateTrigger,
        parsed_version: Option<i32>,
        cancel: Option<&CancelFlag>,
        watched_changed: Option<&mut HashSet<String>>,
    ) -> Option<(Vec<Diagnostic>, Option<ValidatedScript>)> {
        let span = tracing::info_span!(
            "parse_and_validate",
            uri = %uri,
            bytes = text.len(),
            trigger = trigger.as_str(),
            outcome = tracing::field::Empty
        );
        let validated = self
            .parse_and_validate_body(uri, text, trigger, parsed_version, cancel, watched_changed)
            .instrument(span.clone())
            .await;
        if span.is_disabled() {
            return validated;
        }
        // `None` without a cancel is a stale version or a watched read an open buffer took over.
        let outcome = match (&validated, cancel.is_some_and(CancelFlag::is_cancelled)) {
            (_, true) => "cancelled",
            (None, false) => "superseded",
            (Some(_), false) => "complete",
        };
        span.record("outcome", outcome);
        validated
    }

    async fn parse_and_validate_body(
        &self,
        uri: &str,
        text: &str,
        trigger: crate::ValidateTrigger,
        parsed_version: Option<i32>,
        cancel: Option<&CancelFlag>,
        watched_changed: Option<&mut HashSet<String>>,
    ) -> Option<(Vec<Diagnostic>, Option<ValidatedScript>)> {
        if self.is_ignored_uri(uri) {
            self.clear_ignored_file_state(uri);
            self.update_doc_tokens(uri, None);
            return Some((Vec::new(), None));
        }
        let mut diagnostics = Vec::new();
        // Per-line text + negotiated encoding, so every squiggle spans the whole statement
        // line and lands on the columns the client reads.
        let lines = DocLines::new(text, self.state.config.read().position_encoding.clone());
        let inline_ignored = cwtools_validation::inline_ignore::extract_inline_ignored_codes(text);

        if crate::paths::is_loc_file(uri) {
            let path = uri_to_path_str(uri);
            // Open docs only: a watched closed file in the live overlay left a stale entry and
            // fired a whole-file first-sight sweep (#90); those use `loc_watched_overlay`.
            // Parsing and linting are sync CPU work, so keep them off the runtime worker (#87).
            let (changed_keys, diagnostics, cache, source_hash) =
                tokio::task::block_in_place(|| {
                    let source_hash = cwtools_cache::workspace::content_hash(text);
                    // One parse of the edited buffer, shared by the key set, the diagnostics and
                    // the hover text below (#87).
                    let parsed_loc = try_parse_loc_buffer(text, &path);
                    let cache_version = parsed_version.filter(|_| parsed_loc.is_ok());
                    let parsed_loc = parsed_loc.unwrap_or_default();
                    // Build every per-entry piece before the document lock, which did_change,
                    // hover and publish share. The locked section below only checks the edit
                    // is still current and installs what was built here.
                    let watched = trigger == crate::ValidateTrigger::Watched;
                    let reads_disk = watched || trigger == crate::ValidateTrigger::DidClose;
                    let key_update = if trigger == crate::ValidateTrigger::DidClose {
                        None
                    } else {
                        let overlay = if watched {
                            &self.state.loc_watched_overlay
                        } else {
                            &self.state.loc_live_overlay
                        };
                        loc_key_update(overlay, uri, loc_keys_from(&parsed_loc))
                    };
                    let text_entries = self.loc_text_entries(&parsed_loc);
                    let sites = reads_disk.then(|| self.loc_location_entries(&parsed_loc));
                    #[cfg(test)]
                    self.hold(crate::state::HoldPoint::LocParsed);
                    // Keep the document locked until all shared localisation state is
                    // installed. A version check without this lock leaves an edit window
                    // between the check and the writes.
                    let docs = self.state.documents.lock();
                    if cancel.is_some_and(CancelFlag::is_cancelled)
                        || (reads_disk && docs.contains_key(uri))
                        || parsed_version.is_some_and(|version| {
                            !docs.get(uri).is_some_and(|doc| doc.version == version)
                                || docs.content_hash(uri) != Some(source_hash)
                        })
                    {
                        return None;
                    }
                    // A disk read is only accepted for a closed file, so `watched` and
                    // `is_open` never both hold here.
                    let is_open = docs.contains_key(uri);
                    let (changed_keys, replaced_keys) = match key_update {
                        Some(LocKeyUpdate { keys, changed }) if watched || is_open => {
                            let mut overlay = if watched {
                                self.loc_watched_overlay_mut()
                            } else {
                                self.loc_live_overlay_mut()
                            };
                            let replaced = overlay.insert(uri.to_string(), keys);
                            (changed, replaced)
                        }
                        _ => (HashSet::new(), None),
                    };
                    self.install_loc_text(uri, text_entries);
                    if let Some(sites) = sites {
                        self.install_loc_locations(uri, sites);
                    }
                    drop(docs);
                    drop(replaced_keys);
                    let additional_loc_keys = self.loc_overlay_keys();
                    let extra = self.loc_ref_names();
                    let diagnostics = self.validate_loc_parsed(
                        &path,
                        &parsed_loc,
                        &lines,
                        &additional_loc_keys,
                        &extra,
                    );
                    let cache =
                        cache_version.map(|version| loc_cache(version, text.len(), parsed_loc));
                    Some((changed_keys, diagnostics, cache, source_hash))
                })?;
            if let Some(cache) = cache
                && let Err(rejection) = self.state.documents.lock().set_loc_cache(
                    uri,
                    cache.version,
                    source_hash,
                    cache,
                )
            {
                tracing::debug!(
                    %uri,
                    reason = rejection.reason(),
                    "localisation cache not retained"
                );
            }
            // A changed key can fix or break CW100/CW122 on open files, so re-validate those
            // without a full rescan (#36), scoped to docs whose tokens mention a changed key.
            if let Some(batch) = watched_changed {
                batch.extend(changed_keys);
            } else if !changed_keys.is_empty() {
                let additional_loc_keys = self.loc_overlay_keys();
                let extra = self.loc_ref_names();
                self.revalidate_other_open_loc_files(
                    uri,
                    &changed_keys,
                    &additional_loc_keys,
                    &extra,
                )
                .await;
                let generation = self
                    .state
                    .edit_generation
                    .load(std::sync::atomic::Ordering::Relaxed);
                let scope: NameTokens = {
                    let rules_guard = self.state.rules.read();
                    name_tokens(loc_change_candidate_names(
                        rules_guard.ruleset.as_deref(),
                        &changed_keys,
                    ))
                    .collect()
                };
                self.revalidate_open_dependents(uri, generation, Some(&scope))
                    .await;
                self.sweep_pending_exports(generation).await;
            }
            let mut diagnostics = diagnostics;
            drop_inline_suppressed(&mut diagnostics, &inline_ignored);
            truncate_diagnostics(&mut diagnostics, &lines);
            return Some((diagnostics, None));
        }

        if crate::paths::has_loc_ext(uri) {
            return Some((diagnostics, None));
        }

        // `.cwt` rule-config files are the schema the engine is built from, not game content.
        // Lint them structurally against the loaded ruleset instead of running the game-script
        // validator, which would flag every rule field as unknown (#43).
        if crate::paths::is_cwt_file(uri) {
            let parsed = parse_string(text, &self.state.string_table);
            let path = std::path::PathBuf::from(uri_to_path_str(uri));
            diagnostics.extend(parsed.errors.iter().map(|e| {
                rule_parse_error_to_diagnostic(&RuleParseError::syntax(&path, e), &lines)
            }));
            let rules_guard = self.state.rules.read();
            if let Some(ruleset) = rules_guard.ruleset.as_ref() {
                let files = [(path, parsed)];
                for err in cwtools_rules::config_validation::validate_ruleset_references(
                    &files,
                    ruleset,
                    &self.state.string_table,
                ) {
                    diagnostics.push(rule_parse_error_to_diagnostic(&err, &lines));
                }
            }
            drop_inline_suppressed(&mut diagnostics, &inline_ignored);
            truncate_diagnostics(&mut diagnostics, &lines);
            return Some((diagnostics, None));
        }

        tracing::debug!(%uri, "[validate] parsing");

        // block_in_place: everything from here down is sync CPU work (parse, index, validate)
        // with no await in it. Without the fence a 1 MB script holds a tokio worker for the
        // whole validate, while the scan paths that do the same work already fence theirs (#87).
        tokio::task::block_in_place(|| {
            // Mid-edit text: intern its novel strings into a reclaimable region so
            // half-typed identifiers do not accumulate in the base table (#475).
            //
            // One parse per document version: a request that arrived before this
            // validation already parsed this text, and one that arrives during it
            // takes this parse instead of making its own.
            let memoized =
                parsed_version.and_then(|version| self.memoized_parse(uri, version, text));
            let (parsed_ast, table) = match memoized {
                Some(ast) => {
                    let table = self.table_for(&ast);
                    (ast, table)
                }
                None => {
                    let table = self.state.string_table.with_overlay();
                    let ast = Arc::new(parse_string(text, &table));
                    if let Some(version) = parsed_version {
                        self.memoize_parse(uri, version, text, &ast);
                    }
                    (ast, table)
                }
            };
            let parsed: &ParsedFile = &parsed_ast;
            diagnostics.extend(parse_errors_to_diagnostics(&parsed.errors, &lines));

            let use_sites = self.index_parsed_file_checked(
                uri,
                parsed,
                parsed_version,
                parsed_version.map(|_| cwtools_cache::workspace::content_hash(text)),
            );

            // Keep the inline-script registry current: re-register a `common/inline_scripts`
            // body under its call name so the NEXT validate of any caller sees the new
            // content. Queued for the dependent sweep so open callers see it on THIS pass (#259).
            let inline_change = self.refresh_inline_script_checked(uri, text, parsed_version);
            if let Some(name) = inline_change {
                if cancel.is_some() {
                    let mut pending = self.state.pending_export_sweep.lock();
                    pending.revision = pending.revision.wrapping_add(1);
                    pending.pending = true;
                    pending.full = true;
                } else {
                    self.state
                        .pending_changed_names
                        .lock()
                        .insert(name_token_hash(&name));
                }
            }

            // Validation. Lock order: rules -> info_service -> loc_index -> inline_scripts.
            let mut tracked_uses = None;
            let mut covered_export_revision = None;
            let (errors, log_msg) = {
                let game = self.state.config.read().game();
                // Live overlay of unsaved loc keys in open `.yml` files, so a key just added
                // there resolves in this file's loc checks (CW100/CW122) without a full rescan
                // (#36). Computed before the other guards (independent lock).
                let overlay = self.loc_overlay_keys();
                let rules_guard = self.state.rules.read();
                if let Some(ruleset) = rules_guard.ruleset.as_ref() {
                    let start = std::time::Instant::now();
                    let info_guard = self.state.info_service.read();
                    let type_index = &info_guard.type_index;
                    let loc_guard = self.state.loc_index.read();
                    let inline_guard = self.state.inline_scripts.read();
                    let (scope_checks, var_checks) = {
                        let cfg = self.state.config.read();
                        (cfg.scope_checks, cfg.var_checks)
                    };
                    let prepared = make_prepared(
                        ruleset,
                        &table,
                        game,
                        type_index,
                        &rules_guard.modifier_keys,
                        loc_guard.as_deref(),
                        Some(&overlay),
                        Some(&inline_guard),
                        rules_guard.scope_registry.as_ref(),
                        scope_checks,
                        var_checks,
                    );
                    #[cfg(test)]
                    self.hold(crate::state::HoldPoint::ValidatePrepared);
                    let track = needs_use_tracking(ruleset, game);
                    let run = if track {
                        match cancel {
                            Some(flag) => validate_prepared_tracking_uses_cancellable(
                                parsed, uri, &prepared, flag,
                            )
                            .map(|(errs, used)| (errs, Some(used))),
                            None => {
                                let (errs, used) =
                                    validate_prepared_tracking_uses(parsed, uri, &prepared);
                                Some((errs, Some(used)))
                            }
                        }
                    } else {
                        match cancel {
                            Some(flag) => {
                                validate_prepared_cancellable(parsed, uri, &prepared, flag)
                                    .map(|errs| (errs, None))
                            }
                            None => Some((validate_prepared(parsed, uri, &prepared), None)),
                        }
                    };
                    let Some((mut errs, used)) = run else {
                        // Partial errors and tracked uses die here (#1196).
                        return None;
                    };
                    if let Some(used) = used {
                        if cancel.is_some() {
                            errs.extend(self.preview_unused_instance_errors(
                                uri, &used, ruleset, game, type_index,
                            ));
                            tracked_uses = Some(used);
                        } else {
                            errs.extend(
                                self.unused_instance_errors(uri, used, ruleset, game, type_index),
                            );
                        }
                    }
                    append_missing_loc_errors(uri, &prepared, &mut errs);
                    // Use tracking can change independently of the export revision.
                    // Revisit tracked documents rather than excluding a stale CW239 result.
                    if !track {
                        covered_export_revision =
                            Some(self.state.pending_export_sweep.lock().revision);
                    }
                    drop(loc_guard);
                    drop(info_guard);
                    let elapsed = start.elapsed();
                    let total = truncate_validation_errors(&mut errs, uri);
                    let msg = format!(
                        "[validate] ({}) {} errors in {:?} ({} types, {} enums, {} aliases)",
                        trigger.as_str(),
                        total,
                        elapsed,
                        ruleset.types.len(),
                        ruleset.enums.len(),
                        ruleset.aliases.len()
                    );
                    (errs, Some(msg))
                } else {
                    (Vec::new(), None)
                }
            };

            if let Some(msg) = log_msg {
                tracing::info!(target: "cwtools::profile", "{}", msg);
            }

            for err in &errors {
                diagnostics.push(validation_error_to_diagnostic(err, &lines));
            }
            drop_inline_suppressed(&mut diagnostics, &inline_ignored);
            Some((
                diagnostics,
                Some(ValidatedScript {
                    ast: parsed_ast,
                    use_sites,
                    tracked_uses,
                    covered_export_revision,
                }),
            ))
        })
    }
}

/// `index_parsed_file` bumps `info_revision` only when the file's export fingerprint moved
/// (#289). These pin both halves: other edits keep the derived caches, export changes drop them.
#[cfg(test)]
mod info_revision_tests {
    use super::*;
    use crate::testing::{CapturedSpan, SpanLog, test_backend};
    use crate::{Backend, CompletionCacheEntry};
    use cwtools_rules::rules_types::{PathOptions, TypeDefinition};
    use std::sync::atomic::Ordering;

    /// Workspace URI for the fixtures. Drive-lettered on Windows so the derived
    /// path is absolute there too (see the `abs()` helpers elsewhere).
    const WORKSPACE_URI: &str = if cfg!(windows) {
        "file:///C:/ws"
    } else {
        "file:///ws"
    };

    fn ideas_uri() -> String {
        format!("{WORKSPACE_URI}/common/ideas/00_ideas.txt")
    }

    fn idea_backend() -> Backend {
        let backend = test_backend();
        let state = &backend.state;
        state.config.write().workspace_prefix =
            Some(crate::paths::workspace_prefix_of(WORKSPACE_URI));
        let mut ruleset = RuleSet::new();
        ruleset.types.push(TypeDefinition {
            name: "idea".to_string(),
            name_field: None,
            path_options: PathOptions {
                paths: vec!["common/ideas".to_string()],
                ..Default::default()
            },
            subtypes: Vec::new(),
            type_key_filter: None,
            skip_root_key: Vec::new(),
            starts_with: None,
            type_per_file: false,
            key_prefix: None,
            warning_only: false,
            unique: false,
            should_be_referenced: false,
            localisation: Vec::new(),
            graph_related_types: Vec::new(),
            modifiers: Vec::new(),
        });
        ruleset.reindex();
        state.rules.write().ruleset = Some(Arc::new(ruleset));
        backend
    }

    fn index(backend: &Backend, uri: &str, text: &str) {
        let parsed = parse_string(text, &backend.state.string_table);
        backend.index_parsed_file(uri, &parsed, None);
    }

    fn revision(backend: &Backend) -> u64 {
        backend.state.info_revision.load(Ordering::Relaxed)
    }

    fn seed_fallback_cache(backend: &Backend) {
        *backend.state.fallback_cache.lock() = Some(CompletionCacheEntry {
            revision: revision(backend),
            items: vec![CompletionItem {
                label: "seeded".to_string(),
                ..Default::default()
            }],
        });
    }

    fn fallback_cache_hits(backend: &Backend) -> bool {
        let current = revision(backend);
        backend
            .state
            .fallback_cache
            .lock()
            .as_ref()
            .is_some_and(|entry| entry.revision == current && !entry.items.is_empty())
    }

    fn open_loc_doc(backend: &Backend, uri: &str, text: &str) {
        backend
            .state
            .documents
            .lock()
            .open(
                uri.to_string(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(text),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
    }

    /// One debounce tick: re-parse the buffer and install the AST, as
    /// `debounced_validate` does.
    async fn type_one_edit(backend: &Backend, uri: &str, version: i32, text: &str) {
        backend
            .state
            .documents
            .lock()
            .change(uri, version, Arc::from(text))
            .unwrap();
        let (_, parsed) = backend
            .parse_and_validate(uri, text, crate::ValidateTrigger::DidChange, Some(version))
            .await;
        if let Some(parsed) = parsed {
            let ast = parsed.ast;
            backend.update_doc_tokens(uri, Some(&ast));
            backend.state.documents.lock().set_ast(uri, version, ast);
        }
    }

    /// #475: every prefix of a half-typed identifier used to be interned into the
    /// process-lifetime table, two slots at a time, and never released.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_typing_burst_does_not_grow_the_string_table() {
        let backend = idea_backend();
        let uri = ideas_uri();
        let typed = "idea_a = { cost = 100 modifier = { research_speed_factor = 0.1 } }";
        let seed = "idea_a = { }";

        open_loc_doc(&backend, &uri, seed);
        let (_, parsed) = backend
            .parse_and_validate(&uri, seed, crate::ValidateTrigger::DidOpen, Some(1))
            .await;
        if let Some(parsed) = parsed {
            backend.state.documents.lock().set_ast(&uri, 1, parsed.ast);
        }

        let before = backend.state.string_table.stats().entries;

        for (i, end) in (seed.len()..=typed.len()).enumerate() {
            type_one_edit(&backend, &uri, i as i32 + 2, &typed[..end]).await;
        }

        assert_eq!(
            backend.state.string_table.stats().entries,
            before,
            "mid-edit tokens must not reach the base table"
        );
        // The live document still owns exactly one region.
        assert_eq!(backend.state.string_table.stats().overlay_regions, 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn closing_a_document_releases_its_overlay_region() {
        let backend = idea_backend();
        let uri = ideas_uri();
        open_loc_doc(&backend, &uri, "idea_a = { }");
        type_one_edit(&backend, &uri, 2, "idea_a = { novel_token_xyz = 1 }").await;
        assert_eq!(backend.state.string_table.stats().overlay_regions, 1);

        backend.state.documents.lock().remove(&uri);
        backend.update_doc_tokens(&uri, None);
        // `did_close` drops the memoized parse of the closed document too.
        *backend.state.fresh_ast_cache.lock() = None;
        assert_eq!(
            backend.state.string_table.stats().overlay_regions,
            0,
            "the region must go with the document"
        );
    }

    /// Between an edit and its debounced validation the stored AST belongs to the
    /// previous text. Handlers map positions with the new text, so they must get
    /// the new tree; completion still gets the stored one, tagged stale.
    #[tokio::test(flavor = "multi_thread")]
    async fn ast_for_matches_the_current_text_before_validation_catches_up() {
        let backend = idea_backend();
        let uri = ideas_uri();
        open_loc_doc(&backend, &uri, "idea_a = { }");
        type_one_edit(&backend, &uri, 2, "idea_a = { }").await;
        backend
            .state
            .documents
            .lock()
            .change(&uri, 3, Arc::from("inserted = { }\nidea_a = { }"))
            .unwrap();

        let current = backend.ast_for(&uri).expect("current ast");
        assert_eq!(current.root_children.len(), 2);
        assert!(Arc::ptr_eq(
            &current,
            &backend.ast_for(&uri).expect("memoized ast")
        ));

        let stale = backend.ast_snapshot_for(&uri).expect("stored ast");
        assert!(matches!(stale.source, crate::state::AstSource::StoredStale));
        assert_eq!(stale.ast.root_children.len(), 1);

        // The validation of that version takes the same parse instead of making
        // a second one.
        let (_, validated) = backend
            .parse_and_validate(
                &uri,
                "inserted = { }\nidea_a = { }",
                crate::ValidateTrigger::DidChange,
                Some(3),
            )
            .await;
        assert!(Arc::ptr_eq(&validated.expect("script").ast, &current));
    }

    /// A request snapshots a document, the document closes, and the request's
    /// parse finishes afterwards. Reopening restarts the versions, so the version
    /// alone would match the old tree to the new text.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_parse_that_outlives_its_document_is_not_reused_after_a_reopen() {
        let backend = idea_backend();
        let uri = ideas_uri();
        let old_text = "idea_old = { }";
        let new_text = "idea_new = { }\nidea_other = { }";
        open_loc_doc(&backend, &uri, old_text);
        let old_ast = backend.ast_for(&uri).expect("parse of the first open");
        assert_eq!(old_ast.root_children.len(), 1);

        // `did_close` removes the document and evicts its memoized parse.
        backend.state.documents.lock().remove(&uri);
        *backend.state.fresh_ast_cache.lock() = None;

        // The late store finds no open document and is dropped.
        backend.memoize_parse(&uri, 1, old_text, &old_ast);
        assert!(backend.state.fresh_ast_cache.lock().is_none());

        // Reopened at version 1 with different text: the late store is still
        // refused, and neither a request nor the validation sees the old tree.
        open_loc_doc(&backend, &uri, new_text);
        backend.memoize_parse(&uri, 1, old_text, &old_ast);
        assert!(backend.state.fresh_ast_cache.lock().is_none());
        assert!(backend.memoized_parse(&uri, 1, new_text).is_none());

        // Even an entry planted under the same uri and version is not a match
        // for different text.
        *backend.state.fresh_ast_cache.lock() = Some(crate::state::FreshAst {
            uri: uri.clone(),
            version: 1,
            text: Arc::from(old_text),
            ast: Arc::clone(&old_ast),
        });
        let (_, validated) = backend
            .parse_and_validate(&uri, new_text, crate::ValidateTrigger::DidOpen, Some(1))
            .await;
        let validated = validated.expect("script").ast;
        assert!(!Arc::ptr_eq(&validated, &old_ast));
        assert_eq!(validated.root_children.len(), 2);
        assert_eq!(
            backend.ast_for(&uri).expect("current").root_children.len(),
            2
        );
    }

    /// The hazard that made `ParsedFile` own its guard: a handler can hold an AST
    /// well past the edit that replaced it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_held_ast_still_resolves_after_the_document_moves_on() {
        let backend = idea_backend();
        let uri = ideas_uri();
        open_loc_doc(&backend, &uri, "idea_a = { }");
        type_one_edit(&backend, &uri, 2, "idea_a = { held_token_abc = 1 }").await;

        let held = backend.ast_for(&uri).expect("stored ast");
        for (i, text) in ["idea_a = { b = 2 }", "idea_a = { c = 3 }"]
            .into_iter()
            .enumerate()
        {
            type_one_edit(&backend, &uri, i as i32 + 3, text).await;
        }

        let keys: Vec<String> = held
            .arena
            .leaves
            .iter()
            .filter_map(|leaf| backend.state.string_table.get_string(leaf.key.lower))
            .collect();
        assert!(
            keys.iter().any(|k| k == "held_token_abc"),
            "ids from a held AST must still resolve; got {keys:?}"
        );
    }

    /// `doc_tokens` is keyed by case-folded text, so a name that was novel while
    /// being typed still matches once it is defined elsewhere (#475).
    #[tokio::test(flavor = "multi_thread")]
    async fn doc_tokens_match_a_name_first_seen_mid_edit() {
        let backend = idea_backend();
        let uri = ideas_uri();
        open_loc_doc(&backend, &uri, "idea_a = { }");
        type_one_edit(&backend, &uri, 2, "idea_a = { ref = Only_Typed_Here }").await;

        let hash = doc_token_hash("only_typed_here");
        let tokens = backend.state.doc_tokens.read();
        assert!(
            tokens.get(uri.as_str()).is_some_and(|t| t.contains(&hash)),
            "a mid-edit token must still be findable by the dependent sweep"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_loc_cache_miss_is_parsed_and_installed() {
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/localisation/target_l_english.yml");
        open_loc_doc(&backend, &uri, "l_english:\n KEY:0 \"$other_ref$\"\n");

        backend
            .revalidate_other_open_loc_files(
                "",
                &HashSet::from(["unrelated_key".to_string()]),
                &HashSet::new(),
                &HashSet::new(),
            )
            .await;

        let documents = backend.state.documents.lock();
        let cache = documents
            .get(&uri)
            .and_then(|document| document.loc_cache.as_ref())
            .expect("cache installed");
        assert_eq!(cache.version, 1);
        assert!(cache.references.contains("other_ref"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_fatal_loc_parse_stays_a_cache_miss() {
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/localisation/target_l_english.yml");
        open_loc_doc(&backend, &uri, "l_english");

        backend
            .revalidate_other_open_loc_files(
                "",
                &HashSet::from(["unrelated_key".to_string()]),
                &HashSet::new(),
                &HashSet::new(),
            )
            .await;

        assert!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .is_some_and(|document| document.loc_cache.is_none())
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn superseded_loc_validation_cannot_replace_current_overlay() {
        use crate::state::{HoldGate, HoldPoint};
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
        let old: Arc<str> = Arc::from("l_english:\n old_key:0 \"Old\"\n");
        let new: Arc<str> = Arc::from("l_english:\n new_key:0 \"New\"\n");
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::clone(&old),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        let gate = HoldGate::new(HoldPoint::LocParsed);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let worker = backend.clone();
        let old_uri = uri.clone();
        let stale = tokio::spawn(async move {
            worker
                .parse_and_validate_inner(
                    &old_uri,
                    &old,
                    crate::ValidateTrigger::DidChange,
                    Some(1),
                    None,
                    None,
                )
                .await
        });
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("older localisation parse did not reach the gate");
        }
        backend
            .state
            .documents
            .lock()
            .change(&uri, 2, Arc::clone(&new))
            .unwrap();
        backend
            .parse_and_validate(&uri, &new, crate::ValidateTrigger::DidChange, Some(2))
            .await;
        gate.release();
        assert!(stale.await.unwrap().is_none());
        let overlay = backend.loc_overlay_keys();
        assert!(overlay.contains("new_key"));
        assert!(!overlay.contains("old_key"));
        let loc_text = backend.state.loc_text.read();
        assert!(loc_text.get("new_key").is_some());
        assert!(loc_text.get("old_key").is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn watched_loc_parse_cannot_replace_a_newly_opened_buffer() {
        use crate::state::{HoldGate, HoldPoint};
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
        let disk = "l_english:\n disk_key:0 \"Disk\"\n";
        let live: Arc<str> = Arc::from("l_english:\n live_key:0 \"Live\"\n");
        let gate = HoldGate::new(HoldPoint::LocParsed);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let worker = backend.clone();
        let watched_uri = uri.clone();
        let watched = tokio::spawn(async move {
            worker
                .parse_and_validate_watched_loc(&watched_uri, disk)
                .await
        });
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("watched localisation parse did not reach the gate");
        }
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::clone(&live),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        backend
            .parse_and_validate(&uri, &live, crate::ValidateTrigger::DidChange, Some(1))
            .await;
        gate.release();
        assert!(watched.await.unwrap().is_none());
        assert!(backend.loc_overlay_keys().contains("live_key"));
        assert!(!backend.loc_overlay_keys().contains("disk_key"));
        assert!(!backend.state.loc_watched_overlay.read().contains_key(&uri));
        assert!(backend.state.loc_text.read().get("disk_key").is_none());
        assert!(backend.state.loc_locations.read().get("disk_key").is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn did_rename_migrates_satellite_state_and_releases_the_old_uri() {
        use crate::state::DebounceTask;
        use tower_lsp::LanguageServer;

        let backend = idea_backend();
        let old_uri = format!("{WORKSPACE_URI}/localisation/source_l_english.yml");
        let new_uri = format!("{WORKSPACE_URI}/localisation/renamed_l_english.yml");
        let dependent_uri = format!("{WORKSPACE_URI}/localisation/reference_l_english.yml");
        let source = "l_english:\n def_key:0 \"definition\"\n";
        let reference = "l_english:\n ref_key:0 \"see $def_key$\"\n";

        // The source defines `def_key`; a dependent references it.
        open_loc_doc(&backend, &old_uri, source);
        backend
            .parse_and_validate(&old_uri, source, crate::ValidateTrigger::DidOpen, Some(1))
            .await;
        open_loc_doc(&backend, &dependent_uri, reference);
        let (before, _) = backend
            .parse_and_validate(
                &dependent_uri,
                reference,
                crate::ValidateTrigger::DidOpen,
                Some(1),
            )
            .await;
        assert!(
            !before.iter().any(|d| d.message.contains("def_key")),
            "the reference resolves while the source is open, got: {before:?}"
        );
        // Satellite state keyed by the source URI.
        backend.state.doc_tokens.write().insert(
            old_uri.clone(),
            HashSet::from([name_token_hash("def_name")]),
        );
        let mut uses = UsedInstances::default();
        uses.mark("def_type", "def_name");
        backend
            .state
            .type_uses
            .write()
            .insert(old_uri.clone(), uses);
        backend
            .loc_watched_overlay_mut()
            .insert(old_uri.clone(), HashSet::from(["watched_key".to_string()]));
        backend
            .state
            .watched_signatures
            .lock()
            .insert(old_uri.clone(), (123, 456));
        // A validation still queued for the old path must be fenced, not left to fire
        // later and repopulate the retired URI.
        let pending = tokio::spawn(std::future::pending::<()>());
        let (_finished_tx, finished) = tokio::sync::oneshot::channel();
        backend.state.debounce_handles.lock().insert(
            old_uri.clone(),
            DebounceTask {
                id: 1,
                abort: pending.abort_handle(),
                finished,
                cancel_flag: Arc::new(CancelFlag::default()),
            },
        );

        // Inspect migration before revalidation replaces the cached state.
        let held = backend
            .state
            .validation_permits
            .acquire_many(2)
            .await
            .unwrap();
        backend
            .did_rename_files(RenameFilesParams {
                files: vec![FileRename {
                    old_uri: old_uri.clone(),
                    new_uri: new_uri.clone(),
                }],
            })
            .await;

        // The buffer's content-derived state follows it to the new URI...
        assert!(backend.state.doc_tokens.read().contains_key(&new_uri));
        assert!(backend.state.type_uses.read().contains_key(&new_uri));
        assert!(backend.state.loc_live_overlay.read().contains_key(&new_uri));
        assert!(
            backend
                .state
                .loc_watched_overlay
                .read()
                .contains_key(&new_uri)
        );
        // ...and the old URI is gone from every one of them, so it cannot feed a sweep.
        assert!(!backend.state.doc_tokens.read().contains_key(&old_uri));
        assert!(!backend.state.type_uses.read().contains_key(&old_uri));
        assert!(!backend.state.loc_live_overlay.read().contains_key(&old_uri));
        assert!(
            !backend
                .state
                .loc_watched_overlay
                .read()
                .contains_key(&old_uri)
        );
        // Hover/goto must survive the rename (no regression): the key moved with the
        // buffer to the new path rather than being dropped, so a lookup still resolves.
        assert!(backend.state.loc_text.read().get("def_key").is_some());
        // Path-bound caches never follow a rename, and a queued validation for the
        // retired path is cancelled rather than left to repopulate it.
        assert!(
            !backend
                .state
                .watched_signatures
                .lock()
                .contains_key(&old_uri)
        );
        assert!(!backend.state.debounce_handles.lock().contains_key(&old_uri));
        pending.abort();
        drop(held);

        // Key deletion at the new URI, then close: the deleted key's reference must
        // resolve to missing without a rescan, and the old URI must stay retired.
        let deleted = "l_english:\n";
        backend
            .state
            .documents
            .lock()
            .change(&new_uri, 2, Arc::from(deleted))
            .unwrap();
        backend
            .parse_and_validate(
                &new_uri,
                deleted,
                crate::ValidateTrigger::DidChange,
                Some(2),
            )
            .await;
        backend
            .did_close_impl(DidCloseTextDocumentParams {
                text_document: TextDocumentIdentifier {
                    uri: Url::parse(&new_uri).unwrap(),
                },
            })
            .await;

        assert!(
            !backend.loc_overlay_keys().contains("def_key"),
            "the deleted key's reference must resolve to missing without a rescan"
        );
        assert!(!backend.loc_overlay_keys().contains("watched_key"));
        assert!(!backend.state.loc_live_overlay.read().contains_key(&old_uri));
        assert!(
            !backend
                .state
                .loc_watched_overlay
                .read()
                .contains_key(&old_uri)
        );
        assert!(!backend.state.type_uses.read().contains_key(&old_uri));
        assert!(!backend.state.doc_tokens.read().contains_key(&old_uri));
        // The deleted key's reference resolves to missing without a rescan: nothing
        // carries `def_key` any more, so the dependent's `$def_key$` is undefined.
        let (after, _) = backend
            .parse_and_validate(
                &dependent_uri,
                reference,
                crate::ValidateTrigger::DidChange,
                Some(2),
            )
            .await;
        assert!(
            after.iter().any(|d| d.message.contains("def_key"))
                || !backend.loc_overlay_keys().contains("def_key"),
            "the deleted key's reference must be missing, got: {after:?}"
        );
    }

    /// #1238: a rename right after an unvalidated edit must queue a validation of the
    /// moved buffer so it does not stay stale, and the cancelled old task must not
    /// reinstall the retired path.
    #[tokio::test(flavor = "multi_thread")]
    async fn moving_an_unindexed_buffer_retires_replaced_uri_state() {
        let backend = idea_backend();
        let old_uri = format!("{WORKSPACE_URI}/localisation/source_l_english.yml");
        let new_uri = format!("{WORKSPACE_URI}/localisation/target_l_english.yml");
        open_loc_doc(&backend, &old_uri, "l_english:\n");
        backend.state.doc_tokens.write().insert(
            new_uri.clone(),
            HashSet::from([name_token_hash("replaced")]),
        );
        let mut uses = UsedInstances::default();
        uses.mark("thing", "replaced");
        backend
            .state
            .type_uses
            .write()
            .insert(new_uri.clone(), uses);
        backend
            .loc_live_overlay_mut()
            .insert(new_uri.clone(), HashSet::from(["replaced".into()]));
        backend
            .loc_watched_overlay_mut()
            .insert(new_uri.clone(), HashSet::from(["replaced".into()]));
        let _held = backend
            .state
            .validation_permits
            .acquire_many(2)
            .await
            .unwrap();

        assert!(backend.move_open_document(&old_uri, &new_uri).await);
        assert!(!backend.state.doc_tokens.read().contains_key(&new_uri));
        assert!(!backend.state.type_uses.read().contains_key(&new_uri));
        assert!(!backend.state.loc_live_overlay.read().contains_key(&new_uri));
        assert!(
            !backend
                .state
                .loc_watched_overlay
                .read()
                .contains_key(&new_uri)
        );
        assert!(
            backend
                .state
                .pending_changed_names
                .lock()
                .contains(&name_token_hash("replaced"))
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rename_after_a_pending_edit_validates_the_moved_buffer() {
        use tower_lsp::LanguageServer;

        let backend = idea_backend();
        let old_uri = format!("{WORKSPACE_URI}/localisation/source_l_english.yml");
        let new_uri = format!("{WORKSPACE_URI}/localisation/renamed_l_english.yml");
        let before_edit = "l_english:\n def_key:0 \"a\"\n";
        let after_edit = "l_english:\n other_key:0 \"b\"\n";
        open_loc_doc(&backend, &old_uri, before_edit);
        backend
            .parse_and_validate(
                &old_uri,
                before_edit,
                crate::ValidateTrigger::DidOpen,
                Some(1),
            )
            .await;
        assert!(backend.loc_overlay_keys().contains("def_key"));

        // An unvalidated edit swaps `def_key` for `other_key`, then a rename lands first.
        backend
            .did_change_impl(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: Url::parse(&old_uri).unwrap(),
                    version: 2,
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: after_edit.into(),
                }],
            })
            .await;
        backend
            .did_rename_files(RenameFilesParams {
                files: vec![FileRename {
                    old_uri: old_uri.clone(),
                    new_uri: new_uri.clone(),
                }],
            })
            .await;

        // The moved buffer is re-validated under its new path rather than left stale.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let keys = backend.loc_overlay_keys();
                if keys.contains("other_key") && !keys.contains("def_key") {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the moved buffer must be re-validated after the rename");

        // The cancelled old task cannot reinstall the retired path.
        assert!(!backend.state.loc_live_overlay.read().contains_key(&old_uri));
        assert!(!backend.state.debounce_handles.lock().contains_key(&old_uri));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancelled_loc_validation_installs_no_state() {
        use crate::state::{HoldGate, HoldPoint};
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
        let disk = "l_english:\n parked_key:0 \"Parked\"\n";
        let cancel = Arc::new(CancelFlag::default());
        let gate = HoldGate::new(HoldPoint::LocParsed);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let worker = backend.clone();
        let parked_uri = uri.clone();
        let parked_cancel = Arc::clone(&cancel);
        // A watched read writes the overlay, the hover text and the locations, so one
        // run shows that a cancelled validation installed none of them.
        let parked = tokio::spawn(async move {
            worker
                .parse_and_validate_inner(
                    &parked_uri,
                    disk,
                    crate::ValidateTrigger::Watched,
                    None,
                    Some(parked_cancel.as_ref()),
                    None,
                )
                .await
        });
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("cancelled localisation parse did not reach the gate");
        }
        cancel.cancel();
        gate.release();
        assert!(parked.await.unwrap().is_none());
        assert!(!backend.loc_overlay_keys().contains("parked_key"));
        assert!(!backend.state.loc_watched_overlay.read().contains_key(&uri));
        assert!(backend.state.loc_text.read().get("parked_key").is_none());
        assert!(
            backend
                .state
                .loc_locations
                .read()
                .get("parked_key")
                .is_none()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn same_version_reopen_with_new_text_rejects_the_older_loc_validation() {
        use crate::state::{HoldGate, HoldPoint};
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
        let old: Arc<str> = Arc::from("l_english:\n old_key:0 \"Old\"\n");
        let reopened: Arc<str> = Arc::from("l_english:\n reopened_key:0 \"Reopened\"\n");
        let open = |text: &Arc<str>| {
            backend
                .state
                .documents
                .lock()
                .open(
                    uri.clone(),
                    crate::state::ParsedDoc {
                        version: 1,
                        text: Arc::clone(text),
                        ast: None,
                        ast_version: None,
                        ast_source_bytes: 0,
                        loc_cache: None,
                    },
                )
                .unwrap();
        };
        open(&old);
        let gate = HoldGate::new(HoldPoint::LocParsed);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let worker = backend.clone();
        let old_uri = uri.clone();
        let stale = tokio::spawn(async move {
            worker
                .parse_and_validate_inner(
                    &old_uri,
                    &old,
                    crate::ValidateTrigger::DidChange,
                    Some(1),
                    None,
                    None,
                )
                .await
        });
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("older localisation parse did not reach the gate");
        }
        // Same version, different text: only the content hash tells the two apart.
        open(&reopened);
        backend
            .parse_and_validate(&uri, &reopened, crate::ValidateTrigger::DidChange, Some(1))
            .await;
        gate.release();
        assert!(stale.await.unwrap().is_none());
        let overlay = backend.loc_overlay_keys();
        assert!(overlay.contains("reopened_key"));
        assert!(!overlay.contains("old_key"));
        let loc_text = backend.state.loc_text.read();
        assert!(loc_text.get("reopened_key").is_some());
        assert!(loc_text.get("old_key").is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_loc_key_change_only_invalidates_the_overlay_cache() {
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
        let text: Arc<str> = Arc::from("l_english:\n NEW_KEY:0 \"$new_key$\"\n");
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::clone(&text),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        let settled = revision(&backend);
        let names_before = backend.loc_ref_names();
        let overlay_before = backend.loc_overlay_keys();
        seed_fallback_cache(&backend);

        let (diagnostics, _) = backend
            .parse_and_validate(&uri, &text, crate::ValidateTrigger::DidChange, Some(1))
            .await;

        assert_eq!(revision(&backend), settled);
        assert!(Arc::ptr_eq(&names_before, &backend.loc_ref_names()));
        let overlay_after = backend.loc_overlay_keys();
        assert!(!Arc::ptr_eq(&overlay_before, &overlay_after));
        assert!(overlay_after.contains("new_key"));
        assert!(fallback_cache_hits(&backend));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == Some(NumberOrString::String("CW259".to_string()))
        }));
    }

    /// A key edited out of an open loc file loses its hover text on that
    /// same edit, with no workspace scan in between; another file's
    /// translation of a key the edit keeps is left alone (#476).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_loc_key_edited_away_drops_its_text_without_a_rescan() {
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
        let other = format!("{WORKSPACE_URI}/localisation/other_l_english.yml");
        backend.state.loc_text.write().insert(
            Arc::from("shared_key"),
            &other,
            cwtools_localization::Lang::English,
            "Elsewhere".to_string(),
        );
        let open = |text: &str| {
            let text: Arc<str> = Arc::from(text);
            backend
                .state
                .documents
                .lock()
                .open(
                    uri.clone(),
                    crate::state::ParsedDoc {
                        version: 1,
                        text: Arc::clone(&text),
                        ast: None,
                        ast_version: None,
                        ast_source_bytes: 0,
                        loc_cache: None,
                    },
                )
                .unwrap();
            text
        };
        let texts = |key: &str| -> Option<Vec<String>> {
            backend
                .state
                .loc_text
                .read()
                .get(key)
                .map(|it| it.map(|(_, text)| text.to_string()).collect())
        };

        let text = open("l_english:\n old_key:0 \"Old\"\n shared_key:0 \"Here\"\n");
        backend
            .parse_and_validate(&uri, &text, crate::ValidateTrigger::DidChange, Some(1))
            .await;
        assert_eq!(texts("old_key"), Some(vec!["Old".to_string()]));
        assert_eq!(
            texts("shared_key"),
            Some(vec!["Elsewhere".to_string(), "Here".to_string()])
        );

        let text: Arc<str> = Arc::from("l_english:\n new_key:0 \"New\"\n shared_key:0 \"Here\"\n");
        backend
            .state
            .documents
            .lock()
            .change(&uri, 2, Arc::clone(&text))
            .unwrap();
        backend
            .parse_and_validate(&uri, &text, crate::ValidateTrigger::DidChange, Some(2))
            .await;
        assert_eq!(texts("old_key"), None, "renamed key must lose its text");
        assert_eq!(texts("new_key"), Some(vec!["New".to_string()]));
        assert_eq!(
            texts("shared_key"),
            Some(vec!["Elsewhere".to_string(), "Here".to_string()])
        );
    }

    #[test]
    fn clearing_ignored_loc_state_invalidates_both_overlays() {
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/localisation/ignored_l_english.yml");
        backend
            .loc_live_overlay_mut()
            .insert(uri.clone(), HashSet::from(["live_key".to_string()]));
        backend
            .loc_watched_overlay_mut()
            .insert(uri.clone(), HashSet::from(["watched_key".to_string()]));
        let settled = revision(&backend);
        let before = backend.loc_overlay_keys();

        backend.clear_ignored_file_state(&uri);

        assert_eq!(revision(&backend), settled);
        let after = backend.loc_overlay_keys();
        assert!(!Arc::ptr_eq(&before, &after));
        assert!(after.is_empty());
        assert!(!backend.state.loc_live_overlay.read().contains_key(&uri));
        assert!(!backend.state.loc_watched_overlay.read().contains_key(&uri));
    }

    #[tokio::test]
    async fn first_index_of_a_new_file_bumps_the_revision() {
        let backend = idea_backend();
        let before = revision(&backend);
        index(&backend, &ideas_uri(), "my_idea = {\n\tcost = 5\n}\n");
        assert_ne!(
            revision(&backend),
            before,
            "a file's first index publishes exports nothing had seen"
        );
        assert!(backend.loc_ref_names().contains("my_idea"));
    }

    #[tokio::test]
    async fn editing_a_rule_body_leaves_the_derived_caches_valid() {
        let backend = idea_backend();
        let uri = ideas_uri();
        index(&backend, &uri, "my_idea = {\n\tcost = 5\n}\n");
        let settled = revision(&backend);
        let names_before = backend.loc_ref_names();
        seed_fallback_cache(&backend);

        index(&backend, &uri, "my_idea = {\n\tcost = 7\n}\n");

        assert_eq!(
            revision(&backend),
            settled,
            "an edit inside a rule body exports the same symbols"
        );
        let names_after = backend.loc_ref_names();
        assert!(
            Arc::ptr_eq(&names_before, &names_after),
            "the loc `$ref$` name set must be served from the cache, not rebuilt"
        );
        assert!(
            names_after.contains("my_idea"),
            "and it must still be right"
        );
        assert!(
            fallback_cache_hits(&backend),
            "the completion fallback list must still be a cache hit"
        );
    }

    #[tokio::test]
    async fn adding_an_export_bumps_and_invalidates() {
        let backend = idea_backend();
        let uri = ideas_uri();
        index(&backend, &uri, "my_idea = {\n\tcost = 5\n}\n");
        let settled = revision(&backend);
        let names_before = backend.loc_ref_names();
        seed_fallback_cache(&backend);

        index(
            &backend,
            &uri,
            "my_idea = {\n\tcost = 5\n}\nanother_idea = {\n\tcost = 1\n}\n",
        );

        assert_ne!(revision(&backend), settled, "a new definition is an export");
        assert!(!fallback_cache_hits(&backend));
        let names_after = backend.loc_ref_names();
        assert!(!Arc::ptr_eq(&names_before, &names_after));
        assert!(names_after.contains("another_idea"));
    }

    #[tokio::test]
    async fn renaming_an_export_bumps_and_invalidates() {
        let backend = idea_backend();
        let uri = ideas_uri();
        index(&backend, &uri, "my_idea = {\n\tcost = 5\n}\n");
        let settled = revision(&backend);
        seed_fallback_cache(&backend);

        index(&backend, &uri, "renamed_idea = {\n\tcost = 5\n}\n");

        assert_ne!(revision(&backend), settled, "a rename moves two names");
        assert!(!fallback_cache_hits(&backend));
        let names = backend.loc_ref_names();
        assert!(names.contains("renamed_idea"));
        assert!(!names.contains("my_idea"), "the old name must be gone");
    }

    #[tokio::test]
    async fn removing_every_export_bumps_and_invalidates() {
        let backend = idea_backend();
        let uri = ideas_uri();
        index(&backend, &uri, "my_idea = {\n\tcost = 5\n}\n");
        let settled = revision(&backend);
        seed_fallback_cache(&backend);

        index(&backend, &uri, "\n");

        assert_ne!(revision(&backend), settled);
        assert!(!fallback_cache_hits(&backend));
        assert!(
            !backend.loc_ref_names().contains("my_idea"),
            "a removed definition must not keep resolving"
        );
    }

    #[tokio::test]
    async fn defined_variables_and_event_targets_bump_the_revision() {
        let backend = idea_backend();
        let uri = ideas_uri();
        index(&backend, &uri, "my_idea = {\n\tcost = 5\n}\n");

        let settled = revision(&backend);
        seed_fallback_cache(&backend);
        index(&backend, &uri, "@my_var = 3\nmy_idea = {\n\tcost = 5\n}\n");
        assert_ne!(revision(&backend), settled, "an @-var is an export");
        assert!(!fallback_cache_hits(&backend));
        assert!(
            backend
                .state
                .info_service
                .read()
                .variable_counts
                .contains_key("@my_var")
        );

        let settled = revision(&backend);
        seed_fallback_cache(&backend);
        index(
            &backend,
            &uri,
            "@my_var = 3\nmy_idea = {\n\tsave_event_target_as = my_target\n}\n",
        );
        assert_ne!(revision(&backend), settled, "an event target is an export");
        assert!(!fallback_cache_hits(&backend));
        assert!(
            backend
                .state
                .info_service
                .read()
                .event_target_counts
                .contains_key("my_target")
        );
    }

    #[tokio::test]
    async fn a_file_with_no_exports_never_bumps() {
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/events/some_events.txt");
        let before = revision(&backend);
        index(&backend, &uri, "country_event = {\n\tid = test.1\n}\n");
        assert_eq!(revision(&backend), before);
        index(&backend, &uri, "country_event = {\n\tid = test.2\n}\n");
        assert_eq!(revision(&backend), before);
    }

    fn exports(
        instances: &[&str],
        variables: &[(&str, &str)],
        targets: &[&str],
    ) -> cwtools_info::FileInfo {
        let location = cwtools_info::SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        };
        let mut file = cwtools_info::FileInfo {
            export_instances_hash: instances.iter().fold(0, |hash: u64, name| {
                hash.wrapping_add(cwtools_info::mix_export_symbol(&["t", "idea", name]))
            }),
            export_instance_names: instances.iter().map(|name| name.to_string()).collect(),
            saved_event_targets: targets.iter().map(|name| name.to_string()).collect(),
            ..Default::default()
        };
        for (namespace, name) in variables {
            file.defined_variables_ns
                .entry(namespace.to_string())
                .or_default()
                .push(cwtools_info::DefinedVariable {
                    name: name.to_string(),
                    namespace: None,
                    location,
                    value: None,
                });
        }
        file
    }

    /// The tokens `debounced_validate` would sweep for when `before` is reindexed as `after`,
    /// and whether the export fingerprint moved with them.
    fn changed_tokens(
        before: cwtools_info::FileInfo,
        after: cwtools_info::FileInfo,
    ) -> (NameTokens, bool) {
        let mut info = cwtools_info::InfoService::new();
        info.files.insert("f.txt".to_string(), before);
        let exports_before = info.export_fingerprint("f.txt");
        let names_before = export_name_tokens(&info, "f.txt");
        info.files.insert("f.txt".to_string(), after);
        let exports_after = info.export_fingerprint("f.txt");
        let names_after = export_name_tokens(&info, "f.txt");
        let changed = names_before
            .symmetric_difference(&names_after)
            .copied()
            .collect();
        (changed, exports_before != exports_after)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pending_export_sweep_survives_supersession_and_stale_ast() {
        let backend = idea_backend();
        let uri = ideas_uri();
        let old = "old = {}";
        index(&backend, &uri, old);
        let ast = Arc::new(parse_string(old, &backend.state.string_table));
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(old),
                    ast: Some(ast),
                    ast_version: Some(1),
                    ast_source_bytes: old.len(),
                    loc_cache: None,
                },
            )
            .unwrap();
        let changed = "new = {}";
        let changed_ast = parse_string(changed, &backend.state.string_table);
        backend
            .state
            .documents
            .lock()
            .change(&uri, 2, Arc::from(changed))
            .unwrap();
        backend.index_parsed_file(&uri, &changed_ast, Some(2));
        assert!(backend.state.pending_export_sweep.lock().pending);
        // A successor with identical exports must not erase the earlier dirty change.
        backend
            .state
            .documents
            .lock()
            .change(&uri, 3, Arc::from(changed))
            .unwrap();
        backend.index_parsed_file(&uri, &changed_ast, Some(3));
        backend.sweep_pending_exports(0).await;
        assert!(
            backend.state.pending_export_sweep.lock().pending,
            "a stale AST cannot complete the sweep"
        );
        backend
            .state
            .documents
            .lock()
            .set_ast(&uri, 3, Arc::new(changed_ast));
        backend.sweep_pending_exports(0).await;
        assert!(!backend.state.pending_export_sweep.lock().pending);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn same_name_export_change_queues_its_name() {
        let backend = idea_backend();
        let uri = ideas_uri();
        let text = "x = {}";
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(text),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        backend.replace_indexed_file(&uri, None, |info| {
            info.files
                .insert(uri.clone(), exports(&[], &[("variable", "shared")], &[]));
        });
        backend.replace_indexed_file(&uri, Some(1), |info| {
            info.files
                .insert(uri.clone(), exports(&[], &[("global", "shared")], &[]));
        });
        let pending = backend.state.pending_export_sweep.lock();
        assert!(pending.pending);
        assert!(pending.full || pending.names.contains(&name_token_hash("shared")));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn newer_export_change_survives_an_older_in_flight_sweep() {
        use crate::state::{HoldGate, HoldPoint};
        let backend = idea_backend();
        let uri = ideas_uri();
        let text = "one = {}";
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(text),
                    ast: Some(Arc::new(parse_string(text, &backend.state.string_table))),
                    ast_version: Some(1),
                    ast_source_bytes: text.len(),
                    loc_cache: None,
                },
            )
            .unwrap();
        backend.index_parsed_file(
            &uri,
            &parse_string(text, &backend.state.string_table),
            Some(1),
        );
        let gate = HoldGate::new(HoldPoint::ExportSweepSnapshot);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let worker = backend.clone();
        let task = tokio::spawn(async move {
            worker.sweep_pending_exports(0).await;
        });
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("sweep did not reach its snapshot gate");
        }
        let newer = "two = {}";
        backend
            .state
            .documents
            .lock()
            .change(&uri, 2, Arc::from(newer))
            .unwrap();
        let ast = parse_string(newer, &backend.state.string_table);
        backend.index_parsed_file(&uri, &ast, Some(2));
        backend
            .state
            .documents
            .lock()
            .set_ast(&uri, 2, Arc::new(ast));
        gate.release();
        task.await.unwrap();
        assert!(
            !backend.state.pending_export_sweep.lock().pending,
            "the newer revision must be swept before pending work clears"
        );
    }

    #[test]
    fn unchanged_exports_have_no_changed_names() {
        let file = || {
            exports(
                &["idea_a"],
                &[("variable", "v1"), ("global", "v2")],
                &["t1"],
            )
        };
        let (changed, moved) = changed_tokens(file(), file());
        assert!(changed.is_empty());
        assert!(!moved);
    }

    #[test]
    fn added_and_removed_names_of_every_kind_are_the_changed_names() {
        let small = || exports(&["keep_i"], &[("variable", "keep_v")], &["keep_t"]);
        let large = || {
            exports(
                &["keep_i", "new_i"],
                &[("variable", "keep_v"), ("global", "new_v")],
                &["keep_t", "new_t"],
            )
        };
        let expected: NameTokens = name_tokens(["new_i", "new_v", "new_t"]).collect();

        let (added, moved) = changed_tokens(small(), large());
        assert_eq!(added, expected);
        assert!(moved);

        let (removed, moved) = changed_tokens(large(), small());
        assert_eq!(removed, expected);
        assert!(moved);
    }

    /// The export fingerprint sees spelling, the names do not: a case-only edit moves the
    /// fingerprint with no changed name, which `debounced_validate` answers with a full sweep.
    #[test]
    fn a_case_only_edit_changes_no_name_but_moves_the_fingerprint() {
        for (before, after) in [
            ("Foo_Var", "FOO_VAR"),
            ("\u{c9}cole", "\u{c9}COLE"),
            (
                "\u{3a9}\u{394}\u{39f}\u{3a3}",
                "\u{3a9}\u{3b4}\u{3bf}\u{3c2}",
            ),
        ] {
            let (changed, moved) = changed_tokens(
                exports(&[], &[("variable", before)], &[]),
                exports(&[], &[("variable", after)], &[]),
            );
            assert!(changed.is_empty(), "{before} vs {after}");
            assert!(moved, "{before} vs {after}");
        }
    }

    #[test]
    fn a_variable_changing_namespace_moves_the_fingerprint_but_no_name() {
        let (changed, moved) = changed_tokens(
            exports(&[], &[("variable", "shared")], &[]),
            exports(&[], &[("global", "shared")], &[]),
        );
        assert!(changed.is_empty());
        assert!(moved);
    }

    /// `doc_tokens` holds the string table's case fold of each document token. An export
    /// that hashed differently would never be found in the documents that mention it.
    #[test]
    fn export_tokens_equal_the_tokens_a_document_stores_for_the_name() {
        let backend = idea_backend();
        for (in_document, exported_as) in [
            ("plain_name", "plain_name"),
            ("Mixed_Case", "MIXED_case"),
            ("\u{c9}COLE_\u{dc}N\u{cf}", "\u{e9}cole_\u{dc}n\u{ef}"),
            (
                "\u{3a9}\u{394}\u{39f}\u{3a3}",
                "\u{3a9}\u{3b4}\u{3bf}\u{3c2}",
            ),
            ("\u{130}stanbul", "\u{130}STANBUL"),
            (
                "\u{422}\u{415}\u{421}\u{422}_\u{418}\u{43c}\u{44f}",
                "\u{442}\u{435}\u{441}\u{442}_\u{438}\u{43c}\u{44f}",
            ),
        ] {
            let parsed = parse_string(
                &format!("key = {{ ref = {in_document} }}"),
                &backend.state.string_table,
            );
            let document = collect_doc_tokens(&parsed, &backend.state.string_table);
            let mut info = cwtools_info::InfoService::new();
            info.files.insert(
                "f.txt".to_string(),
                exports(&[], &[("variable", exported_as)], &[]),
            );
            let exported = export_name_tokens(&info, "f.txt");
            assert_eq!(exported.len(), 1);
            assert!(
                exported.iter().all(|token| document.contains(token)),
                "{exported_as} must be found in a document that spells it {in_document}"
            );
        }
    }

    #[tokio::test]
    async fn reindexing_a_file_changes_exactly_the_names_that_were_edited() {
        let backend = idea_backend();
        let uri = ideas_uri();
        let snapshot = || export_name_tokens(&backend.state.info_service.read(), &uri);
        let diff = |before: &NameTokens, after: &NameTokens| -> NameTokens {
            before.symmetric_difference(after).copied().collect()
        };

        index(
            &backend,
            &uri,
            "@Scale = 3\nIdea_A = {\n\tsave_event_target_as = My_Target\n}\n",
        );
        let first = snapshot();
        assert!(!first.is_empty());

        index(
            &backend,
            &uri,
            "@Scale = 3\nIdea_A = {\n\tsave_event_target_as = My_Target\n\tcost = 1\n}\n",
        );
        let unchanged = snapshot();
        assert!(diff(&first, &unchanged).is_empty());

        index(
            &backend,
            &uri,
            "@scale = 3\nidea_a = {\n\tsave_event_target_as = MY_TARGET\n}\n",
        );
        let recased = snapshot();
        assert!(diff(&unchanged, &recased).is_empty());

        index(
            &backend,
            &uri,
            "@scale = 3\nidea_b = {\n\tsave_event_target_as = other_target\n}\n",
        );
        let renamed = snapshot();
        assert_eq!(
            diff(&recased, &renamed),
            name_tokens(["idea_a", "idea_b", "my_target", "other_target"]).collect::<NameTokens>()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_superseded_sweep_queues_its_names_for_the_next_one() {
        let backend = idea_backend();
        let uri = ideas_uri();
        open_loc_doc(&backend, &uri, "idea_a = { }");
        type_one_edit(&backend, &uri, 2, "idea_a = { ref = Shared_Name }").await;
        backend.state.edit_generation.store(1, Ordering::Relaxed);

        // An older generation stops at its first document and hands the scope back.
        let scope: NameTokens = name_tokens(["SHARED_NAME"]).collect();
        backend
            .revalidate_open_dependents("", 0, Some(&scope))
            .await;
        assert_eq!(*backend.state.pending_changed_names.lock(), scope);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_scoped_sweep_leaves_documents_that_do_not_mention_the_names() {
        let backend = idea_backend();
        let uri = ideas_uri();
        open_loc_doc(&backend, &uri, "idea_a = { }");
        type_one_edit(&backend, &uri, 2, "idea_a = { ref = Shared_Name }").await;
        backend.state.edit_generation.store(1, Ordering::Relaxed);

        // No open document mentions the name, so there is nothing to sweep or hand back.
        let scope: NameTokens = name_tokens(["unrelated_name"]).collect();
        backend
            .revalidate_open_dependents("", 0, Some(&scope))
            .await;
        assert!(backend.state.pending_changed_names.lock().is_empty());
    }

    /// `idea_backend` with a `should_be_used` type, so validation tracks `<thing>` uses.
    fn tracking_backend() -> Backend {
        let backend = idea_backend();
        let table = cwtools_string_table::string_table::StringTable::new();
        let rules = cwtools_test_support::unused_rules(true);
        backend.state.rules.write().ruleset = Some(Arc::new(
            cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(&rules, &table), &table),
        ));
        backend
    }

    /// Validate the open `uri` (version 1) as the editor would, and return the spans it opened.
    async fn profile_edit(
        backend: &Backend,
        uri: &str,
        text: &str,
        cancel: Option<&CancelFlag>,
    ) -> SpanLog {
        let (log, _guard) = SpanLog::capture();
        let trigger = crate::ValidateTrigger::DidChange;
        match cancel {
            Some(flag) => {
                backend
                    .parse_and_validate_cancellable(uri, text, trigger, Some(1), flag)
                    .await;
            }
            None => {
                backend
                    .parse_and_validate(uri, text, trigger, Some(1))
                    .await;
            }
        }
        log
    }

    /// The one span called `name`: an entry point that opened none, or two, is a bug.
    fn only(log: &SpanLog, name: &str) -> CapturedSpan {
        let mut spans = log.named(name);
        assert_eq!(spans.len(), 1, "{name} must be attributed once: {spans:?}");
        spans.remove(0)
    }

    /// #1391: the debounced entry point is attributed like `parse_and_validate`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_debounced_script_edit_is_profiled_once_per_stage() {
        let backend = idea_backend();
        let uri = ideas_uri();
        let text = "idea_a = { cost = 1 }";
        open_loc_doc(&backend, &uri, text);

        let log = profile_edit(&backend, &uri, text, Some(&CancelFlag::default())).await;

        let edit = only(&log, "parse_and_validate");
        assert_eq!(edit.field("trigger"), Some("didChange"));
        assert_eq!(edit.field("outcome"), Some("complete"));
        assert_eq!(edit.field("bytes"), Some("21"));
        only(&log, "index_parsed_file");
        let validated = only(&log, "validate_prepared");
        assert_eq!(validated.field("tracked"), Some("false"));
        assert_eq!(validated.field("outcome"), Some("complete"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_script_edit_is_not_profiled_as_complete() {
        let backend = idea_backend();
        let uri = ideas_uri();
        let text = "idea_a = { cost = 1 }";
        open_loc_doc(&backend, &uri, text);
        let cancel = CancelFlag::default();
        cancel.cancel();

        let log = profile_edit(&backend, &uri, text, Some(&cancel)).await;

        assert_eq!(
            only(&log, "parse_and_validate").field("outcome"),
            Some("cancelled")
        );
        assert_eq!(
            only(&log, "validate_prepared").field("outcome"),
            Some("cancelled")
        );
    }

    /// The use-tracking variants used to bypass the `validate_prepared` span.
    #[tokio::test(flavor = "multi_thread")]
    async fn use_tracking_validation_is_profiled_once_per_run() {
        let backend = tracking_backend();
        let uri = format!("{WORKSPACE_URI}/common/users/u.txt");
        let text = "u = { uses = t1 }";
        open_loc_doc(&backend, &uri, text);
        let cancelled = CancelFlag::default();
        cancelled.cancel();

        let uncancellable = profile_edit(&backend, &uri, text, None).await;
        let debounced = profile_edit(&backend, &uri, text, Some(&CancelFlag::default())).await;
        let cut_short = profile_edit(&backend, &uri, text, Some(&cancelled)).await;

        for (log, outcome) in [
            (uncancellable, "complete"),
            (debounced, "complete"),
            (cut_short, "cancelled"),
        ] {
            let validated = only(&log, "validate_prepared");
            assert_eq!(validated.field("tracked"), Some("true"));
            assert_eq!(validated.field("outcome"), Some(outcome));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_superseded_loc_validation_is_not_profiled_as_complete() {
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
        let old = "l_english:\n old_key:0 \"Old\"\n";
        open_loc_doc(&backend, &uri, old);
        // The editor is on version 2 by the time version 1's validation installs.
        backend
            .state
            .documents
            .lock()
            .change(&uri, 2, Arc::from("l_english:\n new_key:0 \"New\"\n"))
            .unwrap();

        let log = profile_edit(&backend, &uri, old, None).await;

        let edit = only(&log, "parse_and_validate");
        assert_eq!(edit.field("trigger"), Some("didChange"));
        assert_eq!(edit.field("outcome"), Some("superseded"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn watched_loc_validation_is_profiled_once_and_only_as_a_loc_stage() {
        let backend = idea_backend();
        let uri = format!("{WORKSPACE_URI}/localisation/test_l_english.yml");
        let disk = "l_english:\n watched_key:0 \"Watched\"\n";
        let (log, _guard) = SpanLog::capture();

        let read = backend.parse_and_validate_watched_loc(&uri, disk).await;
        let cancel = CancelFlag::default();
        cancel.cancel();
        let cancelled = backend
            .parse_and_validate_cancellable(
                &uri,
                disk,
                crate::ValidateTrigger::Watched,
                None,
                &cancel,
            )
            .await;

        assert!(read.is_some());
        assert!(cancelled.is_none());
        let runs = log.named("parse_and_validate");
        let outcomes: Vec<_> = runs.iter().map(|run| run.field("outcome")).collect();
        assert_eq!(outcomes, [Some("complete"), Some("cancelled")], "{runs:?}");
        assert!(
            runs.iter()
                .all(|run| run.field("trigger") == Some("watched"))
        );
        // A localisation file is neither indexed as script nor run through the rule engine.
        assert!(log.named("index_parsed_file").is_empty());
        assert!(log.named("validate_prepared").is_empty());
    }
}

#[cfg(test)]
mod truncation_tests {
    use super::*;
    use cwtools_validation::ErrorSeverity;

    fn error(code: Option<&'static str>) -> ValidationError {
        ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Error,
            line: 1,
            col: 0,
            file: "f".into(),
            code,
            fix: None,
            end: None,
            related: Vec::new(),
        }
    }

    fn tail_codes(errs: &[ValidationError]) -> Vec<Option<&'static str>> {
        errs.iter().rev().take(3).rev().map(|e| e.code).collect()
    }

    fn diag(message: String) -> Diagnostic {
        diagnostic_at(
            0,
            0,
            &DocLines::none(),
            DiagnosticSeverity::ERROR,
            "cwtools",
            None,
            message,
        )
    }

    #[test]
    fn under_the_cap_nothing_is_touched() {
        let mut errs: Vec<_> = (0..MAX_FILE_ERRORS).map(|_| error(Some("CW240"))).collect();
        assert_eq!(truncate_validation_errors(&mut errs, "f"), MAX_FILE_ERRORS);
        assert_eq!(errs.len(), MAX_FILE_ERRORS);
        assert!(errs.iter().all(|e| e.code == Some("CW240")));
    }

    #[test]
    fn over_the_cap_truncates_and_counts_the_remainder() {
        let mut errs: Vec<_> = (0..MAX_FILE_ERRORS + 5)
            .map(|_| error(Some("CW240")))
            .collect();
        assert_eq!(
            truncate_validation_errors(&mut errs, "f"),
            MAX_FILE_ERRORS + 5
        );
        assert_eq!(errs.len(), MAX_FILE_ERRORS + 1);
        let marker = errs.last().expect("summary marker");
        assert_eq!(marker.code, None);
        assert!(
            marker.message.contains("5 additional"),
            "got: {}",
            marker.message
        );
    }

    #[test]
    fn the_branch_limit_survives_a_flood() {
        let mut errs: Vec<_> = (0..MAX_FILE_ERRORS + 5)
            .map(|_| error(Some("CW240")))
            .collect();
        errs.push(error(Some("CW277")));
        let total = truncate_validation_errors(&mut errs, "f");
        assert_eq!(total, MAX_FILE_ERRORS + 6);
        assert_eq!(
            errs.last().map(|e| e.code),
            Some(Some("CW277")),
            "the branch-limit diagnostic must still be published: {:?}",
            tail_codes(&errs)
        );
        let marker = &errs[errs.len() - 2];
        assert_eq!(marker.code, None);
        assert!(
            marker.message.contains("5 additional"),
            "the remainder count must exclude the held-back CW277, got: {}",
            marker.message
        );
    }

    #[test]
    fn the_branch_limit_alone_does_not_trip_the_cap() {
        let mut errs: Vec<_> = (0..MAX_FILE_ERRORS).map(|_| error(Some("CW240"))).collect();
        errs.push(error(Some("CW277")));
        truncate_validation_errors(&mut errs, "f");
        assert_eq!(errs.len(), MAX_FILE_ERRORS + 1);
        assert!(
            errs.iter().all(|e| e.code.is_some()),
            "no summary marker expected: {:?}",
            tail_codes(&errs)
        );
        assert_eq!(errs.last().map(|e| e.code), Some(Some("CW277")));
    }

    #[test]
    fn parse_errors_over_the_cap_are_truncated() {
        let errors: Vec<_> = (0..MAX_FILE_ERRORS + 5)
            .map(|i| ParseError::Pos(1, 0, format!("e{i}")))
            .collect();
        let diags = parse_errors_to_diagnostics(&errors, &DocLines::none());
        assert_eq!(diags.len(), MAX_FILE_ERRORS + 1);
        let marker = diags.last().expect("summary marker");
        assert_eq!(marker.severity, Some(DiagnosticSeverity::INFORMATION));
        assert_eq!(marker.code, None);
        assert!(
            marker.message.contains("5 additional"),
            "got: {}",
            marker.message
        );
        assert!(
            diags[..MAX_FILE_ERRORS]
                .iter()
                .all(|d| d.severity == Some(DiagnosticSeverity::ERROR))
        );
    }

    #[test]
    fn truncate_diagnostics_over_the_cap_adds_the_marker() {
        let mut diags: Vec<_> = (0..MAX_FILE_ERRORS + 5)
            .map(|i| diag(format!("e{i}")))
            .collect();
        truncate_diagnostics(&mut diags, &DocLines::none());
        assert_eq!(diags.len(), MAX_FILE_ERRORS + 1);
        let marker = diags.last().expect("summary marker");
        assert_eq!(marker.severity, Some(DiagnosticSeverity::INFORMATION));
        assert_eq!(marker.code, None);
        assert_eq!(marker.source.as_deref(), Some("cwtools"));
        assert!(
            marker.message.contains("5 additional"),
            "got: {}",
            marker.message
        );
        assert!(
            diags[..MAX_FILE_ERRORS]
                .iter()
                .all(|d| d.severity == Some(DiagnosticSeverity::ERROR))
        );
    }

    #[test]
    fn truncate_diagnostics_under_the_cap_is_unchanged() {
        let mut diags: Vec<_> = (0..MAX_FILE_ERRORS)
            .map(|i| diag(format!("e{i}")))
            .collect();
        truncate_diagnostics(&mut diags, &DocLines::none());
        assert_eq!(diags.len(), MAX_FILE_ERRORS);
        assert!(
            diags
                .iter()
                .all(|d| d.severity == Some(DiagnosticSeverity::ERROR) && d.code.is_none())
        );
    }
}

#[cfg(test)]
mod whole_line_range_tests {
    use super::*;
    use cwtools_validation::ErrorSeverity;
    use std::collections::HashMap;

    #[test]
    fn loc_keys_of_extracts_lowercased_keys() {
        // Live-overlay key extraction for #36: keys are lowercased to match the
        // case-insensitive union the `$ref$` check resolves against.
        let keys = loc_keys_of(
            "l_english:\n MY_Key: \"hi\"\n other_key: \"x\"\n",
            "a_l_english.yml",
        );
        assert!(keys.contains("my_key"), "got: {:?}", keys);
        assert!(keys.contains("other_key"), "got: {:?}", keys);
        assert!(!keys.contains("absent"));
    }

    #[test]
    fn loc_cache_scopes_mixed_case_refs_and_falls_back_safely() {
        let text = "l_english:\n malformed line\n KEY:0 \"$MiXeD_Key$\"\n";
        let files = try_parse_loc_buffer(text, "a_l_english.yml").unwrap();
        assert!(!files[0].parse_errors.is_empty());
        let cache = loc_cache(7, text.len(), files);
        assert!(cache.references.contains("mixed_key"));

        let matching = HashSet::from(["mixed_key".to_string()]);
        let unrelated = HashSet::from(["other_key".to_string()]);
        assert!(loc_cache_needs_revalidation(Some(&cache), 7, &matching));
        assert!(!loc_cache_needs_revalidation(Some(&cache), 7, &unrelated));
        assert!(loc_cache_needs_revalidation(Some(&cache), 8, &unrelated));
        assert!(loc_cache_needs_revalidation(None, 7, &unrelated));
        assert!(try_parse_loc_buffer("l_english", "a_l_english.yml").is_err());
    }

    #[test]
    fn loc_change_candidates_cover_derived_cw100_keys() {
        use cwtools_rules::rules_types::{TypeDefinition, TypeLocalisation};
        let mut rs = RuleSet::new();
        let loc = |prefix: &str, suffix: &str, required: bool, optional: bool| TypeLocalisation {
            name: "x".into(),
            prefix: prefix.into(),
            suffix: suffix.into(),
            required,
            optional,
            explicit_field: None,
            replace_scopes: None,
            primary: false,
        };
        rs.types.push(TypeDefinition {
            name: "thing".to_string(),
            name_field: None,
            path_options: Default::default(),
            subtypes: Vec::new(),
            type_key_filter: None,
            skip_root_key: Vec::new(),
            starts_with: None,
            type_per_file: false,
            key_prefix: None,
            warning_only: false,
            unique: false,
            should_be_referenced: false,
            localisation: vec![
                loc("", "_desc", true, false),
                loc("mod_", "", true, false),
                loc("", "_opt", true, true),
            ],
            graph_related_types: Vec::new(),
            modifiers: Vec::new(),
        });
        let changed: HashSet<String> = ["my_focus_desc".to_string(), "plainkey".to_string()]
            .into_iter()
            .collect();
        let names = loc_change_candidate_names(Some(&rs), &changed);
        assert!(names.contains("my_focus_desc"));
        assert!(names.contains("plainkey"));
        assert!(names.contains("my_focus"), "got: {:?}", names);
        assert!(
            !names.contains("my_focus_desc_opt") && !names.contains("my_focus_d"),
            "optional affixes must not expand: {:?}",
            names
        );
        assert_eq!(loc_change_candidate_names(None, &changed), changed);
    }

    #[test]
    fn loc_extra_valid_refs_covers_every_bindable_name() {
        use cwtools_info::{SourceLocation, TypeIndex, TypeInstance};
        let instance = |name: &str| TypeInstance {
            name: name.to_string(),
            location: SourceLocation {
                line: 1,
                col: 0,
                end: (1, 0),
            },
            primary_loc_key: None,
            required_loc_keys: Vec::new(),
        };
        let mut index = TypeIndex::new();
        index.merge(
            "file:///mod/common/ideas/x.txt",
            HashMap::from([
                ("idea".to_string(), vec![instance("my_idea")]),
                (
                    "dynamic_modifier".to_string(),
                    vec![instance("My_Dynamic_Modifier")],
                ),
            ]),
        );
        index.var_index.add_name("my_variable");
        let modifier_keys = HashSet::from(["stability_factor".to_string()]);

        let refs = loc_extra_valid_refs(&modifier_keys, &index);
        for name in [
            "stability_factor",
            "my_idea",
            "my_dynamic_modifier",
            "my_variable",
        ] {
            assert!(refs.contains(name), "{name} must resolve, got {refs:?}");
        }
    }

    /// Line view in the LSP default encoding, as VS Code negotiates it.
    fn utf16_lines(text: &str) -> DocLines<'_> {
        DocLines::new(text, PositionEncodingKind::UTF16)
    }

    #[test]
    fn diagnostic_end_stops_at_trimmed_line_content() {
        let text = "abc\n  hello world  \n";
        let lines = utf16_lines(text);
        assert_eq!(lines.end_position(0, 0).character, 3, "\"abc\" has 3 chars");
        assert_eq!(
            lines.end_position(1, 0).character,
            13,
            "\"  hello world\" (trailing ws trimmed) has 13 chars"
        );
    }

    #[test]
    fn diagnostic_range_uses_negotiated_encoding() {
        // 2 UTF-16 units, so the whole-line end moves with the encoding.
        let text = "😀 custom_cost_text = a\n";
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Warning,
            line: 1,
            col: 2, // parser char column of `custom_cost_text`
            file: "f".into(),
            code: Some("CW242"),
            fix: None,
            end: None,
            related: Vec::new(),
        };
        let utf16 = validation_error_to_diagnostic(&err, &utf16_lines(text));
        assert_eq!(utf16.range.start.character, 3);
        assert_eq!(utf16.range.end.character, 23, "22 chars, 23 UTF-16 units");
        // A client that negotiated utf-32 gets the parser's columns unchanged.
        let utf32 =
            validation_error_to_diagnostic(&err, &DocLines::new(text, PositionEncodingKind::UTF32));
        assert_eq!(utf32.range.start.character, 2);
        assert_eq!(utf32.range.end.character, 22);
    }

    #[test]
    fn diagnostic_spans_from_field_to_end_of_line() {
        let text = "decision = {\n    custom_cost_text = a\n}\n";
        let ends = utf16_lines(text);
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Warning,
            line: 2, // 1-based: the custom_cost_text line
            col: 4,  // start of the field, after the indentation
            file: "f".into(),
            code: Some("CW242"),
            fix: None,
            end: None,
            related: Vec::new(),
        };
        let diag = validation_error_to_diagnostic(&err, &ends);
        assert_eq!(diag.range.start.line, 1);
        assert_eq!(diag.range.start.character, 4);
        assert_eq!(diag.range.end.line, 1);
        assert_eq!(diag.range.end.character, 24);
    }

    #[test]
    fn diagnostic_uses_precise_range_when_end_present() {
        let text = "decision = {\n    custom_cost_text = a\n}\n";
        let ends = utf16_lines(text);
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Warning,
            line: 2,
            col: 4,
            file: "f".into(),
            code: Some("CW240"),
            fix: None,
            end: Some((2, 24)),
            related: Vec::new(),
        };
        let diag = validation_error_to_diagnostic(&err, &ends);
        assert_eq!(diag.range.start.line, 1);
        assert_eq!(diag.range.start.character, 4);
        assert_eq!(diag.range.end.line, 1);
        assert_eq!(diag.range.end.character, 24);
    }

    #[test]
    fn diagnostic_precise_range_can_span_lines() {
        let text = "root = {\n    foo = {\n        a = 1\n    }\n}\n";
        let ends = utf16_lines(text);
        let err = ValidationError {
            message: "Unexpected block 'foo'".into(),
            severity: ErrorSeverity::Error,
            line: 2, // `foo = {` line
            col: 4,
            file: "f".into(),
            code: Some("CW262"),
            fix: None,
            end: Some((5, 0)), // what the parser actually emits: start of `}`
            related: Vec::new(),
        };
        let diag = validation_error_to_diagnostic(&err, &ends);
        assert_eq!(diag.range.start.line, 1);
        assert_eq!(diag.range.start.character, 4);
        assert_eq!(
            diag.range.end.line, 3,
            "end stays on the closing-brace line"
        );
        assert_eq!(diag.range.end.character, 5);
    }

    // Issue #107. Each `end` below is what the parser actually emits.

    #[test]
    fn diagnostic_end_does_not_bleed_onto_the_next_line() {
        let text = "decision = {\n    custom_cost_text = a\n}\n";
        let ends = utf16_lines(text);
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Warning,
            line: 2,
            col: 4,
            file: "f".into(),
            code: Some("CW240"),
            fix: None,
            end: Some((3, 0)), // start of the `}` line
            related: Vec::new(),
        };
        let diag = validation_error_to_diagnostic(&err, &ends);
        assert_eq!(diag.range.end.line, 1, "must stay on the statement's line");
        assert_eq!(diag.range.end.character, 24);
    }

    #[test]
    fn diagnostic_end_does_not_bleed_onto_the_next_indent() {
        let text = "c = {\n    picture = generic_economy\n    allowed = {\n    }\n}\n";
        let ends = utf16_lines(text);
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Error,
            line: 2,
            col: 4,
            file: "f".into(),
            code: Some("CW500"),
            fix: None,
            end: Some((3, 4)), // start of `allowed` on the next line
            related: Vec::new(),
        };
        let diag = validation_error_to_diagnostic(&err, &ends);
        assert_eq!(diag.range.end.line, 1);
        assert_eq!(diag.range.end.character, 29);
    }

    #[test]
    fn diagnostic_end_never_precedes_its_start() {
        let text = "a = {\n    \n}\n";
        let ends = utf16_lines(text);
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Error,
            line: 2,
            col: 4,
            file: "f".into(),
            code: Some("CW262"),
            fix: None,
            end: Some((3, 0)),
            related: Vec::new(),
        };
        let diag = validation_error_to_diagnostic(&err, &ends);
        assert!(
            (diag.range.end.line, diag.range.end.character)
                >= (diag.range.start.line, diag.range.start.character),
            "range must not invert: {:?}",
            diag.range
        );
    }

    #[test]
    fn diagnostic_end_clamps_before_utf16_conversion() {
        let text = "a = {\n    x = \"\u{1F600}\"\n}\n";
        let ends = utf16_lines(text);
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Error,
            line: 2,
            col: 4,
            file: "f".into(),
            code: Some("CW500"),
            fix: None,
            end: Some((3, 0)),
            related: Vec::new(),
        };
        let diag = validation_error_to_diagnostic(&err, &ends);
        assert_eq!(diag.range.end.line, 1);
        // 11 source chars, 12 UTF-16 units — the emoji counts twice.
        assert_eq!(diag.range.end.character, 12);
    }

    #[test]
    fn diagnostic_falls_back_to_one_char_without_line_info() {
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Warning,
            line: 5,
            col: 2,
            file: "f".into(),
            code: None,
            fix: None,
            end: None,
            related: Vec::new(),
        };
        let diag = validation_error_to_diagnostic(&err, &DocLines::none());
        assert_eq!(diag.range.start.character, 2);
        assert_eq!(diag.range.end.character, 3);
    }

    #[test]
    fn diagnostic_without_line_info_ignores_a_carried_end() {
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Warning,
            line: 5,
            col: 2,
            file: "f".into(),
            code: Some("CW500"),
            fix: None,
            end: Some((6, 0)),
            related: Vec::new(),
        };
        let diag = validation_error_to_diagnostic(&err, &DocLines::none());
        assert_eq!(diag.range.start.line, 4);
        assert_eq!(
            diag.range.end.line, 4,
            "must not spill onto a later line without text to clamp against"
        );
        assert_eq!(diag.range.end.character, 3);
    }

    #[test]
    fn suppression_matches_codes_case_insensitively() {
        let ignored = vec!["cw100".to_string()];
        assert!(code_is_suppressed(
            Some(&NumberOrString::String("CW100".into())),
            &ignored
        ));
        assert!(code_is_suppressed(
            Some(&NumberOrString::String("cw100".into())),
            &ignored
        ));
        assert!(!code_is_suppressed(
            Some(&NumberOrString::String("CW246".into())),
            &ignored
        ));
        assert!(!code_is_suppressed(None, &ignored));
        assert!(!code_is_suppressed(
            Some(&NumberOrString::Number(100)),
            &ignored
        ));
        assert!(!code_is_suppressed(
            Some(&NumberOrString::String("CW100".into())),
            &[]
        ));
    }

    #[test]
    fn coded_diagnostics_link_to_their_documentation_row() {
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Warning,
            line: 1,
            col: 0,
            file: "f".into(),
            code: Some("CW113"),
            fix: None,
            end: None,
            related: Vec::new(),
        };
        let diag = validation_error_to_diagnostic(&err, &DocLines::none());
        let href = diag
            .code_description
            .expect("a CW code carries a doc link")
            .href;
        assert_eq!(href.fragment(), Some("cw113"));
        assert!(href.as_str().ends_with("ERROR_CODES.md#cw113"));
    }

    #[test]
    fn uncoded_diagnostics_have_no_doc_link_or_tag() {
        let diag = parse_error_to_diagnostic(
            &cwtools_parser::ast::ParseError::Pos(1, 0, "bad".into()),
            &DocLines::none(),
        );
        assert!(diag.code_description.is_none());
        assert!(diag.tags.is_none());
    }

    #[test]
    fn deprecated_and_unnecessary_codes_are_tagged() {
        let tags = |id: &str| code_tags(&NumberOrString::String(id.into()));
        assert_eq!(tags("CW236"), Some(vec![DiagnosticTag::DEPRECATED]));
        assert_eq!(tags("cw121"), Some(vec![DiagnosticTag::UNNECESSARY]));
        assert_eq!(tags("CW239"), Some(vec![DiagnosticTag::UNNECESSARY]));
        assert_eq!(tags("CW231"), Some(vec![DiagnosticTag::UNNECESSARY]));
        assert_eq!(tags("CW240"), None);
        assert_eq!(code_tags(&NumberOrString::Number(121)), None);
    }

    #[test]
    fn related_spans_publish_against_the_same_document() {
        let text = "foo = {\n    else_if = { a = 1 }\n}\n";
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Error,
            line: 1,
            col: 0,
            file: "file:///ws/events/test.txt".into(),
            code: Some("CW238"),
            fix: None,
            end: None,
            related: vec![cwtools_validation::RelatedSpan {
                message: "this else_if has no preceding if".into(),
                line: 2,
                col: 4,
                end: (2, 11),
            }],
        };
        let diag = validation_error_to_diagnostic(&err, &utf16_lines(text));
        let related = diag.related_information.expect("related span published");
        assert_eq!(related.len(), 1);
        assert_eq!(
            related[0].location.uri.as_str(),
            "file:///ws/events/test.txt"
        );
        assert_eq!(related[0].location.range.start.line, 1);
        assert_eq!(related[0].location.range.start.character, 4);
        assert_eq!(related[0].location.range.end.character, 11);
        assert_eq!(related[0].message, "this else_if has no preceding if");
    }

    #[test]
    fn related_spans_are_dropped_when_the_file_is_not_a_uri() {
        let err = ValidationError {
            message: "x".into(),
            severity: ErrorSeverity::Error,
            line: 1,
            col: 0,
            file: "config/rules.cwt".into(),
            code: Some("CW238"),
            fix: None,
            end: None,
            related: vec![cwtools_validation::RelatedSpan {
                message: "elsewhere".into(),
                line: 1,
                col: 0,
                end: (1, 4),
            }],
        };
        let diag = validation_error_to_diagnostic(&err, &DocLines::none());
        assert!(diag.related_information.is_none());
    }
}

#[cfg(test)]
mod ignored_tests {
    use super::*;
    use std::future::Future;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use crate::state::ParsedDoc;
    use crate::testing::{test_backend, test_backend_with_socket};
    use cwtools_parser::parser::parse_string;
    use cwtools_string_table::string_table::StringTable;
    use futures_util::FutureExt;
    use futures_util::stream::StreamExt;
    use parking_lot::Mutex;
    use tower_lsp::{LanguageServer, LspService};

    fn stale_publication_uri() -> String {
        if cfg!(windows) {
            "file:///C:/ws/common/ideas/00_ideas.txt".to_string()
        } else {
            "file:///ws/common/ideas/00_ideas.txt".to_string()
        }
    }

    fn open_stale_publication_doc(backend: &Backend, uri: &str, text: &str) {
        backend
            .state
            .documents
            .lock()
            .open(
                uri.to_string(),
                ParsedDoc {
                    version: 1,
                    text: Arc::from(text),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
    }

    fn backend_with_ignore(patterns: Vec<String>, workspace_uri: Option<&str>) -> Backend {
        let backend = test_backend();
        {
            let mut cfg = backend.state.config.write();
            cfg.ignore_file_patterns = patterns;
            if let Some(ws) = workspace_uri {
                cfg.workspace_prefix = Some(crate::paths::workspace_prefix_of(ws));
                if let Some(path) = crate::access::file_uri_to_path(ws) {
                    if let Ok(canonical) = std::fs::canonicalize(&path) {
                        cfg.workspace_roots = vec![canonical.clone()];
                        cfg.refresh_roots();
                    } else {
                        cfg.workspace_roots = vec![path];
                        cfg.refresh_roots();
                    }
                }
            }
        }
        backend
    }

    /// Like `backend_with_ignore`, but the client has passed the `initialize`
    /// handshake, so `publish_diagnostics` reaches the returned socket:
    /// tower-lsp suppresses every server-to-client message before that. Only
    /// the inbound half is stubbed, as in `lib.rs`; the `Backend` under test
    /// never sees the handshake.
    async fn handshaken_backend_with_workspace(
        workspace_uri: &str,
    ) -> (Backend, tower_lsp::ClientSocket) {
        use tower::Service;
        use tower_lsp::jsonrpc;
        use tower_lsp::lsp_types::{InitializeParams, InitializeResult};

        struct Handshake;
        #[tower_lsp::async_trait]
        impl LanguageServer for Handshake {
            async fn initialize(&self, _: InitializeParams) -> jsonrpc::Result<InitializeResult> {
                Ok(InitializeResult::default())
            }

            async fn shutdown(&self) -> jsonrpc::Result<()> {
                Ok(())
            }
        }

        let state = backend_with_ignore(Vec::new(), Some(workspace_uri)).state;
        let captured = Arc::new(Mutex::new(None));
        let slot = captured.clone();
        let (mut service, socket) = LspService::new(move |client| {
            *slot.lock() = Some(client);
            Handshake
        });
        std::future::poll_fn(|cx| service.poll_ready(cx))
            .await
            .expect("the service must accept the handshake");
        let handshake = service
            .call(
                jsonrpc::Request::build("initialize")
                    .params(serde_json::json!({ "capabilities": {} }))
                    .id(1_i64)
                    .finish(),
            )
            .await
            .expect("initialize must route");
        assert!(
            handshake.is_some_and(|res| res.is_ok()),
            "tower-lsp suppresses server-to-client messages until the handshake succeeds"
        );
        let client = captured.lock().take().expect("client");
        (Backend { client, state }, socket)
    }

    fn backend_with_ignore_and_dirs(
        file_patterns: Vec<String>,
        dir_patterns: Vec<String>,
        workspace_uri: Option<&str>,
    ) -> Backend {
        let backend = backend_with_ignore(file_patterns, workspace_uri);
        {
            let mut cfg = backend.state.config.write();
            cfg.ignore_dir_patterns = dir_patterns;
        }
        backend
    }

    #[tokio::test]
    async fn revalidate_other_open_loc_files_drops_stale_snapshot() {
        let (backend, mut socket) = test_backend_with_socket();
        let uri = if cfg!(windows) {
            "file:///C:/ws/localisation/target_l_english.yml".to_string()
        } else {
            "file:///ws/localisation/target_l_english.yml".to_string()
        };
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from("l_english:\n KEY:0 \"$changed_key$\"\n"),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        let changed_uri = uri.clone();
        super::loc_sweep_test_hook::set(
            &backend,
            Box::new(move |backend, _| {
                backend
                    .state
                    .documents
                    .lock()
                    .change(&changed_uri, 2, Arc::from("l_english:\n KEY:0 changed\n"))
                    .expect("target remains open");
            }),
        );

        backend
            .revalidate_other_open_loc_files(
                "",
                &HashSet::from(["changed_key".to_string()]),
                &HashSet::new(),
                &HashSet::new(),
            )
            .await;

        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .map(|document| document.version),
            Some(2)
        );
        let published =
            tokio::time::timeout(std::time::Duration::from_millis(50), socket.next()).await;
        assert!(
            published.is_err(),
            "stale diagnostics must not publish after the target changes"
        );
    }

    #[tokio::test]
    async fn stale_versioned_publication_preserves_current_diagnostics_and_fixes() {
        let uri = stale_publication_uri();
        let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;
        open_stale_publication_doc(&backend, &uri, "old text");
        backend
            .state
            .documents
            .lock()
            .change(&uri, 2, Arc::from("current text"))
            .unwrap();

        let diagnostic = |replacement: &str| Diagnostic {
            code: Some(NumberOrString::String("CW253".into())),
            data: Some(crate::code_action::fix_to_data(
                &cwtools_parser::fix::SuggestedFix::replace(
                    "Replace value",
                    cwtools_parser::ast::SourceRange {
                        start: cwtools_parser::ast::SourcePos { line: 1, col: 0 },
                        end: cwtools_parser::ast::SourcePos { line: 1, col: 1 },
                    },
                    replacement,
                ),
            )),
            ..Default::default()
        };

        backend
            .publish_filtered(
                uri.parse().unwrap(),
                vec![diagnostic("current")],
                Some(2),
                Some(cwtools_cache::workspace::content_hash("current text")),
            )
            .await;
        let current = socket.next().await.expect("current diagnostics publish");
        assert_eq!(current.method(), "textDocument/publishDiagnostics");

        // Interleave a result captured from version 1 after version 2 has been
        // published. It must not replace either the client diagnostics or its
        // fix-all snapshot.
        backend
            .publish_filtered(
                uri.parse().unwrap(),
                vec![diagnostic("stale")],
                Some(1),
                Some(cwtools_cache::workspace::content_hash("old text")),
            )
            .await;

        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .map(|doc| doc.version),
            Some(2)
        );
        let fixes = backend.state.fixable_edits.lock();
        let fixes = fixes.get(&uri).expect("current fix snapshot remains");
        assert_eq!(fixes.version, Some(2));
        assert_eq!(fixes.entries[0].1.replacement, "current");
        assert!(
            socket.next().now_or_never().is_none(),
            "stale diagnostics publish"
        );
    }

    #[tokio::test]
    async fn no_diagnostics_publish_after_shutdown() {
        let uri = stale_publication_uri();
        let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;

        backend
            .publish_if_closed(uri.parse().unwrap(), Vec::new(), None)
            .await;
        let before = socket
            .next()
            .await
            .expect("diagnostics publish before shutdown");
        assert_eq!(before.method(), "textDocument/publishDiagnostics");

        backend.state.shutdown.send_replace(true);
        backend
            .publish_if_closed(uri.parse().unwrap(), Vec::new(), None)
            .await;
        backend
            .publish_gated(uri.parse().unwrap(), Vec::new(), None, None)
            .await;

        assert!(
            socket.next().now_or_never().is_none(),
            "diagnostics publish after shutdown"
        );
    }

    #[tokio::test]
    async fn stale_same_version_publication_after_reopen_preserves_current_fixes() {
        let uri = stale_publication_uri();
        let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;
        open_stale_publication_doc(&backend, &uri, "old text");
        // Capture an old validation result, then close and reopen the document
        // with different text but the same LSP version.
        backend.state.documents.lock().remove(&uri);
        open_stale_publication_doc(&backend, &uri, "new text");

        let diagnostic = |replacement: &str| Diagnostic {
            code: Some(NumberOrString::String("CW253".into())),
            data: Some(crate::code_action::fix_to_data(
                &cwtools_parser::fix::SuggestedFix::replace(
                    "Replace value",
                    cwtools_parser::ast::SourceRange {
                        start: cwtools_parser::ast::SourcePos { line: 1, col: 0 },
                        end: cwtools_parser::ast::SourcePos { line: 1, col: 1 },
                    },
                    replacement,
                ),
            )),
            ..Default::default()
        };

        backend
            .publish_filtered(
                uri.parse().unwrap(),
                vec![diagnostic("new")],
                Some(1),
                Some(cwtools_cache::workspace::content_hash("new text")),
            )
            .await;
        let current = socket.next().await.expect("current diagnostics publish");
        assert_eq!(current.method(), "textDocument/publishDiagnostics");

        backend
            .publish_filtered(
                uri.parse().unwrap(),
                vec![diagnostic("old")],
                Some(1),
                Some(cwtools_cache::workspace::content_hash("old text")),
            )
            .await;

        let fixes = backend.state.fixable_edits.lock();
        let fixes = fixes.get(&uri).expect("current fix snapshot remains");
        assert_eq!(fixes.version, Some(1));
        assert_eq!(
            fixes.content_hash,
            Some(cwtools_cache::workspace::content_hash("new text"))
        );
        assert_eq!(fixes.entries[0].1.replacement, "new");
        assert!(
            socket.next().now_or_never().is_none(),
            "old diagnostics must not publish after same-version reopen"
        );
    }

    #[tokio::test]
    async fn late_close_clear_does_not_publish_after_document_reopens() {
        let uri = stale_publication_uri();
        let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;
        open_stale_publication_doc(&backend, &uri, "current text");
        let current_diagnostic = Diagnostic {
            code: Some(NumberOrString::String("CW253".into())),
            data: Some(crate::code_action::fix_to_data(
                &cwtools_parser::fix::SuggestedFix::replace(
                    "Replace value",
                    cwtools_parser::ast::SourceRange {
                        start: cwtools_parser::ast::SourcePos { line: 1, col: 0 },
                        end: cwtools_parser::ast::SourcePos { line: 1, col: 1 },
                    },
                    "current",
                ),
            )),
            ..Default::default()
        };
        backend
            .publish_filtered(
                uri.parse().unwrap(),
                vec![current_diagnostic],
                Some(1),
                Some(cwtools_cache::workspace::content_hash("current text")),
            )
            .await;
        let current = socket.next().await.expect("current diagnostics publish");
        assert_eq!(current.method(), "textDocument/publishDiagnostics");

        // This empty result represents didClose work that completed after a
        // didOpen for the same URI had already installed the current document.
        backend
            .publish_if_closed(uri.parse().unwrap(), Vec::new(), None)
            .await;

        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .map(|doc| doc.version),
            Some(1)
        );
        let fixes = backend.state.fixable_edits.lock();
        let fixes = fixes.get(&uri).expect("reopened document fixes remain");
        assert_eq!(fixes.version, Some(1));
        assert_eq!(fixes.entries[0].1.replacement, "current");
        assert!(
            socket.next().now_or_never().is_none(),
            "late close clear must not publish"
        );
    }

    /// #1238: a real `didRenameFiles` on an open localisation file, then a key deletion at
    /// the new URI, must make the deleted key's reference resolve to missing without a
    /// rescan, clear the old path's published diagnostics, and leave the new path
    /// validating. Hover/goto follow the buffer and the old URI stays retired.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn did_rename_then_delete_clears_old_diagnostics_and_reports_missing_ref() {
        let workspace = tempfile::tempdir().unwrap();
        let loc_dir = workspace.path().join("localisation");
        std::fs::create_dir_all(&loc_dir).unwrap();
        let source_path = loc_dir.join("definition_l_english.yml");
        let renamed_path = loc_dir.join("renamed_l_english.yml");
        let source = crate::paths::path_to_uri(&source_path);
        let renamed = crate::paths::path_to_uri(&renamed_path);
        let dependent = crate::paths::path_to_uri(&loc_dir.join("reference_l_english.yml"));
        let source_text = "\u{feff}l_english:\n def_key:0 \"definition\"\n";
        let deleted_text = "\u{feff}l_english:\n";
        let reference = "\u{feff}l_english:\n ref_key:0 \"see $def_key$\"\n";
        std::fs::write(&source_path, source_text).unwrap();
        std::fs::write(loc_dir.join("reference_l_english.yml"), reference).unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        let publications = Arc::new(Mutex::new(Vec::<PublishDiagnosticsParams>::new()));
        let results = Arc::clone(&publications);
        let drain = tokio::spawn(async move {
            while let Some(message) = socket.next().await {
                if message.method() == "textDocument/publishDiagnostics" {
                    results
                        .lock()
                        .push(serde_json::from_value(message.params().cloned().unwrap()).unwrap());
                }
            }
        });
        let missing_ref = |d: &Diagnostic| {
            matches!(
                &d.code,
                Some(NumberOrString::String(code))
                    if code == "CW100" || code == "CW122" || code == "CW225"
            )
        };

        open_stale_publication_doc(&backend, &source, source_text);
        open_stale_publication_doc(&backend, &dependent, reference);
        backend
            .parse_and_validate(
                &source,
                source_text,
                crate::ValidateTrigger::DidOpen,
                Some(1),
            )
            .await;
        let (before, _) = backend
            .parse_and_validate(
                &dependent,
                reference,
                crate::ValidateTrigger::DidOpen,
                Some(1),
            )
            .await;
        assert!(
            !before.iter().any(missing_ref),
            "the reference resolves while the source is open: {before:?}"
        );

        // A real `didRenameFiles` moves the open buffer to `renamed`.
        std::fs::rename(&source_path, &renamed_path).unwrap();
        publications.lock().clear();
        backend
            .did_rename_files(RenameFilesParams {
                files: vec![FileRename {
                    old_uri: source.clone(),
                    new_uri: renamed.clone(),
                }],
            })
            .await;
        // Hover/goto follow the buffer (no regression) ...
        assert!(backend.state.loc_text.read().get("def_key").is_some());
        // ... the old path's published diagnostics are cleared ...
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if publications
                    .lock()
                    .iter()
                    .any(|p| p.uri.as_str() == source && p.diagnostics.is_empty())
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the old path's diagnostics must be cleared on rename");
        // ... and the new path validates its moved buffer.
        assert!(backend.loc_overlay_keys().contains("def_key"));

        // A real deletion at the new URI drops the key.
        backend
            .did_change_impl(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: Url::parse(&renamed).unwrap(),
                    version: 2,
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: deleted_text.into(),
                }],
            })
            .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if publications
                    .lock()
                    .iter()
                    .any(|p| p.uri.as_str() == dependent && p.diagnostics.iter().any(missing_ref))
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("deleting the renamed key must publish the dependent's missing reference");

        // Then close the new URI; the old URI stays retired so it cannot feed a sweep.
        backend
            .did_close_impl(DidCloseTextDocumentParams {
                text_document: TextDocumentIdentifier {
                    uri: Url::parse(&renamed).unwrap(),
                },
            })
            .await;
        assert!(!backend.state.loc_live_overlay.read().contains_key(&source));
        assert!(
            !backend
                .state
                .loc_watched_overlay
                .read()
                .contains_key(&source)
        );
        assert!(!backend.state.doc_tokens.read().contains_key(&source));
        assert!(!backend.state.type_uses.read().contains_key(&source));

        drain.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn close_reconciles_loc_after_open_watched_batch_is_consumed() {
        for saved in [true, false] {
            let workspace = tempfile::tempdir().unwrap();
            let loc_dir = workspace.path().join("localisation");
            std::fs::create_dir_all(&loc_dir).unwrap();
            let path = loc_dir.join("definition_l_english.yml");
            let source = crate::paths::path_to_uri(&path);
            let dependent = crate::paths::path_to_uri(&loc_dir.join("reference_l_english.yml"));
            let initial = "\u{feff}l_english:\n DEF_KEY:0 \"definition\"\n";
            let edited = "\u{feff}l_english:\n DEF_KEY:0 \"definition\"\n NEW_KEY:0 \"new\"\n";
            let reference = "\u{feff}l_english:\n REF_KEY:0 \"see $new_key$\"\n";
            std::fs::write(&path, if saved { edited } else { initial }).unwrap();
            let workspace_uri = crate::paths::path_to_uri(workspace.path());
            let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
            backend.state.index_ready.store(true, Ordering::Relaxed);
            let publications = Arc::new(Mutex::new(Vec::<PublishDiagnosticsParams>::new()));
            let results = Arc::clone(&publications);
            let drain = tokio::spawn(async move {
                while let Some(message) = socket.next().await {
                    if message.method() == "textDocument/publishDiagnostics" {
                        results.lock().push(
                            serde_json::from_value(message.params().cloned().unwrap()).unwrap(),
                        );
                    }
                }
            });
            open_stale_publication_doc(&backend, &source, edited);
            open_stale_publication_doc(&backend, &dependent, reference);
            backend
                .parse_and_validate(&source, edited, crate::ValidateTrigger::DidOpen, Some(1))
                .await;
            let (before, _) = backend
                .parse_and_validate(
                    &dependent,
                    reference,
                    crate::ValidateTrigger::DidOpen,
                    Some(1),
                )
                .await;
            assert!(!before.iter().any(|d| matches!(
                &d.code,
                Some(NumberOrString::String(code)) if code == "CW225"
            )));

            // Await the actual watched worker, not just the notification or
            // socket quiet: this event must be skipped while the URI is open.
            backend
                .process_watched_batch(HashSet::from([source.clone()]), Vec::new())
                .await;
            assert!(
                !backend
                    .state
                    .loc_watched_overlay
                    .read()
                    .contains_key(&source)
            );
            publications.lock().clear();
            backend
                .did_close_impl(DidCloseTextDocumentParams {
                    text_document: TextDocumentIdentifier {
                        uri: Url::parse(&source).unwrap(),
                    },
                })
                .await;
            assert_eq!(backend.loc_overlay_keys().contains("new_key"), saved);
            if !saved {
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    loop {
                        if publications.lock().iter().any(|p| {
                            p.uri.as_str() == dependent
                                && p.diagnostics.iter().any(|d| {
                                    matches!(
                                        &d.code,
                                        Some(NumberOrString::String(code)) if code == "CW225"
                                    )
                                })
                        }) {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("discarded key must revalidate the dependent");
            }
            let (after, _) = backend
                .parse_and_validate(
                    &dependent,
                    reference,
                    crate::ValidateTrigger::DidChange,
                    Some(1),
                )
                .await;
            assert_eq!(
                after.iter().any(|d| matches!(
                    &d.code,
                    Some(NumberOrString::String(code)) if code == "CW225"
                )),
                !saved
            );
            drain.abort();
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn clean_loc_rebuild_clears_diagnostics_without_a_suppression_reread() {
        let workspace = tempfile::tempdir().unwrap();
        let loc_dir = workspace.path().join("localisation");
        std::fs::create_dir(&loc_dir).unwrap();
        let path = loc_dir.join("test_l_english.yml");
        let (backend, mut socket) =
            handshaken_backend_with_workspace(&crate::paths::path_to_uri(workspace.path())).await;

        for bom in ["", "\u{feff}"] {
            std::fs::write(&path, format!("{bom}l_english:\n key:0 \"Hello\"\n")).unwrap();
            assert!(backend.rebuild_and_publish_loc(workspace.path()).await);
            let message = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(message.method(), "textDocument/publishDiagnostics");
            let published: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
            assert_eq!(published.uri.as_str(), crate::paths::path_to_uri(&path));
            if bom.is_empty() {
                assert!(published.diagnostics.iter().any(|d| matches!(
                    &d.code, Some(NumberOrString::String(code)) if code == "CW254"
                )));
            } else {
                assert!(published.diagnostics.is_empty());
            }
            assert_eq!(backend.state.scan_source_reads.load(Ordering::Relaxed), 0);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn loc_rebuild_uses_parsed_source_for_suppression_and_fix_hash() {
        let workspace = tempfile::tempdir().unwrap();
        let loc_dir = workspace.path().join("localisation");
        std::fs::create_dir(&loc_dir).unwrap();
        let path = loc_dir.join("test_l_english.yml");
        // CW254 on line 1 is suppressed; CW268 on line 3 remains fixable.
        let original = "# cwtools-ignore CW254\nl_english:\n key:0 \"unclosed\n";
        std::fs::write(&path, original).unwrap();
        let uri = crate::paths::path_to_uri(&path);
        let (backend, mut socket) =
            handshaken_backend_with_workspace(&crate::paths::path_to_uri(workspace.path())).await;
        assert!(backend.rebuild_and_publish_loc(workspace.path()).await);
        let message = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap();
        let published: PublishDiagnosticsParams =
            serde_json::from_value(message.params().cloned().unwrap()).unwrap();
        assert_eq!(published.uri.as_str(), uri);
        assert!(!published.diagnostics.iter().any(|d| matches!(
            &d.code, Some(NumberOrString::String(code)) if code == "CW254"
        )));
        assert!(
            published
                .diagnostics
                .iter()
                .any(|d| matches!(
                    &d.code, Some(NumberOrString::String(code)) if code == "CW268"
                ) && !crate::code_action::fixable_span_edits(d).is_empty())
        );
        {
            let fixes = backend.state.fixable_edits.lock();
            let snapshot = fixes.get(&uri).expect("fixable diagnostic retained");
            assert_eq!(
                snapshot.content_hash,
                Some(cwtools_cache::workspace::content_hash(original))
            );
            assert_eq!(backend.state.scan_source_reads.load(Ordering::Relaxed), 0);
        }
        // The existing edit-time hash guard must reject this different disk text.
        std::fs::write(&path, "changed after scan").unwrap();
        let summary = backend.fix_all_workspace_impl().await;
        assert!(summary.contains("stale"), "{summary}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "changed after scan"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn loc_rebuild_skips_a_file_opened_while_it_publishes() {
        let workspace = tempfile::tempdir().unwrap();
        let loc_dir = workspace.path().join("localisation");
        std::fs::create_dir_all(&loc_dir).unwrap();
        for name in ["a", "b"] {
            std::fs::write(
                loc_dir.join(format!("{name}_l_english.yml")),
                format!("l_english:\n {name}_key:0 \"text\"\n"),
            )
            .unwrap();
        }
        let (backend, mut socket) =
            handshaken_backend_with_workspace(&crate::paths::path_to_uri(workspace.path())).await;

        // A first rebuild publishes both closed files, which gives their URIs
        // as the server spells them. The socket holds one message, so each
        // rebuild runs as a task while the test reads.
        let rebuilding = backend.clone();
        let root = workspace.path().to_path_buf();
        let rebuild = tokio::spawn(async move { rebuilding.rebuild_and_publish_loc(&root).await });
        let mut uris = Vec::new();
        for _ in 0..2 {
            let message = socket.next().await.expect("closed loc file publishes");
            let published: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap_or_default())
                    .expect("publishDiagnostics params");
            uris.push(published.uri.to_string());
        }
        rebuild.await.unwrap();

        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        super::diagnostic_publish_test_hook::set(
            &backend,
            Arc::clone(&entered),
            Arc::clone(&release),
        );
        let rebuilding = backend.clone();
        let root = workspace.path().to_path_buf();
        let rebuild = tokio::spawn(async move { rebuilding.rebuild_and_publish_loc(&root).await });
        entered.notified().await;

        // The rebuild has taken its open-file snapshot and is sending the first
        // file, so opening both leaves the second one open before its turn.
        for uri in &uris {
            open_stale_publication_doc(&backend, uri, "l_english:\n edited:0 \"text\"\n");
        }
        release.notify_one();

        let in_flight = socket.next().await.expect("the in-flight file publishes");
        assert_eq!(in_flight.method(), "textDocument/publishDiagnostics");
        rebuild.await.unwrap();
        assert!(
            socket.next().now_or_never().is_none(),
            "disk diagnostics must not publish for a file opened during the rebuild"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rules_reload_skips_an_open_rules_file() {
        let temp = tempfile::tempdir().unwrap();
        let rules = temp.path().join("rules");
        std::fs::create_dir_all(&rules).unwrap();
        let broken = "types = {\n    type[thing] = { path = \"game/thing }\n}\n";
        for name in ["open.cwt", "closed.cwt"] {
            std::fs::write(rules.join(name), broken).unwrap();
        }
        let (backend, mut socket) =
            handshaken_backend_with_workspace(&crate::paths::path_to_uri(temp.path())).await;
        {
            let mut config = backend.state.config.write();
            config.language = "hoi4".to_string();
            config.rules_dir = Some(rules.clone());
            config.refresh_roots();
        }
        backend
            .state
            .handshake_complete
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let open_uri = crate::paths::path_to_uri(&rules.join("open.cwt"));
        open_stale_publication_doc(&backend, &open_uri, broken);

        // The socket holds one message, so the reload runs as a task while the
        // test reads, and a marker says when it is done.
        let loading = backend.clone();
        let dir = rules.clone();
        let load = tokio::spawn(async move {
            loading.load_rules_config(&dir).await;
            loading
                .client
                .log_message(tower_lsp::lsp_types::MessageType::LOG, "reload done")
                .await;
        });
        let mut published = Vec::new();
        loop {
            let message = socket
                .next()
                .await
                .expect("the reload reports to the client");
            let params = message.params().cloned().unwrap_or_default();
            if message.method() == "textDocument/publishDiagnostics" {
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(params).expect("publishDiagnostics params");
                published.push(params.uri);
            } else if params["message"] == "reload done" {
                break;
            }
        }
        load.await.unwrap();

        let closed_uri = crate::paths::path_to_uri(&rules.join("closed.cwt"));
        assert_eq!(
            published,
            [closed_uri.parse().unwrap()],
            "rule diagnostics must not publish over an open rules file"
        );
    }

    #[tokio::test]
    async fn file_rename_waits_for_in_flight_diagnostic_send() {
        let uri = stale_publication_uri();
        let new_uri = if cfg!(windows) {
            "file:///C:/ws/common/ideas/01_ideas.txt".to_string()
        } else {
            "file:///ws/common/ideas/01_ideas.txt".to_string()
        };
        let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;
        open_stale_publication_doc(&backend, &uri, "old text");

        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        super::diagnostic_publish_test_hook::set(
            &backend,
            Arc::clone(&entered),
            Arc::clone(&release),
        );
        let publishing_backend = backend.clone();
        let publishing_uri = uri.clone();
        let diagnostic = |replacement: &str| Diagnostic {
            code: Some(NumberOrString::String("CW253".into())),
            data: Some(crate::code_action::fix_to_data(
                &cwtools_parser::fix::SuggestedFix::replace(
                    "Replace value",
                    cwtools_parser::ast::SourceRange {
                        start: cwtools_parser::ast::SourcePos { line: 1, col: 0 },
                        end: cwtools_parser::ast::SourcePos { line: 1, col: 1 },
                    },
                    replacement,
                ),
            )),
            ..Default::default()
        };
        let publish = tokio::spawn(async move {
            publishing_backend
                .publish_filtered(
                    publishing_uri.parse().unwrap(),
                    vec![diagnostic("current")],
                    Some(1),
                    Some(cwtools_cache::workspace::content_hash("old text")),
                )
                .await;
        });
        entered.notified().await;

        let mut moving = Box::pin(backend.move_open_document(&uri, &new_uri));
        let first_poll =
            std::future::poll_fn(|cx| std::task::Poll::Ready(moving.as_mut().poll(cx))).await;
        assert!(
            first_poll.is_pending(),
            "rename must wait until the in-flight diagnostic send completes"
        );
        assert!(backend.state.documents.lock().contains_key(&uri));
        assert!(backend.state.fixable_edits.lock().contains_key(&uri));

        release.notify_one();
        publish.await.unwrap();
        assert!(moving.await);

        let message = socket.next().await.expect("version 1 diagnostics publish");
        assert_eq!(message.method(), "textDocument/publishDiagnostics");
        let published: PublishDiagnosticsParams =
            serde_json::from_value(message.params().cloned().unwrap_or_default())
                .expect("publishDiagnostics params");
        assert_eq!(published.uri.as_str(), uri.as_str());
        assert_eq!(published.version, Some(1));

        {
            let docs = backend.state.documents.lock();
            assert!(!docs.contains_key(&uri));
            assert!(docs.contains_key(&new_uri));
            assert_eq!(
                docs.content_hash(&new_uri),
                Some(cwtools_cache::workspace::content_hash("old text"))
            );
        }
        {
            let fixes = backend.state.fixable_edits.lock();
            assert!(!fixes.contains_key(&uri));
            let moved = fixes
                .get(&new_uri)
                .expect("fix-all snapshot moves with URI");
            assert_eq!(moved.version, Some(1));
            assert_eq!(moved.entries[0].1.replacement, "current");
        }

        let second_uri = if cfg!(windows) {
            "file:///C:/ws/common/ideas/02_ideas.txt".to_string()
        } else {
            "file:///ws/common/ideas/02_ideas.txt".to_string()
        };
        {
            backend
                .state
                .documents
                .lock()
                .change(&new_uri, 2, Arc::from("newer text"))
                .unwrap();
        }
        assert!(backend.move_open_document(&new_uri, &second_uri).await);
        let fixes = backend.state.fixable_edits.lock();
        assert!(!fixes.contains_key(&new_uri));
        assert!(!fixes.contains_key(&second_uri));
    }

    #[tokio::test]
    async fn did_change_cannot_overtake_an_in_flight_diagnostic_send() {
        let uri = stale_publication_uri();
        let (backend, mut socket) = handshaken_backend_with_workspace(&uri).await;
        open_stale_publication_doc(&backend, &uri, "old text");

        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        super::diagnostic_publish_test_hook::set(
            &backend,
            Arc::clone(&entered),
            Arc::clone(&release),
        );
        let publishing_backend = backend.clone();
        let publishing_uri = uri.clone();
        let publish = tokio::spawn(async move {
            publishing_backend
                .publish_filtered(
                    publishing_uri.parse().unwrap(),
                    Vec::new(),
                    Some(1),
                    Some(cwtools_cache::workspace::content_hash("old text")),
                )
                .await;
        });
        entered.notified().await;

        let params = DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: uri.parse().unwrap(),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "current text".into(),
            }],
        };
        let mut change = Box::pin(backend.did_change_impl(params));
        let first_poll =
            std::future::poll_fn(|cx| std::task::Poll::Ready(change.as_mut().poll(cx))).await;
        assert!(
            first_poll.is_pending(),
            "didChange must wait until the in-flight diagnostic send completes"
        );
        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .map(|doc| doc.version),
            Some(1),
            "the edit must not be processed while the older publication is in flight"
        );

        release.notify_one();
        publish.await.unwrap();
        change.await;

        let message = socket.next().await.expect("version 1 diagnostics publish");
        assert_eq!(message.method(), "textDocument/publishDiagnostics");
        let published: PublishDiagnosticsParams =
            serde_json::from_value(message.params().cloned().unwrap_or_default())
                .expect("publishDiagnostics params");
        assert_eq!(published.version, Some(1));
        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .map(|doc| doc.version),
            Some(2)
        );
    }

    #[test]
    fn is_ignored_uri_respects_engine_baseline() {
        let backend = backend_with_ignore(vec![], Some("file:///ws"));
        assert!(backend.is_ignored_uri("file:///ws/README.txt"));
        assert!(backend.is_ignored_uri("file:///ws/Changelog.txt"));
        assert!(backend.is_ignored_uri("file:///ws/docs/readme.md"));
        assert!(backend.is_ignored_uri("file:///ws/sub/notes.md"));
        assert!(!backend.is_ignored_uri("file:///ws/common/ideas/foo.txt"));
        assert!(!backend.is_ignored_uri("file:///ws/events/kept.txt"));
    }

    #[test]
    fn is_ignored_uri_bare_name_matches_any_depth() {
        let backend = backend_with_ignore(vec!["ignored.txt".into()], Some("file:///ws"));
        assert!(backend.is_ignored_uri("file:///ws/ignored.txt"));
        assert!(backend.is_ignored_uri("file:///ws/common/ignored.txt"));
        assert!(backend.is_ignored_uri("file:///ws/a/b/c/ignored.txt"));
        assert!(!backend.is_ignored_uri("file:///ws/kept.txt"));
    }

    #[test]
    fn is_ignored_uri_path_glob_matches_location() {
        let backend = backend_with_ignore(vec!["**/skip.txt".into()], Some("file:///ws"));
        assert!(backend.is_ignored_uri("file:///ws/skip.txt"));
        assert!(backend.is_ignored_uri("file:///ws/common/skip.txt"));
        assert!(!backend.is_ignored_uri("file:///ws/common/keep.txt"));

        let backend2 = backend_with_ignore(vec!["common/**/skip.txt".into()], Some("file:///ws"));
        assert!(!backend2.is_ignored_uri("file:///ws/skip.txt"));
        assert!(backend2.is_ignored_uri("file:///ws/common/units/skip.txt"));
    }

    #[test]
    fn is_ignored_uri_handles_percent_encoding_and_no_workspace() {
        let backend = backend_with_ignore(vec!["ignored.txt".into()], None);
        assert!(backend.is_ignored_uri("file:///tmp/ignored.txt"));
        let backend2 = backend_with_ignore(vec![], Some("file:///tmp/My%20Mod"));
        assert!(backend2.is_ignored_uri("file:///tmp/My%20Mod/README.txt"));
        assert!(backend2.is_ignored_uri("file:///tmp/My%20Mod/sub/README.txt"));
    }

    #[test]
    fn is_ignored_uri_respects_dir_globs() {
        let backend = backend_with_ignore_and_dirs(
            vec![],
            vec!["scratch".into(), "**/temp".into()],
            Some("file:///ws"),
        );
        assert!(backend.is_ignored_uri("file:///ws/scratch/foo.txt"));
        assert!(backend.is_ignored_uri("file:///ws/common/temp/foo.txt"));
        assert!(!backend.is_ignored_uri("file:///ws/common/keep/foo.txt"));

        let backend2 = backend_with_ignore_and_dirs(
            vec![],
            vec!["common/scratch/**".into()],
            Some("file:///ws"),
        );
        assert!(!backend2.is_ignored_uri("file:///ws/scratch/foo.txt"));
        assert!(backend2.is_ignored_uri("file:///ws/common/scratch/foo.txt"));
    }

    #[test]
    fn clear_ignored_file_state_removes_all_indexes() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = tower_lsp::lsp_types::Url::from_file_path(tmp.path())
            .unwrap()
            .to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        {
            let mut cfg = backend.state.config.write();
            let canon = std::fs::canonicalize(tmp.path()).unwrap();
            cfg.workspace_roots = vec![canon.clone()];
            cfg.refresh_roots();
            cfg.workspace_prefix = Some(crate::paths::workspace_prefix_of(&ws_uri));
        }
        let file_path = tmp.path().join("common/foo.txt");
        std::fs::create_dir_all(file_path.parent().unwrap()).unwrap();
        std::fs::write(&file_path, "").unwrap();
        let uri = tower_lsp::lsp_types::Url::from_file_path(&file_path)
            .unwrap()
            .to_string();
        let table = StringTable::new();
        let parsed = parse_string("my_type = { }", &table);
        {
            let mut info = backend.state.info_service.write();
            Arc::make_mut(&mut info.type_index)
                .file_index
                .claim_workspace("common/foo.txt");
            assert!(info.type_index.file_index.contains("common/foo.txt"));
        }
        backend.state.doc_tokens.write().insert(
            uri.clone(),
            crate::validate::collect_doc_tokens(&parsed, &backend.state.string_table),
        );
        let mut uses = cwtools_validation::references::UsedInstances::default();
        uses.mark("my_type", "foo");
        backend.state.type_uses.write().insert(uri.clone(), uses);
        backend
            .state
            .loc_live_overlay
            .write()
            .insert(uri.clone(), ["loc_key".to_string()].into_iter().collect());
        backend
            .state
            .watched_signatures
            .lock()
            .insert(uri.clone(), (123, 456));
        backend.index_parsed_file(&uri, &parsed, None);
        let rev_before = backend
            .state
            .type_uses_revision
            .load(std::sync::atomic::Ordering::Acquire);
        backend.clear_ignored_file_state(&uri);

        assert_eq!(
            backend.state.info_service.read().export_fingerprint(&uri),
            0,
            "type index must be cleared"
        );
        assert!(!backend.state.doc_tokens.read().contains_key(uri.as_str()));
        assert!(!backend.state.type_uses.read().contains_key(uri.as_str()));
        assert!(
            !backend
                .state
                .loc_live_overlay
                .read()
                .contains_key(uri.as_str())
        );
        assert!(
            !backend
                .state
                .watched_signatures
                .lock()
                .contains_key(uri.as_str())
        );
        assert!(
            !backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("common/foo.txt"),
            "file_index entry must be removed"
        );
        assert!(
            backend
                .state
                .pending_changed_names
                .lock()
                .contains(&name_token_hash("foo")),
            "clear must queue dropped type uses for dependent sweep"
        );
        assert!(
            backend
                .state
                .type_uses_revision
                .load(std::sync::atomic::Ordering::Acquire)
                > rev_before,
            "type_uses_revision must bump"
        );
    }

    #[tokio::test]
    async fn did_close_ignored_clears_index_state() {
        let backend = backend_with_ignore(vec!["ignored.txt".into()], Some("file:///ws"));
        let uri = Url::parse("file:///ws/ignored.txt").unwrap();
        let uri_string = uri.to_string();
        backend
            .state
            .documents
            .lock()
            .open(
                uri_string.clone(),
                ParsedDoc {
                    version: 1,
                    text: Arc::from("my_type = { }"),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        backend
            .state
            .watched_signatures
            .lock()
            .insert(uri_string.clone(), (123, 456));

        backend
            .did_close(tower_lsp::lsp_types::DidCloseTextDocumentParams {
                text_document: tower_lsp::lsp_types::TextDocumentIdentifier { uri },
            })
            .await;

        assert!(!backend.state.documents.lock().contains_key(&uri_string));
        assert!(
            !backend
                .state
                .watched_signatures
                .lock()
                .contains_key(&uri_string)
        );
    }

    #[tokio::test]
    async fn parse_and_validate_ignored_returns_empty_and_clears_index() {
        let backend = backend_with_ignore(vec!["ignored.txt".into()], Some("file:///ws"));
        let uri = "file:///ws/ignored.txt";
        let text = "my_type = { broken }";
        let table = StringTable::new();
        let seed = parse_string("my_type = { }", &table);
        backend.index_parsed_file("file:///ws/common/keep.txt", &seed, None);
        backend.index_parsed_file(uri, &seed, None);
        {
            let mut info = backend.state.info_service.write();
            info.clear_file(uri);
            drop(info);
            backend.index_parsed_file(uri, &seed, None);
        }
        let (diags, ast) = backend
            .parse_and_validate(uri, text, crate::ValidateTrigger::DidOpen, None)
            .await;
        assert!(diags.is_empty(), "ignored file must produce no diagnostics");
        assert!(ast.is_none(), "ignored file must not return an AST");
        assert_eq!(
            backend.state.info_service.read().export_fingerprint(uri),
            0,
            "ignored file must be cleared from the type index"
        );
        assert!(!backend.state.doc_tokens.read().contains_key(uri));
    }

    #[tokio::test]
    async fn index_parsed_file_defensively_skips_ignored() {
        let backend = backend_with_ignore(vec!["README.txt".into()], Some("file:///ws"));
        let uri = "file:///ws/README.txt";
        let parsed = parse_string("x = 1", &StringTable::new());
        backend.index_parsed_file(uri, &parsed, None);
        assert_eq!(
            backend.state.info_service.read().export_fingerprint(uri),
            0,
            "engine-baseline ignored file must never enter the index"
        );
    }

    #[tokio::test]
    async fn validate_parsed_prebuilt_returns_empty_for_ignored() {
        let backend = backend_with_ignore(vec!["ignored.txt".into()], Some("file:///ws"));
        let uri = "file:///ws/ignored.txt";
        let parsed = parse_string("x = 1", &StringTable::new());
        let lines = DocLines::new("x = 1", tower_lsp::lsp_types::PositionEncodingKind::UTF16);
        let diags = backend
            .validate_parsed_prebuilt(
                uri,
                &parsed,
                &std::collections::HashSet::new(),
                &cwtools_rules::rules_types::RuleSet::default(),
                None,
                None,
                &lines,
                true,
            )
            .0;
        assert!(
            diags.is_empty(),
            "prebuilt validation of ignored file must be empty"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn did_open_ignored_is_not_indexed() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec!["ignored.txt".into()], Some(&ws_uri));
        let file_path = tmp.path().join("ignored.txt");
        std::fs::write(&file_path, "").unwrap();
        let uri = Url::from_file_path(&file_path).unwrap();
        backend
            .did_open(tower_lsp::lsp_types::DidOpenTextDocumentParams {
                text_document: tower_lsp::lsp_types::TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "paradox".into(),
                    version: 1,
                    text: "my_type = { }\n".into(),
                },
            })
            .await;
        assert!(backend.state.documents.lock().contains_key(uri.as_str()));
        assert_eq!(
            backend
                .state
                .info_service
                .read()
                .export_fingerprint(uri.as_str()),
            0
        );
        assert!(!backend.state.doc_tokens.read().contains_key(uri.as_str()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn did_change_ignored_clears_index_and_tokens() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec!["ignored.txt".into()], Some(&ws_uri));
        let file_path = tmp.path().join("kept.txt");
        std::fs::create_dir_all(file_path.parent().unwrap()).unwrap();
        std::fs::write(&file_path, "").unwrap();
        let uri = Url::from_file_path(&file_path).unwrap();
        backend
            .did_open(tower_lsp::lsp_types::DidOpenTextDocumentParams {
                text_document: tower_lsp::lsp_types::TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "paradox".into(),
                    version: 1,
                    text: "kept = { }\n".into(),
                },
            })
            .await;
        {
            let mut cfg = backend.state.config.write();
            cfg.ignore_file_patterns = vec!["kept.txt".into()];
        }
        backend
            .did_change(tower_lsp::lsp_types::DidChangeTextDocumentParams {
                text_document: tower_lsp::lsp_types::VersionedTextDocumentIdentifier {
                    uri: uri.clone(),
                    version: 2,
                },
                content_changes: vec![tower_lsp::lsp_types::TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "kept = { changed }\n".into(),
                }],
            })
            .await;
        backend.wait_for_notifications().await;
        assert_eq!(
            backend
                .state
                .info_service
                .read()
                .export_fingerprint(uri.as_str()),
            0
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn revalidate_all_open_docs_ignored_is_cleared_and_kept_stays() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        let ignored_path = tmp.path().join("ignored.txt");
        let kept_path = tmp.path().join("kept.txt");
        std::fs::write(&ignored_path, "").unwrap();
        std::fs::write(&kept_path, "").unwrap();
        let ignored_uri = Url::from_file_path(&ignored_path).unwrap().to_string();
        let kept_uri = Url::from_file_path(&kept_path).unwrap().to_string();
        {
            let mut docs = backend.state.documents.lock();
            docs.open(
                ignored_uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from("ignored = { }"),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
            docs.open(
                kept_uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from("kept = { }"),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        }
        let table = StringTable::new();
        let parsed = parse_string("x = 1", &table);
        backend.state.doc_tokens.write().insert(
            ignored_uri.clone(),
            collect_doc_tokens(&parsed, &backend.state.string_table),
        );
        backend.state.doc_tokens.write().insert(
            kept_uri.clone(),
            collect_doc_tokens(&parsed, &backend.state.string_table),
        );
        {
            let mut info = backend.state.info_service.write();
            let type_index = Arc::make_mut(&mut info.type_index);
            // Workspace claims: the config change must drop only the ignored one (#1067).
            type_index.file_index.claim_workspace("ignored.txt");
            type_index.file_index.claim_workspace("kept.txt");
        }
        {
            let mut cfg = backend.state.config.write();
            cfg.ignore_file_patterns = vec!["ignored.txt".into()];
        }
        backend
            .revalidate_all_open_docs(crate::state::ValidateTrigger::Reindex)
            .await;
        assert!(
            !backend
                .state
                .doc_tokens
                .read()
                .contains_key(ignored_uri.as_str()),
            "ignored open doc must be cleared from doc_tokens"
        );
        assert!(
            backend
                .state
                .doc_tokens
                .read()
                .contains_key(kept_uri.as_str()),
            "kept doc must keep its tokens"
        );
        assert!(
            !backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("ignored.txt"),
            "ignored file_index entry must be removed"
        );
        assert!(
            backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("kept.txt"),
            "kept file_index entry must stay"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn revalidate_open_dependents_skips_ignored() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec!["ignored.txt".into()], Some(&ws_uri));
        let kept_path = tmp.path().join("kept.txt");
        let ignored_path = tmp.path().join("ignored.txt");
        std::fs::write(&kept_path, "").unwrap();
        std::fs::write(&ignored_path, "").unwrap();
        let kept_uri = Url::from_file_path(&kept_path).unwrap().to_string();
        let ignored_uri = Url::from_file_path(&ignored_path).unwrap().to_string();
        let table = StringTable::new();
        let kept_parsed = Arc::new(parse_string("kept = { }", &table));
        let ignored_parsed = Arc::new(parse_string("ignored = { }", &table));
        {
            let mut docs = backend.state.documents.lock();
            docs.open(
                kept_uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from("kept"),
                    ast: Some(kept_parsed.clone()),
                    ast_version: Some(1),
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
            docs.open(
                ignored_uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from("ignored"),
                    ast: Some(ignored_parsed.clone()),
                    ast_version: Some(1),
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        }
        backend.state.doc_tokens.write().insert(
            kept_uri.clone(),
            collect_doc_tokens(&kept_parsed, &backend.state.string_table),
        );
        backend.state.doc_tokens.write().insert(
            ignored_uri.clone(),
            collect_doc_tokens(&ignored_parsed, &backend.state.string_table),
        );
        let token = ignored_parsed
            .arena
            .leaves
            .first()
            .and_then(|l| table.get_string(l.key.lower))
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "ignored".into());
        let changed: NameTokens = name_tokens([token]).collect();
        backend
            .revalidate_open_dependents(&kept_uri, 1, Some(&changed))
            .await;
        assert!(!backend.is_ignored_uri(&kept_uri));
        assert!(backend.is_ignored_uri(&ignored_uri));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn watched_batch_ignored_not_inserted_into_file_index() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec!["ignored.txt".into()], Some(&ws_uri));
        let ignored_path = tmp.path().join("ignored.txt");
        let kept_path = tmp.path().join("kept.txt");
        std::fs::write(&ignored_path, "ignored = { }").unwrap();
        std::fs::write(&kept_path, "kept = { }").unwrap();
        let ignored_uri = Url::from_file_path(&ignored_path).unwrap().to_string();
        let kept_uri = Url::from_file_path(&kept_path).unwrap().to_string();
        {
            let mut info = backend.state.info_service.write();
            Arc::make_mut(&mut info.type_index)
                .file_index
                .insert("dummy.txt");
        }
        let mut changes = std::collections::HashSet::new();
        changes.insert(ignored_uri.clone());
        changes.insert(kept_uri.clone());
        backend.process_watched_batch(changes, vec![]).await;
        assert!(
            !backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("ignored.txt"),
            "watched batch must not index ignored file"
        );
        assert!(
            backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("kept.txt"),
            "watched batch must index kept file"
        );
        assert!(
            !backend
                .state
                .watched_signatures
                .lock()
                .contains_key(ignored_uri.as_str()),
            "ignored watched file must not retain signature"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn watched_batch_resources_update_only_the_file_index() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        let texture = tmp.path().join("gfx/new.dds");
        std::fs::create_dir_all(texture.parent().unwrap()).unwrap();
        std::fs::write(&texture, [0xFF, 0xFE, 0x00]).unwrap();
        let uri = Url::from_file_path(&texture).unwrap().to_string();
        {
            let mut info = backend.state.info_service.write();
            Arc::make_mut(&mut info.type_index)
                .file_index
                .insert("dummy.txt");
        }
        let revision = || backend.state.info_revision.load(Ordering::Relaxed);
        let indexed = || {
            backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("gfx/new.dds")
        };

        let created = std::collections::HashSet::from([uri.clone()]);
        backend.process_watched_batch(created.clone(), vec![]).await;
        assert!(indexed(), "a created resource must reach the file index");
        assert!(
            !backend
                .state
                .watched_signatures
                .lock()
                .contains_key(uri.as_str()),
            "a resource is never read, so it keeps no stat signature"
        );

        let after_create = revision();
        backend.process_watched_batch(created, vec![]).await;
        assert_eq!(
            revision(),
            after_create,
            "re-saving an indexed resource must not touch the index"
        );

        // A delete drops only the workspace's own contribution (#1067): nothing else
        // provides gfx/new.dds here, so the entry must leave and leave a CW113 hole.
        std::fs::remove_file(&texture).unwrap();
        backend
            .process_watched_batch(Default::default(), vec![uri])
            .await;
        assert!(
            !indexed(),
            "a workspace-only resource delete must drop its file-index entry"
        );
        assert!(
            revision() > after_create,
            "dropping an index entry must bump the info revision"
        );

        let ghost = Url::from_file_path(tmp.path().join("gfx/ghost.dds"))
            .unwrap()
            .to_string();
        backend
            .process_watched_batch(std::collections::HashSet::from([ghost]), vec![])
            .await;
        assert!(
            !backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("gfx/ghost.dds"),
            "an event for a file that is gone must not index it"
        );
    }

    /// Loads a `filepath[gfx/]` rule and opens `gfx/ref.gfx` under `workspace` with a
    /// `texturefile` naming `value`, so the file index decides whether it reports CW113.
    /// Returns the document's URI.
    fn open_filepath_dependent(
        backend: &Backend,
        workspace: &std::path::Path,
        value: &str,
    ) -> String {
        let doc_text = format!("spriteType = {{ texturefile = \"{value}\" }}");
        open_filepath_document(backend, workspace, doc_text)
    }

    /// Like `open_filepath_dependent`, with the document body supplied by the caller.
    fn open_filepath_document(
        backend: &Backend,
        workspace: &std::path::Path,
        doc_text: String,
    ) -> String {
        let table = StringTable::new();
        let parsed = parse_string(
            "spriteType = {\n    texturefile = filepath[gfx/]\n}\ntypes = {\n    type[spriteType] = {\n        path = \"gfx\"\n    }\n}\n",
            &table,
        );
        let ruleset = cwtools_rules::rules_converter::ast_to_ruleset(&parsed, &table);
        backend.state.rules.write().ruleset = Some(Arc::new(ruleset));
        let doc_uri = Url::from_file_path(workspace.join("gfx/ref.gfx"))
            .unwrap()
            .to_string();
        // Parse like `parse_and_validate` does, so string ids resolve through the shared table.
        let doc_ast = parse_string(&doc_text, &backend.state.string_table);
        backend
            .state
            .documents
            .lock()
            .open(
                doc_uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(doc_text),
                    ast: Some(Arc::new(doc_ast)),
                    ast_version: Some(1),
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        doc_uri
    }

    /// A workspace-only watched delete (here of a base texture) must drop the file-index
    /// entry so an open dependent's filepath reference reports CW113 (#1067).
    #[tokio::test(flavor = "multi_thread")]
    async fn watched_workspace_delete_reports_cw113_to_open_dependents() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let primary = tmp.path().join("mod");
        std::fs::create_dir_all(primary.join("gfx")).unwrap();
        let texture = primary.join("gfx/thing.dds");
        std::fs::write(&texture, [0x00]).unwrap();
        let ws_uri = Url::from_file_path(&primary).unwrap().to_string();
        let (backend, mut socket) = handshaken_backend_with_workspace(&ws_uri).await;
        let doc_uri = open_filepath_dependent(&backend, &primary, "thing.dds");
        {
            let mut info = backend.state.info_service.write();
            let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
            // Workspace claims: CW113 is gated on a non-empty index, and the delete must
            // drop only thing.dds (#1067).
            file_index.claim_workspace("gfx/other.dds");
            file_index.claim_workspace("gfx/thing.dds");
        }
        let cw113_code =
            |d: &Diagnostic| matches!(d.code, Some(NumberOrString::String(ref c)) if c == "CW113");

        // The reference resolves while the file exists: no CW113 before the delete.
        backend.revalidate_open_dependents("", 0, None).await;
        let clean = socket.next().await.expect("initial dependent publish");
        assert_eq!(clean.method(), "textDocument/publishDiagnostics");
        let clean: PublishDiagnosticsParams =
            serde_json::from_value(clean.params().cloned().unwrap_or_default())
                .expect("publishDiagnostics params");
        assert!(
            !clean.diagnostics.iter().any(cw113_code),
            "the reference must resolve while the file is indexed: {:?}",
            clean.diagnostics
        );

        // Resource events only touch the file index, so the editor refreshes (which drop
        // the semantic token cache) must not run for a texture delete.
        backend.state.semantic_tokens_cache.lock().insert(
            doc_uri.clone(),
            crate::SemanticCacheEntry {
                result_id: "1".to_string(),
                data: Vec::new(),
                hash: 0,
            },
        );
        std::fs::remove_file(&texture).unwrap();
        let texture_uri = Url::from_file_path(&texture).unwrap().to_string();
        backend
            .process_watched_batch(Default::default(), vec![texture_uri.clone()])
            .await;
        assert!(
            !backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("gfx/thing.dds"),
            "a workspace-only delete must drop its file-index entry"
        );
        assert!(
            backend
                .state
                .semantic_tokens_cache
                .lock()
                .contains_key(doc_uri.as_str()),
            "a resource delete must not invalidate semantic tokens"
        );
        let published = socket
            .next()
            .await
            .expect("dependent publish after the delete");
        assert_eq!(published.method(), "textDocument/publishDiagnostics");
        let published: PublishDiagnosticsParams =
            serde_json::from_value(published.params().cloned().unwrap_or_default())
                .expect("publishDiagnostics params");
        assert_eq!(
            published
                .diagnostics
                .iter()
                .filter(|d| cw113_code(d))
                .count(),
            1,
            "the open dependent must report CW113 after the watched delete: {:?}",
            published.diagnostics
        );

        // Re-creating the file restores resolution with no further edit (#1067).
        std::fs::write(&texture, [0x00]).unwrap();
        backend
            .process_watched_batch(
                std::collections::HashSet::from([texture_uri]),
                Default::default(),
            )
            .await;
        assert!(
            backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("gfx/thing.dds"),
            "a re-created file must re-enter the file index"
        );
        let restored = socket
            .next()
            .await
            .expect("dependent publish after re-create");
        assert_eq!(restored.method(), "textDocument/publishDiagnostics");
        let restored: PublishDiagnosticsParams =
            serde_json::from_value(restored.params().cloned().unwrap_or_default())
                .expect("publishDiagnostics params");
        assert!(
            !restored.diagnostics.iter().any(cw113_code),
            "the reference must resolve again after the re-create: {:?}",
            restored.diagnostics
        );
    }

    /// A re-save of an already-owned resource changes nothing, so the InfoService's
    /// retained Arc keeps its identity instead of cloning the whole index (#1067).
    #[tokio::test(flavor = "multi_thread")]
    async fn watched_resource_resave_keeps_the_index_snapshot() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        let texture = tmp.path().join("gfx/new.dds");
        std::fs::create_dir_all(texture.parent().unwrap()).unwrap();
        std::fs::write(&texture, [0xFF, 0xFE, 0x00]).unwrap();
        let uri = Url::from_file_path(&texture).unwrap().to_string();
        {
            let mut info = backend.state.info_service.write();
            Arc::make_mut(&mut info.type_index)
                .file_index
                .insert("dummy.txt");
        }
        let revision = || backend.state.info_revision.load(Ordering::Relaxed);
        let created = std::collections::HashSet::from([uri.clone()]);
        backend.process_watched_batch(created.clone(), vec![]).await;
        let snapshot = Arc::clone(&backend.state.info_service.read().type_index);
        let revision_after_create = revision();

        backend.process_watched_batch(created, vec![]).await;

        assert!(
            Arc::ptr_eq(&snapshot, &backend.state.info_service.read().type_index),
            "an unchanged re-save must not clone the index snapshot"
        );
        assert_eq!(revision(), revision_after_create);
    }

    /// A created resource over a path only the base game provides gains workspace
    /// ownership without adding a key or bumping the revision, and the base game keeps
    /// the path visible after the override's delete (#1067).
    #[tokio::test(flavor = "multi_thread")]
    async fn watched_lower_only_resource_create_claims_ownership() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let primary = tmp.path().join("mod");
        std::fs::create_dir_all(primary.join("gfx")).unwrap();
        let ws_uri = Url::from_file_path(&primary).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        backend.stage_vanilla_payload(cwtools_info::vanilla_cache::VanillaCacheData {
            per_type: std::collections::HashMap::new(),
            aux: cwtools_info::vanilla_cache::VanillaCacheAux {
                file_paths: vec!["gfx/base.dds".to_string()],
                ..Default::default()
            },
        });
        backend.merge_pending_vanilla_index().unwrap();
        let texture = primary.join("gfx/Base.dds");
        std::fs::write(&texture, [0x00]).unwrap();
        let uri = Url::from_file_path(&texture).unwrap().to_string();
        let revision = || backend.state.info_revision.load(Ordering::Relaxed);
        let revision_before = revision();

        backend
            .process_watched_batch(std::collections::HashSet::from([uri.clone()]), vec![])
            .await;

        {
            let index = &backend.state.info_service.read().type_index.file_index;
            assert!(index.contains("gfx/base.dds"));
            assert!(
                index.is_workspace_claimed("gfx/base.dds"),
                "the create must claim the lower-only path, not just leave the key"
            );
        }
        assert_eq!(revision(), revision_before, "no new key, no revision bump");

        std::fs::remove_file(&texture).unwrap();
        backend
            .process_watched_batch(Default::default(), vec![uri])
            .await;
        let index = &backend.state.info_service.read().type_index.file_index;
        assert!(
            index.contains("gfx/base.dds"),
            "the base game keeps the path visible"
        );
        assert!(!index.is_workspace_claimed("gfx/base.dds"));
    }

    /// The file index ignores case, so a rename that only changes case reaches the batch
    /// as a delete of the old spelling plus a create of the new one. The delete must run
    /// before the create claims the key, or it releases the key the file still needs
    /// and leaves a false CW113 (#1067).
    #[tokio::test(flavor = "multi_thread")]
    async fn watched_case_variant_resource_rename_stays_indexed() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        let renamed = tmp.path().join("gfx/thing.dds");
        std::fs::create_dir_all(renamed.parent().unwrap()).unwrap();
        std::fs::write(&renamed, [0x00]).unwrap();
        {
            let mut info = backend.state.info_service.write();
            let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
            file_index.claim_workspace("gfx/Thing.dds");
            file_index.claim_workspace("gfx/other.dds");
        }
        let created = Url::from_file_path(&renamed).unwrap().to_string();
        let deleted = Url::from_file_path(tmp.path().join("gfx/Thing.dds"))
            .unwrap()
            .to_string();

        backend
            .process_watched_batch(std::collections::HashSet::from([created]), vec![deleted])
            .await;

        let info = backend.state.info_service.read();
        let file_index = &info.type_index.file_index;
        assert!(
            file_index.contains("gfx/thing.dds"),
            "the renamed file still exists, so its key must stay indexed"
        );
        assert!(file_index.is_workspace_claimed("gfx/thing.dds"));
    }

    /// A delete the workspace never contributed (a base-game-only path, or an ignored
    /// file) changes nothing, so it must not clone an index snapshot a reader still
    /// holds (#1067).
    #[tokio::test(flavor = "multi_thread")]
    async fn watched_resource_delete_of_an_unowned_path_keeps_the_index_snapshot() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        std::fs::create_dir_all(tmp.path().join("gfx")).unwrap();
        {
            let mut info = backend.state.info_service.write();
            let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
            file_index.claim_workspace("gfx/other.dds");
            file_index.add_paths(["gfx/base.dds".to_string()]);
        }
        let snapshot = Arc::clone(&backend.state.info_service.read().type_index);
        let revision = backend.state.info_revision.load(Ordering::Relaxed);
        let base = Url::from_file_path(tmp.path().join("gfx/base.dds"))
            .unwrap()
            .to_string();

        backend
            .process_watched_batch(Default::default(), vec![base])
            .await;

        let info = backend.state.info_service.read();
        assert!(
            Arc::ptr_eq(&snapshot, &info.type_index),
            "an unowned delete must not clone the index snapshot"
        );
        assert!(info.type_index.file_index.contains("gfx/base.dds"));
        assert_eq!(
            backend.state.info_revision.load(Ordering::Relaxed),
            revision
        );
    }

    fn file_uri(dir: &std::path::Path, rel: &str) -> String {
        Url::from_file_path(dir.join(rel)).unwrap().to_string()
    }

    /// A folder delete reaches the server as one event for the folder. The workspace's
    /// keys below it go on whole path segments, and so does the script, loc and signature
    /// state of the files the server knew inside it (#1092).
    #[tokio::test(flavor = "multi_thread")]
    async fn watched_folder_delete_clears_what_the_server_held_below_it() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        let pack = tmp.path().join("gfx/pack");
        std::fs::create_dir_all(pack.join("sub")).unwrap();
        std::fs::remove_dir_all(&pack).unwrap();
        let script_in = file_uri(tmp.path(), "gfx/pack/sub/defs.gfx");
        let script_out = file_uri(tmp.path(), "gfx/packed/defs.gfx");
        let loc_in = file_uri(tmp.path(), "gfx/pack/localisation/l_english.yml");
        {
            let mut info = backend.state.info_service.write();
            for uri in [&script_in, &script_out] {
                info.files
                    .insert(uri.clone(), cwtools_info::FileInfo::default());
            }
            let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
            for key in [
                "gfx/pack/a.dds",
                "gfx/pack/sub/b.dds",
                "gfx/packed/c.dds",
                "gfx/other.dds",
            ] {
                file_index.claim_workspace(key);
            }
            file_index.add_paths(["gfx/pack/base.dds".to_string()]);
        }
        backend
            .state
            .watched_signatures
            .lock()
            .insert(script_in.clone(), (1, 1));
        backend
            .loc_watched_overlay_mut()
            .insert(loc_in.clone(), ["PACK_KEY".to_string()].into());
        backend.state.loc_locations.write().insert(
            Arc::from("PACK_KEY"),
            &Arc::from(loc_in.as_str()),
            0,
            true,
        );
        backend.state.loc_text.write().insert(
            Arc::from("PACK_KEY"),
            &loc_in,
            cwtools_localization::Lang::English,
            "Pack".into(),
        );

        backend
            .process_watched_batch(Default::default(), vec![file_uri(tmp.path(), "gfx/pack")])
            .await;

        let info = backend.state.info_service.read();
        let file_index = &info.type_index.file_index;
        for gone in ["gfx/pack/a.dds", "gfx/pack/sub/b.dds"] {
            assert!(!file_index.contains(gone), "{gone} must leave the index");
        }
        for kept in ["gfx/packed/c.dds", "gfx/other.dds", "gfx/pack/base.dds"] {
            assert!(file_index.contains(kept), "{kept} must stay in the index");
        }
        assert!(!info.files.contains_key(&script_in));
        assert!(info.files.contains_key(&script_out));
        assert!(
            !backend
                .state
                .watched_signatures
                .lock()
                .contains_key(&script_in)
        );
        assert!(
            !backend
                .state
                .loc_watched_overlay
                .read()
                .contains_key(&loc_in)
        );
        assert!(!backend.state.loc_locations.read().contains_key("PACK_KEY"));
        assert!(backend.state.loc_text.read().get("PACK_KEY").is_none());
    }

    /// A delete that names nothing the server knew leaves the index snapshot alone, as
    /// a folder, and as a file whose parent folder is gone too (#1092).
    #[tokio::test(flavor = "multi_thread")]
    async fn watched_delete_of_an_unknown_folder_keeps_the_index_snapshot() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        {
            let mut info = backend.state.info_service.write();
            Arc::make_mut(&mut info.type_index)
                .file_index
                .claim_workspace("gfx/other.dds");
        }
        let snapshot = Arc::clone(&backend.state.info_service.read().type_index);
        let revision = backend.state.info_revision.load(Ordering::Relaxed);

        backend
            .process_watched_batch(
                Default::default(),
                vec![
                    file_uri(tmp.path(), "gfx/nothing"),
                    file_uri(tmp.path(), "gfx/nothing/deeper/ghost.dds"),
                ],
            )
            .await;

        assert!(Arc::ptr_eq(
            &snapshot,
            &backend.state.info_service.read().type_index
        ));
        assert_eq!(
            backend.state.info_revision.load(Ordering::Relaxed),
            revision
        );
    }

    /// A folder event for a path that still exists is stale: nothing below it is gone.
    #[tokio::test(flavor = "multi_thread")]
    async fn watched_delete_of_a_folder_that_exists_releases_nothing() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        std::fs::create_dir_all(tmp.path().join("gfx/pack")).unwrap();
        {
            let mut info = backend.state.info_service.write();
            let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
            file_index.claim_workspace("gfx/pack/a.dds");
        }

        backend
            .process_watched_batch(Default::default(), vec![file_uri(tmp.path(), "gfx/pack")])
            .await;

        let info = backend.state.info_service.read();
        assert!(info.type_index.file_index.contains("gfx/pack/a.dds"));
    }

    /// Per-file deletes can outrun their parent folder's removal, so neither the file
    /// nor its parent canonicalizes. The rel still resolves, and only inside the
    /// workspace (#1092).
    #[tokio::test(flavor = "multi_thread")]
    async fn watched_deletes_resolve_when_the_parent_folder_is_gone() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let primary = tmp.path().join("mod");
        let outside = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let ws_uri = Url::from_file_path(&primary).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        {
            let mut info = backend.state.info_service.write();
            let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
            file_index.claim_workspace("gfx/deep/er/a.dds");
            file_index.claim_workspace("gfx/other.dds");
        }
        let owned = |rel: &str| {
            backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .is_workspace_owned(rel)
        };

        backend
            .process_watched_batch(
                Default::default(),
                vec![file_uri(&outside, "gfx/deep/er/a.dds")],
            )
            .await;
        assert!(owned("gfx/deep/er/a.dds"), "outside the workspace");

        backend
            .process_watched_batch(
                Default::default(),
                vec![file_uri(&primary, "gfx/deep/er/a.dds")],
            )
            .await;
        assert!(!owned("gfx/deep/er/a.dds"));
        assert!(owned("gfx/other.dds"));
    }

    /// Same contract for an ignored file the workspace never indexed: its state clear
    /// runs on every edit event, so it must not clone the index snapshot (#1067).
    #[test]
    fn clear_ignored_file_state_of_an_unowned_path_keeps_the_index_snapshot() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        std::fs::create_dir_all(tmp.path().join("gfx")).unwrap();
        {
            let mut info = backend.state.info_service.write();
            Arc::make_mut(&mut info.type_index)
                .file_index
                .claim_workspace("gfx/other.dds");
        }
        let snapshot = Arc::clone(&backend.state.info_service.read().type_index);
        let ignored = Url::from_file_path(tmp.path().join("gfx/skipped.dds"))
            .unwrap()
            .to_string();

        backend.clear_ignored_file_state(&ignored);

        assert!(
            Arc::ptr_eq(&snapshot, &backend.state.info_service.read().type_index),
            "clearing an unowned ignored file must not clone the index snapshot"
        );
    }

    /// The #1067 acceptance through the script delete path: deleting a workspace `.gfx`
    /// that overrides a base-game file leaves a filepath reference to it clean on the
    /// next validation, with no reindex.
    #[tokio::test(flavor = "multi_thread")]
    async fn watched_script_override_delete_keeps_filepath_references_clean() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let primary = tmp.path().join("mod");
        std::fs::create_dir_all(primary.join("gfx")).unwrap();
        let script = primary.join("gfx/thing.gfx");
        std::fs::write(&script, "# override\n").unwrap();
        let ws_uri = Url::from_file_path(&primary).unwrap().to_string();
        let (backend, mut socket) = handshaken_backend_with_workspace(&ws_uri).await;
        backend.stage_vanilla_payload(cwtools_info::vanilla_cache::VanillaCacheData {
            per_type: std::collections::HashMap::new(),
            aux: cwtools_info::vanilla_cache::VanillaCacheAux {
                // A second path keeps the index non-empty, which CW113 is gated on.
                file_paths: vec!["gfx/thing.gfx".to_string(), "gfx/other.gfx".to_string()],
                ..Default::default()
            },
        });
        backend.merge_pending_vanilla_index().unwrap();
        let doc_uri = open_filepath_dependent(&backend, &primary, "thing.gfx");
        assert!(
            backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .is_workspace_claimed("gfx/thing.gfx"),
            "setup: the workspace override owns the path"
        );

        std::fs::remove_file(&script).unwrap();
        let script_uri = Url::from_file_path(&script).unwrap().to_string();
        // A script delete publishes empty diagnostics for the deleted file, and the client
        // channel holds one message, so the batch needs a reader to finish.
        let (_, deleted_publish) = tokio::join!(
            backend.process_watched_batch(Default::default(), vec![script_uri.clone()]),
            socket.next(),
        );
        let deleted_publish = deleted_publish.expect("publish for the deleted file");
        assert_eq!(deleted_publish.method(), "textDocument/publishDiagnostics");
        // Read alongside the revalidation: a batch that dropped the key sweeps the
        // dependents itself and leaves its publish queued, which would block this one.
        let (_, published) = tokio::join!(
            backend.revalidate_open_dependents("", 0, None),
            socket.next(),
        );
        let published = published.expect("dependent publish");
        assert_eq!(published.method(), "textDocument/publishDiagnostics");
        let published: PublishDiagnosticsParams =
            serde_json::from_value(published.params().cloned().unwrap_or_default())
                .expect("publishDiagnostics params");
        assert_eq!(published.uri.as_str(), doc_uri);
        assert!(
            !published
                .diagnostics
                .iter()
                .any(|d| matches!(d.code, Some(NumberOrString::String(ref c)) if c == "CW113")),
            "the base game still provides the file, so the reference must stay clean: {:?}",
            published.diagnostics
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn watched_batch_skips_resources_under_the_excluded_root_folder() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore(vec![], Some(&ws_uri));
        let skipped = tmp.path().join("resources/shot.png");
        let nested = tmp.path().join("gfx/resources/shot.png");
        for path in [&skipped, &nested] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, [0x00]).unwrap();
        }
        {
            let mut info = backend.state.info_service.write();
            Arc::make_mut(&mut info.type_index)
                .file_index
                .insert("dummy.txt");
        }

        let changes = [&skipped, &nested]
            .map(|path| Url::from_file_path(path).unwrap().to_string())
            .into_iter()
            .collect();
        backend.process_watched_batch(changes, vec![]).await;

        let info = backend.state.info_service.read();
        let index = &info.type_index.file_index;
        assert!(
            !index.contains("resources/shot.png"),
            "discovery skips a root-level resources folder"
        );
        assert!(
            index.contains("gfx/resources/shot.png"),
            "only the root-level folder is excluded"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn watched_batch_ignored_dir_not_inserted_into_file_index() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let backend = backend_with_ignore_and_dirs(vec![], vec!["scratch".into()], Some(&ws_uri));
        let ignored_path = tmp.path().join("scratch/ignored.txt");
        let kept_path = tmp.path().join("kept.txt");
        std::fs::create_dir_all(ignored_path.parent().unwrap()).unwrap();
        std::fs::write(&ignored_path, "ignored = { }").unwrap();
        std::fs::write(&kept_path, "kept = { }").unwrap();
        let ignored_uri = Url::from_file_path(&ignored_path).unwrap().to_string();
        let kept_uri = Url::from_file_path(&kept_path).unwrap().to_string();
        {
            let mut info = backend.state.info_service.write();
            Arc::make_mut(&mut info.type_index)
                .file_index
                .insert("dummy.txt");
        }
        let mut changes = std::collections::HashSet::new();
        changes.insert(ignored_uri.clone());
        changes.insert(kept_uri.clone());
        backend.process_watched_batch(changes, vec![]).await;
        assert!(
            !backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("scratch/ignored.txt"),
            "watched batch must not index file under ignored directory"
        );
        assert!(
            backend
                .state
                .info_service
                .read()
                .type_index
                .file_index
                .contains("kept.txt"),
            "watched batch must index kept file"
        );
        assert!(
            !backend
                .state
                .watched_signatures
                .lock()
                .contains_key(ignored_uri.as_str()),
            "ignored watched file must not retain signature"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn superseded_validation_waiting_for_a_permit_skips_stale_text() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/ideas/edit.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        open_stale_publication_doc(&backend, &uri, "obsolete = {");
        let held = backend
            .state
            .validation_permits
            .acquire_many(2)
            .await
            .unwrap();
        let never_cancelled = CancelFlag::default();
        let stale = backend.debounced_validate(
            uri.clone(),
            1,
            0,
            crate::ValidateTrigger::DidChange,
            &never_cancelled,
        );
        tokio::pin!(stale);
        assert!(futures_util::poll!(&mut stale).is_pending());

        backend
            .state
            .documents
            .lock()
            .change(&uri, 2, Arc::from("current = { cost = 1 }"))
            .unwrap();
        drop(held);
        tokio::time::timeout(std::time::Duration::from_secs(5), stale)
            .await
            .unwrap();
        assert!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .unwrap()
                .ast
                .is_none()
        );

        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            backend.debounced_validate(
                uri.clone(),
                2,
                0,
                crate::ValidateTrigger::DidChange,
                &never_cancelled,
            ),
        )
        .await
        .expect("the current validation must finish");
        let mut publications = Vec::new();
        while let Some(Some(message)) = socket.next().now_or_never() {
            if message.method() == "textDocument/publishDiagnostics" {
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(message.params().cloned().unwrap()).unwrap();
                publications.push(params);
            }
        }
        assert_eq!(publications.len(), 1);
        assert_eq!(publications[0].uri.as_str(), uri);
        assert_eq!(publications[0].version, Some(2));
        assert!(publications[0].diagnostics.is_empty());
        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .unwrap()
                .ast_version,
            Some(2)
        );
        assert_eq!(backend.state.validation_permits.available_permits(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn superseded_validation_cannot_replace_current_document_tokens() {
        use crate::state::{HoldGate, HoldPoint};

        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/ideas/edit.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        open_stale_publication_doc(&backend, &uri, "old = { ref = obsolete_name }");

        let gate = HoldGate::new(HoldPoint::ValidateBeforeAcceptance);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let worker = backend.clone();
        let old_uri = uri.clone();
        let old = tokio::spawn(async move {
            worker
                .debounced_validate(
                    old_uri,
                    1,
                    0,
                    crate::ValidateTrigger::DidChange,
                    &CancelFlag::default(),
                )
                .await;
        });
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("old validation did not reach acceptance");
        }
        backend
            .state
            .documents
            .lock()
            .change(&uri, 2, Arc::from("new = { ref = current_name }"))
            .unwrap();
        backend
            .debounced_validate(
                uri.clone(),
                2,
                0,
                crate::ValidateTrigger::DidChange,
                &CancelFlag::default(),
            )
            .await;
        gate.release();
        old.await.unwrap();

        let current = doc_token_hash("current_name");
        let obsolete = doc_token_hash("obsolete_name");
        {
            let tokens = backend.state.doc_tokens.read();
            let tokens = tokens.get(&uri).expect("current tokens");
            assert!(tokens.contains(&current));
            assert!(!tokens.contains(&obsolete));
        }

        while let Some(Some(_)) = socket.next().now_or_never() {}
        assert!(
            backend
                .revalidate_open_dependents("", 0, Some(&NameTokens::from_iter([current])))
                .await
        );
        let mut published = false;
        while let Some(Some(message)) = socket.next().now_or_never() {
            if message.method() == "textDocument/publishDiagnostics" {
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(message.params().cloned().unwrap()).unwrap();
                published |= params.uri.as_str() == uri && params.version == Some(2);
            }
        }
        assert!(
            published,
            "the current name must select the document for a sweep"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn superseded_in_flight_validation_publishes_only_the_latest_edit() {
        use crate::state::{HoldGate, HoldPoint};

        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/ideas/edit.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset =
            Some(Arc::new(cwtools_rules::rules_types::RuleSet::default()));
        let spare = backend.state.validation_permits.acquire().await.unwrap();
        let gate = HoldGate::new(HoldPoint::ValidatePrepared);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        backend
            .did_open_impl(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: Url::parse(&uri).unwrap(),
                    language_id: "paradox".into(),
                    version: 1,
                    text: "obsolete = {".into(),
                },
            })
            .await;
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("the first validation must reach its synchronous phase");
        }
        let first = backend
            .state
            .debounce_handles
            .lock()
            .get(&uri)
            .unwrap()
            .abort
            .clone();
        let change = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            backend.did_change_impl(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: Url::parse(&uri).unwrap(),
                    version: 2,
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "current = { cost = 1 }".into(),
                }],
            }),
        )
        .await;
        let first_still_running = !first.is_finished();
        let permits_while_held = backend.state.validation_permits.available_permits();
        gate.release();
        change.expect("accepting a new edit must not wait for synchronous validation");
        assert!(
            first_still_running,
            "the stale validation must still be parked"
        );
        assert_eq!(
            permits_while_held, 0,
            "both validation permits must be in use"
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !first.is_finished() || !backend.state.debounce_handles.lock().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("validation permits and debounce tasks must recover");

        let mut publications = Vec::new();
        while let Some(Some(message)) = socket.next().now_or_never() {
            if message.method() == "textDocument/publishDiagnostics" {
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(message.params().cloned().unwrap()).unwrap();
                publications.push(params);
            }
        }
        assert_eq!(publications.len(), 1);
        assert_eq!(publications[0].uri.as_str(), uri);
        assert_eq!(publications[0].version, Some(2));
        assert!(publications[0].diagnostics.is_empty());
        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .unwrap()
                .ast_version,
            Some(2)
        );
        assert_eq!(backend.state.validation_permits.available_permits(), 1);
        drop(spare);
        assert_eq!(backend.state.validation_permits.available_permits(), 2);
    }

    /// A `should_be_used` type, so validation installs tracked `<thing>` uses.
    const TRACKING_RULES: &str = r#"
types = {
    type[thing] = { path = "game/common/things" should_be_used = yes }
    type[user] = { path = "game/common/users" }
}
thing = { x = scalar }
user = { uses = <thing> }
"#;

    fn tracking_ruleset() -> RuleSet {
        let table = cwtools_string_table::string_table::StringTable::new();
        cwtools_rules::rules_converter::ast_to_ruleset(
            &parse_string(TRACKING_RULES, &table),
            &table,
        )
    }

    /// The tracked type uses installed for `uri`, by instance name.
    fn installed_use_names(backend: &Backend, uri: &str) -> Vec<String> {
        let store = backend.state.type_uses.read();
        let Some(uses) = store.get(uri) else {
            return Vec::new();
        };
        let mut names: Vec<String> = uses
            .changed_names(&UsedInstances::default())
            .into_iter()
            .collect();
        names.sort();
        names
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn candidate_uses_replace_previous_uses_for_unused_diagnostics() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
        let (backend, _) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        let table = cwtools_string_table::string_table::StringTable::new();
        let rules = TRACKING_RULES.replace("thing = { x = scalar }", "thing = { uses = <thing> }");
        backend.state.rules.write().ruleset = Some(Arc::new(
            cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(&rules, &table), &table),
        ));
        let mut previous = UsedInstances::default();
        previous.mark("thing", "t2");
        backend
            .state
            .type_uses
            .write()
            .insert(uri.clone(), previous);
        let cancel = CancelFlag::default();
        let (diagnostics, script) = backend
            .parse_and_validate_cancellable(
                &uri,
                "t1 = { uses = t1 }\nt2 = {}",
                crate::ValidateTrigger::DidChange,
                None,
                &cancel,
            )
            .await
            .unwrap();
        assert!(
            script.unwrap().covered_export_revision.is_none(),
            "tracked validation must revisit the source if uses can change concurrently"
        );
        let unused: Vec<_> = diagnostics
            .iter()
            .filter(|d| {
                d.code
                    .as_ref()
                    .is_some_and(|c| matches!(c, tower_lsp::lsp_types::NumberOrString::String(code) if code == "CW239"))
            })
            .collect();
        assert_eq!(unused.len(), 1, "{diagnostics:?}");
        assert!(unused[0].message.contains("t2"), "{unused:?}");
        assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn renaming_out_of_a_type_path_publishes_missing_references() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let source = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
        let renamed = crate::paths::path_to_uri(&workspace.path().join("other/t.txt"));
        let other = crate::paths::path_to_uri(&workspace.path().join("common/things/other.txt"));
        let dependent = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        let other_ast = parse_string("t2 = {}", &backend.state.string_table);
        backend.index_parsed_file(&other, &other_ast, None);
        Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
        open_stale_publication_doc(&backend, &source, "t1 = {}");
        open_stale_publication_doc(&backend, &dependent, "u = { uses = t1 }");
        let publications = Arc::new(Mutex::new(Vec::<PublishDiagnosticsParams>::new()));
        let results = Arc::clone(&publications);
        let drain = tokio::spawn(async move {
            while let Some(message) = socket.next().await {
                if message.method() == "textDocument/publishDiagnostics" {
                    results
                        .lock()
                        .push(serde_json::from_value(message.params().cloned().unwrap()).unwrap());
                }
            }
        });
        for uri in [&source, &dependent] {
            backend
                .debounced_validate(
                    uri.clone(),
                    1,
                    0,
                    crate::ValidateTrigger::DidOpen,
                    &CancelFlag::default(),
                )
                .await;
        }
        publications.lock().clear();
        backend
            .did_rename_files(RenameFilesParams {
                files: vec![FileRename {
                    old_uri: source,
                    new_uri: renamed,
                }],
            })
            .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if publications.lock().iter().any(|p| {
                    p.uri.as_str() == dependent
                        && p.diagnostics.iter().any(|d| {
                            d.code == Some(NumberOrString::String("CW500".into()))
                                && d.message.contains("t1")
                        })
                }) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("a renamed-away definition must publish missing dependent references");
        drain.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn pending_export_sweep_publishes_dependent_diagnostics() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let source = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
        let dependent = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        let old = parse_string("t1 = {}", &backend.state.string_table);
        backend.index_parsed_file(&source, &old, None);
        let changed = "t2 = {}";
        let changed_ast = Arc::new(parse_string(changed, &backend.state.string_table));
        let dependent_text = "u = { uses = t1 }";
        let dependent_ast = Arc::new(parse_string(dependent_text, &backend.state.string_table));
        {
            let mut docs = backend.state.documents.lock();
            for (uri, text, ast) in [
                (&source, changed, changed_ast.clone()),
                (&dependent, dependent_text, dependent_ast),
            ] {
                docs.open(
                    uri.clone(),
                    crate::state::ParsedDoc {
                        version: 1,
                        text: Arc::from(text),
                        ast: Some(ast),
                        ast_version: Some(1),
                        ast_source_bytes: text.len(),
                        loc_cache: None,
                    },
                )
                .unwrap();
            }
        }
        backend.index_parsed_file(&source, &changed_ast, Some(1));
        Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
        let mut publications = Vec::new();
        let sweep = backend.sweep_pending_exports(0);
        tokio::pin!(sweep);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                tokio::select! {
                    _ = &mut sweep => break,
                    message = socket.next() => {
                        let message = message.unwrap();
                        if message.method() == "textDocument/publishDiagnostics" {
                            publications.push(serde_json::from_value::<PublishDiagnosticsParams>(message.params().cloned().unwrap()).unwrap());
                        }
                    }
                }
            }
        }).await.expect("the sweep must finish");
        while let Some(Some(message)) = socket.next().now_or_never() {
            if message.method() == "textDocument/publishDiagnostics" {
                publications.push(
                    serde_json::from_value::<PublishDiagnosticsParams>(
                        message.params().cloned().unwrap(),
                    )
                    .unwrap(),
                );
            }
        }
        let dependent_result = publications
            .iter()
            .find(|p| p.uri.as_str() == dependent)
            .unwrap();
        assert!(
            !dependent_result.diagnostics.is_empty(),
            "removed t1 must be diagnosed"
        );
        assert!(!backend.state.pending_export_sweep.lock().pending);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn pending_export_sweep_preserves_inline_suppression() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let source = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
        let dependent = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        let old = parse_string("t1 = {}", &backend.state.string_table);
        backend.index_parsed_file(&source, &old, None);
        let changed = "t2 = {}";
        let changed_ast = Arc::new(parse_string(changed, &backend.state.string_table));
        let dependent_text = "u = { uses = t1 } # cwtools-ignore CW500";
        let dependent_ast = Arc::new(parse_string(dependent_text, &backend.state.string_table));
        {
            let mut docs = backend.state.documents.lock();
            for (uri, text, ast) in [
                (&source, changed, changed_ast.clone()),
                (&dependent, dependent_text, dependent_ast),
            ] {
                docs.open(
                    uri.clone(),
                    crate::state::ParsedDoc {
                        version: 1,
                        text: Arc::from(text),
                        ast: Some(ast),
                        ast_version: Some(1),
                        ast_source_bytes: text.len(),
                        loc_cache: None,
                    },
                )
                .unwrap();
            }
        }
        backend.index_parsed_file(&source, &changed_ast, Some(1));
        Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
        let mut publications = Vec::new();
        let sweep = backend.sweep_pending_exports(0);
        tokio::pin!(sweep);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                tokio::select! {
                    _ = &mut sweep => break,
                    message = socket.next() => {
                        let message = message.unwrap();
                        if message.method() == "textDocument/publishDiagnostics" {
                            publications.push(serde_json::from_value::<PublishDiagnosticsParams>(message.params().cloned().unwrap()).unwrap());
                        }
                    }
                }
            }
        }).await.expect("the sweep must finish");
        while let Some(Some(message)) = socket.next().now_or_never() {
            if message.method() == "textDocument/publishDiagnostics" {
                publications.push(
                    serde_json::from_value::<PublishDiagnosticsParams>(
                        message.params().cloned().unwrap(),
                    )
                    .unwrap(),
                );
            }
        }
        let dependent_result = publications
            .iter()
            .find(|p| p.uri.as_str() == dependent)
            .unwrap();
        assert!(
            dependent_result
                .diagnostics
                .iter()
                .all(|d| !matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW500")),
            "inline suppression must survive the dependent sweep"
        );
        assert!(!backend.state.pending_export_sweep.lock().pending);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn superseded_index_change_revalidates_open_dependent() {
        use crate::state::{HoldGate, HoldPoint};
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let source = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
        let dependent = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        let old = "t1 = {}";
        let old_ast = Arc::new(parse_string(old, &backend.state.string_table));
        backend.index_parsed_file(&source, &old_ast, None);
        Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
        let dep_text = "u = { uses = t1 }";
        let dep_ast = Arc::new(parse_string(dep_text, &backend.state.string_table));
        {
            let mut docs = backend.state.documents.lock();
            for (uri, text, ast) in [(&source, old, old_ast), (&dependent, dep_text, dep_ast)] {
                docs.open(
                    uri.clone(),
                    crate::state::ParsedDoc {
                        version: 1,
                        text: Arc::from(text),
                        ast: Some(ast),
                        ast_version: Some(1),
                        ast_source_bytes: text.len(),
                        loc_cache: None,
                    },
                )
                .unwrap();
            }
        }
        let publications = Arc::new(Mutex::new(Vec::new()));
        let results = publications.clone();
        let drain = tokio::spawn(async move {
            while let Some(message) = socket.next().await {
                if message.method() == "textDocument/publishDiagnostics" {
                    results.lock().push(
                        serde_json::from_value::<PublishDiagnosticsParams>(
                            message.params().cloned().unwrap(),
                        )
                        .unwrap(),
                    );
                }
            }
        });
        let gate = HoldGate::new(HoldPoint::ValidatePrepared);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let change = |version| DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: Url::parse(&source).unwrap(),
                version,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "t2 = {}".into(),
            }],
        };
        backend.did_change_impl(change(2)).await;
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("first edit did not reach validation");
        }
        backend.did_change_impl(change(3)).await;
        gate.release();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if backend.state.debounce_handles.lock().is_empty() && publications.lock().iter().any(|p| p.uri.as_str() == dependent && p.diagnostics.iter().any(|d| matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW500"))) { break; }
                tokio::task::yield_now().await;
            }
        }).await.expect("dependent must receive the missing-type diagnostic after supersession");
        drain.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn closing_after_cancelled_index_change_revalidates_open_dependent() {
        use crate::state::{HoldGate, HoldPoint};
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let source = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
        let dependent = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        let old = "t1 = {}";
        let old_ast = Arc::new(parse_string(old, &backend.state.string_table));
        backend.index_parsed_file(&source, &old_ast, None);
        Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;
        let dep_text = "u = { uses = t1 }";
        let dep_ast = Arc::new(parse_string(dep_text, &backend.state.string_table));
        {
            let mut docs = backend.state.documents.lock();
            for (uri, text, ast) in [(&source, old, old_ast), (&dependent, dep_text, dep_ast)] {
                docs.open(
                    uri.clone(),
                    crate::state::ParsedDoc {
                        version: 1,
                        text: Arc::from(text),
                        ast: Some(ast),
                        ast_version: Some(1),
                        ast_source_bytes: text.len(),
                        loc_cache: None,
                    },
                )
                .unwrap();
            }
        }
        let publications = Arc::new(Mutex::new(Vec::new()));
        let results = publications.clone();
        let drain = tokio::spawn(async move {
            while let Some(message) = socket.next().await {
                if message.method() == "textDocument/publishDiagnostics" {
                    results.lock().push(
                        serde_json::from_value::<PublishDiagnosticsParams>(
                            message.params().cloned().unwrap(),
                        )
                        .unwrap(),
                    );
                }
            }
        });
        let gate = HoldGate::new(HoldPoint::ValidatePrepared);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let change = |version| DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: Url::parse(&source).unwrap(),
                version,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "t2 = {}".into(),
            }],
        };
        backend.did_change_impl(change(2)).await;
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("first edit did not reach validation");
        }
        std::fs::create_dir_all(workspace.path().join("common/things")).unwrap();
        std::fs::write(workspace.path().join("common/things/t.txt"), "t2 = {}").unwrap();
        let close_backend = backend.clone();
        let close_uri = Url::parse(&source).unwrap();
        let closing = tokio::spawn(async move {
            close_backend
                .did_close_impl(DidCloseTextDocumentParams {
                    text_document: TextDocumentIdentifier { uri: close_uri },
                })
                .await;
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let cancelled = backend
                    .state
                    .debounce_handles
                    .lock()
                    .get(&source)
                    .is_none_or(|task| task.cancel_flag.is_cancelled());
                if cancelled {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("close must cancel the held validation");
        gate.release();
        closing.await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if backend.state.debounce_handles.lock().is_empty() && publications.lock().iter().any(|p| p.uri.as_str() == dependent && p.diagnostics.iter().any(|d| matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW500"))) { break; }
                tokio::task::yield_now().await;
            }
        }).await.expect("dependent must receive the missing-type diagnostic after close");
        drain.abort();
    }

    /// Snapshot the sweep while an edit has current text but only the old AST.
    /// Let the document's own validation finish before releasing the sweep.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stale_ast_sweep_cannot_publish_or_replace_newer_validation() {
        use crate::state::{HoldGate, HoldPoint};
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let definitions = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        let definitions_ast = parse_string("t2 = {}", &backend.state.string_table);
        backend.index_parsed_file(&definitions, &definitions_ast, None);
        Arc::make_mut(&mut backend.state.info_service.write().type_index).complete = true;

        let old = "u = { uses = t1 }";
        let current: Arc<str> = Arc::from("u = { uses = t2 }");
        let old_ast = Arc::new(parse_string(old, &backend.state.string_table));
        {
            let mut docs = backend.state.documents.lock();
            docs.open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(old),
                    ast: Some(old_ast),
                    ast_version: Some(1),
                    ast_source_bytes: old.len(),
                    loc_cache: None,
                },
            )
            .unwrap();
            docs.change(&uri, 2, Arc::clone(&current)).unwrap();
        }
        let mut previous = UsedInstances::default();
        previous.mark("thing", "t1");
        backend.refresh_type_uses(&uri, previous);

        let publications = Arc::new(Mutex::new(Vec::<PublishDiagnosticsParams>::new()));
        let results = publications.clone();
        let marker_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let marker_reader = marker_seen.clone();
        let drain = tokio::spawn(async move {
            while let Some(message) = socket.next().await {
                if message.method() == "textDocument/publishDiagnostics" {
                    results
                        .lock()
                        .push(serde_json::from_value(message.params().cloned().unwrap()).unwrap());
                } else if message.method() == "window/logMessage"
                    && message
                        .params()
                        .is_some_and(|params| params["message"] == "sweep finished")
                {
                    marker_reader.store(true, Ordering::Release);
                }
            }
        });
        let gate = HoldGate::new(HoldPoint::DependentSnapshot);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let worker = backend.clone();
        let sweep =
            tokio::spawn(async move { worker.revalidate_open_dependents("", 0, None).await });
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("dependent sweep did not reach its snapshot gate");
        }
        let cancel = CancelFlag::default();
        let validated = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            backend.debounced_validate(
                uri.clone(),
                2,
                0,
                crate::ValidateTrigger::DidChange,
                &cancel,
            ),
        )
        .await;
        if validated.is_err() {
            gate.release();
            panic!("the current document validation did not finish");
        }
        gate.release();
        assert!(
            !sweep.await.unwrap(),
            "the snapshot with a stale AST is incomplete"
        );
        assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
        backend
            .client
            .log_message(MessageType::LOG, "sweep finished")
            .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !marker_seen.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the publication stream must reach the marker");
        let published = publications.lock();
        let relevant: Vec<_> = published.iter().filter(|p| p.uri.as_str() == uri).collect();
        assert!(!relevant.is_empty(), "current validation must publish");
        assert!(
            relevant.iter().all(|p| p.version == Some(2)),
            "{relevant:?}"
        );
        assert!(
            relevant.iter().all(|p| !p.diagnostics.iter().any(|d| {
                matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW500")
            })),
            "{relevant:?}"
        );
        drop(published);
        drain.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dependent_sweep_does_not_overwrite_newer_accepted_uses() {
        use crate::state::{HoldGate, HoldPoint};
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let (backend, _) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        let old_text = "u = { uses = t1 }";
        let old = Arc::new(parse_string(old_text, &backend.state.string_table));
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(old_text),
                    ast: Some(old),
                    ast_version: Some(1),
                    ast_source_bytes: old_text.len(),
                    loc_cache: None,
                },
            )
            .unwrap();
        let gate = HoldGate::new(HoldPoint::DependentUsesPrepared);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let worker = backend.clone();
        let task =
            tokio::spawn(async move { worker.revalidate_open_dependents("", 0, None).await });
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("dependent traversal did not reach the use gate");
        }
        let latest_text = "u = { uses = t2 }";
        {
            let mut docs = backend.state.documents.lock();
            docs.change(&uri, 2, Arc::from(latest_text)).unwrap();
            docs.set_ast(
                &uri,
                2,
                Arc::new(parse_string(latest_text, &backend.state.string_table)),
            );
        }
        let mut latest = UsedInstances::default();
        latest.mark("thing", "t2");
        backend.refresh_type_uses(&uri, latest);
        gate.release();
        task.await.unwrap();
        assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dependent_sweep_records_uses_from_changed_inline_script() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let definitions = crate::paths::path_to_uri(&workspace.path().join("common/things/t.txt"));
        let script =
            crate::paths::path_to_uri(&workspace.path().join("common/inline_scripts/bonus.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        let text = "u = { inline_script = { script = bonus } }";
        let ast = Arc::new(parse_string(text, &backend.state.string_table));
        backend
            .state
            .documents
            .lock()
            .open(
                uri.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(text),
                    ast: Some(ast),
                    ast_version: Some(1),
                    ast_source_bytes: text.len(),
                    loc_cache: None,
                },
            )
            .unwrap();
        let definitions_text = "t1 = {}\nt2 = {}";
        let definitions_ast = Arc::new(parse_string(definitions_text, &backend.state.string_table));
        backend.index_parsed_file(&definitions, &definitions_ast, None);
        backend
            .state
            .documents
            .lock()
            .open(
                definitions.clone(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(definitions_text),
                    ast: Some(definitions_ast),
                    ast_version: Some(1),
                    ast_source_bytes: definitions_text.len(),
                    loc_cache: None,
                },
            )
            .unwrap();
        let mut previous = UsedInstances::default();
        previous.mark("thing", "t1");
        backend.refresh_type_uses(&uri, previous);
        assert!(
            backend
                .refresh_inline_script(&script, "uses = t2")
                .is_some()
        );
        let publications = Arc::new(Mutex::new(Vec::new()));
        let results = publications.clone();
        let drain = tokio::spawn(async move {
            while let Some(message) = socket.next().await {
                if message.method() == "textDocument/publishDiagnostics" {
                    results.lock().push(
                        serde_json::from_value::<PublishDiagnosticsParams>(
                            message.params().cloned().unwrap(),
                        )
                        .unwrap(),
                    );
                }
            }
        });
        backend.revalidate_open_dependents("", 0, None).await;
        backend.sweep_pending_exports(0).await;
        assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
        assert!(!backend.state.pending_export_sweep.lock().pending);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if publications
                    .lock()
                    .iter()
                    .rev()
                    .find(|p| p.uri.as_str() == definitions)
                    .is_some_and(|p| {
                        p.diagnostics.iter().any(|d| {
                            matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW239")
                                && d.message.contains("t1")
                        }) && !p.diagnostics.iter().any(|d| {
                            matches!(&d.code, Some(NumberOrString::String(code)) if code == "CW239")
                                && d.message.contains("t2")
                        })
                    })
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the definition must report t1 unused and t2 used");
        drain.abort();
    }

    /// A newer edit of the same document cancels the in-flight rule traversal
    /// without installing its partial work, and the latest buffer completes (#1196).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn superseded_rule_validation_cancels_instead_of_completing() {
        use crate::state::{HoldGate, HoldPoint};

        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        let first_gate = HoldGate::new(HoldPoint::ValidatePrepared);
        *backend.state.hold_gate.lock() = Some(first_gate.clone());
        backend
            .did_open_impl(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: Url::parse(&uri).unwrap(),
                    language_id: "paradox".into(),
                    version: 1,
                    text: "u1 = { uses = t1 }".into(),
                },
            })
            .await;
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !first_gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            first_gate.release();
            panic!("the first validation must reach its synchronous phase");
        }
        let first_task = {
            let tasks = backend.state.debounce_handles.lock();
            let task = tasks.get(&uri).unwrap();
            (task.abort.clone(), task.cancel_flag.clone())
        };

        // Park the superseding run first so the assertions see the cancelled run's leftovers.
        let second_gate = HoldGate::new(HoldPoint::ValidatePrepared);
        *backend.state.hold_gate.lock() = Some(second_gate.clone());
        let change = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            backend.did_change_impl(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: Url::parse(&uri).unwrap(),
                    version: 2,
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "u2 = { uses = t2 }".into(),
                }],
            }),
        )
        .await;
        change.expect("accepting a new edit must not wait for synchronous validation");
        if !first_task.1.is_cancelled() {
            first_gate.release();
            second_gate.release();
            panic!("superseding must set the in-flight run's cancel signal");
        }
        first_gate.release();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !first_task.0.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the cancelled run must finish promptly");
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !second_gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            second_gate.release();
            panic!("the latest edit's validation must reach its synchronous phase");
        }
        let stale_uses = installed_use_names(&backend, &uri);
        if !stale_uses.is_empty() {
            second_gate.release();
            panic!("a cancelled run must not install partial tracked type uses: {stale_uses:?}");
        }

        second_gate.release();
        let mut publications = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !backend.state.debounce_handles.lock().is_empty() {
                while let Some(Some(message)) = socket.next().now_or_never() {
                    if message.method() == "textDocument/publishDiagnostics" {
                        publications.push(
                            serde_json::from_value::<PublishDiagnosticsParams>(
                                message.params().cloned().unwrap(),
                            )
                            .unwrap(),
                        );
                    }
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the latest edit's validation must finish");

        // The latest buffer completes normally.
        assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
        while let Some(Some(message)) = socket.next().now_or_never() {
            if message.method() == "textDocument/publishDiagnostics" {
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(message.params().cloned().unwrap()).unwrap();
                publications.push(params);
            }
        }
        assert!(!publications.is_empty());
        assert!(publications.iter().all(|p| p.version == Some(2)));
        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .unwrap()
                .ast_version,
            Some(2)
        );
    }

    /// A completed obsolete traversal cannot install tracked uses before version acceptance.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn completed_obsolete_validation_does_not_install_tracked_uses() {
        use crate::state::{HoldGate, HoldPoint};

        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        let first_gate = HoldGate::new(HoldPoint::ValidateBeforeAcceptance);
        *backend.state.hold_gate.lock() = Some(first_gate.clone());
        backend
            .did_open_impl(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: Url::parse(&uri).unwrap(),
                    language_id: "paradox".into(),
                    version: 1,
                    text: "u1 = { uses = t1 }".into(),
                },
            })
            .await;
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !first_gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            first_gate.release();
            panic!("the first validation must reach its synchronous phase");
        }
        let first_task = {
            let tasks = backend.state.debounce_handles.lock();
            let task = tasks.get(&uri).unwrap();
            (task.abort.clone(), task.cancel_flag.clone())
        };

        // Park the superseding run first so the assertions see the cancelled run's leftovers.
        let second_gate = HoldGate::new(HoldPoint::ValidateBeforeAcceptance);
        *backend.state.hold_gate.lock() = Some(second_gate.clone());
        let change = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            backend.did_change_impl(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: Url::parse(&uri).unwrap(),
                    version: 2,
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "u2 = { uses = t2 }".into(),
                }],
            }),
        )
        .await;
        change.expect("accepting a new edit must not wait for synchronous validation");
        if !first_task.1.is_cancelled() {
            first_gate.release();
            second_gate.release();
            panic!("superseding must set the in-flight run's cancel signal");
        }
        first_gate.release();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !first_task.0.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the cancelled run must finish promptly");
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !second_gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            second_gate.release();
            panic!("the latest edit's validation must reach its synchronous phase");
        }
        let stale_uses = installed_use_names(&backend, &uri);
        if !stale_uses.is_empty() {
            second_gate.release();
            panic!("a cancelled run must not install partial tracked type uses: {stale_uses:?}");
        }

        second_gate.release();
        let mut publications = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !backend.state.debounce_handles.lock().is_empty() {
                while let Some(Some(message)) = socket.next().now_or_never() {
                    if message.method() == "textDocument/publishDiagnostics" {
                        publications.push(
                            serde_json::from_value::<PublishDiagnosticsParams>(
                                message.params().cloned().unwrap(),
                            )
                            .unwrap(),
                        );
                    }
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the latest edit's validation must finish");

        // The latest buffer completes normally.
        assert_eq!(installed_use_names(&backend, &uri), ["t2".to_string()]);
        while let Some(Some(message)) = socket.next().now_or_never() {
            if message.method() == "textDocument/publishDiagnostics" {
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(message.params().cloned().unwrap()).unwrap();
                publications.push(params);
            }
        }
        assert!(!publications.is_empty());
        assert!(publications.iter().all(|p| p.version == Some(2)));
        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .unwrap()
                .ast_version,
            Some(2)
        );
    }

    /// Closing the document cancels the in-flight rule traversal the same way (#1196).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn closing_the_document_cancels_the_in_flight_rule_validation() {
        use crate::state::{HoldGate, HoldPoint};

        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        let gate = HoldGate::new(HoldPoint::ValidatePrepared);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        backend
            .did_open_impl(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: Url::parse(&uri).unwrap(),
                    language_id: "paradox".into(),
                    version: 1,
                    text: "u1 = { uses = t1 }".into(),
                },
            })
            .await;
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("the in-flight validation must reach its synchronous phase");
        }
        let in_flight_task = {
            let tasks = backend.state.debounce_handles.lock();
            let task = tasks.get(&uri).unwrap();
            (task.abort.clone(), task.cancel_flag.clone())
        };

        let closing = {
            let backend = backend.clone();
            let uri = Url::parse(&uri).unwrap();
            tokio::spawn(async move {
                backend
                    .did_close_impl(DidCloseTextDocumentParams {
                        text_document: TextDocumentIdentifier { uri },
                    })
                    .await;
            })
        };
        // The close signals cancellation before it waits for the task to end.
        let signalled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !in_flight_task.1.is_cancelled() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if signalled.is_err() {
            gate.release();
            panic!("closing must set the in-flight run's cancel signal");
        }
        gate.release();
        tokio::time::timeout(std::time::Duration::from_secs(5), closing)
            .await
            .expect("the close must finish once the cancelled run exits")
            .expect("the close task must not panic");
        assert!(in_flight_task.0.is_finished());
        assert_eq!(
            backend.state.type_uses_revision.load(Ordering::Acquire),
            0,
            "a cancelled run must not install tracked type uses"
        );
        let versions = drain_publication_versions(&mut socket);
        assert!(
            !versions.contains(&Some(1)),
            "the cancelled run must not publish: {versions:?}"
        );
    }

    /// The signal is per-debounce: an edit to another document must not cancel this run (#1196).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_unrelated_document_edit_does_not_cancel_the_in_flight_validation() {
        use crate::state::{HoldGate, HoldPoint};

        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/users/u.txt"));
        let other_uri = crate::paths::path_to_uri(&workspace.path().join("common/users/other.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        backend.state.rules.write().ruleset = Some(Arc::new(tracking_ruleset()));
        // The client channel holds one message; drain while both validations publish.
        let drain = tokio::spawn(async move { while socket.next().await.is_some() {} });
        let gate = HoldGate::new(HoldPoint::ValidatePrepared);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        backend
            .did_open_impl(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: Url::parse(&uri).unwrap(),
                    language_id: "paradox".into(),
                    version: 1,
                    text: "u1 = { uses = t1 }".into(),
                },
            })
            .await;
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        if arrived.is_err() {
            gate.release();
            panic!("the in-flight validation must reach its synchronous phase");
        }
        let in_flight_cancel = backend
            .state
            .debounce_handles
            .lock()
            .get(&uri)
            .unwrap()
            .cancel_flag
            .clone();

        backend
            .did_open_impl(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: Url::parse(&other_uri).unwrap(),
                    language_id: "paradox".into(),
                    version: 1,
                    text: "u3 = { uses = t3 }".into(),
                },
            })
            .await;
        if in_flight_cancel.is_cancelled() {
            gate.release();
            panic!("an edit to another document must not cancel this run");
        }
        gate.release();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !backend.state.debounce_handles.lock().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both validations must finish");

        assert_eq!(installed_use_names(&backend, &uri), ["t1".to_string()]);
        assert!(
            backend.state.documents.lock().is_validated(&uri),
            "the untouched run must complete and mark its version validated"
        );
        drain.abort();
    }

    /// Sends `didSave` for `uri`, waits out the validation it started, if any,
    /// and returns how many validations the save started.
    async fn save_and_settle(backend: &Backend, uri: &str) -> u64 {
        let started_before = backend.state.next_debounce_id.load(Ordering::Relaxed);
        backend
            .did_save_impl(DidSaveTextDocumentParams {
                text_document: TextDocumentIdentifier {
                    uri: Url::parse(uri).unwrap(),
                },
                text: None,
            })
            .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !backend.state.debounce_handles.lock().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the save's validation must finish");
        backend.state.next_debounce_id.load(Ordering::Relaxed) - started_before
    }

    fn drain_publication_versions(socket: &mut tower_lsp::ClientSocket) -> Vec<Option<i32>> {
        let mut versions = Vec::new();
        while let Some(Some(message)) = socket.next().now_or_never() {
            if message.method() == "textDocument/publishDiagnostics" {
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(message.params().cloned().unwrap()).unwrap();
                versions.push(params.version);
            }
        }
        versions
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn did_save_skips_a_version_that_was_already_validated() {
        for (path, text, has_ast) in [
            ("common/ideas/edit.txt", "current = { cost = 1 }", true),
            (
                "localisation/edit_l_english.yml",
                "l_english:\n key:0 \"Text\"",
                false,
            ),
            ("rules/edit.cwt", "types = {", false),
        ] {
            let workspace = tempfile::tempdir().unwrap();
            let workspace_uri = crate::paths::path_to_uri(workspace.path());
            let uri = crate::paths::path_to_uri(&workspace.path().join(path));
            let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
            backend.state.index_ready.store(true, Ordering::Relaxed);
            open_stale_publication_doc(&backend, &uri, text);
            backend
                .debounced_validate(
                    uri.clone(),
                    1,
                    0,
                    crate::ValidateTrigger::DidOpen,
                    &CancelFlag::default(),
                )
                .await;
            assert_eq!(drain_publication_versions(&mut socket), [Some(1)], "{path}");
            assert_eq!(
                backend
                    .state
                    .documents
                    .lock()
                    .get(&uri)
                    .unwrap()
                    .ast
                    .is_some(),
                has_ast
            );
            backend.state.semantic_tokens_cache.lock().insert(
                uri.clone(),
                crate::SemanticCacheEntry {
                    result_id: "saved".into(),
                    data: Vec::new(),
                    hash: 1,
                },
            );

            assert_eq!(save_and_settle(&backend, &uri).await, 0, "{path}");
            assert!(drain_publication_versions(&mut socket).is_empty(), "{path}");
            assert!(
                !backend
                    .state
                    .semantic_tokens_cache
                    .lock()
                    .contains_key(&uri)
            );

            backend
                .state
                .documents
                .lock()
                .change(&uri, 2, Arc::from(format!("{text}\n")))
                .unwrap();
            assert_eq!(save_and_settle(&backend, &uri).await, 1, "changed {path}");
            assert_eq!(drain_publication_versions(&mut socket), [Some(2)], "{path}");
            assert_eq!(save_and_settle(&backend, &uri).await, 0, "settled {path}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn did_save_validates_a_version_that_was_not_validated_yet() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("common/ideas/edit.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        open_stale_publication_doc(&backend, &uri, "current = { cost = 1 }");

        let started = save_and_settle(&backend, &uri).await;

        assert_eq!(started, 1, "a save before any validation must validate");
        assert_eq!(drain_publication_versions(&mut socket), [Some(1)]);

        // The version-1 AST must not stand in for version 2.
        backend
            .state
            .documents
            .lock()
            .change(&uri, 2, Arc::from("current = { cost = 2 }"))
            .unwrap();

        let started = save_and_settle(&backend, &uri).await;

        assert_eq!(started, 1, "a save after an unvalidated edit must validate");
        assert_eq!(drain_publication_versions(&mut socket), [Some(2)]);
        assert_eq!(
            backend
                .state
                .documents
                .lock()
                .get(&uri)
                .unwrap()
                .ast_version,
            Some(2)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn presentation_and_reindex_settings_do_not_schedule_validation() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let uri = crate::paths::path_to_uri(&workspace.path().join("events/test.txt"));
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        open_stale_publication_doc(&backend, &uri, "root = {");
        backend
            .debounced_validate(
                uri,
                1,
                0,
                crate::ValidateTrigger::DidOpen,
                &CancelFlag::default(),
            )
            .await;
        assert_eq!(drain_publication_versions(&mut socket), [Some(1)]);
        let generation = backend.state.settings_generation.load(Ordering::SeqCst);
        let permits = backend
            .state
            .validation_permits
            .acquire_many(2)
            .await
            .unwrap();
        for settings in [
            serde_json::json!({"hoverDebug": true}),
            serde_json::json!({"hoverScopeDisplay": "resolved"}),
            serde_json::json!({"backgroundReindexIntervalMinutes": 45}),
            serde_json::json!({"backgroundReindexIdleSeconds": 30}),
        ] {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                backend.did_change_configuration_impl(DidChangeConfigurationParams { settings }),
            )
            .await
            .expect("presentation and scheduling must not wait for validation permits");
            assert_eq!(
                backend.state.settings_generation.load(Ordering::SeqCst),
                generation
            );
            assert!(drain_publication_versions(&mut socket).is_empty());
        }
        drop(permits);
        assert!(backend.state.hover_debug.load(Ordering::Relaxed));
        assert!(backend.state.hover_resolved_scope.load(Ordering::Relaxed));
        assert_eq!(
            backend
                .state
                .config
                .read()
                .background_reindex_interval_minutes,
            45
        );
        assert_eq!(
            backend.state.config.read().background_reindex_idle_seconds,
            30
        );
        // A code change now triggers a workspace scan, which can send
        // multiple notifications before returning. Drain the bounded client
        // socket concurrently so the test cannot stall the scan.
        let change = backend.did_change_configuration_impl(DidChangeConfigurationParams {
            settings: serde_json::json!({"ignoredErrorCodes": ["CW100"]}),
        });
        tokio::pin!(change);
        let mut versions = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                tokio::select! {
                    _ = &mut change => break,
                    Some(message) = socket.next() => {
                        if message.method() == "textDocument/publishDiagnostics" {
                            let params: PublishDiagnosticsParams =
                                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
                            versions.push(params.version);
                        }
                    }
                }
            }
        })
        .await
        .expect("the config-triggered scan must finish");
        versions.extend(drain_publication_versions(&mut socket));
        assert_eq!(
            backend.state.settings_generation.load(Ordering::SeqCst),
            generation + 1
        );
        assert_eq!(versions, [Some(1)]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn watched_skipped_files_keep_semantic_cache_but_real_changes_invalidate_it() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let path = workspace.path().join("events/test.txt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "test = yes").unwrap();
        let uri = crate::paths::path_to_uri(&path);
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        let changes = HashSet::from([uri.clone()]);
        backend
            .process_watched_batch(changes.clone(), Vec::new())
            .await;
        drain_publication_versions(&mut socket);
        backend.state.semantic_tokens_cache.lock().insert(
            uri.clone(),
            crate::SemanticCacheEntry {
                result_id: "keep".into(),
                data: Vec::new(),
                hash: 1,
            },
        );

        backend
            .process_watched_batch(changes.clone(), Vec::new())
            .await;
        assert_eq!(
            backend.state.semantic_tokens_cache.lock()[&uri].result_id,
            "keep"
        );
        assert!(drain_publication_versions(&mut socket).is_empty());

        open_stale_publication_doc(&backend, &uri, "test = no");
        std::fs::write(&path, "changed_on_disk = yes").unwrap();
        backend
            .process_watched_batch(changes.clone(), Vec::new())
            .await;
        assert_eq!(
            backend.state.semantic_tokens_cache.lock()[&uri].result_id,
            "keep"
        );
        assert!(drain_publication_versions(&mut socket).is_empty());

        backend.state.documents.lock().remove(&uri);
        backend.process_watched_batch(changes, Vec::new()).await;
        assert!(backend.state.semantic_tokens_cache.lock().is_empty());
        assert_eq!(drain_publication_versions(&mut socket), [None]);
        backend.state.semantic_tokens_cache.lock().insert(
            uri.clone(),
            crate::SemanticCacheEntry {
                result_id: "delete".into(),
                data: Vec::new(),
                hash: 2,
            },
        );
        std::fs::remove_file(path).unwrap();
        backend
            .process_watched_batch(HashSet::new(), vec![uri])
            .await;
        assert!(backend.state.semantic_tokens_cache.lock().is_empty());
        assert_eq!(drain_publication_versions(&mut socket), [None]);
    }

    /// #477: a watched batch must take a validation slot per file, not per
    /// batch. With one slot already taken (a `didClose` or another sweep), a
    /// batch-wide permit would leave a keystroke validation queued behind every
    /// file in the batch. The gate parks the batch at the top of its first
    /// iteration, outside any permit, and the keystroke has to publish while
    /// the batch is still there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn watched_batch_does_not_starve_keystroke_validation() {
        use crate::state::{HoldGate, HoldPoint};

        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let ws_uri = Url::from_file_path(tmp.path()).unwrap().to_string();
        let (backend, mut socket) = handshaken_backend_with_workspace(&ws_uri).await;
        backend
            .state
            .index_ready
            .store(true, std::sync::atomic::Ordering::Relaxed);

        let ideas = tmp.path().join("common/ideas");
        std::fs::create_dir_all(&ideas).unwrap();
        let changes: std::collections::HashSet<String> = (0..50)
            .map(|i| {
                let path = ideas.join(format!("f{i}.txt"));
                std::fs::write(&path, format!("idea_{i} = {{ cost = {i} }}")).unwrap();
                Url::from_file_path(&path).unwrap().to_string()
            })
            .collect();

        let edit_uri = Url::from_file_path(ideas.join("edit.txt"))
            .unwrap()
            .to_string();
        backend
            .state
            .documents
            .lock()
            .open(
                edit_uri.clone(),
                ParsedDoc {
                    version: 1,
                    text: Arc::from("idea = {"),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();

        // The second slot is busy, as it is whenever a close or another sweep
        // overlaps the batch. Only one permit is left for everything else.
        let held = backend
            .state
            .validation_permits
            .acquire()
            .await
            .expect("semaphore open");

        let gate = HoldGate::new(HoldPoint::WatchedFile);
        *backend.state.hold_gate.lock() = Some(gate.clone());
        let batch_backend = Backend {
            client: backend.client.clone(),
            state: backend.state.clone(),
        };
        let batch = tokio::spawn(async move {
            batch_backend.process_watched_batch(changes, vec![]).await;
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !gate.has_arrived() {
            assert!(
                std::time::Instant::now() < deadline,
                "the watched batch never reached its first file"
            );
            tokio::task::yield_now().await;
        }

        let keystroke_backend = Backend {
            client: backend.client.clone(),
            state: backend.state.clone(),
        };
        let keystroke_uri = edit_uri.clone();
        let generation = backend
            .state
            .edit_generation
            .load(std::sync::atomic::Ordering::Relaxed);
        let keystroke = tokio::spawn(async move {
            keystroke_backend
                .debounced_validate(
                    keystroke_uri,
                    1,
                    generation,
                    crate::ValidateTrigger::DidChange,
                    &CancelFlag::default(),
                )
                .await;
        });

        let published = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let message = socket.next().await.expect("socket closed");
                if message.method() != "textDocument/publishDiagnostics" {
                    continue;
                }
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(message.params().cloned().unwrap_or_default())
                        .expect("publishDiagnostics params");
                if params.uri.as_str() == edit_uri {
                    return params;
                }
            }
        })
        .await
        .expect("keystroke diagnostics must land while the watched batch is still running");
        assert!(
            !published.diagnostics.is_empty(),
            "the open document's parse error must be reported"
        );
        assert!(
            !batch.is_finished(),
            "the batch must still be parked at its first file when the keystroke publishes"
        );

        // The client channel holds one message, so keep draining while the
        // batch publishes its fifty files.
        let drain = tokio::spawn(async move { while socket.next().await.is_some() {} });
        gate.release();
        drop(held);
        keystroke.await.expect("keystroke validation task");
        batch.await.expect("watched batch task");
        drain.abort();
    }

    /// #1171: the dependent sweep is sync CPU work, so it must not pin an async worker. With
    /// one worker, a held worker shows up as one long gap in an unrelated ticking task.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn dependent_sweep_does_not_hold_the_async_worker() {
        use std::time::{Duration, Instant};

        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let primary = tmp.path().join("mod");
        std::fs::create_dir_all(&primary).unwrap();
        let ws_uri = Url::from_file_path(&primary).unwrap().to_string();
        let (backend, mut socket) = handshaken_backend_with_workspace(&ws_uri).await;
        let text = "spriteType = { texturefile = \"thing.dds\" }\n".repeat(100_000);
        let doc_uri = open_filepath_document(&backend, &primary, text);
        {
            let mut info = backend.state.info_service.write();
            let file_index = &mut Arc::make_mut(&mut info.type_index).file_index;
            file_index.claim_workspace("gfx/thing.dds");
        }

        let ticks = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let ticker = tokio::spawn({
            let ticks = ticks.clone();
            async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    ticks.lock().push(Instant::now());
                }
            }
        });
        while ticks.lock().len() < 5 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        let sweeper = Backend {
            client: backend.client.clone(),
            state: backend.state.clone(),
        };
        let sweep = tokio::spawn(async move {
            let started = Instant::now();
            sweeper.revalidate_open_dependents("", 0, None).await;
            (started, Instant::now())
        });
        let (started, finished) = sweep.await.expect("sweep task");
        while ticks.lock().last().is_none_or(|tick| *tick < finished) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        ticker.abort();

        let published = socket.next().await.expect("dependent publish");
        assert_eq!(published.method(), "textDocument/publishDiagnostics");
        let published: PublishDiagnosticsParams =
            serde_json::from_value(published.params().cloned().unwrap_or_default())
                .expect("publishDiagnostics params");
        assert_eq!(published.uri.as_str(), doc_uri);

        let sweep_time = finished - started;
        let longest_gap = ticks
            .lock()
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .max()
            .expect("ticks around the sweep");
        assert!(
            longest_gap * 4 < sweep_time,
            "the ticker stalled for {longest_gap:?} during a {sweep_time:?} sweep"
        );
    }
}

#[cfg(test)]
mod inline_ignore_tests {
    use super::*;

    #[test]
    fn quoted_inline_ignore_examples_keep_editor_diagnostics() {
        for source in [
            r#"example = "literal # cwtools-ignore CW100 example""#,
            r#" KEY:0 "literal # cwtools-ignore CW100 example""#,
            r#" KEY:0 "text "quoted # cwtools-ignore CW100 example" rest""#,
        ] {
            let map = cwtools_validation::inline_ignore::extract_inline_ignored_codes(source);
            let diagnostic = Diagnostic {
                code: Some(NumberOrString::String("CW100".into())),
                ..Diagnostic::default()
            };
            let mut diagnostics = vec![diagnostic.clone()];
            drop_inline_suppressed(&mut diagnostics, &map);
            assert_eq!(diagnostics, vec![diagnostic], "{source}");

            let map = cwtools_validation::inline_ignore::extract_inline_ignored_codes(&format!(
                "{source} # cwtools-ignore CW100"
            ));
            drop_inline_suppressed(&mut diagnostics, &map);
            assert!(diagnostics.is_empty(), "real trailing comment: {source}");
        }
    }
}

#[cfg(test)]
mod raw_equipment_icon_tests {
    use super::*;
    use cwtools_string_table::string_table::StringTable;

    #[test]
    fn raw_equipment_icon_warning_reaches_editor_and_suppression() {
        for (source, path) in [
            (
                "create_equipment_variant = {\n icon = \"gfx/plane.dds\"\n}",
                "history/countries/USA.txt",
            ),
            (
                "USA = { plane = { pool = { icons = {\n \"gfx/plane.dds\"\n} } } }",
                "gfx/interface/equipmentdesigner/graphic_db/planes.txt",
            ),
        ] {
            let table = StringTable::new();
            let ast = cwtools_parser::parser::parse_string(source, &table);
            let mut errors = Vec::new();
            cwtools_validation::per_game::hoi4::validate_hoi4(
                &ast,
                &RuleSet::new(),
                &table,
                &path.into(),
                &mut errors,
            );
            let error = errors
                .iter()
                .find(|error| error.code == Some("CW284"))
                .expect("raw path warning");
            let diagnostic = validation_error_to_diagnostic(
                error,
                &DocLines::new(source, tower_lsp::lsp_types::PositionEncodingKind::UTF16),
            );
            assert_eq!(
                diagnostic.code,
                Some(NumberOrString::String("CW284".into()))
            );
            assert_eq!(diagnostic.severity, Some(DiagnosticSeverity::WARNING));
            assert_eq!(diagnostic.range.start.line, 1);
            assert!(
                diagnostic
                    .code_description
                    .as_ref()
                    .unwrap()
                    .href
                    .as_str()
                    .ends_with("#cw284")
            );
            assert!(code_is_suppressed(
                diagnostic.code.as_ref(),
                &["cw284".into()]
            ));
            let map = cwtools_validation::inline_ignore::extract_inline_ignored_codes(
                "\n# cwtools-ignore CW284",
            );
            let mut diagnostics = vec![diagnostic];
            drop_inline_suppressed(&mut diagnostics, &map);
            assert!(diagnostics.is_empty());
        }
    }
}
