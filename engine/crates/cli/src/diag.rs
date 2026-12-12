use cwtools_driver::diagnostic_hash::{
    diag_hash, diag_hash_for_native_path, legacy_diag_hash, legacy_diag_hash_for_native_path,
};
use cwtools_validation::{ErrorSeverity, ValidationError};
use std::borrow::Cow;
use std::path::Path;

/// One-slot memo of a file's trimmed lines, feeding [`diag_hash`]. Diagnostics
/// arrive grouped by file from both the validation and loc passes, so a single
/// slot keeps each file to one read and only one file resident.
#[derive(Default)]
pub(crate) struct SourceLines {
    file: String,
    text: String,
    /// Byte range of each trimmed line. `usize` because `read_text` has no size cap.
    lines: Vec<(usize, usize)>,
    inline_ignored: cwtools_validation::inline_ignore::InlineIgnoreMap,
}

impl SourceLines {
    /// Trimmed text of 1-based `line` in `file`; `""` when the file can't be
    /// read or the line doesn't exist (whole-file diagnostics report line 0).
    pub(crate) fn trimmed(&mut self, file: &str, line: u32) -> &str {
        self.trimmed_from(file, Path::new(file), line)
    }

    /// Read through the native path while memoizing by its lossless identity
    /// key. This lets reports display a lossy spelling without conflating two
    /// distinct non-UTF-8 filenames internally.
    pub(crate) fn trimmed_path(&mut self, key: &str, path: &Path, line: u32) -> &str {
        self.trimmed_from(key, path, line)
    }

    fn trimmed_from(&mut self, key: &str, path: &Path, line: u32) -> &str {
        if self.file != key {
            // The read owns its text, so it moves in without a copy.
            self.text = cwtools_file_manager::read_text(path).unwrap_or_default();
            self.index(key);
        }
        line.checked_sub(1)
            .and_then(|i| self.lines.get(i as usize))
            .and_then(|&(start, end)| self.text.get(start..end))
            .unwrap_or("")
    }

    /// Seed `key` from a source already read through its indexed snapshot, so
    /// the next lookup for it needs no second read. `None` memoizes an empty file.
    pub(crate) fn set_text(&mut self, key: &str, text: Option<&str>) {
        self.text.clear();
        self.text.push_str(text.unwrap_or_default());
        self.index(key);
    }

    /// Index the text now in the slot under `key`, reusing the buffers' capacity.
    fn index(&mut self, key: &str) {
        self.file.clear();
        self.file.push_str(key);
        self.lines.clear();
        self.inline_ignored.clear();
        let base = self.text.as_ptr() as usize;
        for (i, line) in self.text.lines().enumerate() {
            let line = line.trim();
            // `lines` and `trim` only narrow the slice, so its address gives the offset.
            let start = line.as_ptr() as usize - base;
            self.lines.push((start, start + line.len()));
            if let Some(codes) = cwtools_validation::inline_ignore::inline_directive_codes(line) {
                self.inline_ignored
                    .insert(i as u32 + 1, codes.into_iter().collect());
            }
        }
    }

    /// Whether a `# cwtools-ignore` directive in `file` suppresses a
    /// diagnostic with 1-based `line` and `code`. Reuses the same memo the
    /// trimmed-line lookup maintains, so per file it is one read at most.
    pub(crate) fn inline_suppressed(&mut self, file: &str, line: u32, code: &str) -> bool {
        self.trimmed(file, line);
        cwtools_validation::inline_ignore::inline_suppressed(&self.inline_ignored, line, code)
    }

    pub(crate) fn inline_suppressed_path(
        &mut self,
        key: &str,
        path: &Path,
        line: u32,
        code: &str,
    ) -> bool {
        self.trimmed_path(key, path, line);
        cwtools_validation::inline_ignore::inline_suppressed(&self.inline_ignored, line, code)
    }
}

/// Escape a field for CSV output.
fn csv_escape(s: &str) -> Cow<'_, str> {
    if s.contains([',', '"', '\r', '\n']) {
        Cow::Owned(format!("\"{}\"", s.replace('"', "\"\"")))
    } else {
        Cow::Borrowed(s)
    }
}

