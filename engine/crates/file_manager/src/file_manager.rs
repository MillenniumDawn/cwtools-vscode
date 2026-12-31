//! Finds a mod's files and reads them. Applies the ignore lists, `replace_path` and parent-mod
//! layering, detects the encoding, and keeps a scan inside its size budget.

use cwtools_parser::ast::{Arena, Child, ParseError};
use cwtools_parser::parser::{parse_string, parse_string_without_comments};
use cwtools_string_table::fnv::{FNV_OFFSET, fnv1a};
use cwtools_string_table::string_table::StringTable;
use std::path::{Path, PathBuf};
use thiserror::Error;

use crate::dlc::{
    dlc_archives, dlc_folders, name_in_pack, packed_files, packed_path, read_packed,
    split_packed_path,
};

/// A lossless, injective string key for a native filesystem path.
///
/// Ordinary UTF-8 paths retain their existing spelling. A path that cannot be
/// represented as UTF-8 gets a NUL-prefixed hex encoding of its native encoded bytes;
/// NUL cannot occur in a filesystem path, so this cannot collide with a valid
/// path's UTF-8 spelling. Keep this for identity keys only; use `Path::display`
/// when a human-readable lossy spelling is wanted.
pub fn path_identity(path: &Path) -> std::borrow::Cow<'_, str> {
    if let Some(path) = path.to_str() {
        return std::borrow::Cow::Borrowed(path);
    }

    use std::fmt::Write as _;
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut key = String::with_capacity(14 + bytes.len() * 2);
    key.push_str("\0cwtools-path:");
    for byte in bytes {
        write!(key, "{byte:02x}").expect("writing to a String cannot fail");
    }
    std::borrow::Cow::Owned(key)
}

/// Windows-1252 to Unicode mappings for bytes 0x80-0x9F, which differ from Latin-1.
/// Source: <https://encoding.spec.whatwg.org/index-windows-1252.txt>
const CP1252_HIGH: [char; 32] = [
    '\u{20AC}', // 0x80 €
    '\u{FFFD}', // 0x81 (undefined → replacement char)
    '\u{201A}', // 0x82 ‚
    '\u{0192}', // 0x83 ƒ
    '\u{201E}', // 0x84 „
    '\u{2026}', // 0x85 …
    '\u{2020}', // 0x86 †
    '\u{2021}', // 0x87 ‡
    '\u{02C6}', // 0x88 ˆ
    '\u{2030}', // 0x89 ‰
    '\u{0160}', // 0x8A Š
    '\u{2039}', // 0x8B ‹
    '\u{0152}', // 0x8C Œ
    '\u{FFFD}', // 0x8D (undefined)
    '\u{017D}', // 0x8E Ž
    '\u{FFFD}', // 0x8F (undefined)
    '\u{FFFD}', // 0x90 (undefined)
    '\u{2018}', // 0x91 '
    '\u{2019}', // 0x92 '
    '\u{201C}', // 0x93 "
    '\u{201D}', // 0x94 "
    '\u{2022}', // 0x95 •
    '\u{2013}', // 0x96 –
    '\u{2014}', // 0x97 —
    '\u{02DC}', // 0x98 ˜
    '\u{2122}', // 0x99 ™
    '\u{0161}', // 0x9A š
    '\u{203A}', // 0x9B ›
    '\u{0153}', // 0x9C œ
    '\u{FFFD}', // 0x9D (undefined)
    '\u{017E}', // 0x9E ž
    '\u{0178}', // 0x9F Ÿ
];

/// Decode a single byte as Windows-1252.
#[inline]
fn cp1252_byte(b: u8) -> char {
    if b < 0x80 {
        b as char
    } else if b <= 0x9F {
        CP1252_HIGH[(b - 0x80) as usize]
    } else {
        b as char
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileEncoding {
    /// Valid UTF-8 starting with the UTF-8 BOM (`EF BB BF`). What Paradox wants
    /// for loc files.
    Utf8Bom,
    /// Valid UTF-8 but with no BOM.
    Utf8NoBom,
    /// Not valid UTF-8 (decoded via Windows-1252 fallback).
    NonUtf8,
}

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Read a file as UTF-8 when valid, otherwise decode it using Windows-1252.
pub fn read_text(path: &Path) -> Result<String, FileError> {
    read_text_with_encoding(path).map(|(s, _)| s)
}

/// As [`read_text`], but also reports how the file was encoded so callers can
/// enforce encoding rules (e.g. localisation must be UTF-8 BOM).
pub fn read_text_with_encoding(path: &Path) -> Result<(String, FileEncoding), FileError> {
    Ok(decode_bytes(std::fs::read(path)?))
}

/// Read a file as text through a hard byte cap, returning the raw byte count. An over-cap
/// file is refused, not truncated, since a truncated script would parse into garbage.
/// Bulk discovery uses this; the unbounded [`read_text`] is for a file opened by name.
/// Also reads a file in a DLC archive.
/// Zero is a literal cap; use [`ScanBudget::read_cap`] to normalize unlimited budgets.
pub fn read_text_capped(path: &Path, max_bytes: u64) -> Result<(String, u64), FileError> {
    read_text_capped_with_encoding(path, max_bytes).map(|(s, _, n)| (s, n))
}

/// Read at most an already-reserved number of source bytes. The caller must
/// verify that the source still matches its pre-read metadata snapshot.
pub fn read_text_reserved(path: &Path, reserved: u64) -> Result<(String, u64), FileError> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(reserved)
        .read_to_end(&mut bytes)?;
    let len = bytes.len() as u64;
    Ok((decode_bytes(bytes).0, len))
}

/// Like [`read_text_capped`], but also reports the detected encoding.
pub fn read_text_capped_with_encoding(
    path: &Path,
    max_bytes: u64,
) -> Result<(String, FileEncoding, u64), FileError> {
    use std::io::Read as _;
    // `limit` bounds the allocation as well as the read, so a file that grows under
    // us or misreports its length still can't outrun the cap.
    let limit = max_bytes.saturating_add(1);
    let bytes = match std::fs::File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(limit).read_to_end(&mut bytes)?;
            bytes
        }
        Err(error) => read_packed(path, limit).unwrap_or(Err(error))?,
    };
    let n = bytes.len() as u64;
    if n > max_bytes {
        return Err(FileError::OverLimit {
            path: path.to_path_buf(),
            limit: max_bytes,
        });
    }
    let (text, enc) = decode_bytes(bytes);
    Ok((text, enc, n))
}

