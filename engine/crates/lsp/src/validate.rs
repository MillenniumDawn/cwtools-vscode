//! Validation of one document, from its text to the diagnostics sent to the client. Also decides
//! which other open documents an edit makes stale.

use std::collections::HashSet;
use std::sync::Arc;

use tower_lsp::lsp_types::*;
use tracing::Instrument;

use cwtools_error_codes::CW602_RULES_UNEXPANDED_ALIAS;
use cwtools_file_manager::FileEncoding;
use cwtools_game::constants::Game;
use cwtools_localization::CsvDialect;
use cwtools_parser::ast::{ParseError, ParsedFile};
use cwtools_parser::parser::{parse_string, parse_string_without_comments};
use cwtools_rules::config_validation::validate_ruleset_references;
use cwtools_rules::rules_types::{RequiredInstance, RuleSet};
use cwtools_rules::ruleset_loader::{RuleParseError, validate_rules_file};
use cwtools_string_table::string_table::StringId;
use cwtools_validation::per_game::hoi4::gui_elements;
use cwtools_validation::references::{UsedInstances, check_unused_instances, needs_use_tracking};
use cwtools_validation::{
    CancelFlag, FilePaths, InlineScripts, Prepared, ValidationError, validate_prepared,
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

/// Text to validate, with its content hash when the caller already has it.
#[derive(Clone, Copy)]
pub(crate) struct SourceText<'a> {
    pub(crate) text: &'a str,
    pub(crate) hash: Option<u64>,
}

impl<'a> SourceText<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        Self { text, hash: None }
    }

    fn hash(self) -> u64 {
        self.hash
            .unwrap_or_else(|| cwtools_cache::workspace::content_hash(self.text))
    }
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
        col: d.col.saturating_sub(1).min(u16::MAX as usize) as u16,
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
    game: Option<Game>,
) -> Result<Vec<cwtools_localization::LocFile>, cwtools_localization::LocFileParseError> {
    cwtools_localization::parse_loc_files_for_game(path, text, None, game)
}

pub fn parse_loc_buffer(text: &str, path: &str) -> Vec<cwtools_localization::LocFile> {
    try_parse_loc_buffer(text, path, None).unwrap_or_default()
}

