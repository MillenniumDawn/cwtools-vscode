//! The parse cache on disk: one entry per source file, one directory per workspace, pruned to
//! a limit on entries and size.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::cache_format::CachedSource;
use crate::convert::{
    archived_to_arena, arena_to_cached, cached_errors_to_parse, errors_to_cached,
};
use crate::io::{
    read_errors_from_file, serialize_errors_to_file, serialize_to_file, with_archived_file,
};
use cwtools_parser::ast::ParsedFile;
use cwtools_string_table::fnv::{FNV_OFFSET, fnv1a};
use cwtools_string_table::string_table::StringTable;

/// Bump when cache layout, fingerprint semantics or parser output change so old
/// parse entries miss.
const CACHE_VERSION: u32 = 14;

// Off on Windows: stable std has no file id or ChangeTime, so a restored mtime hides an edit.
pub const PATH_METADATA_CACHE_SUPPORTED: bool = cfg!(unix);

// ── Fingerprinting ──────────────────────────────────────────────────────────

/// Fast FNV-1a hash of source text for content-keyed cache entries.
pub fn content_hash(text: &str) -> u64 {
    fnv1a(text.as_bytes(), FNV_OFFSET)
}

/// A source's content hash and inline-ignore codes, stored beside its parse so a
/// metadata hit does not have to read the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMeta {
    pub content_hash: u64,
    pub inline_ignored: HashMap<u32, HashSet<String>>,
}

impl SourceMeta {
    pub fn new(text: &str, inline_ignored: HashMap<u32, HashSet<String>>) -> Self {
        Self {
            content_hash: content_hash(text),
            inline_ignored,
        }
    }
}

impl From<&SourceMeta> for CachedSource {
    fn from(meta: &SourceMeta) -> Self {
        let mut inline_ignored: Vec<(u32, Vec<String>)> = meta
            .inline_ignored
            .iter()
            .map(|(line, codes)| {
                let mut codes: Vec<String> = codes.iter().cloned().collect();
                codes.sort_unstable();
                (*line, codes)
            })
            .collect();
        inline_ignored.sort_unstable_by_key(|(line, _)| *line);
        Self {
            content_hash: meta.content_hash,
            inline_ignored,
        }
    }
}

impl From<CachedSource> for SourceMeta {
    fn from(cached: CachedSource) -> Self {
        Self {
            content_hash: cached.content_hash,
            inline_ignored: cached
                .inline_ignored
                .into_iter()
                .map(|(line, codes)| (line, codes.into_iter().collect()))
                .collect(),
        }
    }
}

/// Source metadata captured before reading and parsing a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCacheKey {
    hash: u64,
}

/// Capture the path, mtime, and size key used for a no-read cache lookup.
pub fn source_cache_key(path: &Path) -> Option<SourceCacheKey> {
    let metadata = fs::metadata(path).ok()?;
    Some(source_cache_key_from_metadata(path, &metadata))
}

/// [`source_cache_key`] from the `fs::metadata` of `path` that the caller
/// already has, so one `stat` serves both the key and its own size check.
pub fn source_cache_key_from_metadata(path: &Path, metadata: &fs::Metadata) -> SourceCacheKey {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut hash = fnv1a(absolute.to_string_lossy().as_bytes(), FNV_OFFSET);
    hash = fnv1a(b"\x1e", hash);
    hash = fnv1a(&metadata.len().to_le_bytes(), hash);
    if let Some(modified) = modified {
        hash = fnv1a(&modified.as_secs().to_le_bytes(), hash);
        hash = fnv1a(&modified.subsec_nanos().to_le_bytes(), hash);
    } else {
        hash = fnv1a(&[0; 12], hash);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash = fnv1a(&metadata.dev().to_le_bytes(), hash);
        hash = fnv1a(&metadata.ino().to_le_bytes(), hash);
        hash = fnv1a(&metadata.ctime().to_le_bytes(), hash);
        hash = fnv1a(&metadata.ctime_nsec().to_le_bytes(), hash);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        hash = fnv1a(&metadata.creation_time().to_le_bytes(), hash);
        hash = fnv1a(&metadata.file_attributes().to_le_bytes(), hash);
    }
    SourceCacheKey { hash }
}

/// Fingerprint inputs that affect cached parses and rendered diagnostic sidecars.
/// A mismatch with `settings.sig` invalidates the workspace cache.
pub fn settings_fingerprint(language: &str, workspace_root: &Path) -> u64 {
    fingerprint(language, workspace_root, cwtools_i18n::locale().tag())
}

fn fingerprint(language: &str, workspace_root: &Path, locale: &str) -> u64 {
    let mut h = FNV_OFFSET;
    let sep = |h: u64| fnv1a(b"\x1e", h);
    h = fnv1a(language.as_bytes(), h);
    h = sep(h);
    // Workspace root — distinguishes two mods opened in different windows.
    let workspace_root = fs::canonicalize(workspace_root).unwrap_or_else(|_| {
        std::path::absolute(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf())
    });
    h = fnv1a(workspace_root.to_string_lossy().as_bytes(), h);
    h = sep(h);
    // Display locale — the `.cwe` sidecar stores rendered diagnostic text.
    h = fnv1a(locale.as_bytes(), h);
    h = sep(h);
    fnv1a(&CACHE_VERSION.to_le_bytes(), h)
}

const PARSE_CACHE_DIR: &str = "parse-cache";

/// Layout: `<cache_dir>/parse-cache/<workspace-fingerprint-hex>/`
fn workspace_cache_dir(cache_dir: &Path, fingerprint: u64) -> PathBuf {
    cache_dir
        .join(PARSE_CACHE_DIR)
        .join(format!("{:016x}", fingerprint))
}

fn settings_sig_path(dir: &Path) -> PathBuf {
    dir.join("settings.sig")
}

fn file_cache_path(dir: &Path, hash: u64) -> PathBuf {
    dir.join(format!("{:016x}.cwb", hash))
}

fn error_cache_path(dir: &Path, hash: u64) -> PathBuf {
    dir.join(format!("{:016x}.cwe", hash))
}

/// Read the stored fingerprint from `settings.sig`; missing or malformed files are cache misses.
fn read_settings_sig(dir: &Path) -> std::io::Result<Option<u64>> {
    let bytes = match fs::read(settings_sig_path(dir)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if bytes.len() != 8 {
        return Ok(None);
    }
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&bytes);
    Ok(Some(u64::from_le_bytes(buf)))
}

/// Write the current fingerprint to `settings.sig`.
fn write_settings_sig(dir: &Path, sig: u64) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(settings_sig_path(dir), sig.to_le_bytes())
}

pub fn validate_or_clear(cache_dir: &Path, fingerprint: u64) -> std::io::Result<bool> {
    // Different fingerprints can race while pruning and creating cache dirs.
    // Retry transient filesystem errors so the race does not fail a scan.
    match try_validate_or_clear(cache_dir, fingerprint) {
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::AlreadyExists
                    | std::io::ErrorKind::Interrupted
            ) =>
        {
            try_validate_or_clear(cache_dir, fingerprint)
        }
        other => other,
    }
}