/// Decode already-read file bytes by the same rules as [`read_text`], for callers that
/// must own the read (the LSP's URI access boundary reads through a cap) but still
/// need script files to decode identically.
pub fn decode_bytes(bytes: Vec<u8>) -> (String, FileEncoding) {
    let has_bom = bytes.starts_with(&UTF8_BOM);
    // Fast path: valid UTF-8 (includes pure ASCII). The BOM, when present, is
    // valid UTF-8 (U+FEFF) and is kept in the string — existing parsers already
    // tolerate a leading BOM character.
    let bytes = match String::from_utf8(bytes) {
        Ok(s) => {
            let enc = if has_bom {
                FileEncoding::Utf8Bom
            } else {
                FileEncoding::Utf8NoBom
            };
            return (s, enc);
        }
        Err(e) => e.into_bytes(),
    };
    // Not valid UTF-8: strip a leading BOM if any, then decode as Windows-1252.
    let body = if has_bom { &bytes[3..] } else { &bytes[..] };
    let text = body.iter().map(|&b| cp1252_byte(b)).collect();
    (text, FileEncoding::NonUtf8)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Script,
    Localisation,
    Resource,
}

pub const SCRIPT_EXTENSIONS: &[&str] = &["txt", "gui", "gfx", "sfx", "asset", "map"];

pub fn is_loc_ext(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("yml") || ext.eq_ignore_ascii_case("yaml")
}

/// Classify a file by its extension, matching F# FileManager.fs:215-273.
pub(crate) fn classify_extension(path: &Path) -> FileKind {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if SCRIPT_EXTENSIONS.contains(&ext.as_str()) {
        FileKind::Script
    } else if is_loc_ext(&ext) {
        FileKind::Localisation
    } else {
        FileKind::Resource
    }
}

pub const EXCLUDED_DIRS: &[&str] = &[
    ".git",
    ".claude",
    "target",
    ".vs",
    "node_modules",
    "out",
    "dist",
    "bin",
    "obj",
    ".idea",
    ".vscode",
];

pub const EXCLUDED_ROOT_DIRS: &[&str] = &["resources"];

/// File names and globs that are never scanned or validated. Shared by
/// `FileManagerConfig::default` and `is_ignored_logical_path`, which runs
/// several times per edit and must not rebuild a config to read six strings.
pub const DEFAULT_EXCLUDE_PATTERNS: &[&str] = &[
    "Changelog.txt",
    "README.txt",
    "LICENSE.txt",
    "README.md",
    "LICENSE.md",
    "*.md",
];

pub fn is_excluded_dir(name: &str) -> bool {
    EXCLUDED_DIRS.iter().any(|d| name.eq_ignore_ascii_case(d))
}

pub fn is_excluded_root_dir(name: &str) -> bool {
    EXCLUDED_ROOT_DIRS
        .iter()
        .any(|d| name.eq_ignore_ascii_case(d))
}

fn accept_script_file(cfg: &FileManagerConfig, path: &Path, relative: &str) -> bool {
    if classify_extension(path) != FileKind::Script {
        return false;
    }
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !cfg
        .file_patterns
        .iter()
        .any(|pat| glob_match(pat, file_name))
    {
        return false;
    }
    if cfg
        .exclude_patterns
        .iter()
        .any(|pat| ignore_glob_match(pat, file_name, relative))
    {
        return false;
    }
    if cfg.max_file_size > 0
        && let Ok(meta) = path.metadata()
        && meta.len() > cfg.max_file_size
    {
        return false;
    }
    true
}

#[derive(Debug, Error)]
pub enum FileError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("directory does not exist: {0}")]
    MissingRoot(PathBuf),
    #[error("file-count budget exhausted at {0}")]
    FileCountBudget(PathBuf),
    /// A file exceeded the hard read cap for a scan. Distinct from a parse error: a
    /// special file that reports length 0 (e.g. `/dev/zero`) is refused, not read to EOF.
    #[error("file exceeds the {limit} byte read cap: {path}")]
    OverLimit { path: PathBuf, limit: u64 },
}

#[derive(Debug, Clone)]
pub struct DiscoveredFile {
    pub path: PathBuf,
    pub logical_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPath {
    pub path: PathBuf,
    pub root_relative_path: String,
    pub kind: FileKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryFailure {
    pub path: PathBuf,
    pub error: String,
}

impl DiscoveryFailure {
    pub fn file_count_budget(path: PathBuf) -> Self {
        Self {
            path,
            error: FILE_COUNT_BUDGET_ERROR.to_string(),
        }
    }

    pub fn is_file_count_budget(&self) -> bool {
        self.error == FILE_COUNT_BUDGET_ERROR
    }
}

#[derive(Debug, Default)]
pub struct DiscoveryReport {
    pub files: Vec<DiscoveredPath>,
    pub failures: Vec<DiscoveryFailure>,
    /// Eligible files consumed before layer shadowing, for a shared scan budget.
    pub examined: usize,
}

pub struct ParsedFile {
    pub path: PathBuf,
    pub logical_path: String,
    pub arena: Arena,
    pub root_children: Vec<Child>,
    pub errors: Vec<ParseError>,
}

#[derive(Debug, Clone)]
pub struct ModDescriptor {
    pub name: String,
    pub path: Option<String>,
    pub replace_paths: Vec<String>,
}

/// What a folder holds, by the folders directly in it. A game install reads as a `Mod`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectoryType {
    Mod,
    MultipleMod,
    Unknown,
}

#[derive(Clone)]
pub struct FileManagerConfig {
    pub root: PathBuf,
    pub include_dirs: Vec<String>,
    pub file_patterns: Vec<String>,
    pub exclude_patterns: Vec<String>,
    pub exclude_dirs: Vec<String>,
    pub exclude_dir_patterns: Vec<String>,
    pub exclude_root_dirs: Vec<String>,
    pub max_file_size: u64,
    /// Per-scan resource budget (file count and total bytes).
    pub scan_budget: ScanBudget,
}

/// Per-scan resource budget: guards one discovery/read pass against a pathological tree
/// (a symlink to `/`, a special file that reports length 0, a huge number of files) so it
/// can't allocate without bound. A limit of 0 disables it.
#[derive(Debug, Clone, Copy)]
pub struct ScanBudget {
    pub max_files: usize,
    pub max_bytes: u64,
    /// Hard per-file read cap (bytes). 0 = no per-file cap.
    pub max_file_size: u64,
}

impl Default for ScanBudget {
    fn default() -> Self {
        Self {
            max_files: 100_000,
            max_bytes: 2 * 1024 * 1024 * 1024, // 2 GiB
            // Loc and rules files can legitimately run to a few MB. The CLI's script
            // cap (2 MB) is a separate field, `FileManagerConfig::max_file_size`.
            max_file_size: 64 * 1024 * 1024, // 64 MB
        }
    }
}

impl ScanBudget {
    /// Convert a zero file limit to an unlimited discovery countdown.
    pub fn files_remaining(&self) -> usize {
        if self.max_files == 0 {
            usize::MAX
        } else {
            self.max_files
        }
    }