/// Lowercased loc keys defined in a single loc file's text. A cheap single-file
/// parse used to keep the live overlay current on edit (#36).
pub(crate) fn loc_keys_of(text: &str, path: &str, game: Option<Game>) -> HashSet<String> {
    loc_keys_from(&try_parse_loc_buffer(text, path, game).unwrap_or_default())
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
type LocTextEntry = (
    Arc<str>,
    cwtools_localization::Lang,
    cwtools_localization::TextSlice,
);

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
        .flat_map(|entry| &entry.elements().refs)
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

/// Ordering used when a file is over the cap: lower rank is kept first.
fn severity_rank(severity: &cwtools_validation::ErrorSeverity) -> u8 {
    match severity {
        cwtools_validation::ErrorSeverity::Error => 0,
        cwtools_validation::ErrorSeverity::Warning => 1,
        cwtools_validation::ErrorSeverity::Information => 2,
        cwtools_validation::ErrorSeverity::Hint => 3,
    }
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
        // Stable sort: the most severe diagnostics survive the cap, and
        // discovery order is kept within each severity.
        errs.sort_by_key(|e| severity_rank(&e.severity));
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
    paths: FilePaths,
    prepared: &Prepared,
    errs: &mut Vec<cwtools_validation::ValidationError>,
) {
    if let (Some(loc), Some(type_index)) = (prepared.loc_index, prepared.type_index)
        && !loc.union().is_empty()
    {
        let overlay = prepared.extra_loc_keys;
        let instances = type_index.instances_in_file(paths.identity);
        errs.extend(cwtools_validation::missing_loc::check_missing_localisation(
            &instances,
            paths.logical,
            &paths.identity.into(),
            prepared.ruleset,
            |k| loc.exists_any(k) || overlay.is_some_and(|o| o.contains(k)),
        ));
    }
}

pub(crate) fn validate_parsed_with_indexes(
    paths: FilePaths,
    parsed: &ParsedFile,
    prepared: &Prepared,
    lines: &DocLines,
    track_uses: bool,
) -> (Vec<Diagnostic>, Option<UsedInstances>) {
    let mut diagnostics = parse_errors_to_diagnostics(&parsed.errors, lines);
    let (mut errs, used) = if track_uses {
        let (errs, used) = validate_prepared_tracking_uses(parsed, paths, prepared);
        (errs, Some(used))
    } else {
        (validate_prepared(parsed, paths, prepared), None)
    };
    append_missing_loc_errors(paths, prepared, &mut errs);
    truncate_validation_errors(&mut errs, paths.identity);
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
    // Stable, so discovery order holds within a severity.
    diagnostics.sort_by_key(|d| match d.severity {
        Some(DiagnosticSeverity::ERROR) => 0,
        Some(DiagnosticSeverity::WARNING) => 1,
        Some(DiagnosticSeverity::INFORMATION) => 2,
        _ => 3,
    });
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

/// What ends a name inside a token, as in `event_target:my_target.owner` or `my_flag@ROOT`.
const NAME_ENDS: [char; 5] = ['.', ':', '@', '^', '?'];

pub fn collect_doc_tokens(
    ast: &ParsedFile,
    table: &cwtools_string_table::string_table::StringTable,
    required_instances: &[(Option<String>, RequiredInstance)],
) -> HashSet<u64> {
    use cwtools_parser::ast::{Child, Value};
    let arena = &ast.arena;
    let mut ids: HashSet<StringId> = arena.leaves.iter().map(|leaf| leaf.key.lower).collect();
    let mut numbers = HashSet::new();
    let entries = arena.leaf_values.iter().map(|entry| &entry.value);
    for value in arena.leaves.iter().map(|leaf| &leaf.value).chain(entries) {
        match value {
            Value::String(t) | Value::QString(t) => {
                ids.insert(t.lower);
            }
            Value::Int(number) => {
                numbers.insert(*number);
            }
            _ => {}
        }
    }
    ids.remove(&StringId(0));
    // Dedupe as ids first, so this resolves once per distinct token. `with_string`
    // takes a single shard guard, not the 64 that `with_read` would.
    let mut tokens = HashSet::with_capacity(ids.len());
    let mut flag = String::new();
    for &id in &ids {
        table.with_string(id, |token| {
            let token = cwtools_parser::unquote(token);
            tokens.insert(doc_token_hash(token));
            if let Some(at) = token.find('@') {
                tokens.insert(doc_token_hash(&token[..=at]));
            }
            for name in token.split(NAME_ENDS) {
                tokens.insert(doc_token_hash(name));
                // `area_GER` reads what `area_@ROOT` sets, which is exported as `area_`.
                if let Some(last) = name.rfind('_') {
                    tokens.insert(doc_token_hash(&name[..=last]));
                }
                // `areaGER` and `area12` read the flag that `area@ROOT` sets, which is exported as
                // `area@`.
                let tag = name.len().checked_sub(3).and_then(|tag| name.get(..tag));
                let id = name.trim_end_matches(|c: char| c.is_ascii_digit());
                for stem in tag.into_iter().chain((id != name).then_some(id)) {
                    flag.clear();
                    flag.push_str(stem);
                    flag.push('@');
                    tokens.insert(doc_token_hash(&flag));
                }
            }
        });
    }
    // `transfer_state = 7` names the state 7.
    tokens.extend(numbers.iter().map(|n| doc_token_hash(&n.to_string())));
    // The text of `create_unit` has names in quotes of their own.
    for &id in &ids {
        table.with_string(id, |text| {
            let names = cwtools_parser::unquote(text).split('"').skip(1);
            tokens.extend(names.map(doc_token_hash));
        });
    }
    // A name the game builds from a value or a key is not in the text, but the file depends on it.
    let built = |id, required: &RequiredInstance| {
        table.with_string(id, |value| {
            name_token_hash(&required.name_for(value.trim_matches('"')))
        })
    };
    for (key, required) in required_instances {
        let Some(key) = key else {
            let blocks = arena.leaves.iter();
            let blocks = blocks.filter(|leaf| matches!(leaf.value, Value::Clause(_)));
            let keys: HashSet<StringId> = blocks.map(|leaf| leaf.key.lower).collect();
            tokens.extend(keys.into_iter().filter_map(|id| built(id, required)));
            continue;
        };
        let key = table.intern(key).lower;
        for leaf in arena.leaves.iter().filter(|leaf| leaf.key.lower == key) {
            let entries = match &leaf.value {
                Value::Clause(children) => children.as_slice(),
                _ => &[],
            };
            let entries = entries.iter().filter_map(|child| match child {
                Child::LeafValue(idx) => Some(&arena.leaf_values[*idx as usize].value),
                _ => None,
            });
            for value in std::iter::once(&leaf.value).chain(entries) {
                if let Value::String(t) | Value::QString(t) = value {
                    tokens.extend(built(t.lower, required));
                }
            }
        }
    }
    // An event of a scripted GUI, such as `my_button_click`, depends on the button `my_button`.
    for &id in &ids {
        table.with_string(id, |name| {
            for block in ["effects", "triggers"] {
                tokens.extend(gui_elements(block, name).map(doc_token_hash));
            }
        });
    }
    tokens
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

    fn doc_tokens_of(&self, ast: &ParsedFile) -> HashSet<u64> {
        let ruleset = self.state.rules.read().ruleset.clone();
        let required = ruleset
            .as_deref()
            .map_or(&[][..], RuleSet::required_instances);
        collect_doc_tokens(ast, &self.state.string_table, required)
    }

    pub(crate) fn update_doc_tokens(&self, uri: &str, ast: Option<&Arc<ParsedFile>>) {
        match ast {
            Some(ast) => {
                let toks = self.doc_tokens_of(ast);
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

    /// Index every open script from its buffer, except the URIs in `skip`.
    ///
    /// A workspace scan skips open files, so after a rules change this rebuilds
    /// their exports before validating any closed files that may refer to them.
    pub(crate) fn reindex_open_scripts(&self, skip: &HashSet<String>) {
        let scripts: Vec<_> = {
            let docs = self.state.documents.lock();
            docs.iter()
                .filter(|(uri, _)| crate::paths::is_script_file(uri) && !skip.contains(*uri))
                .filter_map(|(uri, doc)| Some((uri.clone(), doc.version, docs.content_hash(uri)?)))
                .collect()
        };
        let prefix = self.state.config.read().workspace_prefix.clone();
        for (uri, version, hash) in scripts {
            if !self.is_ignored_uri(&uri)
                && let Some(ast) = self.ast_for(&uri)
            {
                // Callers refresh all reference sites once after the batch.
                let path = logical_path_from_uri(&uri, &prefix);
                self.index_parsed_file_as_checked(
                    &uri,
                    &ast,
                    Some(version),
                    Some(hash),
                    &path,
                    false,
                );
            }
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
    /// `info_service` write lock. Returns whether the references kept for open
    /// buffers have to be renewed, which needs the lock released.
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
            self.state.pending_export_sweep.lock().add(names);
        }
        drop(info);
        drop(documents);
        if exports_changed {
            self.bump_info_revision();
        }
        self.take_key_name_changes()
    }

    /// Whether the references kept for open buffers are out of date, because a name
    /// that some file has as a key came or went. A scan leaves the changes for its end.
    fn take_key_name_changes(&self) -> bool {
        !self
            .state
            .scan_in_progress
            .load(std::sync::atomic::Ordering::SeqCst)
            && self.state.info_service.read().take_key_name_changes()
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
        // Everything is classified below, so the changes up to here are dealt with.
        self.state
            .info_service
            .read()
            .type_index
            .take_instance_name_changes();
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

    /// `source` is the open document version `text` belongs to and its hash.
    fn refresh_inline_script_checked(
        &self,
        uri: &str,
        text: &str,
        source: Option<(i32, u64)>,
    ) -> Option<String> {
        if self.is_ignored_uri(uri) {
            return None;
        }
        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let logical_path = logical_path_from_uri(uri, &ws_prefix);
        if !InlineScripts::is_script_path(&logical_path) {
            return None;
        }
        let parsed = Arc::new(parse_string_without_comments(
            text,
            &self.state.string_table,
        ));
        let (mut registry, documents) = loop {
            let registry = self.state.inline_scripts.write();
            if source.is_none() {
                break (registry, None);
            }
            if let Some(docs) = self.state.documents.try_lock() {
                break (registry, Some(docs));
            }
            drop(registry);
            std::thread::yield_now();
        };
        if let (Some((version, hash)), Some(docs)) = (source, documents.as_ref())
            && (!docs.get(uri).is_some_and(|doc| doc.version == version)
                || docs.content_hash(uri) != Some(hash))
        {
            return None;
        }
        // Recorded under the registry guard, so a scan whose snapshot predates this
        // write replays it at its install instead of clobbering it (#1239).
        self.state.inline_script_mutations.lock().record(
            crate::state::InlineScriptMutation::Changed {
                logical_path: logical_path.clone(),
                ast: Arc::clone(&parsed),
            },
        );
        registry.insert_shared(&logical_path, parsed)
    }

    /// `uri`'s path relative to the workspace, which is what path rules match.
    fn logical_path(&self, uri: &str) -> String {
        logical_path_from_uri(uri, &self.state.config.read().workspace_prefix)
    }

    pub(crate) fn remove_inline_script(&self, uri: &str) -> Option<String> {
        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let logical_path = logical_path_from_uri(uri, &ws_prefix);
        let mut registry = self.state.inline_scripts.write();
        // Logged even when nothing was registered: a scan whose snapshot still holds the
        // deleted body must drop it at its install rather than resurrect it (#1239).
        if InlineScripts::is_script_path(&logical_path) {
            self.state.inline_script_mutations.lock().record(
                crate::state::InlineScriptMutation::Removed {
                    logical_path: logical_path.clone(),
                },
            );
        }
        registry.remove(&logical_path)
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
        let logical = self.logical_path(uri);
        let paths = FilePaths {
            identity: uri,
            logical: &logical,
        };
        let (mut diagnostics, used) =
            validate_parsed_with_indexes(paths, parsed, &prepared, lines, track);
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
        let logical = self.logical_path(uri);
        let paths = FilePaths {
            identity: uri,
            logical: &logical,
        };
        let (_, used) = validate_prepared_tracking_uses(parsed, paths, &prepared);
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
        // The hash `did_change` stored with this text, so neither validation nor
        // publication hashes the buffer again (#1675).
        let (text, text_hash) = {
            let docs = self.state.documents.lock();
            match (docs.get(&uri), docs.content_hash(&uri)) {
                (Some(d), Some(hash)) if d.version == expected_version => (d.text.clone(), hash),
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
            .parse_and_validate_cancellable(
                &uri,
                &text,
                trigger,
                Some(expected_version),
                Some(text_hash),
                cancel,
            )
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
        let tokens = parsed.as_ref().map(|ast| self.doc_tokens_of(ast));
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
                Some(text_hash),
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
        self.refresh_province_report(&uri).await;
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
                                let names = name_tokens(&changed).collect();
                                self.state.pending_export_sweep.lock().add(names);
                            }
                        }
                    }
                    let inline_ignored =
                        cwtools_validation::inline_ignore::extract_inline_ignored_codes(&text);
                    drop_inline_suppressed(&mut diagnostics, &inline_ignored);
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
                let display = crate::paths::loc_entry_display(file, entry);
                if !display.is_empty() {
                    let key = loc_index
                        .as_deref()
                        .and_then(|index| index.key(&entry.key))
                        .unwrap_or_else(|| Arc::from(entry.key.to_lowercase()));
                    entries.push((key, lang, display));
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
                (key, entry.line.saturating_sub(1), lang == primary_lang)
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
        let loc_languages = if files.first().is_some_and(|file| file.csv_dialect.is_some()) {
            self.state.config.read().loc_languages.clone()
        } else {
            None
        };
        let files = files.iter().filter(|file| match file.csv_dialect {
            Some(CsvDialect::Ck2 | CsvDialect::Vic2) => file.lang.is_none_or(|lang| {
                loc_languages
                    .as_ref()
                    .is_none_or(|langs| langs.contains(&lang))
            }),
            Some(_) => false,
            None => true,
        });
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

    /// Parses a localisation document and notes how its file is encoded.
    fn parse_loc_document(
        &self,
        uri: &str,
        text: &str,
        path: &str,
        game: Option<Game>,
    ) -> Result<Vec<cwtools_localization::LocFile>, cwtools_localization::LocFileParseError> {
        let mut files = try_parse_loc_buffer(text, path, game)?;
        for file in files.iter_mut().filter(|file| file.csv_dialect.is_none()) {
            file.encoding = self.loc_encoding(uri, text);
        }
        Ok(files)
    }

    /// How the file of a localisation document is encoded (CW254), or `None` when it is not on
    /// disk. An editor leaves the BOM out of the text it sends, so only the file can tell that
    /// there is none.
    fn loc_encoding(&self, uri: &str, text: &str) -> Option<FileEncoding> {
        if text.starts_with('\u{feff}') {
            return Some(FileEncoding::Utf8Bom);
        }
        let path = self.authorized_path(uri)?;
        crate::access::read_encoding(&path, crate::access::MAX_URI_READ_BYTES)
    }

    /// Whether the file of an open localisation document is encoded in another way than when
    /// the document was validated. The editor sends no edit for that.
    pub(crate) fn loc_encoding_changed(&self, uri: &str) -> bool {
        let Some((text, known)) = self.state.documents.lock().get(uri).and_then(|document| {
            let file = document.loc_cache.as_ref()?.files.first()?;
            file.csv_dialect
                .is_none()
                .then(|| (Arc::clone(&document.text), file.encoding))
        }) else {
            return false;
        };
        tokio::task::block_in_place(|| self.loc_encoding(uri, &text)) != known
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
        let (encoding, game) = {
            let config = self.state.config.read();
            (config.position_encoding.clone(), config.game())
        };
        for target in targets {
            let path = uri_to_path_str(&target.uri);
            let cache = match target.cache {
                Some(cache) => cache,
                None => {
                    let parsed = self.parse_loc_document(&target.uri, &target.text, &path, game);
                    let (cache, cacheable) = match parsed {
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
        let game = self.state.config.read().game();
        let keys = loc_keys_of(text, path, game);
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
        self.parse_and_validate_inner(
            uri,
            SourceText::new(text),
            trigger,
            parsed_version,
            None,
            None,
        )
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
        text_hash: Option<u64>,
        cancel: &CancelFlag,
    ) -> Option<(Vec<Diagnostic>, Option<ValidatedScript>)> {
        let outcome = self
            .parse_and_validate_inner(
                uri,
                SourceText {
                    text,
                    hash: text_hash,
                },
                trigger,
                parsed_version,
                Some(cancel),
                None,
            )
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
                SourceText::new(text),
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
        source: SourceText<'_>,
        trigger: crate::ValidateTrigger,
        parsed_version: Option<i32>,
        cancel: Option<&CancelFlag>,
        watched_changed: Option<&mut HashSet<String>>,
    ) -> Option<(Vec<Diagnostic>, Option<ValidatedScript>)> {
        let span = tracing::info_span!(
            "parse_and_validate",
            uri = %uri,
            bytes = source.text.len(),
            trigger = trigger.as_str(),
            outcome = tracing::field::Empty
        );
        let validated = self
            .parse_and_validate_body(
                uri,
                source,
                trigger,
                parsed_version,
                cancel,
                watched_changed,
            )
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
        source: SourceText<'_>,
        trigger: crate::ValidateTrigger,
        parsed_version: Option<i32>,
        cancel: Option<&CancelFlag>,
        watched_changed: Option<&mut HashSet<String>>,
    ) -> Option<(Vec<Diagnostic>, Option<ValidatedScript>)> {
        // A keystroke's caller passes the hash `did_change` stored, so the
        // buffer is hashed once per edit.
        let text = source.text;
        let text_hash = || source.hash();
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
            let game = self.state.config.read().game();
            // Open docs only: a watched closed file in the live overlay left a stale entry and
            // fired a whole-file first-sight sweep (#90); those use `loc_watched_overlay`.
            // Parsing and linting are sync CPU work, so keep them off the runtime worker (#87).
            let (changed_keys, diagnostics, cache, source_hash) =
                tokio::task::block_in_place(|| {
                    let source_hash = text_hash();
                    // One parse of the edited buffer, shared by the key set, the diagnostics and
                    // the hover text below (#87).
                    let parsed_loc = self.parse_loc_document(uri, text, &path, game);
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
            let to_diagnostic = |err: &RuleParseError| rule_parse_error_to_diagnostic(err, &lines);
            let table = &self.state.string_table;
            let own = validate_rules_file(&path, &parsed, table);
            diagnostics.extend(own.iter().map(to_diagnostic));
            // A `single_alias` that cannot be expanded only shows in the merged rules, so the
            // last load reports it.
            let unexpanded = NumberOrString::String(CW602_RULES_UNEXPANDED_ALIAS.id.to_string());
            if let Some(last) = self.state.rule_diagnostics.lock().get(uri) {
                diagnostics.extend(
                    last.iter()
                        .filter(|d| d.code.as_ref() == Some(&unexpanded))
                        .cloned(),
                );
            }
            if let Some(ruleset) = self.state.rules.read().ruleset.as_ref() {
                let files = [(path, parsed)];
                let undefined = validate_ruleset_references(&files, ruleset, table);
                diagnostics.extend(undefined.iter().map(to_diagnostic));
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
            // The document version this text belongs to, with its hash.
            let source = parsed_version.map(|version| (version, text_hash()));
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
                source.map(|(_, hash)| hash),
            );

            // Keep the inline-script registry current: re-register a `common/inline_scripts`
            // body under its call name so the NEXT validate of any caller sees the new
            // content. Queued for the dependent sweep so open callers see it on THIS pass (#259).
            let inline_change = self.refresh_inline_script_checked(uri, text, source);
            if let Some(name) = inline_change {
                if cancel.is_some() {
                    let every_file = NameTokens::default();
                    self.state.pending_export_sweep.lock().add(every_file);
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
                    let logical = self.logical_path(uri);
                    let paths = FilePaths {
                        identity: uri,
                        logical: &logical,
                    };
                    let run = if track {
                        match cancel {
                            Some(flag) => validate_prepared_tracking_uses_cancellable(
                                parsed, paths, &prepared, flag,
                            )
                            .map(|(errs, used)| (errs, Some(used))),
                            None => {
                                let (errs, used) =
                                    validate_prepared_tracking_uses(parsed, paths, &prepared);
                                Some((errs, Some(used)))
                            }
                        }
                    } else {
                        match cancel {
                            Some(flag) => {
                                validate_prepared_cancellable(parsed, paths, &prepared, flag)
                                    .map(|errs| (errs, None))
                            }
                            None => Some((validate_prepared(parsed, paths, &prepared), None)),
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
                    append_missing_loc_errors(paths, &prepared, &mut errs);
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
mod info_revision_tests;

#[cfg(test)]
mod truncation_tests;

#[cfg(test)]
mod whole_line_range_tests;

#[cfg(test)]
mod cancellation_tests;

#[cfg(test)]
mod dependent_tests;

#[cfg(test)]
mod ignored_tests;

#[cfg(test)]
mod loc_rebuild_tests;

#[cfg(test)]
mod loc_encoding_tests;

#[cfg(test)]
mod publication_tests;

#[cfg(test)]
mod save_tests;

#[cfg(test)]
mod test_support;

// Keep the watched-file tests beside the scanner without exposing validation internals.
#[cfg(test)]
#[path = "scan/watched_tests.rs"]
mod watched_tests;

#[cfg(test)]
mod inline_ignore_tests;

#[cfg(test)]
mod raw_equipment_icon_tests;