fn try_validate_or_clear(cache_dir: &Path, fingerprint: u64) -> std::io::Result<bool> {
    let dir = workspace_cache_dir(cache_dir, fingerprint);
    // Refuse symlinks and files so clearing a cache cannot delete data outside it (#159).
    if fs::symlink_metadata(&dir).is_ok_and(|metadata| !metadata.is_dir()) {
        return Err(std::io::Error::other(
            "cannot use a cache directory that is a symlink or a file",
        ));
    }
    let sig_path = settings_sig_path(&dir);
    match read_settings_sig(&dir) {
        // A hit lists nothing: whoever writes entries calls `prune` afterward.
        Ok(Some(stored)) if stored == fingerprint => Ok(true),
        Ok(_) => {
            tracing::debug!(path = %sig_path.display(), "parse cache settings signature miss; clearing");
            clear_cache_dir(&dir)?;
            write_settings_sig(&dir, fingerprint)?;
            prune_all_cache_dirs(cache_dir, &dir, Vec::new());
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Enforce the per-fingerprint and global cache caps after a batch of writes.
/// Call it after any scan that stored an entry: [`validate_or_clear`] does not.
pub fn prune(cache_dir: &Path, fingerprint: u64) {
    let dir = workspace_cache_dir(cache_dir, fingerprint);
    let entries = prune_cache_dir(&dir);
    prune_all_cache_dirs(cache_dir, &dir, entries);
}

#[derive(Debug, Default)]
pub struct Removal {
    pub files: usize,
    pub failures: Vec<(PathBuf, std::io::Error)>,
}

/// Remove every parse cache under `cache_dir`, and nothing else. The root is client-chosen
/// (#159), so an entry goes only when it is positively ours and no symlink is followed.
pub fn remove_all(cache_dir: &Path) -> Removal {
    let root = cache_dir.join(PARSE_CACHE_DIR);
    let mut removal = Removal::default();
    // A missing root is the ordinary case. Any other failure must reach the caller,
    // since silence there reads as success.
    match fs::symlink_metadata(&root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            removal
                .failures
                .push((root, std::io::Error::other("not a directory")));
            return removal;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return removal,
        Err(error) => {
            removal.failures.push((root, error));
            return removal;
        }
    }
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) => {
            removal.failures.push((root, error));
            return removal;
        }
    };
    let mut owned = 0usize;
    let mut swept_all = true;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !is_owned_cache_dir(&dir) {
            tracing::debug!(path = %dir.display(), "not a cwtools cache directory; left alone");
            swept_all = false;
            continue;
        }
        owned += 1;
        swept_all &= remove_owned_cache_dir(&dir, &mut removal);
    }
    // Only remove the root after clearing something out of it; an empty one we
    // never wrote to is not ours.
    if swept_all && owned > 0 {
        let _ = fs::remove_dir(&root);
    }
    removal
}

/// Whether `path` names a real directory rather than a symlink to one.
fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Identify cache dirs written here by their fingerprint name and 8-byte settings signature.
fn is_owned_cache_dir(dir: &Path) -> bool {
    if !is_real_dir(dir) {
        return false;
    }
    let named_by_fingerprint = dir
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.len() == 16
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        });
    named_by_fingerprint
        && fs::symlink_metadata(settings_sig_path(dir))
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == 8)
}

/// Delete only regular files in an owned cache dir; leave symlinks and subdirectories alone.
fn remove_owned_cache_dir(dir: &Path, removal: &mut Removal) -> bool {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            removal.failures.push((dir.to_path_buf(), error));
            return false;
        }
    };
    let mut emptied = true;
    for entry in entries.flatten() {
        let path = entry.path();
        // `remove_file` unlinks the name and never follows a symlink, so nothing
        // destructive can slip in between this check and that call.
        if !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
            emptied = false;
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => removal.files += 1,
            Err(error) => {
                removal.failures.push((path, error));
                emptied = false;
            }
        }
    }
    if emptied && let Err(error) = fs::remove_dir(dir) {
        removal.failures.push((dir.to_path_buf(), error));
        return false;
    }
    emptied
}

fn clear_cache_dir(dir: &Path) -> std::io::Result<()> {
    let files = match fs::read_dir(dir) {
        Ok(files) => Some(files),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if let Some(files) = files {
        for entry in files {
            let path = entry?.path();
            if path.is_file() {
                fs::remove_file(path)?;
            }
        }
    }
    fs::create_dir_all(dir)
}

/// Cap on the number of `.cwb` entries kept in a single workspace cache dir.
const MAX_CACHE_ENTRIES: usize = 50_000;

/// Cap on total `.cwb` and parse-error sidecar bytes in one workspace cache dir.
const MAX_CACHE_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB

/// Caps across all workspace/settings fingerprints under one cache root.
const MAX_TOTAL_CACHE_ENTRIES: usize = 100_000;
const MAX_TOTAL_CACHE_BYTES: u64 = 4 * 1024 * 1024 * 1024; // 4 GiB

/// Prune to ~80% of the caps so we don't re-prune on every scan.
const PRUNE_TARGET_RATIO: f64 = 0.8;

/// A `.cwb` entry: its mtime, its size plus its `.cwe` sidecar's, and its path.
type CacheEntry = (std::time::SystemTime, u64, PathBuf);

/// If the cache dir exceeds either cap (entry count or total size), delete the
/// oldest `.cwb` entries by mtime until it's back under ~80% of both caps. One
/// directory scan; runs at most once per workspace scan. No-op when under cap.
/// Returns the entries left on disk.
fn prune_cache_dir(dir: &Path) -> Vec<CacheEntry> {
    prune_cache_dir_with_caps(dir, MAX_CACHE_ENTRIES, MAX_CACHE_BYTES)
}

fn prune_all_cache_dirs(cache_dir: &Path, current_dir: &Path, current_entries: Vec<CacheEntry>) {
    prune_all_cache_dirs_with_caps(
        cache_dir,
        MAX_TOTAL_CACHE_ENTRIES,
        MAX_TOTAL_CACHE_BYTES,
        Some((current_dir, current_entries)),
    );
}

/// `current` is the dir just pruned by [`prune_cache_dir`] and what it left, so
/// the global pass does not list it again.
fn prune_all_cache_dirs_with_caps(
    cache_dir: &Path,
    max_entries: usize,
    max_bytes: u64,
    current: Option<(&Path, Vec<CacheEntry>)>,
) {
    let root = cache_dir.join(PARSE_CACHE_DIR);
    let Ok(dirs) = fs::read_dir(root) else {
        return;
    };
    // Ownership-checked, not just `is_dir`: the cache root comes from the LSP client, and
    // the sweep below deletes. An unrelated directory that happens to sit under a
    // `parse-cache` is none of our business (#159).
    let dirs: Vec<PathBuf> = dirs
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_owned_cache_dir(path))
        .collect();
    let (current_dir, mut current_entries) = match current {
        Some((dir, entries)) => (Some(dir), entries),
        None => (None, Vec::new()),
    };
    let mut entries = Vec::new();
    if dirs.len() > 2 {
        for dir in &dirs {
            if current_dir == Some(dir.as_path()) {
                entries.append(&mut current_entries);
            } else {
                entries.extend(collect_cache_entries(dir));
            }
        }
        prune_entries(&mut entries, max_entries, max_bytes);
    }
    remove_empty_cache_dirs(&dirs, current_dir, &entries);
}

/// `kept` is what the global prune left on disk. A dir with none of those is
/// listed again before the sweep, so a stale list never deletes a live dir.
fn remove_empty_cache_dirs(dirs: &[PathBuf], current_dir: Option<&Path>, kept: &[CacheEntry]) {
    let occupied: HashSet<&Path> = kept
        .iter()
        .filter_map(|(_, _, path)| path.parent())
        .collect();
    for dir in dirs {
        if current_dir.is_some_and(|current| current == dir)
            || occupied.contains(dir.as_path())
            || count_cache_entries(dir) != 0
        {
            continue;
        }
        let mut removal = Removal::default();
        remove_owned_cache_dir(dir, &mut removal);
        for (path, error) in removal.failures {
            tracing::debug!(path = %path.display(), %error, "could not remove empty cache dir");
        }
    }
}

fn count_cache_entries(dir: &Path) -> usize {
    let Ok(files) = fs::read_dir(dir) else {
        return 0;
    };
    files
        .flatten()
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "cwb")
        })
        .count()
}

/// Cap-parameterized core of [`prune_cache_dir`] (lets tests use small caps
/// instead of writing 50k files).
fn prune_cache_dir_with_caps(dir: &Path, max_entries: usize, max_bytes: u64) -> Vec<CacheEntry> {
    let mut entries = collect_cache_entries(dir);
    prune_entries(&mut entries, max_entries, max_bytes);
    entries
}