    /// Convert a zero per-file limit to an unlimited hard read cap.
    pub fn read_cap(&self) -> u64 {
        if self.max_file_size == 0 {
            u64::MAX
        } else {
            self.max_file_size
        }
    }
}

impl FileManagerConfig {
    /// Zero means unlimited, matching the no-filter discovery check.
    pub fn read_cap(&self) -> u64 {
        if self.max_file_size == 0 {
            u64::MAX
        } else {
            self.max_file_size
        }
    }
}

/// Atomic running total of bytes read in one scan, shared across the parallel read
/// fan-out so the whole scan stops adding files once the total-byte budget is exhausted.
#[derive(Debug, Default)]
pub struct ScanBytes(std::sync::atomic::AtomicU64);

impl ScanBytes {
    pub fn new() -> Self {
        Self(std::sync::atomic::AtomicU64::new(0))
    }

    /// Reserve `n` bytes against `max_bytes` (0 = unlimited). Returns true if
    /// the reservation is accepted, false if it would exceed the budget.
    pub fn try_reserve(&self, n: u64, max_bytes: u64) -> bool {
        use std::sync::atomic::Ordering;
        if max_bytes == 0 {
            return true;
        }
        let mut cur = self.0.load(Ordering::Relaxed);
        loop {
            if cur.saturating_add(n) > max_bytes {
                return false;
            }
            match self
                .0
                .compare_exchange_weak(cur, cur + n, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Default for FileManagerConfig {
    fn default() -> Self {
        Self {
            root: PathBuf::from("."),
            include_dirs: vec![
                "common".into(),
                "events".into(),
                "history".into(),
                "gfx".into(),
                "interface".into(),
                "decisions".into(),
                "missions".into(),
                "sound".into(),
                "music".into(),
            ],
            file_patterns: SCRIPT_EXTENSIONS.iter().map(|e| format!("*.{e}")).collect(),
            exclude_patterns: DEFAULT_EXCLUDE_PATTERNS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            exclude_dirs: EXCLUDED_DIRS.iter().map(|s| s.to_string()).collect(),
            exclude_dir_patterns: vec![],
            exclude_root_dirs: EXCLUDED_ROOT_DIRS.iter().map(|s| s.to_string()).collect(),
            max_file_size: 2 * 1024 * 1024, // 2 MB
            scan_budget: ScanBudget::default(),
        }
    }
}

pub struct FileManager {
    pub config: FileManagerConfig,
    pub string_table: StringTable,
}

impl FileManager {
    pub fn new(config: FileManagerConfig) -> Self {
        Self {
            config,
            string_table: StringTable::new(),
        }
    }

    pub fn with_string_table(config: FileManagerConfig, table: StringTable) -> Self {
        Self {
            config,
            string_table: table,
        }
    }

    pub fn discover_files(&self) -> Result<Vec<DiscoveredFile>, FileError> {
        let (files, failures) = self.discover_files_with_failures()?;
        if let Some(failure) = failures.iter().find(|f| f.is_file_count_budget()) {
            return Err(FileError::FileCountBudget(failure.path.clone()));
        }
        Ok(files)
    }

    pub fn discover_files_with_failures(
        &self,
    ) -> Result<(Vec<DiscoveredFile>, Vec<DiscoveryFailure>), FileError> {
        let mut failures = Vec::new();
        let mut paths: Vec<(PathBuf, String)> = Vec::new();
        let root = &self.config.root;
        if !root.is_dir() {
            return Err(FileError::MissingRoot(root.clone()));
        }

        for include_dir in &self.config.include_dirs {
            let dir = if include_dir == "." {
                root.clone()
            } else {
                root.join(include_dir)
            };
            if !dir.exists() {
                continue;
            }
            if self.collect_paths(&dir, &mut paths, &mut failures)? {
                break;
            }
        }

        Ok((
            paths
                .into_iter()
                .map(|(path, logical_path)| DiscoveredFile { path, logical_path })
                .collect(),
            failures,
        ))
    }

    pub fn discover_and_parse(&mut self) -> Result<Vec<ParsedFile>, FileError> {
        let files = self.discover_files()?;
        Ok(self.parse_files(files))
    }

    /// Parse a discovered subset with the same byte and per-file limits used
    /// by `discover_and_parse`. Callers that layer files after discovery can
    /// filter this list without bypassing the normal scan budget.
    pub fn parse_files(&self, files: Vec<DiscoveredFile>) -> Vec<ParsedFile> {
        use rayon::prelude::*;

        let table = &self.string_table;
        let max_file_size = self.config.read_cap();
        let max_bytes = self.config.scan_budget.max_bytes;
        let bytes = ScanBytes::new();
        files
            .into_par_iter()
            .filter_map(|file| {
                let content = match read_text_capped(&file.path, max_file_size) {
                    Ok((content, n)) => {
                        if !bytes.try_reserve(n, max_bytes) {
                            eprintln!(
                                "warn: skipping {}: scan byte budget exceeded",
                                file.path.display()
                            );
                            return None;
                        }
                        content
                    }
                    Err(e) => {
                        eprintln!("warn: skipping {}: {}", file.path.display(), e);
                        return None;
                    }
                };
                let parsed = parse_string_without_comments(&content, table);
                Some(ParsedFile {
                    path: file.path,
                    logical_path: file.logical_path,
                    arena: parsed.arena,
                    root_children: parsed.root_children,
                    errors: parsed.errors,
                })
            })
            .collect()
    }

    fn collect_paths(
        &self,
        dir: &Path,
        out: &mut Vec<(PathBuf, String)>,
        failures: &mut Vec<DiscoveryFailure>,
    ) -> Result<bool, FileError> {
        let root_prefix = normalize_root_prefix(&self.config.root);
        let is_root_level = dir == self.config.root.as_path();
        let cfg = &self.config;
        let mut accept = |path: &Path| -> Option<(PathBuf, String)> {
            if classify_extension(path) != FileKind::Script {
                return None;
            }
            let logical_path = compute_logical_path_with_root(path, &root_prefix);
            if !accept_script_file(cfg, path, &logical_path) {
                return None;
            }
            Some((path.to_path_buf(), logical_path))
        };
        let mut on_err = |path: &Path, e: std::io::Error| {
            eprintln!("warn: skipping {}: {}", path.display(), e);
            failures.push(DiscoveryFailure {
                path: path.to_path_buf(),
                error: e.to_string(),
            });
        };
        let mut state = WalkState {
            out: Vec::new(),
            remaining_files: self
                .config
                .scan_budget
                .files_remaining()
                .saturating_sub(out.len()),
            exhausted: false,
        };
        walk_dir_generic(
            dir,
            WalkRoot {
                prefix: &root_prefix,
                is_root_level,
            },
            cfg,
            &[],
            &mut accept,
            &mut on_err,
            &mut state,
        )
        .map_err(FileError::from)?;
        out.extend(state.out);
        Ok(state.exhausted)
    }

    pub fn discover_files_multi_mod(&self) -> Result<Vec<DiscoveredFile>, FileError> {
        let (files, failures) = self.discover_files_multi_mod_with_failures();
        if let Some(failure) = failures.iter().find(|f| f.is_file_count_budget()) {
            return Err(FileError::FileCountBudget(failure.path.clone()));
        }
        Ok(files)
    }

    pub fn discover_files_multi_mod_with_failures(
        &self,
    ) -> (Vec<DiscoveredFile>, Vec<DiscoveryFailure>) {
        let (files, failures, _) = self.discover_files_multi_mod_with_usage();
        (files, failures)
    }

    pub fn discover_files_multi_mod_with_usage(
        &self,
    ) -> (Vec<DiscoveredFile>, Vec<DiscoveryFailure>, usize) {
        let (mods, mut failures) = expand_multiple_mods_with_failures(&self.config.root);
        let (files, walk_failures, examined) = discover_files_multi_mod_with_failures(
            None,
            &mods,
            &self.config.include_dirs,
            &self.config.exclude_dir_patterns,
            self.config.scan_budget,
            &|path, logical| accept_script_file(&self.config, path, logical),
        );
        failures.extend(walk_failures);
        (
            files
                .into_iter()
                .map(|(path, logical_path)| DiscoveredFile { path, logical_path })
                .collect(),
            failures,
            examined,
        )
    }

    pub fn discover_and_parse_multi_mod(&mut self) -> Result<Vec<ParsedFile>, FileError> {
        Ok(self.parse_files(self.discover_files_multi_mod()?))
    }

    pub fn parse_single_file(&mut self, path: &Path) -> Result<ParsedFile, FileError> {
        let content = read_text(path)?;
        let logical_path = compute_logical_path(path, &self.config.root);
        let parsed = parse_string(&content, &self.string_table);
        Ok(ParsedFile {
            path: path.to_path_buf(),
            logical_path,
            arena: parsed.arena,
            root_children: parsed.root_children,
            errors: parsed.errors,
        })
    }
}

pub fn discover_paths(
    roots: &[&Path],
    config: &FileManagerConfig,
    kinds: &[FileKind],
) -> Result<DiscoveryReport, FileError> {
    let mut report = DiscoveryReport::default();
    let mut state = WalkState {
        out: Vec::new(),
        remaining_files: config.scan_budget.files_remaining(),
        exhausted: false,
    };

    for root in roots {
        if !root.is_dir() {
            return Err(FileError::MissingRoot((*root).to_path_buf()));
        }
        let root_prefix = normalize_root_prefix(root);
        let root_in_mod = localisation_folder_in_mod(root);
        let mut accept = |path: &Path| {
            let relative = compute_logical_path_with_root(path, &root_prefix);
            accept_path_in_folder(config, kinds, path, &relative, &root_in_mod)
        };
        let mut on_err = |path: &Path, error: std::io::Error| {
            report.failures.push(DiscoveryFailure {
                path: path.to_path_buf(),
                error: error.to_string(),
            });
        };
        walk_dir_generic(
            root,
            WalkRoot {
                prefix: &root_prefix,
                is_root_level: true,
            },
            config,
            &[],
            &mut accept,
            &mut on_err,
            &mut state,
        )
        .map_err(FileError::from)?;
        if state.exhausted {
            break;
        }
    }
    report.examined = config.scan_budget.files_remaining() - state.remaining_files;
    report.files = state.out;
    Ok(report)
}

/// The files of the DLC packs in the install at `config.root`, by the path the game mounts them
/// at. A pack that cannot be read is a failure and does not stop the others. The file limit counts
/// them apart from the other files, so `examined` stays zero.
pub fn discover_packed_paths(config: &FileManagerConfig, kinds: &[FileKind]) -> DiscoveryReport {
    let mut report = DiscoveryReport::default();
    let limit = config.scan_budget.files_remaining();
    for folder in dlc_folders(&config.root) {
        match discover_paths(&[&folder], config, kinds) {
            Ok(found) => {
                report.files.extend(found.files);
                report.failures.extend(found.failures);
            }
            Err(error) => report.failures.push(DiscoveryFailure {
                path: folder.clone(),
                error: error.to_string(),
            }),
        }
        if report.files.len() > limit {
            report.files.truncate(limit);
            report
                .failures
                .push(DiscoveryFailure::file_count_budget(folder));
            return report;
        }
    }
    for archive in dlc_archives(&config.root) {
        let files = match packed_files(&archive) {
            Ok(files) => files,
            Err(error) => {
                report.failures.push(DiscoveryFailure {
                    path: archive,
                    error: error.to_string(),
                });
                continue;
            }
        };
        for file in files {
            let path = packed_path(&archive, &file.name);
            let Some(found) = accept_discovered_path(config, kinds, &path, file.name) else {
                continue;
            };
            if found.kind == FileKind::Script && file.size > config.read_cap() {
                continue;
            }
            if report.files.len() == limit {
                report
                    .failures
                    .push(DiscoveryFailure::file_count_budget(archive));
                return report;
            }
            report.files.push(found);
        }
    }
    report
}

pub fn discover_paths_multi_mod(config: &FileManagerConfig, kinds: &[FileKind]) -> DiscoveryReport {
    let include_dirs = [".".to_string()];
    let (mods, mut failures) = expand_multiple_mods_with_failures(&config.root);
    let (files, walk_failures, examined) = discover_files_multi_mod_with_failures(
        None,
        &mods,
        &include_dirs,
        &config.exclude_dir_patterns,
        config.scan_budget,
        &|path, logical| accept_discovered_path(config, kinds, path, logical.to_string()).is_some(),
    );
    failures.extend(walk_failures);
    DiscoveryReport {
        files: files
            .into_iter()
            .filter_map(|(path, root_relative_path)| {
                accept_discovered_path(config, kinds, &path, root_relative_path)
            })
            .collect(),
        failures,
        examined,
    }
}

fn accept_discovered_path(
    config: &FileManagerConfig,
    kinds: &[FileKind],
    path: &Path,
    root_relative_path: String,
) -> Option<DiscoveredPath> {
    accept_path_in_folder(config, kinds, path, &root_relative_path, "")
}

/// `relative` is the path in the folder that is walked, `root_in_mod` where that folder is in
/// its mod.
fn accept_path_in_folder(
    config: &FileManagerConfig,
    kinds: &[FileKind],
    path: &Path,
    relative: &str,
    root_in_mod: &str,
) -> Option<DiscoveredPath> {
    let kind = classify_extension(path);
    if !kinds.contains(&kind) {
        return None;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if config
        .exclude_patterns
        .iter()
        .any(|pattern| ignore_glob_match(pattern, file_name, relative))
    {
        return None;
    }
    let root_relative_path = format!("{root_in_mod}{relative}");
    if kind == FileKind::Script
        && (!is_included_script_path(&root_relative_path, &config.include_dirs)
            || !accept_script_file(config, path, &root_relative_path))
    {
        return None;
    }
    if kind == FileKind::Localisation
        && (!is_localisation_path(&root_relative_path) || has_hidden_component(&root_relative_path))
    {
        return None;
    }
    Some(DiscoveredPath {
        path: path.to_path_buf(),
        root_relative_path,
        kind,
    })
}

fn is_included_script_path(path: &str, include_dirs: &[String]) -> bool {
    include_dirs.iter().any(|dir| {
        if dir == "." {
            return true;
        }
        let dir = dir.replace('\\', "/").trim_matches('/').to_string();
        path.strip_prefix(&dir)
            .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn is_localisation_path(path: &str) -> bool {
    path.split('/').any(|component| {
        component.eq_ignore_ascii_case("localisation")
            || component.eq_ignore_ascii_case("localisation_synced")
            || component.eq_ignore_ascii_case("localization")
    })
}

/// Where `root` is in its mod, such as `localisation/german/`, when it is a localisation folder or
/// a folder in one. Empty for any other folder, also for a mod that is kept in one of that name.
fn localisation_folder_in_mod(root: &Path) -> String {
    let is_mod = classify_directory(root) != DirectoryType::Unknown
        || root.join("descriptor.mod").is_file()
        || root.join("localization").is_dir();
    let absolute = root
        .canonicalize()
        .or_else(|_| std::path::absolute(root))
        .unwrap_or_default();
    let names: Vec<_> = absolute
        .components()
        .map(|name| name.as_os_str().to_string_lossy())
        .collect();
    match names.iter().rposition(|name| is_localisation_path(name)) {
        Some(at) if !is_mod => names[at..].join("/") + "/",
        _ => String::new(),
    }
}

fn has_hidden_component(path: &str) -> bool {
    path.split('/').any(|component| component.starts_with('.'))
}

pub(crate) fn compute_logical_path(path: &Path, root: &Path) -> String {
    compute_logical_path_with_root(path, &normalize_root_prefix(root))
}

fn normalize_root_prefix(root: &Path) -> String {
    let s = normalize_slashes(root.to_string_lossy());
    if s.ends_with('/') {
        s.into_owned()
    } else {
        format!("{}/", s)
    }
}

fn compute_logical_path_with_root(path: &Path, root_prefix: &str) -> String {
    let path_str = normalize_slashes(path.to_string_lossy());

    if let Some(rel) = path_str.strip_prefix(root_prefix) {
        rel.to_string()
    } else {
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string()
    }
}

/// Convert backslashes to forward slashes, avoiding a full scan/allocation when
/// the string contains none (the common case on Unix).
fn normalize_slashes(s: std::borrow::Cow<'_, str>) -> std::borrow::Cow<'_, str> {
    if s.contains('\\') {
        std::borrow::Cow::Owned(s.replace('\\', "/"))
    } else {
        s
    }
}

/// Parse a mod descriptor into its name, path, and replacement paths.
pub(crate) fn parse_mod_descriptor(path: &Path) -> Result<ModDescriptor, FileError> {
    let raw = read_text(path)?;
    // Strip UTF-8 BOM (U+FEFF) so the first key isn't parsed as "\u{FEFF}name".
    let content = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
    Ok(parse_mod_descriptor_str(content))
}

fn parse_mod_descriptor_str(content: &str) -> ModDescriptor {
    let mut name = String::new();
    let mut mod_path = None;
    let mut replace_paths = Vec::new();

    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = descriptor_value(v);
            match key {
                "name" => name = val,
                "path" | "archive" => mod_path = Some(val),
                "replace_path" => replace_paths.push(val),
                _ => {}
            }
        }
    }

    ModDescriptor {
        name,
        path: mod_path,
        replace_paths,
    }
}

/// Extract a `.mod` value. A quoted value is the text between the quotes, so a trailing
/// comment or an `=` inside them is handled (`"common/ideas" # keep` -> `common/ideas`).
fn descriptor_value(v: &str) -> String {
    let v = v.trim();
    if let Some(rest) = v.strip_prefix('"') {
        match rest.split_once('"') {
            Some((inner, _)) => inner.to_string(),
            None => rest.to_string(),
        }
    } else {
        v.split('#').next().unwrap_or(v).trim().to_string()
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedMod {
    pub descriptor: ModDescriptor,
    pub root: PathBuf,
}

/// Read each `*.mod` descriptor in the workspace's `mod` and `mods` folders.
pub fn expand_multiple_mods(workspace: &Path) -> Vec<ResolvedMod> {
    expand_multiple_mods_with_failures(workspace).0
}

fn expand_multiple_mods_with_failures(
    workspace: &Path,
) -> (Vec<ResolvedMod>, Vec<DiscoveryFailure>) {
    let mut out = Vec::new();
    let mut failures = Vec::new();
    for name in ["mod", "mods"] {
        let folder = workspace.join(name);
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(e) => {
                failures.push(DiscoveryFailure {
                    path: folder,
                    error: e.to_string(),
                });
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    failures.push(DiscoveryFailure {
                        path: folder.clone(),
                        error: e.to_string(),
                    });
                    continue;
                }
            };
            let path = entry.path();
            if !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("mod"))
            {
                continue;
            }
            let desc = match parse_mod_descriptor(&path) {
                Ok(desc) => desc,
                Err(FileError::Io(e)) => {
                    failures.push(DiscoveryFailure {
                        path,
                        error: e.to_string(),
                    });
                    continue;
                }
                Err(_) => continue,
            };
            if let Some(mod_path) = &desc.path {
                let root = if Path::new(mod_path).is_absolute() {
                    PathBuf::from(mod_path)
                } else {
                    workspace.join(mod_path)
                };
                match std::fs::metadata(&root) {
                    Ok(metadata) if metadata.is_dir() => out.push(ResolvedMod {
                        descriptor: desc,
                        root,
                    }),
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => failures.push(DiscoveryFailure {
                        path: root,
                        error: e.to_string(),
                    }),
                }
            }
        }
    }
    out.sort_by(|a, b| a.descriptor.name.cmp(&b.descriptor.name));
    (out, failures)
}

/// Mirrors F# FileManager.fs:91-147:
pub fn discover_files_multi_mod(
    vanilla_root: Option<&Path>,
    mods: &[ResolvedMod],
    include_dirs: &[String],
    exclude_dir_patterns: &[String],
    budget: ScanBudget,
) -> Result<Vec<(PathBuf, String)>, FileError> {
    let (files, failures, _) = discover_files_multi_mod_with_failures(
        vanilla_root,
        mods,
        include_dirs,
        exclude_dir_patterns,
        budget,
        &|_, _| true,
    );
    if let Some(failure) = failures.iter().find(|f| f.is_file_count_budget()) {
        return Err(FileError::FileCountBudget(failure.path.clone()));
    }
    Ok(files)
}

fn discover_files_multi_mod_with_failures(
    vanilla_root: Option<&Path>,
    mods: &[ResolvedMod],
    include_dirs: &[String],
    exclude_dir_patterns: &[String],
    budget: ScanBudget,
    eligible: &dyn Fn(&Path, &str) -> bool,
) -> (Vec<(PathBuf, String)>, Vec<DiscoveryFailure>, usize) {
    use std::collections::HashMap;

    let mut best: HashMap<String, (PathBuf, usize)> = HashMap::new();
    let mut remaining = budget.files_remaining();
    let mut exhausted = false;
    let mut failures = Vec::new();

    let mut sources: Vec<(usize, &Path, &[String])> = Vec::new();

    if let Some(v) = vanilla_root {
        sources.push((0, v, include_dirs));
    }
    for (i, m) in mods.iter().enumerate() {
        sources.push((i + 1, &m.root, include_dirs));
    }

    for (priority, root, dirs) in &sources {
        let root_prefix = normalize_root_prefix(root);
        for include_dir in *dirs {
            if exhausted {
                break;
            }
            let dir = if *include_dir == "." {
                root.to_path_buf()
            } else {
                root.join(include_dir)
            };
            match std::fs::metadata(&dir) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    failures.push(DiscoveryFailure {
                        path: dir,
                        error: e.to_string(),
                    });
                    continue;
                }
            }
            collect_files_recursive(
                &dir,
                &root_prefix,
                *priority,
                exclude_dir_patterns,
                &mut MultiWalkState {
                    out: &mut best,
                    remaining_files: &mut remaining,
                    exhausted: &mut exhausted,
                    failures: &mut failures,
                    eligible,
                },
            );
        }
    }

    let logical_lower: HashMap<String, String> = best
        .keys()
        .map(|k| (k.clone(), k.to_ascii_lowercase()))
        .collect();
    for (i, m) in mods.iter().enumerate().rev() {
        let mod_priority = i + 1;
        for rp in &m.descriptor.replace_paths {
            let prefix_lower = replace_path_prefix(rp);
            best.retain(|logical, (_path, file_prio)| {
                let ll = &logical_lower[logical.as_str()];
                !(replace_path_covers(&prefix_lower, ll) && *file_prio < mod_priority)
            });
        }
    }

    let mut result: Vec<(PathBuf, String)> = best
        .into_iter()
        .map(|(logical, (abs_path, _prio))| (abs_path, logical))
        .collect();
    result.sort_by(|a, b| a.1.cmp(&b.1));
    (result, failures, budget.files_remaining() - remaining)
}

/// Normalize a descriptor `replace_path` for matching: backslash → slash
/// (Windows-authored .mod files), no leading/trailing slash, lowercase.
fn replace_path_prefix(replace_path: &str) -> String {
    replace_path
        .replace('\\', "/")
        .trim_matches('/')
        .to_ascii_lowercase()
}

/// Whether a normalized `replace_path` covers a lowercase direct child file.
/// HOI4 applies `replace_path` to files directly in the named directory, not
/// recursively to files in nested directories.
fn replace_path_covers(prefix_lower: &str, logical_lower: &str) -> bool {
    logical_lower
        .strip_prefix(prefix_lower)
        .is_some_and(|rest| {
            rest.strip_prefix('/')
                .is_some_and(|file| !file.is_empty() && !file.contains('/'))
        })
}

/// The descriptor at a mod root (`<root>/descriptor.mod`), if it has one.
pub fn read_root_descriptor(root: &Path) -> Option<ModDescriptor> {
    parse_mod_descriptor(&root.join("descriptor.mod")).ok()
}

/// Load-order shadowing across mod layers (#786), highest priority first:
/// claim the primary mod's files, then walk the parents from last-loaded to
/// first, keeping only what [`LayerShadow::hides`] lets through and claiming
/// each layer before moving down. A file is hidden when a higher layer has
/// the same root-relative path (case-insensitively, as the game resolves it)
/// or a higher layer's descriptor `replace_path` covers it.
#[derive(Clone, Debug, Default)]
pub struct LayerShadow {
    claimed: std::collections::HashSet<String>,
    replaced: Vec<String>,
}

impl LayerShadow {
    pub fn hides(&self, logical_path: &str) -> bool {
        let lower = logical_path.replace('\\', "/").to_ascii_lowercase();
        self.claimed.contains(&lower)
            || self
                .replaced
                .iter()
                .any(|prefix| replace_path_covers(prefix, &lower))
    }

    /// Record a layer's files and its `replace_path`s so every lower layer is
    /// shadowed by them.
    pub fn claim<'a>(
        &mut self,
        logical_paths: impl IntoIterator<Item = &'a str>,
        replace_paths: &[String],
    ) {
        self.claimed.extend(
            logical_paths
                .into_iter()
                .map(|path| path.replace('\\', "/").to_ascii_lowercase()),
        );
        self.replaced
            .extend(replace_paths.iter().map(|rp| replace_path_prefix(rp)));
    }

    /// Claim the `replace_path`s from a mod root's descriptor.
    pub fn claim_descriptor(&mut self, root: &Path) {
        if let Some(descriptor) = read_root_descriptor(root) {
            self.claim(std::iter::empty::<&str>(), &descriptor.replace_paths);
        }
    }

    /// Whether this shadow contains any directory-level `replace_path` rule.
    pub fn has_replace_paths(&self) -> bool {
        !self.replaced.is_empty()
    }

    /// Stable cache-key component for views filtered by this shadow.
    pub fn replacement_fingerprint(&self) -> String {
        let mut paths = self.replaced.clone();
        paths.sort();
        paths.dedup();
        let mut hash = FNV_OFFSET;
        for path in paths {
            hash = fnv1a(path.as_bytes(), hash);
            hash = fnv1a(b"\x1e", hash);
        }
        format!("rp:{hash:016x}")
    }

    /// Whether `path` is hidden by a claimed `replace_path` relative to `root`.
    pub fn hides_file_under(&self, root: &Path, path: &Path) -> bool {
        if let Some((_, name)) = split_packed_path(path) {
            return self.hides(&name);
        }
        let relative = path
            .strip_prefix(root)
            .ok()
            .map(Path::to_path_buf)
            .or_else(|| {
                let canonical_path = std::fs::canonicalize(path).ok()?;
                // A caller that already resolved `root` skips resolving it again.
                if let Ok(relative) = canonical_path.strip_prefix(root) {
                    return Some(relative.to_path_buf());
                }
                let canonical_root = std::fs::canonicalize(root).ok()?;
                canonical_path
                    .strip_prefix(canonical_root)
                    .ok()
                    .map(Path::to_path_buf)
            });
        let Some(logical_path) = relative.as_deref().and_then(Path::to_str) else {
            return false;
        };
        let logical_path = logical_path.replace('\\', "/");
        self.hides(name_in_pack(&logical_path).unwrap_or(&logical_path))
    }
}

struct MultiWalkState<'a> {
    out: &'a mut std::collections::HashMap<String, (PathBuf, usize)>,
    remaining_files: &'a mut usize,
    exhausted: &'a mut bool,
    failures: &'a mut Vec<DiscoveryFailure>,
    eligible: &'a dyn Fn(&Path, &str) -> bool,
}

fn collect_files_recursive(
    dir: &Path,
    root_prefix: &str,
    priority: usize,
    exclude_dir_patterns: &[String],
    state: &mut MultiWalkState<'_>,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            state.failures.push(DiscoveryFailure {
                path: dir.to_path_buf(),
                error: e.to_string(),
            });
            return;
        }
    };
    let mut sorted = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => sorted.push(entry),
            Err(error) => state.failures.push(DiscoveryFailure {
                path: dir.to_path_buf(),
                error: error.to_string(),
            }),
        }
    }
    sorted.sort_by_key(|entry| entry.file_name());
    for entry in sorted {
        if *state.exhausted {
            break;
        }
        let path = entry.path();
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(e) => {
                state.failures.push(DiscoveryFailure {
                    path,
                    error: e.to_string(),
                });
                continue;
            }
        };
        // Reject symlinks and non-regular files outright (see `walk_dir_generic`).
        if ft.is_symlink() || !(ft.is_dir() || ft.is_file()) {
            continue;
        }
        if ft.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let dir_relative = if has_path_pattern(exclude_dir_patterns) {
                compute_logical_path_with_root(&path, root_prefix)
            } else {
                String::new()
            };
            let skip = is_excluded_dir(name)
                || exclude_dir_patterns
                    .iter()
                    .any(|pat| ignore_glob_match(pat, name, &dir_relative));
            if skip {
                continue;
            }
            collect_files_recursive(&path, root_prefix, priority, exclude_dir_patterns, state);
        } else {
            let logical = compute_logical_path_with_root(&path, root_prefix);
            if !(state.eligible)(&path, &logical) {
                // A rejected higher-priority file still shadows the lower layer.
                if state
                    .out
                    .get(&logical)
                    .is_some_and(|(_, old_priority)| priority > *old_priority)
                {
                    state.out.remove(&logical);
                }
                continue;
            }
            if *state.remaining_files == 0 {
                *state.exhausted = true;
                state.failures.push(DiscoveryFailure {
                    path,
                    error: FILE_COUNT_BUDGET_ERROR.to_string(),
                });
                break;
            }
            *state.remaining_files -= 1;
            let entry = state.out.entry(logical).or_insert((path.clone(), priority));
            if priority > entry.1 {
                *entry = (path, priority);
            }
        }
    }
}