/// One rendered diagnostic row for the `validate` report. Reads only
/// file/severity/code/message/line/hash — never a diagnostic's `fix`, so a
/// `SuggestedFix` payload is inert here (locked in by `fix_payload_is_inert_in_report`).
pub(crate) struct Diag {
    pub(crate) file: cwtools_validation::FilePath,
    pub(crate) severity: cwtools_validation::ErrorSeverity,
    /// The catalog id (`""` for a diagnostic with no code). Both sources hand
    /// one out as `&'static str`, so the row never owns a copy.
    pub(crate) code: &'static str,
    pub(crate) message: String,
    pub(crate) line: u32,
    /// 1-based column, normalised from the emitting subsystem's convention.
    /// Only the `github` and `sarif` reports read it, so it stays out of the
    /// hash and the cli/csv/json rows.
    pub(crate) col: u32,
    pub(crate) hash: String,
    /// The previous line-number digest, for matching older baselines only.
    /// Empty unless an `--ignore-hashes` baseline was loaded — nothing else
    /// reads it, and computing one costs another relativize-and-digest per
    /// diagnostic.
    pub(crate) legacy_hash: String,
    /// Exclusive end of the diagnostic's span, 1-based line and column, when
    /// the emit site had a range to give. Only the `sarif` report reads it, so
    /// it stays out of the hash and the cli/csv/json rows.
    pub(crate) end: Option<(u32, u32)>,
    /// Secondary spans the message refers to, always inside this row's own
    /// file. Same contract as `end`: `sarif` only.
    pub(crate) related: Vec<Related>,
}

/// A secondary span on a report row, normalised to the 1-based columns the CI
/// formats use. `end` is exclusive, like [`Diag::end`].
pub(crate) struct Related {
    pub(crate) message: String,
    pub(crate) line: u32,
    pub(crate) col: u32,
    pub(crate) end: (u32, u32),
}

/// Whether a `--ignore-hashes` baseline suppresses `d`. Both digests are
/// accepted for the migration window: baselines written before the digest
/// became content-derived keep matching, while only the new one is ever
/// emitted, so a rewritten baseline converts itself.
pub(crate) fn is_ignored(ignored: &std::collections::HashSet<String>, d: &Diag) -> bool {
    ignored.contains(&d.hash) || ignored.contains(&d.legacy_hash)
}

/// The legacy line-number digest, or an empty string when no baseline is loaded
/// and nothing will ever compare against it.
fn legacy_hash_if_wanted(
    wanted: bool,
    root: &Path,
    file: &str,
    code: &str,
    message: &str,
    line: u32,
) -> String {
    if wanted {
        legacy_diag_hash(root, file, code, message, line)
    } else {
        String::new()
    }
}

/// Map a `ValidationError` to a report `Diag`, computing its hash from the
/// trimmed source line. The `fix` field is deliberately dropped. `root` is the
/// mod root the hash is relativized against.
#[cfg(test)]
pub(crate) fn validation_to_diag(
    root: &Path,
    err: ValidationError,
    line_text: &str,
    legacy: bool,
) -> Diag {
    let display_file = err.file.clone();
    let native_file = Path::new(display_file.as_ref()).to_path_buf();
    validation_to_diag_with_path(root, err, &native_file, display_file, line_text, legacy)
}

/// Map a `ValidationError` to a report `Diag`, computing its hash from the
/// trimmed source line and retaining a readable path display separately from
/// the lossless identity key carried by the error. The `fix` field is dropped.
pub(crate) fn validation_to_diag_with_path(
    root: &Path,
    err: ValidationError,
    native_file: &Path,
    display_file: impl Into<cwtools_validation::FilePath>,
    line_text: &str,
    legacy: bool,
) -> Diag {
    let code = err.code.unwrap_or_default();
    let hash =
        diag_hash_for_native_path(root, &err.file, native_file, code, &err.message, line_text);
    let legacy_hash = if legacy {
        legacy_diag_hash_for_native_path(root, &err.file, native_file, code, &err.message, err.line)
    } else {
        String::new()
    };
    Diag {
        file: display_file.into(),
        severity: err.severity,
        code,
        message: err.message,
        line: err.line,
        // Parser columns are 0-based; both CI formats are 1-based.
        col: err.col as u32 + 1,
        hash,
        legacy_hash,
        // The parser's exclusive 0-based end column lands on SARIF's exclusive
        // 1-based `endColumn` by the same +1; the line is 1-based already.
        end: err.end.map(|(line, col)| (line, col as u32 + 1)),
        related: err
            .related
            .into_iter()
            .map(|r| Related {
                message: r.message,
                line: r.line,
                col: r.col as u32 + 1,
                end: (r.end.0, r.end.1 as u32 + 1),
            })
            .collect(),
    }
}