/// List `dir` once, taking each `.cwe` sidecar size from the same pass as its `.cwb`.
fn collect_cache_entries(dir: &Path) -> Vec<CacheEntry> {
    let Ok(files) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    let mut sidecar_sizes: HashMap<OsString, u64> = HashMap::new();
    for entry in files.flatten() {
        let path = entry.path();
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("cwb") => {
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                let mtime = metadata.modified().unwrap_or(std::time::UNIX_EPOCH);
                entries.push((mtime, metadata.len(), path));
            }
            Some("cwe") => {
                if let (Some(stem), Ok(metadata)) = (path.file_stem(), entry.metadata()) {
                    sidecar_sizes.insert(stem.to_owned(), metadata.len());
                }
            }
            _ => {}
        }
    }
    for (_, size, path) in &mut entries {
        let sidecar_size = path
            .file_stem()
            .and_then(|stem| sidecar_sizes.get(stem))
            .copied()
            .unwrap_or(0);
        *size = size.saturating_add(sidecar_size);
    }
    entries
}

/// Evict the oldest entries until under ~80% of both caps; `entries` keeps the rest.
fn prune_entries(entries: &mut Vec<CacheEntry>, max_entries: usize, max_bytes: u64) {
    let total_bytes = entries
        .iter()
        .fold(0u64, |total, (_, size, _)| total.saturating_add(*size));
    if entries.len() <= max_entries && total_bytes <= max_bytes {
        return;
    }
    entries.sort_by_key(|(mtime, _, _)| *mtime);

    let target_count = (max_entries as f64 * PRUNE_TARGET_RATIO) as usize;
    let target_bytes = (max_bytes as f64 * PRUNE_TARGET_RATIO) as u64;
    let mut cur_count = entries.len();
    let mut cur_bytes = total_bytes;
    entries.retain(|(_, size, path)| {
        if cur_count <= target_count && cur_bytes <= target_bytes {
            return true;
        }
        if fs::remove_file(path).is_err() {
            return true;
        }
        let _ = fs::remove_file(path.with_extension("cwe"));
        cur_count -= 1;
        cur_bytes = cur_bytes.saturating_sub(*size);
        false
    });
}

fn load_hash(
    cache_dir: &Path,
    fingerprint: u64,
    hash: u64,
    table: &StringTable,
    load_errors: bool,
) -> Option<(ParsedFile, Option<SourceMeta>)> {
    let dir = workspace_cache_dir(cache_dir, fingerprint);
    let path = file_cache_path(&dir, hash);
    let (arena, root_children) =
        match with_archived_file(&path, |archived| archived_to_arena(archived, table)) {
            Ok(Ok(parsed)) => parsed,
            Ok(Err(error)) | Err(error) => {
                log_cache_read_error(&path, &error);
                return None;
            }
        };
    let (errors, source) = if load_errors {
        let error_path = error_cache_path(&dir, hash);
        match read_errors_from_file(&error_path) {
            Ok(mut errors) => {
                let source = errors.source.take().map(SourceMeta::from);
                (cached_errors_to_parse(errors), source)
            }
            Err(error) => {
                log_cache_read_error(&error_path, &error);
                return None;
            }
        }
    } else {
        (Vec::new(), None)
    };
    // Rehydrated from the on-disk cache through the base table, so no overlay.
    Some((ParsedFile::new(arena, root_children, errors), source))
}

fn log_cache_read_error(path: &Path, error: &crate::io::CacheError) {
    if matches!(
        error,
        crate::io::CacheError::Io(error)
            if error.kind() == std::io::ErrorKind::NotFound
    ) {
        tracing::debug!(path = %path.display(), "parse cache miss");
    } else {
        tracing::warn!(path = %path.display(), error = %error, "parse cache read failed");
    }
}

fn store_hash(
    cache_dir: &Path,
    fingerprint: u64,
    hash: u64,
    parsed: &ParsedFile,
    source: Option<&SourceMeta>,
    table: &StringTable,
) {
    let dir = workspace_cache_dir(cache_dir, fingerprint);
    let path = file_cache_path(&dir, hash);
    let cached = arena_to_cached(&parsed.arena, &parsed.root_children, table);
    if let Err(error) = serialize_to_file(&cached, &path) {
        tracing::warn!(path = %path.display(), error = %error, "parse cache write failed");
        return;
    }
    let error_path = error_cache_path(&dir, hash);
    let errors = errors_to_cached(&parsed.errors, source.map(CachedSource::from));
    if let Err(error) = serialize_errors_to_file(&errors, &error_path) {
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&error_path);
        tracing::warn!(path = %error_path.display(), error = %error, "parse error cache write failed");
    }
}

fn load_path_inner(
    cache_dir: &Path,
    fingerprint: u64,
    source_path: &Path,
    table: &StringTable,
    load_errors: bool,
) -> Option<(ParsedFile, SourceCacheKey, Option<SourceMeta>)> {
    if !PATH_METADATA_CACHE_SUPPORTED {
        return None;
    }
    let key = source_cache_key(source_path)?;
    let (parsed, source) = load_keyed(
        cache_dir,
        fingerprint,
        source_path,
        &key,
        table,
        load_errors,
    )?;
    Some((parsed, key, source))
}

/// Load the entry for `key`, then re-stat the source: a file that changed while
/// the entry was read no longer matches the key it was filed under.
fn load_keyed(
    cache_dir: &Path,
    fingerprint: u64,
    source_path: &Path,
    key: &SourceCacheKey,
    table: &StringTable,
    load_errors: bool,
) -> Option<(ParsedFile, Option<SourceMeta>)> {
    if !PATH_METADATA_CACHE_SUPPORTED {
        return None;
    }
    let loaded = load_hash(cache_dir, fingerprint, key.hash, table, load_errors)?;
    (source_cache_key(source_path).as_ref() == Some(key)).then_some(loaded)
}

/// [`load_path`] for a caller that already has `key`, taken from the source's
/// current metadata. It stats the source once, after the read, to confirm the
/// key still holds, where [`load_path`] also stats it up front.
pub fn load_path_with_key(
    cache_dir: &Path,
    fingerprint: u64,
    source_path: &Path,
    key: &SourceCacheKey,
    table: &StringTable,
) -> Option<(ParsedFile, SourceMeta)> {
    let (parsed, source) = load_keyed(cache_dir, fingerprint, source_path, key, table, true)?;
    Some((parsed, source?))
}

/// Like [`load_path_with_key`], but skip the error and source metadata sidecar
/// when only the tree is needed for indexing.
pub fn load_path_for_index_with_key(
    cache_dir: &Path,
    fingerprint: u64,
    source_path: &Path,
    key: &SourceCacheKey,
    table: &StringTable,
) -> Option<ParsedFile> {
    let (parsed, _) = load_keyed(cache_dir, fingerprint, source_path, key, table, false)?;
    Some(parsed)
}

/// Load a source's parse and stored [`SourceMeta`] by its metadata key, without
/// opening the source. An entry stored without a `SourceMeta` is a miss.
pub fn load_path(
    cache_dir: &Path,
    fingerprint: u64,
    source_path: &Path,
    table: &StringTable,
) -> Option<(ParsedFile, SourceCacheKey, SourceMeta)> {
    let (parsed, key, source) = load_path_inner(cache_dir, fingerprint, source_path, table, true)?;
    Some((parsed, key, source?))
}

pub fn load_path_for_index(
    cache_dir: &Path,
    fingerprint: u64,
    source_path: &Path,
    table: &StringTable,
) -> Option<(ParsedFile, SourceCacheKey)> {
    let (parsed, key, _) = load_path_inner(cache_dir, fingerprint, source_path, table, false)?;
    Some((parsed, key))
}