const FILE_COUNT_BUDGET_ERROR: &str = "file-count budget exhausted";

/// `state.out`. Symlinks and non-regular files (fifos, sockets, devices) are
/// rejected outright: a symlink can point outside the root or into a cycle,
/// and the remaining per-scan file budget.
struct WalkState<T> {
    out: Vec<T>,
    remaining_files: usize,
    exhausted: bool,
}

#[derive(Clone, Copy)]
struct WalkRoot<'a> {
    prefix: &'a str,
    is_root_level: bool,
}

fn walk_dir_generic<T>(
    dir: &Path,
    root: WalkRoot<'_>,
    cfg: &FileManagerConfig,
    extra_dir_globs: &[String],
    accept: &mut dyn FnMut(&Path) -> Option<T>,
    on_dir_err: &mut dyn FnMut(&Path, std::io::Error),
    state: &mut WalkState<T>,
) -> std::io::Result<()> {
    let dir_paths_needed =
        has_path_pattern(&cfg.exclude_dir_patterns) || has_path_pattern(extra_dir_globs);
    let mut entries: Vec<(std::ffi::OsString, PathBuf, std::fs::FileType)> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(error) => {
                on_dir_err(&entry.path(), error);
                continue;
            }
        };
        entries.push((entry.file_name(), entry.path(), ft));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (_name, path, ft) in entries {
        if state.exhausted {
            break;
        }
        // `file_type()` from `read_dir` doesn't follow symlinks, so this is a
        // single stat-free check that rejects symlinks and special files.
        if ft.is_symlink() || !(ft.is_dir() || ft.is_file()) {
            continue;
        }
        if ft.is_dir() {
            let dir_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let dir_relative = if dir_paths_needed {
                compute_logical_path_with_root(&path, root.prefix)
            } else {
                String::new()
            };
            let skip = cfg
                .exclude_dirs
                .iter()
                .any(|ex| dir_name.eq_ignore_ascii_case(ex))
                || cfg
                    .exclude_dir_patterns
                    .iter()
                    .any(|pat| ignore_glob_match(pat, dir_name, &dir_relative))
                || extra_dir_globs
                    .iter()
                    .any(|pat| ignore_glob_match(pat, dir_name, &dir_relative))
                || (root.is_root_level
                    && cfg
                        .exclude_root_dirs
                        .iter()
                        .any(|ex| dir_name.eq_ignore_ascii_case(ex)));
            if !skip
                && let Err(e) = walk_dir_generic(
                    &path,
                    WalkRoot {
                        is_root_level: false,
                        ..root
                    },
                    cfg,
                    extra_dir_globs,
                    accept,
                    on_dir_err,
                    state,
                )
            {
                on_dir_err(&path, e);
            }
            continue;
        }

        if let Some(item) = accept(&path) {
            if state.remaining_files == 0 {
                state.exhausted = true;
                on_dir_err(&path, std::io::Error::other(FILE_COUNT_BUDGET_ERROR));
                break;
            }
            state.remaining_files -= 1;
            state.out.push(item);
        }
    }
    Ok(())
}