/// Map a `LocDiagnostic` to a report `Diag`, computing its hash. Consumes the
/// diagnostic (moves file/message). The `fix` field is deliberately dropped,
/// same as `validation_to_diag`. `root` is the mod root the hash is
/// relativized against.
pub(crate) fn loc_diagnostic_to_diag(
    root: &Path,
    d: cwtools_localization::LocDiagnostic,
    line_text: &str,
    legacy: bool,
) -> Diag {
    let line = d.line as u32;
    let hash = diag_hash(root, &d.file, d.code, &d.message, line_text);
    let legacy_hash = legacy_hash_if_wanted(legacy, root, &d.file, d.code, &d.message, line);
    Diag {
        file: d.file.as_str().into(),
        severity: d.severity,
        code: d.code,
        message: d.message,
        line,
        // Loc diagnostics already count columns from 1.
        col: (d.col as u32).max(1),
        hash,
        legacy_hash,
        // A loc diagnostic carries a point, not a range.
        end: None,
        related: Vec::new(),
    }
}

/// Map a rules-config `RuleParseError` to a report `Diag`, computing its hash
/// from the trimmed source line. Consumes the error (moves the message). `root`
/// is the rules root the hash is relativized against, so a baseline survives the
/// ruleset being checked out somewhere else.
pub(crate) fn rule_error_to_diag(
    root: &Path,
    err: cwtools_rules::ruleset_loader::RuleParseError,
    line_text: &str,
    legacy: bool,
) -> Diag {
    let file = err.file.to_string_lossy().into_owned();
    let hash = diag_hash(root, &file, err.code, &err.message, line_text);
    let legacy_hash = legacy_hash_if_wanted(legacy, root, &file, err.code, &err.message, err.line);
    Diag {
        file: file.as_str().into(),
        severity: err.severity,
        code: err.code,
        message: err.message,
        line: err.line,
        // Rules columns are 0-based; both CI formats are 1-based.
        col: err.col as u32 + 1,
        hash,
        legacy_hash,
        // A rules-config problem carries a point, not a range.
        end: None,
        related: Vec::new(),
    }
}

/// Map a `LocService` fatal parse error (a file that couldn't even be
/// lenient-parsed, so there's no line number) to a report `Diag`. Always
/// Error-severity; `line` is 0 like other whole-file diagnostics, so there's no
/// source line to key the hash on. `root` is the mod root the hash is
/// relativized against.
pub(crate) fn loc_parse_error_to_diag(
    root: &Path,
    file: String,
    message: String,
    legacy: bool,
) -> Diag {
    let hash = diag_hash(root, &file, "", &message, "");
    let legacy_hash = legacy_hash_if_wanted(legacy, root, &file, "", &message, 0);
    Diag {
        file: file.as_str().into(),
        severity: ErrorSeverity::Error,
        code: "",
        message,
        line: 0,
        col: 1,
        hash,
        legacy_hash,
        end: None,
        related: Vec::new(),
    }
}

/// One CSV report row (trailing newline included).
pub(crate) fn csv_row(d: &Diag) -> String {
    format!(
        "{},{},{:?},{},{},{}\n",
        csv_escape(&d.file),
        d.line,
        d.severity,
        csv_escape(d.code),
        csv_escape(&d.message),
        d.hash
    )
}

/// One JSON report row (trailing newline included); `last` suppresses the comma.
pub(crate) fn json_row(d: &Diag, last: bool) -> String {
    #[derive(serde::Serialize)]
    struct JsonRow<'a> {
        file: &'a str,
        line: u32,
        severity: String,
        code: &'a str,
        message: &'a str,
        hash: &'a str,
    }
    let row = JsonRow {
        file: &d.file,
        line: d.line,
        severity: format!("{:?}", d.severity),
        code: d.code,
        message: &d.message,
        hash: &d.hash,
    };
    let mut s = String::from("  ");
    s.push_str(&serde_json::to_string(&row).unwrap());
    if !last {
        s.push(',');
    }
    s.push('\n');
    s
}

/// The ANSI color of a severity tag, matching the three levels a reader
/// actually triages by: red stops the build, yellow probably should, and the
/// two advisory levels recede.
fn severity_color(s: ErrorSeverity) -> &'static str {
    match s {
        ErrorSeverity::Error => "\x1b[31m",
        ErrorSeverity::Warning => "\x1b[33m",
        ErrorSeverity::Information | ErrorSeverity::Hint => "\x1b[90m",
    }
}