/// Persist an entry only if the source metadata still matches the snapshot
/// captured before the source was read.
pub fn store_path(
    cache_dir: &Path,
    fingerprint: u64,
    source_path: &Path,
    source_key: &SourceCacheKey,
    parsed: &ParsedFile,
    source: &SourceMeta,
    table: &StringTable,
) {
    if PATH_METADATA_CACHE_SUPPORTED && source_cache_key(source_path).as_ref() == Some(source_key) {
        store_hash(
            cache_dir,
            fingerprint,
            source_key.hash,
            parsed,
            Some(source),
            table,
        );
    }
}

fn load_inner(
    cache_dir: &Path,
    fingerprint: u64,
    text: &str,
    table: &StringTable,
    load_errors: bool,
) -> Option<ParsedFile> {
    let (parsed, _) = load_hash(
        cache_dir,
        fingerprint,
        content_hash(text),
        table,
        load_errors,
    )?;
    Some(parsed)
}

pub fn load(
    cache_dir: &Path,
    fingerprint: u64,
    text: &str,
    table: &StringTable,
) -> Option<ParsedFile> {
    load_inner(cache_dir, fingerprint, text, table, true)
}

pub fn load_for_index(
    cache_dir: &Path,
    fingerprint: u64,
    text: &str,
    table: &StringTable,
) -> Option<ParsedFile> {
    load_inner(cache_dir, fingerprint, text, table, false)
}