pub fn classify_directory(dir: &Path) -> DirectoryType {
    classify_directory_with_failures(dir).0
}

pub fn classify_directory_with_failures(dir: &Path) -> (DirectoryType, Vec<DiscoveryFailure>) {
    let mut failures = Vec::new();
    let game_folders = ["common", "events", "interface", "gfx", "localisation"];
    if game_folders.iter().any(|sub| dir.join(sub).is_dir()) {
        return (DirectoryType::Mod, failures);
    }

    let mut multi = false;
    for name in ["mod", "mods"] {
        let folder = dir.join(name);
        match std::fs::read_dir(&folder) {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(entry) => {
                            multi |= entry
                                .path()
                                .extension()
                                .is_some_and(|e| e.eq_ignore_ascii_case("mod"))
                        }
                        Err(e) => failures.push(DiscoveryFailure {
                            path: folder.clone(),
                            error: e.to_string(),
                        }),
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(e) => failures.push(DiscoveryFailure {
                path: folder,
                error: e.to_string(),
            }),
        }
    }
    (
        if multi {
            DirectoryType::MultipleMod
        } else {
            DirectoryType::Unknown
        },
        failures,
    )
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    if !pattern.contains(['*', '?']) {
        return pattern == text;
    }
    if let Some(suffix) = pattern.strip_prefix('*')
        && !suffix.contains(['*', '?'])
    {
        return text.ends_with(suffix);
    }
    if let Some(prefix) = pattern.strip_suffix('*')
        && !prefix.contains(['*', '?'])
    {
        return text.starts_with(prefix);
    }
    glob_match_general(pattern, text)
}