/// One grouped-CLI report row (the per-diagnostic line, not the file header).
/// `color` paints the severity tag; it is off for everything but a report going
/// to a terminal, so a redirected run is unchanged (see `run::color_enabled`).
pub(crate) fn cli_row(d: &Diag, color: bool) -> String {
    let code_part = if d.code.is_empty() {
        String::new()
    } else {
        format!("[{}] ", d.code)
    };
    let severity = if color {
        format!("{}[{:?}]\x1b[0m", severity_color(d.severity), d.severity)
    } else {
        format!("[{:?}]", d.severity)
    };
    format!(
        "    {} {}{} (line {})\n",
        severity, code_part, d.message, d.line
    )
}

/// Ordinal rank for `--min-severity` filtering: higher is more severe.
pub(crate) fn severity_rank(s: ErrorSeverity) -> u8 {
    match s {
        ErrorSeverity::Error => 3,
        ErrorSeverity::Warning => 2,
        ErrorSeverity::Information => 1,
        ErrorSeverity::Hint => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::ast::{SourcePos, SourceRange};
    use cwtools_parser::fix::SuggestedFix;
    use cwtools_test_support::abs;
    use std::path::PathBuf;

    #[test]
    fn source_lines_decode_cp1252_like_the_engine() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("source.txt");
        std::fs::write(&file, b"caf\xe9 = no\n").unwrap();
        let mut lines = SourceLines::default();
        assert_eq!(lines.trimmed_path("source", &file, 1), "caf\u{e9} = no");
    }

    fn err_base() -> ValidationError {
        ValidationError {
            message: "redundant default, remove it".to_string(),
            severity: ErrorSeverity::Information,
            line: 12,
            col: 4,
            file: "common/ideas/x.txt".into(),
            code: Some("CW282"),
            fix: None,
            end: None,
            related: Vec::new(),
        }
    }

    #[test]
    fn csv_escape_quotes_record_separators_and_special_fields() {
        for (input, expected) in [
            ("plain", "plain"),
            ("a\rb", "\"a\rb\""),
            ("a\nb", "\"a\nb\""),
            ("a\r\nb", "\"a\r\nb\""),
            ("a,b", "\"a,b\""),
            ("a\"b", "\"a\"\"b\""),
        ] {
            assert_eq!(csv_escape(input), expected, "field: {input:?}");
        }
    }

    #[test]
    fn csv_row_quotes_carriage_returns_in_path_and_message() {
        let root = Path::new(".");
        let mut err = err_base();
        err.file = "common/a\rb.txt".into();
        err.message = "first\rsecond".to_string();
        let diag = validation_to_diag(root, err, "x", false);
        assert_eq!(
            csv_row(&diag),
            format!(
                "\"common/a\rb.txt\",12,Information,CW282,\"first\rsecond\",{}\n",
                diag.hash
            )
        );
    }

    /// Bug: the digest used to be keyed on whatever path string an invocation
    /// happened to produce. The same file under the mod root, spelled
    /// absolute in one run, relative in another, `./`-prefixed in a third and
    /// backslash-separated in a fourth (as a Windows run would spell it),
    /// must all collapse to one digest.
    #[test]
    fn diag_hash_is_stable_across_path_spellings_of_the_same_file() {
        let root = PathBuf::from(abs("repo/mod"));
        let spellings = [
            abs("repo/mod/common/x.txt"),
            "common/x.txt".to_string(),
            abs("repo/mod/./common/x.txt"),
            r"\repo\mod\common\x.txt".to_string(),
        ];
        let hashes: Vec<String> = spellings
            .iter()
            .map(|f| diag_hash(&root, f, "CW282", "m", "cost = 150"))
            .collect();
        for (spelling, hash) in spellings.iter().zip(&hashes) {
            assert_eq!(
                *hash, hashes[0],
                "{spelling:?} must hash the same as {:?}",
                spellings[0]
            );
        }
    }

    /// Non-UTF-8 identity keys must be relativized while still native paths;
    /// hashing their encoded absolute spelling makes baselines depend on the
    /// checkout location and on whether the root was passed relatively.
    #[cfg(unix)]
    // macOS filesystems reject filenames with invalid UTF-8 bytes (EILSEQ),
    // so skip before the test attempts to create its fixture files there.
    #[cfg_attr(
        target_os = "macos",
        ignore = "macOS rejects non-UTF-8 filenames with EILSEQ"
    )]
    #[test]
    fn non_utf8_diagnostic_hash_is_stable_across_roots_and_root_spellings() {
        use cwtools_file_manager::path_identity;
        use std::os::unix::ffi::OsStringExt;

        let cwd = std::path::absolute(".").unwrap();
        let first_root = tempfile::tempdir_in(".").unwrap();
        let second_root = tempfile::tempdir_in(".").unwrap();
        let first_root_abs = std::path::absolute(first_root.path()).unwrap();
        let second_root_abs = std::path::absolute(second_root.path()).unwrap();
        let first_root_relative = first_root_abs.strip_prefix(&cwd).unwrap();
        let filename = std::ffi::OsString::from_vec(b"script-\x80.txt".to_vec());
        let first_file = first_root_abs.join(&filename);
        let second_file = second_root_abs.join(&filename);
        std::fs::write(&first_file, "bad = 1\n").unwrap();
        std::fs::write(&second_file, "bad = 1\n").unwrap();

        let first_key = path_identity(&first_file);
        let second_key = path_identity(&second_file);
        let diag_for = |root: &Path, path: &Path, key: &str| {
            validation_to_diag_with_path(
                root,
                ValidationError {
                    message: "message".to_string(),
                    severity: ErrorSeverity::Error,
                    line: 7,
                    col: 0,
                    file: key.to_string().into(),
                    code: Some("CW282"),
                    fix: None,
                    end: None,
                    related: Vec::new(),
                },
                path,
                path.display().to_string(),
                "bad = 1",
                true,
            )
        };
        let first = diag_for(&first_root_abs, &first_file, &first_key);
        let second = diag_for(&second_root_abs, &second_file, &second_key);
        let relative_root = diag_for(first_root_relative, &first_file, &first_key);
        assert_eq!(
            first.hash, second.hash,
            "checkout roots must not affect hashes"
        );
        assert_eq!(
            first.hash, relative_root.hash,
            "relative and absolute root spellings must agree"
        );
        assert_eq!(first.legacy_hash, second.legacy_hash);
        assert_eq!(first.legacy_hash, relative_root.legacy_hash);
    }

    /// A file outside the root (e.g. a vanilla install path reported
    /// alongside mod files) still produces a stable digest, not a panic.
    #[test]
    fn diag_hash_is_stable_for_a_file_outside_the_root() {
        let root = PathBuf::from(abs("repo/mod"));
        let a = diag_hash(
            &root,
            &abs("vanilla/common/x.txt"),
            "CW282",
            "m",
            "cost = 150",
        );
        let b = diag_hash(
            &root,
            &abs("vanilla/common/x.txt"),
            "CW282",
            "m",
            "cost = 150",
        );
        assert_eq!(a, b);
    }

    /// Same diagnostic on the same source text, moved down two lines.
    #[test]
    fn hash_survives_line_motion() {
        let mut moved = err_base();
        moved.line += 2;
        let root = Path::new(".");
        let before = validation_to_diag(root, err_base(), "cost = 150", true);
        let after = validation_to_diag(root, moved, "cost = 150", true);
        assert_eq!(
            before.hash, after.hash,
            "inserting a line above a diagnostic must not change its digest"
        );
        assert_ne!(
            before.legacy_hash, after.legacy_hash,
            "the legacy digest is the one that moved"
        );
    }

    /// Editing the offending line is a real change: the baseline entry should
    /// stop matching so the diagnostic is re-triaged.
    #[test]
    fn hash_changes_when_the_source_line_changes() {
        let root = Path::new(".");
        let a = validation_to_diag(root, err_base(), "cost = 150", true);
        let b = validation_to_diag(root, err_base(), "cost = 200", true);
        assert_ne!(a.hash, b.hash);
    }

    /// Migration: a baseline written with the old line-number digest still
    /// suppresses its diagnostic, and only the new digest is emitted.
    #[test]
    fn legacy_hashes_still_match_but_are_not_emitted() {
        let root = Path::new(".");
        let d = validation_to_diag(root, err_base(), "cost = 150", true);
        let legacy = legacy_diag_hash(
            root,
            "common/ideas/x.txt",
            "CW282",
            "redundant default, remove it",
            12,
        );
        assert_eq!(d.legacy_hash, legacy);
        assert_ne!(
            d.hash, legacy,
            "the emitted digest is the content-derived one"
        );

        let baseline: std::collections::HashSet<String> = [legacy].into_iter().collect();
        assert!(
            is_ignored(&baseline, &d),
            "old baselines must keep matching"
        );

        let fresh: std::collections::HashSet<String> = [d.hash.clone()].into_iter().collect();
        assert!(is_ignored(&fresh, &d), "new baselines match too");
        // The report and --output-hashes only ever see the new digest.
        assert!(csv_row(&d).contains(&d.hash));
        assert!(!csv_row(&d).contains(&d.legacy_hash));
    }

    /// The legacy digest exists only to match an `--ignore-hashes` baseline, so
    /// a run without one does not compute it. Everything else about the row is
    /// unchanged, including the emitted digest.
    #[test]
    fn legacy_hash_is_skipped_without_a_baseline() {
        let root = Path::new(".");
        let with_baseline = validation_to_diag(root, err_base(), "cost = 150", true);
        let without = validation_to_diag(root, err_base(), "cost = 150", false);

        assert!(
            without.legacy_hash.is_empty(),
            "no baseline means no legacy digest, got {:?}",
            without.legacy_hash
        );
        assert!(!with_baseline.legacy_hash.is_empty());
        assert_eq!(
            with_baseline.hash, without.hash,
            "the emitted digest must not depend on whether a baseline was loaded"
        );
        assert_eq!(csv_row(&with_baseline), csv_row(&without));
    }

    /// Skipping the legacy digest must not change which diagnostics a baseline
    /// suppresses. The new digest still matches, and an unrelated baseline still
    /// does not — an empty `legacy_hash` must never be treated as a match.
    #[test]
    fn skipping_the_legacy_hash_does_not_change_suppression() {
        let root = Path::new(".");
        let d = validation_to_diag(root, err_base(), "cost = 150", false);

        let fresh: std::collections::HashSet<String> = [d.hash.clone()].into_iter().collect();
        assert!(
            is_ignored(&fresh, &d),
            "a baseline holding the new digest still suppresses"
        );

        let unrelated: std::collections::HashSet<String> =
            ["0000000000000000".to_string()].into_iter().collect();
        assert!(
            !is_ignored(&unrelated, &d),
            "an unrelated baseline must not suppress"
        );
        assert!(
            !is_ignored(&std::collections::HashSet::new(), &d),
            "an empty baseline must not suppress"
        );
    }

    /// The legacy digest is a compatibility contract with baselines already on
    /// disk, so its bytes are frozen, not just its shape. This value is FNV-1a-64
    /// over `common/ideas/x.txt|CW282|redundant default|12`, exactly what the
    /// old line-number `diag_hash` emitted.
    #[test]
    fn legacy_hash_digest_is_frozen() {
        assert_eq!(
            legacy_diag_hash(
                Path::new("."),
                "common/ideas/x.txt",
                "CW282",
                "redundant default",
                12
            ),
            "8e7fd969bd9ea463"
        );
    }

    /// Whole-file diagnostics (line 0) have no source line; the digest still
    /// distinguishes them by file/code/message.
    #[test]
    fn parse_error_hashes_are_distinct_without_a_source_line() {
        let root = Path::new(".");
        let a = loc_parse_error_to_diag(root, "l_english.yml".into(), "bad yaml".into(), true);
        let b = loc_parse_error_to_diag(root, "l_english.yml".into(), "worse yaml".into(), true);
        assert_ne!(a.hash, b.hash);
    }

    #[test]
    fn source_lines_trims_and_handles_missing_input() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("x.txt");
        std::fs::write(&file, "first\n    indented = yes\n").unwrap();
        let path = file.to_str().unwrap();

        let mut sources = SourceLines::default();
        assert_eq!(sources.trimmed(path, 2), "indented = yes");
        assert_eq!(sources.trimmed(path, 1), "first");
        assert_eq!(sources.trimmed(path, 0), "", "line 0 has no source line");
        assert_eq!(sources.trimmed(path, 99), "", "past the end of the file");
        assert_eq!(sources.trimmed("/no/such/file.txt", 1), "");
        // The slot re-fills when the file changes back.
        assert_eq!(sources.trimmed(path, 1), "first");
    }

    /// Every 1-based line of the slot for `key` equals the `lines` plus `trim`
    /// reference, and lines 0 and one past the end are empty.
    fn assert_matches_reference(sources: &mut SourceLines, key: &str, text: &str) {
        let expected: Vec<&str> = text.lines().map(str::trim).collect();
        assert_eq!(sources.lines.len(), expected.len(), "{text:?}");
        for (i, want) in expected.iter().enumerate() {
            let line = i as u32 + 1;
            assert_eq!(sources.trimmed(key, line), *want, "{text:?}, line {line}");
        }
        assert_eq!(sources.trimmed(key, 0), "", "{text:?}, line 0");
        let past_end = expected.len() as u32 + 1;
        assert_eq!(sources.trimmed(key, past_end), "", "{text:?}, past the end");
    }

    #[test]
    fn source_lines_match_lines_and_trim_for_every_line_ending() {
        let mut sources = SourceLines::default();
        for text in [
            "",
            "\n",
            "\r\n\r\n",
            "only",
            "no trailing newline\nlast",
            "crlf\r\n  indented  \r\n\r\nlast\r\n",
            "lone\rcr in the middle\nand at the end\r",
            "blank\n\n   \n\t\nlines\n\n",
            "\u{feff}bom stays on line one\n  next\n",
            "  caf\u{e9} \u{1f600} w\u{f6}rld  \n\u{a0}\u{3000}nbsp edges\u{3000}\u{a0}\n\u{85}nel\u{2028}\n",
        ] {
            // One slot reused across texts, as it is across files.
            sources.set_text("memo", Some(text));
            assert_matches_reference(&mut sources, "memo", text);
        }
    }

    #[test]
    fn source_lines_read_from_disk_match_lines_and_trim() {
        let tmp = tempfile::tempdir().unwrap();
        let mut sources = SourceLines::default();
        // The BOM is kept on a UTF-8 file and stripped from a CP1252 one.
        for (name, bytes, first) in [
            (
                "bom_utf8",
                b"\xef\xbb\xbfkey = 1\r\n  \xc3\xa9 = 2  \r\nlast".as_slice(),
                "\u{feff}key = 1",
            ),
            (
                "bom_cp1252",
                b"\xef\xbb\xbfcaf\xe9 = no\r\n  \x93q\x94 \r\nlast\r",
                "caf\u{e9} = no",
            ),
            ("cp1252", b"caf\xe9 = no\n\n  \x80 \n", "caf\u{e9} = no"),
        ] {
            let file = tmp.path().join(name);
            std::fs::write(&file, bytes).unwrap();
            let text = cwtools_file_manager::read_text(&file).unwrap();
            assert_eq!(sources.trimmed_path(name, &file, 1), first);
            assert_matches_reference(&mut sources, name, &text);
        }
    }

    #[test]
    fn source_lines_second_file_replaces_the_first_with_its_suppressions() {
        let tmp = tempfile::tempdir().unwrap();
        let second = tmp.path().join("second.txt");
        std::fs::write(&second, "x = 1\ny = 2\n").unwrap();

        let mut sources = SourceLines::default();
        sources.set_text(
            "first",
            Some("a = 1\n# cwtools-ignore CW100\nb = 2\nc = 3\nd = 4\ne = 5\n"),
        );
        for line in 1..=3 {
            assert!(sources.inline_suppressed("first", line, "CW100"), "{line}");
        }
        assert!(!sources.inline_suppressed("first", 4, "CW100"));
        assert_eq!(sources.trimmed("first", 6), "e = 5");

        for line in 1..=3 {
            assert!(
                !sources.inline_suppressed_path("second", &second, line, "CW100"),
                "{line}"
            );
        }
        assert!(sources.inline_ignored.is_empty());
        assert_eq!(sources.lines.len(), 2);
        assert_eq!(sources.trimmed("second", 2), "y = 2");
        assert_eq!(sources.trimmed("second", 3), "");
        assert_eq!(sources.trimmed("second", 6), "");

        sources.set_text("third", None);
        assert!(sources.lines.is_empty());
        assert_eq!(sources.trimmed("third", 1), "");
    }

    /// The buffers keep their allocation when a smaller source replaces a larger one.
    #[test]
    fn set_text_reuses_buffers_for_a_smaller_source() {
        let mut sources = SourceLines::default();
        sources.set_text("big", Some("a = 1\nb = 2\nc = 3\nd = 4\n"));
        let (text, lines) = (sources.text.as_ptr(), sources.lines.as_ptr());
        sources.set_text("small", Some("e = 5\n"));
        assert_eq!(sources.text.as_ptr(), text);
        assert_eq!(sources.lines.as_ptr(), lines);
        assert_eq!(sources.trimmed("small", 1), "e = 5");
    }

    #[test]
    fn json_row_escapes_special_characters_via_serde() {
        let root = Path::new(".");
        let mut err = err_base();
        err.message = "say \"hi\"\\bye\n\r\t\u{0001}end".to_string();
        err.file = "a/b\"c.txt".into();
        let d = validation_to_diag(root, err, "x", false);
        let row = json_row(&d, true);
        // Must be valid JSON and round-trip.
        let v: serde_json::Value = serde_json::from_str(&row).unwrap();
        assert_eq!(v["message"], "say \"hi\"\\bye\n\r\t\u{0001}end");
        assert_eq!(v["file"], "a/b\"c.txt");
        // Raw bytes must not contain a literal newline inside the string value.
        assert!(row.contains("\\n"));
        assert!(row.contains("\\r"));
        assert!(row.contains("\\t"));
        assert!(row.contains("\\\""));
        assert!(row.contains("\\\\"));
    }

    #[test]
    fn json_report_rows_form_a_valid_json_array() {
        let root = Path::new(".");
        let d0 = validation_to_diag(root, err_base(), "x", false);
        let mut e1 = err_base();
        e1.message = "other".to_string();
        let d1 = validation_to_diag(root, e1, "y", false);
        let mut out = String::from("[\n");
        out.push_str(&json_row(&d0, false));
        out.push_str(&json_row(&d1, true));
        out.push_str("]\n");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v.as_array().unwrap().len(), 2);
    }

    // Inertness guard: a fix payload, an end position and a related span must not
    // change the digest or any of the three text rows. `sarif` reads the end and
    // the related spans on purpose (see `report`); nothing else may, or an
    // existing `--ignore-hashes` baseline would stop matching the moment an emit
    // site started recording a range.
    #[test]
    fn fix_payload_is_inert_in_report() {
        let base = err_base();
        let mut with_extras = base.clone();
        with_extras.fix = Some(SuggestedFix::delete(
            "Remove redundant default",
            SourceRange {
                start: SourcePos { line: 12, col: 4 },
                end: SourcePos { line: 13, col: 0 },
            },
        ));
        with_extras.end = Some((12, 30));
        with_extras.related = vec![cwtools_validation::RelatedSpan {
            message: "defined here".to_string(),
            line: 4,
            col: 2,
            end: (4, 8),
        }];

        let root = Path::new(".");
        let d0 = validation_to_diag(root, base, "cost = 150", true);
        let d1 = validation_to_diag(root, with_extras, "cost = 150", true);

        assert_eq!(d0.hash, d1.hash, "hash must ignore the extras");
        assert_eq!(d0.legacy_hash, d1.legacy_hash);
        assert_eq!(csv_row(&d0), csv_row(&d1), "csv row must ignore the extras");
        assert_eq!(json_row(&d0, true), json_row(&d1, true));
        assert_eq!(
            cli_row(&d0, false),
            cli_row(&d1, false),
            "cli row must ignore the extras"
        );
        // The sarif report is the one that does read them.
        assert_eq!(
            d1.end,
            Some((12, 31)),
            "0-based exclusive col becomes 1-based"
        );
        assert_eq!(d1.related.len(), 1);
        assert_eq!(d1.related[0].col, 3);
        assert_eq!(d1.related[0].end, (4, 9));
    }

    fn row_diag(severity: ErrorSeverity) -> Diag {
        Diag {
            file: "x.txt".into(),
            severity,
            code: "CW100",
            message: "m".to_string(),
            line: 3,
            col: 1,
            hash: String::new(),
            legacy_hash: String::new(),
            end: None,
            related: Vec::new(),
        }
    }

    /// The uncolored row is the shape every existing baseline and CI log holds.
    #[test]
    fn cli_row_without_color_is_plain_text() {
        assert_eq!(
            cli_row(&row_diag(ErrorSeverity::Error), false),
            "    [Error] [CW100] m (line 3)\n"
        );
    }

    #[test]
    fn cli_row_with_color_wraps_only_the_severity_tag() {
        let row = cli_row(&row_diag(ErrorSeverity::Warning), true);
        assert_eq!(row, "    \x1b[33m[Warning]\x1b[0m [CW100] m (line 3)\n");
        // One escape pair: the message and the code stay unpainted.
        assert_eq!(row.matches('\x1b').count(), 2);
    }

    #[test]
    fn cli_row_colors_the_three_triage_levels_apart() {
        let color_of = |s| {
            cli_row(&row_diag(s), true)
                .split_once('[')
                .map(|(_, rest)| format!("[{}", rest.split('m').next().unwrap()))
                .unwrap()
        };
        assert_eq!(color_of(ErrorSeverity::Error), "[31");
        assert_eq!(color_of(ErrorSeverity::Warning), "[33");
        assert_eq!(color_of(ErrorSeverity::Information), "[90");
        assert_eq!(color_of(ErrorSeverity::Hint), "[90");
    }
}