pub fn store(
    cache_dir: &Path,
    fingerprint: u64,
    text: &str,
    parsed: &ParsedFile,
    table: &StringTable,
) {
    store_hash(
        cache_dir,
        fingerprint,
        content_hash(text),
        parsed,
        None,
        table,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::ast::ParseError;
    use cwtools_parser::parser::parse_string;

    #[test]
    fn content_hash_is_deterministic_and_distinguishes() {
        assert_eq!(content_hash("foo = 1"), content_hash("foo = 1"));
        assert_ne!(content_hash("foo = 1"), content_hash("foo = 2"));
    }

    #[test]
    fn settings_fingerprint_stable_and_sensitive() {
        let root = Path::new("/tmp/ws");
        let base = settings_fingerprint("hoi4", root);
        // Identical inputs -> identical fingerprint.
        assert_eq!(base, settings_fingerprint("hoi4", root));
        assert_ne!(base, settings_fingerprint("stellaris", root));
        assert_ne!(base, settings_fingerprint("hoi4", Path::new("/tmp/other")));
        // Locale changes alter rendered diagnostics in `.cwe` sidecars. Pass
        // locale explicitly so this test is independent of process-global state.
        assert_ne!(
            fingerprint("hoi4", root, "en"),
            fingerprint("hoi4", root, "de")
        );
        assert_eq!(base, fingerprint("hoi4", root, "en"));
        let absolute = fs::canonicalize(".").unwrap();
        assert_eq!(
            settings_fingerprint("hoi4", Path::new(".")),
            settings_fingerprint("hoi4", &absolute)
        );
    }

    #[test]
    fn content_hash_golden_vector() {
        assert_eq!(content_hash("foo = 1"), 0x091f_4fcd_13ec_8f1b);
        assert_eq!(content_hash(""), 0xcbf2_9ce4_8422_2325);
    }

    #[test]
    fn validate_or_clear_first_miss_then_hit() {
        let tmp = tempfile::tempdir().unwrap();
        let fp = 0xdead_beef_u64;
        assert!(!validate_or_clear(tmp.path(), fp).unwrap());
        // Same fingerprint on the next scan -> valid.
        assert!(validate_or_clear(tmp.path(), fp).unwrap());
    }

    #[test]
    fn validate_or_clear_preserves_entries_when_settings_sig_read_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let fp = 0xfeed_face_u64;
        assert!(!validate_or_clear(tmp.path(), fp).unwrap());
        let dir = workspace_cache_dir(tmp.path(), fp);
        let entry = file_cache_path(&dir, 1);
        fs::write(&entry, b"keep me").unwrap();

        fs::remove_file(settings_sig_path(&dir)).unwrap();
        fs::create_dir(settings_sig_path(&dir)).unwrap();

        assert!(validate_or_clear(tmp.path(), fp).is_err());
        assert_eq!(fs::read(entry).unwrap(), b"keep me");
    }

    #[test]
    fn validate_or_clear_reports_an_unusable_cache_root() {
        let tmp = tempfile::tempdir().unwrap();
        let blocker = tmp.path().join("not-a-directory");
        fs::write(&blocker, b"x").unwrap();

        assert!(validate_or_clear(&blocker, 1).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn validate_or_clear_refuses_a_symlinked_cache_dir() {
        // A settings change takes the clearing branch, which used to remove every
        // file behind a symlink at the fingerprint path (#159).
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("payroll.csv");
        fs::write(&victim, b"keep me").unwrap();
        let dir = workspace_cache_dir(tmp.path(), 42);
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(outside.path(), &dir).unwrap();

        assert!(validate_or_clear(tmp.path(), 42).is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"keep me");
        assert!(
            !settings_sig_path(&dir).exists(),
            "a signature was written through the link"
        );
    }

    #[test]
    fn store_then_load_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let fp = 1234;
        validate_or_clear(tmp.path(), fp).unwrap(); // create the dir + sig
        let text = "foo = { bar = 1 baz = \"two\" }\n";
        let parsed = parse_string(text, &table);

        assert!(load(tmp.path(), fp, text, &table).is_none());

        store(tmp.path(), fp, text, &parsed, &table);

        let loaded = load(tmp.path(), fp, text, &table).expect("expected a cache hit");
        assert_eq!(loaded.root_children.len(), parsed.root_children.len());
        assert!(loaded.errors.is_empty());
    }

    #[test]
    fn an_over_cap_entry_misses_instead_of_failing_the_caller() {
        // Oversized client-provided cache entries degrade to misses (#162).
        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let fp = 162;
        validate_or_clear(tmp.path(), fp).unwrap();
        let text = "a = 1\n";
        let parsed = parse_string(text, &table);
        store(tmp.path(), fp, text, &parsed, &table);
        assert!(load(tmp.path(), fp, text, &table).is_some());

        // Extending the entry past the read cap makes it miss without invalidating other entries.
        let dir = workspace_cache_dir(tmp.path(), fp);
        let path = file_cache_path(&dir, content_hash(text));
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(crate::io::MAX_ARCHIVE_FILE_BYTES + 1)
            .unwrap();

        assert!(load(tmp.path(), fp, text, &table).is_none());
    }

    #[test]
    fn load_misses_on_changed_text() {
        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let fp = 99;
        validate_or_clear(tmp.path(), fp).unwrap();
        let text = "a = 1\n";
        let parsed = parse_string(text, &table);
        store(tmp.path(), fp, text, &parsed, &table);
        assert!(load(tmp.path(), fp, "a = 2\n", &table).is_none());
    }

    #[test]
    fn store_preserves_parse_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let fp = 7;
        validate_or_clear(tmp.path(), fp).unwrap();
        let text = "x = 1\n";
        let mut parsed = parse_string(text, &table);
        parsed.errors.push(ParseError::Pos(3, 4, "boom".into()));
        store(tmp.path(), fp, text, &parsed, &table);

        let loaded = load(tmp.path(), fp, text, &table).expect("expected a cache hit");
        assert!(matches!(
            loaded.errors.as_slice(),
            [ParseError::Pos(3, 4, message)] if message == "boom"
        ));

        let dir = workspace_cache_dir(tmp.path(), fp);
        fs::write(error_cache_path(&dir, content_hash(text)), b"broken").unwrap();
        assert!(load(tmp.path(), fp, text, &table).is_none());
    }

    #[test]
    fn previous_parser_version_cannot_serve_speculative_quote_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let root = fs::canonicalize(tmp.path()).unwrap();
        // Reproduce the v10 fingerprint independently of the current version.
        let mut old_fp = fnv1a(b"hoi4", FNV_OFFSET);
        old_fp = fnv1a(b"\x1e", old_fp);
        old_fp = fnv1a(root.to_string_lossy().as_bytes(), old_fp);
        old_fp = fnv1a(b"\x1e", old_fp);
        old_fp = fnv1a(b"en", old_fp);
        old_fp = fnv1a(b"\x1e", old_fp);
        old_fp = fnv1a(&10_u32.to_le_bytes(), old_fp);
        validate_or_clear(tmp.path(), old_fp).unwrap();

        let text = "a = {\n  \"foo\n  b = 1\n}\n";
        let mut old_parse = parse_string(text, &table);
        assert!(old_parse.errors.is_empty());
        old_parse.errors.push(ParseError::Pos(
            2,
            2,
            "unclosed quoted string starting at line 2".into(),
        ));
        store(tmp.path(), old_fp, text, &old_parse, &table);
        let old_hit = load(tmp.path(), old_fp, text, &table).expect("v10 cache hit");
        assert_eq!(old_hit.errors.len(), 1);

        let current_fp = fingerprint("hoi4", &root, "en");
        validate_or_clear(tmp.path(), current_fp).unwrap();
        assert!(
            load(tmp.path(), current_fp, text, &table).is_none(),
            "the upgraded parser must miss the v10 entry and its old diagnostic"
        );
        let fresh = parse_string(text, &table);
        assert!(fresh.errors.is_empty());
        store(tmp.path(), current_fp, text, &fresh, &table);
        let current_hit = load(tmp.path(), current_fp, text, &table).expect("current cache hit");
        assert!(current_hit.errors.is_empty());
    }

    #[test]
    fn wrong_sidecar_version_invalidates_an_otherwise_valid_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let fp = 7;
        validate_or_clear(tmp.path(), fp).unwrap();
        let text = "x = 1\n";
        let parsed = parse_string(text, &table);
        store(tmp.path(), fp, text, &parsed, &table);
        assert!(load(tmp.path(), fp, text, &table).is_some());

        let dir = workspace_cache_dir(tmp.path(), fp);
        let path = error_cache_path(&dir, content_hash(text));
        let mut bytes = fs::read(&path).unwrap();
        bytes[4] = bytes[4].wrapping_add(1);
        fs::write(&path, bytes).unwrap();

        assert!(matches!(
            read_errors_from_file(&path),
            Err(crate::io::CacheError::Deserialize {
                msg: "incompatible or missing error-cache header",
                source: None,
            })
        ));
        assert!(load(tmp.path(), fp, text, &table).is_none());
        assert!(load_for_index(tmp.path(), fp, text, &table).is_some());
    }

    #[test]
    fn malformed_sidecar_body_with_a_valid_header_invalidates_the_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let fp = 7;
        validate_or_clear(tmp.path(), fp).unwrap();
        let text = "x = 1\n";
        let parsed = parse_string(text, &table);
        store(tmp.path(), fp, text, &parsed, &table);
        assert!(load(tmp.path(), fp, text, &table).is_some());

        let dir = workspace_cache_dir(tmp.path(), fp);
        let path = error_cache_path(&dir, content_hash(text));
        let mut bytes = fs::read(&path).unwrap();
        bytes.truncate(5);
        bytes.push(255);
        fs::write(&path, bytes).unwrap();

        assert!(matches!(
            read_errors_from_file(&path),
            Err(crate::io::CacheError::Deserialize {
                msg: "error-cache rkyv access failed",
                source: Some(_),
            })
        ));
        assert!(load(tmp.path(), fp, text, &table).is_none());
        assert!(load_for_index(tmp.path(), fp, text, &table).is_some());
    }

    #[test]
    fn corrupt_sidecars_degrade_to_a_miss_and_index_load_still_hits() {
        const ERRORS_MAGIC: &[u8; 4] = b"CWE\0";
        const ERRORS_FORMAT_VERSION: u8 = 3;

        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let fp = 7;
        validate_or_clear(tmp.path(), fp).unwrap();
        let text = "x = 1\n";
        let mut parsed = parse_string(text, &table);
        parsed.errors.push(ParseError::Pos(3, 4, "boom".into()));
        store(tmp.path(), fp, text, &parsed, &table);

        let dir = workspace_cache_dir(tmp.path(), fp);
        let path = error_cache_path(&dir, content_hash(text));
        let valid = fs::read(&path).unwrap();
        let header = [ERRORS_MAGIC.as_slice(), &[ERRORS_FORMAT_VERSION]].concat();
        let mut bad_magic = valid.clone();
        bad_magic[0] ^= 0xff;
        let mut wrong_version = valid.clone();
        wrong_version[4] = ERRORS_FORMAT_VERSION + 1;
        let mut garbage = header.clone();
        garbage.extend_from_slice(b"not an archive");
        let mut corrupted = header;
        corrupted.extend(std::iter::repeat_n(0xff, valid.len() - 5));

        for invalid in [
            bad_magic,
            wrong_version,
            valid[..5].to_vec(),
            valid[..5 + (valid.len() - 5) / 2].to_vec(),
            garbage,
            corrupted,
        ] {
            fs::write(&path, invalid).unwrap();
            assert!(load(tmp.path(), fp, text, &table).is_none());
            assert!(load_for_index(tmp.path(), fp, text, &table).is_some());
        }
    }

    #[test]
    fn index_load_skips_parse_error_sidecar() {
        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let fp = 7;
        validate_or_clear(tmp.path(), fp).unwrap();
        let text = "x = 1\n";
        let mut parsed = parse_string(text, &table);
        parsed.errors.push(ParseError::Pos(3, 4, "boom".into()));
        store(tmp.path(), fp, text, &parsed, &table);

        let indexed = load_for_index(tmp.path(), fp, text, &table).expect("expected a cache hit");
        assert!(indexed.errors.is_empty());

        let dir = workspace_cache_dir(tmp.path(), fp);
        fs::write(error_cache_path(&dir, content_hash(text)), b"broken").unwrap();
        assert!(load_for_index(tmp.path(), fp, text, &table).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn path_key_hits_until_source_metadata_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.txt");
        fs::write(&source, "a = 1\n").unwrap();
        let table = StringTable::new();
        let fp = 8;
        validate_or_clear(tmp.path(), fp).unwrap();
        let parsed = parse_string("a = 1\n", &table);

        let source_key = source_cache_key(&source).unwrap();
        store_path(
            tmp.path(),
            fp,
            &source,
            &source_key,
            &parsed,
            &meta("a = 1\n"),
            &table,
        );
        assert!(load_path(tmp.path(), fp, &source, &table).is_some());

        fs::write(&source, "a = 200\n").unwrap();
        assert!(load_path(tmp.path(), fp, &source, &table).is_none());
    }

    fn meta(text: &str) -> SourceMeta {
        SourceMeta::new(text, HashMap::new())
    }

    fn codes<const N: usize>(list: [&str; N]) -> HashSet<String> {
        list.into_iter().map(String::from).collect()
    }

    #[test]
    fn source_meta_is_stored_sorted_and_round_trips() {
        let meta = SourceMeta::new(
            "x",
            HashMap::from([(9, codes(["cw246", "cw100"])), (2, codes([]))]),
        );

        let cached = CachedSource::from(&meta);

        assert_eq!(
            cached.inline_ignored,
            [
                (2, vec![]),
                (9, vec!["cw100".to_string(), "cw246".to_string()])
            ]
        );
        assert_eq!(SourceMeta::from(cached), meta);
    }

    #[cfg(unix)]
    #[test]
    fn path_hit_returns_the_stored_source_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.txt");
        let text = "a = 1 # cwtools-ignore CW100\n";
        fs::write(&source, text).unwrap();
        let table = StringTable::new();
        let fp = 11;
        validate_or_clear(tmp.path(), fp).unwrap();
        let parsed = parse_string(text, &table);
        let stored = SourceMeta::new(text, HashMap::from([(1, codes(["cw100"]))]));

        let source_key = source_cache_key(&source).unwrap();
        store_path(
            tmp.path(),
            fp,
            &source,
            &source_key,
            &parsed,
            &stored,
            &table,
        );

        let (_, key, loaded) = load_path(tmp.path(), fp, &source, &table).expect("path hit");
        assert_eq!(key, source_key);
        assert_eq!(loaded, stored);
        assert_eq!(loaded.content_hash, content_hash(text));
    }

    #[test]
    fn a_key_from_held_metadata_matches_the_key_that_stats_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.txt");
        fs::write(&source, "a = 1\n").unwrap();

        let metadata = fs::metadata(&source).unwrap();
        assert_eq!(
            Some(source_cache_key_from_metadata(&source, &metadata)),
            source_cache_key(&source)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_keyed_load_hits_and_returns_the_stored_source_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.txt");
        let text = "a = 1 # cwtools-ignore CW100\n";
        fs::write(&source, text).unwrap();
        let table = StringTable::new();
        let fp = 14;
        validate_or_clear(tmp.path(), fp).unwrap();
        let parsed = parse_string(text, &table);
        let stored = SourceMeta::new(text, HashMap::from([(1, codes(["cw100"]))]));
        let source_key = source_cache_key(&source).unwrap();
        store_path(
            tmp.path(),
            fp,
            &source,
            &source_key,
            &parsed,
            &stored,
            &table,
        );

        let (_, loaded) =
            load_path_with_key(tmp.path(), fp, &source, &source_key, &table).expect("keyed hit");
        assert_eq!(loaded, stored);
    }

    #[cfg(unix)]
    #[test]
    fn a_keyed_load_misses_a_source_changed_since_the_key_was_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.txt");
        fs::write(&source, "a = 1\n").unwrap();
        let table = StringTable::new();
        let fp = 15;
        validate_or_clear(tmp.path(), fp).unwrap();
        let parsed = parse_string("a = 1\n", &table);
        let source_key = source_cache_key(&source).unwrap();
        store_path(
            tmp.path(),
            fp,
            &source,
            &source_key,
            &parsed,
            &meta("a = 1\n"),
            &table,
        );
        assert!(load_path_with_key(tmp.path(), fp, &source, &source_key, &table).is_some());
        assert!(
            load_path_for_index_with_key(tmp.path(), fp, &source, &source_key, &table).is_some()
        );

        fs::write(&source, "a = 200\n").unwrap();
        assert!(
            load_path_with_key(tmp.path(), fp, &source, &source_key, &table).is_none(),
            "the entry is still on disk under the old key, but the source no longer matches it"
        );
        assert!(
            load_path_for_index_with_key(tmp.path(), fp, &source, &source_key, &table).is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn full_path_load_misses_a_sidecar_without_source_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.txt");
        fs::write(&source, "a = 1\n").unwrap();
        let table = StringTable::new();
        let fp = 12;
        validate_or_clear(tmp.path(), fp).unwrap();
        let parsed = parse_string("a = 1\n", &table);
        let source_key = source_cache_key(&source).unwrap();
        store_hash(tmp.path(), fp, source_key.hash, &parsed, None, &table);

        assert!(load_path(tmp.path(), fp, &source, &table).is_none());
        assert!(load_path_for_index(tmp.path(), fp, &source, &table).is_some());
        assert!(load_path_with_key(tmp.path(), fp, &source, &source_key, &table).is_none());
        assert!(
            load_path_for_index_with_key(tmp.path(), fp, &source, &source_key, &table).is_some()
        );
    }

    #[cfg(unix)]
    #[test]
    fn previous_sidecar_version_is_a_clean_miss_for_a_full_path_load() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.txt");
        fs::write(&source, "a = 1\n").unwrap();
        let table = StringTable::new();
        let fp = 13;
        validate_or_clear(tmp.path(), fp).unwrap();
        let parsed = parse_string("a = 1\n", &table);
        let source_key = source_cache_key(&source).unwrap();
        store_path(
            tmp.path(),
            fp,
            &source,
            &source_key,
            &parsed,
            &meta("a = 1\n"),
            &table,
        );
        assert!(load_path(tmp.path(), fp, &source, &table).is_some());

        let dir = workspace_cache_dir(tmp.path(), fp);
        let path = error_cache_path(&dir, source_key.hash);
        let mut bytes = fs::read(&path).unwrap();
        bytes[4] = 2; // the sidecar layout before it carried a `SourceMeta` (#867)
        fs::write(&path, bytes).unwrap();

        assert!(load_path(tmp.path(), fp, &source, &table).is_none());
        assert!(load_path_for_index(tmp.path(), fp, &source, &table).is_some());
        assert!(
            load_path_for_index_with_key(tmp.path(), fp, &source, &source_key, &table).is_some()
        );
    }

    #[cfg(not(unix))]
    #[test]
    fn path_key_never_hits_without_metadata_support() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.txt");
        fs::write(&source, "a = 1\n").unwrap();
        let table = StringTable::new();
        let fp = 8;
        validate_or_clear(tmp.path(), fp).unwrap();
        let parsed = parse_string("a = 1\n", &table);

        let source_key = source_cache_key(&source).unwrap();
        store_path(
            tmp.path(),
            fp,
            &source,
            &source_key,
            &parsed,
            &meta("a = 1\n"),
            &table,
        );
        assert!(load_path(tmp.path(), fp, &source, &table).is_none());

        // Seed a readable entry even though store_path is disabled here.
        store_hash(
            tmp.path(),
            fp,
            source_key.hash,
            &parsed,
            Some(&meta("a = 1\n")),
            &table,
        );
        assert!(load_path_with_key(tmp.path(), fp, &source, &source_key, &table).is_none());
        assert!(
            load_path_for_index_with_key(tmp.path(), fp, &source, &source_key, &table).is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn path_key_detects_same_size_edit_with_restored_mtime() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.txt");
        fs::write(&source, "a = 1\n").unwrap();
        let modified = source.metadata().unwrap().modified().unwrap();
        let table = StringTable::new();
        let fp = 9;
        validate_or_clear(tmp.path(), fp).unwrap();
        let parsed = parse_string("a = 1\n", &table);
        let source_key = source_cache_key(&source).unwrap();
        let stored_ctime = ctime_of(&source);
        store_path(
            tmp.path(),
            fp,
            &source,
            &source_key,
            &parsed,
            &meta("a = 1\n"),
            &table,
        );

        // The kernel stamps ctime from a coarse clock, so a rewrite in the
        // same tick as the stored key is invisible. Repeat until it advances.
        let mut advanced = false;
        for _ in 0..30 {
            fs::write(&source, "a = 2\n").unwrap();
            filetime_set(&source, modified);
            if ctime_of(&source) != stored_ctime {
                advanced = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(advanced, "ctime did not advance within 300 ms");
        assert!(load_path(tmp.path(), fp, &source, &table).is_none());
        assert!(load_path_with_key(tmp.path(), fp, &source, &source_key, &table).is_none());
        assert!(
            load_path_for_index_with_key(tmp.path(), fp, &source, &source_key, &table).is_none()
        );
    }

    #[test]
    fn path_store_skips_a_source_changed_during_parse() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.txt");
        fs::write(&source, "a = 1\n").unwrap();
        let table = StringTable::new();
        let fp = 10;
        validate_or_clear(tmp.path(), fp).unwrap();
        let source_key = source_cache_key(&source).unwrap();
        let parsed = parse_string("a = 1\n", &table);

        fs::write(&source, "a = 200\n").unwrap();
        store_path(
            tmp.path(),
            fp,
            &source,
            &source_key,
            &parsed,
            &meta("a = 1\n"),
            &table,
        );
        assert!(load_hash(tmp.path(), fp, source_key.hash, &table, true).is_none());
    }

    #[test]
    fn prune_cache_dir_evicts_oldest_over_entry_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let max_entries = 10usize;
        // Write more `.cwb` files than the (small) cap, staggered mtimes.
        let n = max_entries + 5;
        let base = std::time::SystemTime::now() - std::time::Duration::from_secs(n as u64 + 10);
        let mut paths = Vec::with_capacity(n);
        for i in 0..n {
            let p = dir.join(format!("{:016x}.cwb", i as u64));
            fs::write(&p, b"x").unwrap();
            filetime_set(&p, base + std::time::Duration::from_secs(i as u64));
            paths.push(p);
        }
        assert_eq!(count_cwb(dir), n);
        prune_cache_dir_with_caps(dir, max_entries, u64::MAX);
        let remaining = count_cwb(dir);
        // Pruned down to ~80% of the cap.
        let target = (max_entries as f64 * PRUNE_TARGET_RATIO) as usize;
        assert!(
            remaining <= target + 1,
            "pruned to {remaining}, want ~{target}"
        );
        assert!(paths.last().unwrap().exists(), "newest entry was evicted");
        assert!(!paths.first().unwrap().exists(), "oldest entry survived");
    }

    #[test]
    fn global_prune_bounds_entries_across_fingerprints() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::time::SystemTime::now() - std::time::Duration::from_secs(20);
        let mut paths = Vec::new();
        for fingerprint in [1u64, 2, 3] {
            // A real cache dir, signature and all: the sweep only touches dirs
            // it can identify as ours (#159).
            let dir = workspace_cache_dir(tmp.path(), fingerprint);
            fs::create_dir_all(&dir).unwrap();
            fs::write(settings_sig_path(&dir), fingerprint.to_le_bytes()).unwrap();
            for i in 0..4u64 {
                let path = dir.join(format!("{fingerprint}-{i}.cwb"));
                fs::write(&path, b"x").unwrap();
                filetime_set(
                    &path,
                    base + std::time::Duration::from_secs(paths.len() as u64),
                );
                paths.push(path);
            }
        }

        prune_all_cache_dirs_with_caps(tmp.path(), 5, u64::MAX, None);
        let remaining: usize = [1u64, 2, 3]
            .iter()
            .map(|fingerprint| count_cwb(&workspace_cache_dir(tmp.path(), *fingerprint)))
            .sum();
        assert!(remaining <= 4);
        assert!(paths.last().unwrap().exists());
        assert!(!paths.first().unwrap().exists());
    }

    /// An owned cache dir holding `entries` `.cwb` files, older for lower fingerprints.
    fn dir_with_entries(root: &Path, fingerprint: u64, entries: u64) -> PathBuf {
        let dir = workspace_cache_dir(root, fingerprint);
        fs::create_dir_all(&dir).unwrap();
        fs::write(settings_sig_path(&dir), fingerprint.to_le_bytes()).unwrap();
        let base = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        for i in 0..entries {
            let path = dir.join(format!("{i}.cwb"));
            fs::write(&path, b"x").unwrap();
            let age = std::time::Duration::from_secs(fingerprint * 10 + i);
            filetime_set(&path, base + age);
        }
        dir
    }

    #[test]
    fn global_prune_sweeps_a_dir_it_emptied() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = [1u64, 2, 3].map(|fingerprint| dir_with_entries(tmp.path(), fingerprint, 4));
        let current = collect_cache_entries(&dirs[2]);

        // 12 entries against a cap of 8 evicts the 6 oldest: all of dir 1 and two of dir 2.
        prune_all_cache_dirs_with_caps(tmp.path(), 8, u64::MAX, Some((&dirs[2], current)));

        assert!(!dirs[0].exists(), "the emptied dir was not swept");
        assert_eq!(count_cwb(&dirs[1]), 2);
        assert_eq!(count_cwb(&dirs[2]), 4);
    }

    #[test]
    fn global_prune_does_not_count_entries_the_dir_prune_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = [(1u64, 2u64), (2, 2), (3, 6)]
            .map(|(fingerprint, entries)| dir_with_entries(tmp.path(), fingerprint, entries));

        // A cap of 2 trims the current dir from 6 entries to 1.
        let current = prune_cache_dir_with_caps(&dirs[2], 2, u64::MAX);
        assert_eq!(current.len(), 1);
        // 5 entries are left across the dirs, which fits the cap. The 10 listed before
        // the dir prune would not, and would evict from the other dirs.
        prune_all_cache_dirs_with_caps(tmp.path(), 5, u64::MAX, Some((&dirs[2], current)));

        assert_eq!(count_cwb(&dirs[0]), 2);
        assert_eq!(count_cwb(&dirs[1]), 2);
        assert_eq!(count_cwb(&dirs[2]), 1);
    }

    #[test]
    fn a_warm_hit_leaves_other_cache_dirs_alone_until_a_writer_prunes() {
        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let fp = 31;
        assert!(!validate_or_clear(tmp.path(), fp).unwrap());
        // Made after the miss, whose sweep would have taken it.
        let stale = dir_with_entries(tmp.path(), 32, 0);

        assert!(validate_or_clear(tmp.path(), fp).unwrap());
        assert!(stale.exists(), "a hit that wrote nothing swept another dir");

        // A scan killed after its writes and before its prune leaves entries behind.
        let text = "k = 1\n";
        store(tmp.path(), fp, text, &parse_string(text, &table), &table);
        assert!(validate_or_clear(tmp.path(), fp).unwrap());
        assert!(stale.exists(), "a hit swept another dir");
        assert!(load(tmp.path(), fp, text, &table).is_some());

        // The next scan that writes prunes: the stale dir goes, the live one stays.
        prune(tmp.path(), fp);
        assert!(!stale.exists(), "a writer's prune left the stale dir");
        assert!(load(tmp.path(), fp, text, &table).is_some());
    }

    #[test]
    fn a_settings_miss_sweeps_a_stale_empty_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let stale = dir_with_entries(tmp.path(), 1, 0);

        assert!(!validate_or_clear(tmp.path(), 2).unwrap());

        assert!(!stale.exists());
    }

    // A sparse file reaches the real byte cap without writing 2 GiB; Windows would allocate it.
    #[cfg(unix)]
    #[test]
    fn an_interrupted_scans_overage_waits_for_the_next_writers_prune() {
        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let fp = 33;
        validate_or_clear(tmp.path(), fp).unwrap();
        let dir = workspace_cache_dir(tmp.path(), fp);
        // A scan wrote this entry and its sidecar, then died before it pruned.
        let old = file_cache_path(&dir, 1);
        let sidecar = error_cache_path(&dir, 1);
        fs::File::create(&old)
            .unwrap()
            .set_len(MAX_CACHE_BYTES + 1)
            .unwrap();
        fs::write(&sidecar, b"x").unwrap();
        filetime_set(
            &old,
            std::time::SystemTime::now() - std::time::Duration::from_secs(60),
        );

        assert!(validate_or_clear(tmp.path(), fp).unwrap());
        assert!(old.exists(), "a hit pruned instead of the next writer");

        let text = "k = 1\n";
        store(tmp.path(), fp, text, &parse_string(text, &table), &table);
        prune(tmp.path(), fp);

        assert!(!old.exists(), "the byte cap was not enforced");
        assert!(!sidecar.exists(), "the evicted entry's sidecar survived");
        assert!(load(tmp.path(), fp, text, &table).is_some());
    }

    // ── Ownership-checked removal (#159) ────────────────────────────────────

    /// A per-fingerprint cache dir in the shape `validate_or_clear` + `store`
    fn owned_cache_dir(root: &Path, fingerprint: u64) -> PathBuf {
        let dir = workspace_cache_dir(root, fingerprint);
        fs::create_dir_all(&dir).unwrap();
        fs::write(settings_sig_path(&dir), fingerprint.to_le_bytes()).unwrap();
        fs::write(file_cache_path(&dir, 1), b"cwb").unwrap();
        dir
    }

    #[test]
    fn remove_all_clears_owned_cache_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = owned_cache_dir(tmp.path(), 0xdead_beef);

        let removal = remove_all(tmp.path());

        assert!(removal.failures.is_empty(), "{:?}", removal.failures);
        assert_eq!(removal.files, 2, "settings.sig + one entry");
        assert!(!dir.exists());
        assert!(!tmp.path().join(PARSE_CACHE_DIR).exists());
    }

    #[test]
    fn remove_all_leaves_a_foreign_parse_cache_directory() {
        // The cache root is client input (#159), so a directory that merely happens to be
        // named `parse-cache` must come through untouched.
        let tmp = tempfile::tempdir().unwrap();
        let foreign = tmp.path().join(PARSE_CACHE_DIR).join("important");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join("notes.txt"), b"keep me").unwrap();
        // A fingerprint-shaped name and an invalid signature do not prove ownership.
        let lookalike = tmp.path().join(PARSE_CACHE_DIR).join("deadbeefdeadbeef");
        fs::create_dir_all(&lookalike).unwrap();
        fs::write(settings_sig_path(&lookalike), b"no").unwrap();
        fs::write(lookalike.join("payroll.csv"), b"keep me").unwrap();

        let removal = remove_all(tmp.path());

        assert!(removal.failures.is_empty(), "{:?}", removal.failures);
        assert_eq!(removal.files, 0);
        assert!(foreign.join("notes.txt").exists());
        assert!(lookalike.join("payroll.csv").exists());
    }

    #[test]
    fn remove_all_leaves_an_empty_foreign_parse_cache_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(PARSE_CACHE_DIR);
        fs::create_dir_all(&root).unwrap();

        let removal = remove_all(tmp.path());

        assert!(removal.failures.is_empty(), "{:?}", removal.failures);
        assert!(root.exists());
    }

    #[test]
    fn remove_all_reports_a_parse_cache_it_cannot_use() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(PARSE_CACHE_DIR), b"not a cache").unwrap();

        let removal = remove_all(tmp.path());

        assert_eq!(removal.files, 0);
        assert_eq!(removal.failures.len(), 1, "{:?}", removal.failures);
    }

    #[cfg(unix)]
    #[test]
    fn remove_all_does_not_follow_a_symlinked_cache_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = owned_cache_dir(outside.path(), 1);
        fs::create_dir_all(tmp.path().join(PARSE_CACHE_DIR)).unwrap();
        std::os::unix::fs::symlink(
            &target,
            tmp.path().join(PARSE_CACHE_DIR).join("0123456789abcdef"),
        )
        .unwrap();

        let removal = remove_all(tmp.path());

        assert_eq!(removal.files, 0);
        assert!(removal.failures.is_empty(), "{:?}", removal.failures);
        assert!(settings_sig_path(&target).exists(), "target was followed");
    }

    #[test]
    fn global_prune_leaves_a_foreign_directory_under_parse_cache() {
        // Regression for #159: pruning an owned cache must leave foreign directories intact.
        let tmp = tempfile::tempdir().unwrap();
        let foreign = tmp.path().join(PARSE_CACHE_DIR).join("Documents");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join("taxes.pdf"), b"keep me").unwrap();
        let owned = owned_cache_dir(tmp.path(), 7);
        fs::remove_file(file_cache_path(&owned, 1)).unwrap();

        prune_all_cache_dirs_with_caps(tmp.path(), 5, u64::MAX, None);

        assert!(foreign.join("taxes.pdf").exists(), "foreign file deleted");
        assert!(!owned.exists(), "an empty owned cache dir is still swept");
    }

    #[test]
    fn prune_cache_dir_noop_under_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for i in 0..10u64 {
            fs::write(dir.join(format!("{:016x}.cwb", i)), b"x").unwrap();
        }
        prune_cache_dir_with_caps(dir, 50, u64::MAX);
        assert_eq!(count_cwb(dir), 10);
    }

    #[test]
    fn prune_cache_dir_counts_sidecar_bytes_against_the_byte_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let n = 10usize;
        let base = std::time::SystemTime::now() - std::time::Duration::from_secs(n as u64 + 10);
        let mut paths = Vec::with_capacity(n);
        for i in 0..n {
            let p = dir.join(format!("{:016x}.cwb", i as u64));
            fs::write(&p, b"x").unwrap();
            fs::write(p.with_extension("cwe"), [0u8; 9]).unwrap();
            filetime_set(&p, base + std::time::Duration::from_secs(i as u64));
            paths.push(p);
        }
        // The `.cwb` files total 10 bytes, under the cap; with sidecars the dir holds 100.
        prune_cache_dir_with_caps(dir, 50, 80);
        // 80% of 80 is 64, so the four oldest 10-byte entries go.
        assert_eq!(count_cwb(dir), 6);
        for path in &paths[..4] {
            assert!(!path.exists(), "oldest entry survived");
            assert!(!path.with_extension("cwe").exists(), "sidecar survived");
        }
        for path in &paths[4..] {
            assert!(path.exists(), "newer entry was evicted");
            assert!(path.with_extension("cwe").exists(), "sidecar was evicted");
        }
    }

    #[test]
    fn collect_cache_entries_adds_each_sidecar_to_its_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("a.cwb"), b"x").unwrap();
        fs::write(dir.join("a.cwe"), [0u8; 9]).unwrap();
        fs::write(dir.join("b.cwb"), b"xy").unwrap();
        fs::write(dir.join("orphan.cwe"), [0u8; 100]).unwrap();

        let mut entries = collect_cache_entries(dir);
        entries.sort_by(|(_, _, left), (_, _, right)| left.cmp(right));

        let sizes: Vec<u64> = entries.iter().map(|(_, size, _)| *size).collect();
        assert_eq!(sizes, [10, 2]);
    }

    fn count_cwb(dir: &Path) -> usize {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "cwb"))
            .count()
    }

    #[cfg(unix)]
    fn ctime_of(path: &Path) -> (i64, i64) {
        use std::os::unix::fs::MetadataExt;
        let metadata = path.metadata().unwrap();
        (metadata.ctime(), metadata.ctime_nsec())
    }

    fn filetime_set(path: &Path, t: std::time::SystemTime) {
        let f = fs::File::options().write(true).open(path).unwrap();
        f.set_modified(t).unwrap();
    }

    #[test]
    fn different_fingerprint_uses_separate_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let table = StringTable::new();
        let text = "k = 1\n";
        let parsed = parse_string(text, &table);
        validate_or_clear(tmp.path(), 1).unwrap();
        store(tmp.path(), 1, text, &parsed, &table);
        validate_or_clear(tmp.path(), 2).unwrap();
        // Same text, different settings fingerprint -> different dir -> miss.
        assert!(load(tmp.path(), 2, text, &table).is_none());
        assert!(load(tmp.path(), 1, text, &table).is_some());
    }

    #[test]
    fn concurrent_validate_or_clear_shares_a_cache_root() {
        // Two racing `validate_or_clear` calls on one root must not leave it unusable
        // (#159 follow-up). Empty dirs are pruned, so assert only no hard error.
        use std::sync::Arc;
        let tmp = tempfile::tempdir().unwrap();
        let cache_root = Arc::new(tmp.path().to_path_buf());
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let root = Arc::clone(&cache_root);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    validate_or_clear(&root, 0x1000 + i).is_ok()
                })
            })
            .collect();
        for h in handles {
            assert!(h.join().unwrap(), "concurrent validate_or_clear failed");
        }
        // A fresh fingerprint must still be creatable after the race.
        assert!(!validate_or_clear(cache_root.as_path(), 0x9fff).unwrap_or(true));
        assert!(validate_or_clear(cache_root.as_path(), 0x9fff).unwrap());
    }
}