/// Greedy two-pointer wildcard match (`*` = any run, `?` = one char). Worst case is
/// O(m*n) (a long literal segment after a `*` re-scanned against a near-miss text),
/// which the callers' pattern-length caps keep bounded (#169).
fn glob_match_general(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_greedy(&p, &t)
}

/// Windows users write `\`, so both separators count.
fn is_path_pattern(pattern: &str) -> bool {
    pattern.contains(['/', '\\'])
}

fn has_path_pattern(patterns: &[String]) -> bool {
    patterns.iter().any(|p| is_path_pattern(p))
}

/// Match one user ignore glob against a discovered entry. A pattern with a separator is
/// matched against `relative`, the root-relative path, so the client's `**/skip.txt`
/// spelling of every `errors.ignorefiles` entry matches the file it names (#244).
pub fn ignore_glob_match(pattern: &str, name: &str, relative: &str) -> bool {
    if is_path_pattern(pattern) {
        path_glob_match(pattern, relative)
    } else {
        glob_match(pattern, name)
    }
}

pub fn is_ignored_logical_path(logical_path: &str, extra_file_globs: &[String]) -> bool {
    let normalized = normalize_slashes(std::borrow::Cow::Borrowed(logical_path));
    let file_name = normalized
        .rsplit_once('/')
        .map_or(&*normalized, |(_, name)| name);
    DEFAULT_EXCLUDE_PATTERNS
        .iter()
        .any(|pat| ignore_glob_match(pat, file_name, &normalized))
        || extra_file_globs
            .iter()
            .any(|pat| ignore_glob_match(pat, file_name, &normalized))
}

pub fn is_ignored_path(
    logical_path: &str,
    extra_file_globs: &[String],
    extra_dir_globs: &[String],
) -> bool {
    let normalized = normalize_slashes(std::borrow::Cow::Borrowed(logical_path));
    if is_ignored_logical_path(&normalized, extra_file_globs) {
        return true;
    }
    if extra_dir_globs.is_empty() {
        return false;
    }
    let mut segment_start = 0;
    for (separator, _) in normalized.match_indices('/') {
        let dir_name = &normalized[segment_start..separator];
        let dir_relative = &normalized[..separator];
        if extra_dir_globs
            .iter()
            .any(|pat| ignore_glob_match(pat, dir_name, dir_relative))
        {
            return true;
        }
        segment_start = separator + 1;
    }
    false
}

fn path_glob_match(pattern: &str, path: &str) -> bool {
    let mut segments: Vec<&str> = pattern.split(['/', '\\']).collect();
    if segments.first() == Some(&"") {
        segments.remove(0);
    }
    if segments.last() == Some(&"") {
        segments.pop();
        segments.push("**");
    }
    let text: Vec<&str> = path.split('/').collect();
    segments_greedy(&segments, &text)
}

fn segments_greedy(p: &[&str], t: &[&str]) -> bool {
    let (m, n) = (p.len(), t.len());
    let mut i = 0; // position in t
    let mut j = 0; // position in p
    let mut star: Option<usize> = None; // most recent '**'
    let mut mark = 0; // t position the star run restarts from
    while i < n {
        if j < m && p[j] == "**" {
            star = Some(j);
            j += 1;
            mark = i;
        } else if j < m && glob_match(p[j], t[i]) {
            i += 1;
            j += 1;
        } else if let Some(s) = star {
            j = s + 1;
            mark += 1;
            i = mark;
        } else {
            return false;
        }
    }
    while j < m && p[j] == "**" {
        j += 1;
    }
    j == m
}

fn glob_greedy(p: &[char], t: &[char]) -> bool {
    let (m, n) = (p.len(), t.len());
    let mut i = 0; // position in t
    let mut j = 0; // position in p
    let mut star: Option<usize> = None; // most recent '*'
    let mut mark = 0; // t position the star segment restarts from
    while i < n {
        if j < m && p[j] == '*' {
            star = Some(j);
            j += 1;
            mark = i;
        } else if j < m && (p[j] == '?' || p[j] == t[i]) {
            i += 1;
            j += 1;
        } else if let Some(s) = star {
            j = s + 1;
            mark += 1;
            i = mark;
        } else {
            return false;
        }
    }
    while j < m && p[j] == '*' {
        j += 1;
    }
    j == m
}

#[cfg(test)]
mod tests;
