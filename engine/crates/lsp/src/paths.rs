//! Conversions between URIs, file paths and mod-relative paths, and between character columns
//! and the position encoding agreed with the client.

use std::borrow::Cow;

use tower_lsp::lsp_types::Url;

use crate::state::LineIndex;

#[cfg(test)]
use tower_lsp::lsp_types::PositionEncodingKind;

pub(crate) fn uri_to_path_str(uri: &str) -> String {
    if let Ok(url) = Url::parse(uri)
        && let Ok(path) = url.to_file_path()
        && let Some(s) = path.to_str()
    {
        return s.to_string();
    }
    uri.strip_prefix("file://").unwrap_or(uri).to_string()
}

/// Convert a filesystem path to a `file://` URI, percent-encoding special characters. This
/// is the spelling every index keys on; see [`canonical_uri`] for why that matters.
pub(crate) fn path_to_uri(path: &std::path::Path) -> String {
    Url::from_file_path(path)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| format!("file://{}", path.display()))
}

/// The scheme of a file in a DLC archive. No editor can open such a path, so the client asks for
/// the text with `getPackedText`.
const PACKED_SCHEME: &str = "cwtools-dlc";

/// The URI of a base game file, on disk or in a DLC archive.
pub(crate) fn base_game_uri(path: &std::path::Path) -> String {
    let uri = path_to_uri(path);
    match uri.strip_prefix("file:") {
        Some(rest) if cwtools_file_manager::split_packed_path(path).is_some() => {
            format!("{PACKED_SCHEME}:{rest}")
        }
        _ => uri,
    }
}

/// The path [`base_game_uri`] made `uri` from, for a file in a DLC archive.
pub(crate) fn packed_uri_to_path(uri: &str) -> Option<std::path::PathBuf> {
    let rest = uri.strip_prefix(PACKED_SCHEME)?;
    Url::parse(&format!("file{rest}")).ok()?.to_file_path().ok()
}

/// Normalize file URI spellings to the path-to-URI form used by index keys; on Windows this
/// folds VS Code's drive-letter case and percent-encoding. The workspace folder URI is folded
/// too, since [`logical_path_from_uri`] strips its prefix with a plain case-sensitive compare.
pub(crate) fn canonical_uri(uri: &str) -> String {
    if let Ok(url) = Url::parse(uri)
        && let Some(canonical) = canonical_url(&url)
    {
        return canonical.into();
    }
    uri.to_string()
}

fn canonical_url(url: &Url) -> Option<Url> {
    if url.scheme() != "file" {
        return None;
    }
    let path = url.to_file_path().ok()?;
    let canonical = path_to_uri(&path);
    if canonical == url.as_str() {
        return None;
    }
    Url::parse(&canonical).ok()
}

pub(crate) fn canonicalize_url(url: &mut Url) {
    if let Some(canonical) = canonical_url(url) {
        *url = canonical;
    }
}

pub(crate) fn canonicalize_uri_string(uri: &mut String) {
    let canonical = canonical_uri(uri);
    if *uri != canonical {
        *uri = canonical;
    }
}

pub fn workspace_prefix_of(workspace_uri: &str) -> std::sync::Arc<str> {
    let ws_path = normalize_separators(uri_to_path_str(workspace_uri));
    std::sync::Arc::from(ws_path.trim_end_matches('/'))
}

pub fn logical_path_from_uri(uri: &str, workspace_prefix: &Option<std::sync::Arc<str>>) -> String {
    // Logical paths are `/`-separated downstream. On Windows `uri_to_path_str` yields
    // backslashes, so normalize before stripping, or the path leaks into name extraction.
    let path = normalize_separators(uri_to_path_str(uri));
    if let Some(prefix) = workspace_prefix
        && let Some(rel) = path.strip_prefix(prefix.as_ref())
        // `/mods/base` is not the parent of `/mods/base_extra/...`.
        && (rel.is_empty() || rel.starts_with('/'))
    {
        return rel.trim_start_matches('/').to_string();
    }
    path
}

/// Normalize path separators to `/`. On the common (Linux/macOS) path the input has no
/// backslash, so the owned string is returned unchanged with no allocation or
/// scan-and-copy; only Windows paths actually pay the `replace`.
fn normalize_separators(path: String) -> String {
    if path.contains('\\') {
        path.replace('\\', "/")
    } else {
        path
    }
}

/// `u16`; the LSP column is UTF-16 code units (they agree on BMP-only lines).
/// need — see the `position_encoding` note in `initialize_impl`.
pub(crate) fn lsp_pos_to_source(pos: tower_lsp::lsp_types::Position) -> (u32, u16) {
    (pos.line + 1, pos.character.min(u16::MAX as u32) as u16)
}

pub(crate) fn lsp_pos_to_source_in_text(
    text: &str,
    pos: tower_lsp::lsp_types::Position,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> (u32, u16) {
    lsp_pos_to_source_in_line(line_at(text, None, pos.line), pos, encoding)
}

/// [`lsp_pos_to_source_in_text`] for a caller that already holds the cursor line.
pub(crate) fn lsp_pos_to_source_in_line(
    line: &str,
    pos: tower_lsp::lsp_types::Position,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> (u32, u16) {
    let column = prefix_in_line(line, pos.character, encoding)
        .chars()
        .count();
    (pos.line + 1, column.min(u16::MAX as usize) as u16)
}

/// Parse a string into an LSP Url, falling back to a clone of `fallback` on error. A failed
/// parse is logged: the fallback silently resolved a location to the wrong document once
/// (the `"<vanilla-cache>"` sentinel, #62), so a stray non-URI is worth a breadcrumb.
pub(crate) fn parse_uri(uri_str: impl AsRef<str>, fallback: &Url) -> Url {
    let uri_str = uri_str.as_ref();
    uri_str.parse().unwrap_or_else(|_| {
        tracing::warn!(uri = %uri_str, "parse_uri: not a valid URI, using fallback location");
        fallback.clone()
    })
}

pub(crate) fn utf16_byte_index(text: &str, column: u32) -> usize {
    let mut utf16 = 0_u32;
    for (byte, ch) in text.char_indices() {
        let next = utf16 + ch.len_utf16() as u32;
        if next > column {
            return byte;
        }
        utf16 = next;
    }
    text.len()
}

fn utf32_byte_index(text: &str, column: u32) -> usize {
    text.char_indices()
        .nth(column as usize)
        .map_or(text.len(), |(byte, _)| byte)
}

pub(crate) fn utf16_len(text: &str) -> u32 {
    text.encode_utf16().count() as u32
}

pub(crate) fn encoded_position_len(
    text: &str,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> u32 {
    if encoding == &tower_lsp::lsp_types::PositionEncodingKind::UTF32 {
        text.chars().count() as u32
    } else {
        utf16_len(text)
    }
}

/// A parser column (0-based chars) rendered in the negotiated encoding, for callers that
/// already hold the line. Every position a handler publishes goes through here off a
/// [`crate::lines::DocLines`], so no request re-scans the document to find the line.
pub(crate) fn source_column_to_lsp(
    line: &str,
    source_column: u32,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> u32 {
    let chars = line.chars().take(source_column as usize);
    if encoding == &tower_lsp::lsp_types::PositionEncodingKind::UTF32 {
        chars.count() as u32
    } else {
        chars.map(|ch| ch.len_utf16() as u32).sum()
    }
}

/// The text of line `line0` without its terminator, or `""` past the end. With the open
/// document's `index` it is a lookup; without one it walks `text` from the start.
pub(crate) fn line_at<'a>(text: &'a str, index: Option<&LineIndex>, line0: u32) -> &'a str {
    let line = match index {
        Some(index) => index.line_as_lines(text, line0),
        None => text.lines().nth(line0 as usize),
    };
    line.unwrap_or("")
}

pub(crate) fn line_prefix_with_encoding<'a>(
    text: &'a str,
    line0: u32,
    char0: u32,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> &'a str {
    prefix_in_line(line_at(text, None, line0), char0, encoding)
}

/// The part of `line` before column `char0`, for a caller that already holds the line.
pub(crate) fn prefix_in_line<'a>(
    line: &'a str,
    char0: u32,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> &'a str {
    &line[..position_byte_index(line, char0, encoding)]
}

/// The rest of `line` from column `char0` on.
pub(crate) fn suffix_in_line<'a>(
    line: &'a str,
    char0: u32,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> &'a str {
    &line[position_byte_index(line, char0, encoding)..]
}

pub(crate) fn position_byte_index(
    text: &str,
    column: u32,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> usize {
    if encoding == &tower_lsp::lsp_types::PositionEncodingKind::UTF32 {
        utf32_byte_index(text, column)
    } else {
        utf16_byte_index(text, column)
    }
}

/// The key whose value the cursor is about to type, when `line` up to the cursor ends in an operator.
pub(crate) fn value_key_in_line(
    line: &str,
    char0: u32,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> Option<String> {
    let upto = prefix_in_line(line, char0, encoding);
    let trimmed = upto.trim_end();
    if !trimmed.ends_with(['=', '<', '>', '!', '?']) {
        return None;
    }
    let op_pos = trimmed.find(['=', '<', '>', '!', '?'])?;
    let key_part = &trimmed[..op_pos];
    let key = key_part
        .rsplit(|c: char| c.is_whitespace() || c == '{')
        .find(|s| !s.is_empty())?;
    if key.is_empty() || key.contains('}') || key.contains('"') {
        return None;
    }
    Some(key.to_string())
}

/// Where the name at the end of `prefix` starts. A name takes in its scope, as in
/// `global.EU_member`, its target, as in `opinion@GER`, its index, as in `my_array^i`, and the
/// dashes and slashes of `GER_hans-peter` or a file path. Only a quoted one has spaces.
fn name_start(prefix: &str) -> usize {
    let quoted = prefix.matches('"').count() % 2 == 1;
    let in_name = |c: char| match c {
        ' ' => quoted,
        _ if quoted => !matches!(c, '"' | '[' | ']' | '$'),
        _ => c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '@' | '^' | '-' | '/'),
    };
    let name = &prefix[prefix.trim_end_matches(in_name).len()..];
    prefix.len() - name.trim_start_matches([' ', '-']).len()
}

/// The range of the name ending at column `char0` of `line`, which is line `line0`.
pub(crate) fn current_token_range_in_line(
    line: &str,
    line0: u32,
    char0: u32,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> tower_lsp::lsp_types::Range {
    use tower_lsp::lsp_types::{Position, Range};
    let prefix = prefix_in_line(line, char0, encoding);
    Range {
        start: Position {
            line: line0,
            character: encoded_position_len(&prefix[..name_start(prefix)], encoding),
        },
        end: Position {
            line: line0,
            character: encoded_position_len(prefix, encoding),
        },
    }
}

pub(crate) fn current_token_text_with_encoding(
    text: &str,
    line0: u32,
    char0: u32,
    start_char: u32,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> String {
    current_token_text_in_line(line_at(text, None, line0), char0, start_char, encoding)
}

/// [`current_token_text_with_encoding`] for a caller that already holds the cursor line.
pub(crate) fn current_token_text_in_line(
    line: &str,
    char0: u32,
    start_char: u32,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> String {
    let index = |column| position_byte_index(line, column, encoding);
    let start = index(start_char);
    let end = index(char0);
    line.get(start..end).unwrap_or("").to_string()
}

pub(crate) fn is_loc_file(uri: &str) -> bool {
    if !has_loc_ext(uri) {
        return false;
    }
    let path = normalize_separators(uri_to_path_str(uri)).to_ascii_lowercase();
    LOC_DIR_NAMES
        .iter()
        .any(|dir| cwtools_info::path_contains_segment(&path, dir))
}

const LOC_DIR_NAMES: [&str; 3] = ["localisation", "localisation_synced", "localization"];
const SCRIPTED_LOC_DIR_NAMES: [&str; 3] = [
    "scripted_loc",
    "scripted_localisation",
    "scripted_localization",
];

pub(crate) fn is_scripted_loc_file(uri: &str) -> bool {
    if !is_script_file(uri) {
        return false;
    }
    let path = normalize_separators(uri_to_path_str(uri)).to_ascii_lowercase();
    SCRIPTED_LOC_DIR_NAMES
        .iter()
        .any(|dir| cwtools_info::path_contains_segment(&path, dir))
}

/// The extension of the file `uri` names, as [`std::path::Path::extension`] gives it, but cheap
/// enough to ask for every file of the game. Path completion does.
fn extension(uri: &str) -> Option<&str> {
    let (stem, extension) = uri.rsplit('/').next()?.rsplit_once('.')?;
    (!stem.is_empty()).then_some(extension)
}

pub(crate) fn has_loc_ext(uri: &str) -> bool {
    extension(uri).is_some_and(cwtools_file_manager::is_loc_ext)
}

pub(crate) fn is_cwt_file(uri: &str) -> bool {
    extension(uri).is_some_and(|extension| extension.eq_ignore_ascii_case("cwt"))
}

/// A file discovery indexes by path only. `.cwt` classifies as a resource too, but the rules lint owns it.
pub(crate) fn is_resource_file(uri: &str) -> bool {
    !is_script_file(uri) && !has_loc_ext(uri) && !is_cwt_file(uri)
}

/// A `map/definition.csv`, which the province map reads and no scan indexes. One under a
/// localisation folder is localisation.
pub(crate) fn is_province_map(uri: &str) -> bool {
    let path = normalize_separators(uri_to_path_str(uri)).to_ascii_lowercase();
    path.ends_with("/map/definition.csv") && is_stray_loc_file(uri)
}

/// A localisation extension outside a localisation folder: discovery skips it, so a watched event for it is noise.
pub(crate) fn is_stray_loc_file(uri: &str) -> bool {
    has_loc_ext(uri) && !is_loc_file(uri)
}

pub(crate) fn is_script_file(uri: &str) -> bool {
    extension(uri).is_some_and(|extension| {
        cwtools_file_manager::SCRIPT_EXTENSIONS
            .iter()
            .any(|script| extension.eq_ignore_ascii_case(script))
    })
}

/// Locate the `$KEY$` loc-reference token under the cursor in a loc line, as the key plus its
/// `[start, end)` range in the negotiated encoding. Mirrors the loc parser: a non-identifier
/// body (a currency `$`) is literal text, not a reference.
pub(crate) fn loc_ref_at_cursor_with_encoding(
    line: &str,
    col: u32,
    encoding: &tower_lsp::lsp_types::PositionEncodingKind,
) -> Option<(String, u32, u32)> {
    let mut dollars: Vec<(u32, usize)> = Vec::new();
    let mut encoded_col: u32 = 0;
    for (b, ch) in line.char_indices() {
        if ch == '$' {
            dollars.push((encoded_col, b));
        }
        encoded_col += if encoding == &tower_lsp::lsp_types::PositionEncodingKind::UTF32 {
            1
        } else {
            ch.len_utf16() as u32
        };
    }
    let mut i = 0;
    while i + 1 < dollars.len() {
        let (open_col, open_b) = dollars[i];
        let (close_col, close_b) = dollars[i + 1];
        let inner = &line[open_b + 1..close_b];
        let key = inner.split('|').next().unwrap_or(inner);
        if is_loc_ident(key) {
            let end_col = close_col + 1;
            if col >= open_col && col <= end_col {
                return Some((key.to_string(), open_col, end_col));
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    None
}

fn is_loc_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

pub(crate) fn default_cache_dir() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    if let Ok(x) = std::env::var("XDG_CACHE_HOME")
        && !x.is_empty()
    {
        return Some(PathBuf::from(x).join("cwtools"));
    }
    if let Ok(la) = std::env::var("LOCALAPPDATA")
        && !la.is_empty()
    {
        return Some(PathBuf::from(la).join("cwtools"));
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        let home = PathBuf::from(home);
        #[cfg(target_os = "macos")]
        {
            return Some(home.join("Library/Caches/cwtools"));
        }
        #[cfg(not(target_os = "macos"))]
        {
            return Some(home.join(".cache/cwtools"));
        }
    }
    Some(std::env::temp_dir().join("cwtools"))
}

pub(crate) fn discover_vanilla_dir(game: &str) -> Option<std::path::PathBuf> {
    let folder = match game {
        "hoi4" => "Hearts of Iron IV",
        "stellaris" => "Stellaris",
        "eu4" => "Europa Universalis IV",
        "ck2" => "Crusader Kings II",
        "ck3" => "Crusader Kings III",
        "vic2" => "Victoria 2",
        "vic3" => "Victoria 3",
        "ir" => "ImperatorRome",
        "eu5" => "Europa Universalis V",
        _ => return None,
    };

    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    // Steam library roots to probe (Linux, macOS, Windows).
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Some(h) = &home {
        roots.push(h.join(".steam/steam/steamapps/common"));
        roots.push(h.join(".local/share/Steam/steamapps/common"));
        roots.push(h.join("Library/Application Support/Steam/steamapps/common"));
    }
    roots.push(std::path::PathBuf::from(
        "C:/Program Files (x86)/Steam/steamapps/common",
    ));
    roots.push(std::path::PathBuf::from(
        "C:/Program Files/Steam/steamapps/common",
    ));

    let install_dir = roots
        .into_iter()
        .map(|r| r.join(folder))
        .find(|p| p.is_dir())?;

    // These games keep their script data under `game/`, while the converted
    // rules paths are relative to that data root (the converter strips a
    // leading `game/` from paths in the upstream configs).
    if matches!(game, "ck3" | "vic3" | "ir" | "eu5") {
        let game_dir = install_dir.join("game");
        if cwtools_file_manager::classify_directory(&game_dir)
            == cwtools_file_manager::DirectoryType::Mod
        {
            return Some(game_dir);
        }
    }

    Some(install_dir)
}

pub(crate) fn strip_loc_comment(s: &str) -> &str {
    if let Some(last_quote) = s.rfind('"') {
        let after = &s[last_quote + 1..];
        if let Some(hash) = after.find('#') {
            &s[..last_quote + 1 + hash]
        } else {
            s
        }
    } else {
        if let Some(hash) = s.find('#') {
            &s[..hash]
        } else {
            s
        }
    }
}

/// Extract the display text of a loc line for hover. The value runs from the first `"` to
/// the LAST `"`, so a `#` inside the quotes is kept as data (issue #50) while a trailing
/// `# comment` after the closing quote is dropped.
pub(crate) fn loc_display_text(desc: &str) -> &str {
    if let Some(rest) = desc.strip_prefix('"') {
        if let Some(end) = rest.rfind('"') {
            return &rest[..end];
        }
        return strip_loc_comment(rest).trim_end();
    }
    strip_loc_comment(desc).trim_end()
}

pub(crate) fn loc_entry_display(
    file: &cwtools_localization::LocFile,
    entry: &cwtools_localization::LocEntry,
) -> cwtools_localization::TextSlice {
    entry.desc.with(match file.csv_dialect {
        Some(dialect) if dialect != cwtools_localization::CsvDialect::Plain => {
            dialect.value(&entry.desc)
        }
        _ => Cow::Borrowed(loc_display_text(&entry.desc)),
    })
}

pub(crate) fn lang_display_name(lang: cwtools_localization::Lang) -> &'static str {
    match lang {
        cwtools_localization::Lang::English => "English",
        cwtools_localization::Lang::French => "French",
        cwtools_localization::Lang::German => "German",
        cwtools_localization::Lang::Spanish => "Spanish",
        cwtools_localization::Lang::Russian => "Russian",
        cwtools_localization::Lang::Polish => "Polish",
        cwtools_localization::Lang::BrazPor => "Brazilian Portuguese",
        cwtools_localization::Lang::SimpChinese => "Chinese",
        cwtools_localization::Lang::Japanese => "Japanese",
        cwtools_localization::Lang::Korean => "Korean",
        cwtools_localization::Lang::Turkish => "Turkish",
        cwtools_localization::Lang::Default => "Default",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value_key(
        text: &str,
        line0: u32,
        char0: u32,
        encoding: &PositionEncodingKind,
    ) -> Option<String> {
        value_key_in_line(line_at(text, None, line0), char0, encoding)
    }

    #[test]
    fn default_cache_dir_agrees_with_the_driver_copy() {
        let ours = default_cache_dir().expect("the LSP copy always answers");
        assert_eq!(
            Some(&ours),
            cwtools_driver::default_cache_dir().as_ref(),
            "the LSP and CLI cache directories have drifted apart"
        );
        assert_eq!(
            ours.file_name().and_then(|n| n.to_str()),
            Some("cwtools"),
            "got: {}",
            ours.display()
        );
    }

    #[test]
    fn is_loc_file_matches_all_loc_extensions() {
        // Hover/goto, completion, and validate must agree (#2/#217).
        assert!(is_loc_file("file:///mod/localisation/foo_l_english.yml"));
        assert!(is_loc_file("file:///mod/localisation/foo_l_english.yaml"));
        assert!(is_loc_file("file:///mod/localisation/names.csv"));
        // Case-insensitive (Windows), extension and directory alike.
        assert!(is_loc_file("file:///MOD/LOCALISATION/FOO.YML"));
        assert!(is_loc_file("file:///MOD/Localisation/FOO.YAML"));
        assert!(!is_loc_file("file:///mod/common/ideas/foo.txt"));
        assert!(!is_loc_file("file:///mod/gfx/foo.gfx"));
    }

    #[test]
    fn is_scripted_loc_file_matches_scripted_localisation_directories() {
        assert!(is_scripted_loc_file(
            "file:///mod/common/scripted_loc/foo.txt"
        ));
        assert!(is_scripted_loc_file(
            "file:///mod/common/scripted_localisation/foo.txt"
        ));
        assert!(is_scripted_loc_file(
            "file:///MOD/COMMON/SCRIPTED_LOCALIZATION/FOO.TXT"
        ));
        assert!(!is_scripted_loc_file(
            "file:///mod/common/scripted_effects/foo.txt"
        ));
        assert!(!is_scripted_loc_file(
            "file:///mod/common/scripted_loc/foo.yml"
        ));
    }

    #[test]
    fn is_loc_file_requires_a_localisation_directory() {
        assert!(!is_loc_file("file:///repo/.github/workflows/ci.yml"));
        assert!(!is_loc_file("file:///repo/docker-compose.yaml"));
        assert!(!is_loc_file("file:///repo/data/export.csv"));
        assert!(is_loc_file("file:///mod/localization/foo_l_english.yml"));
        assert!(is_loc_file(
            "file:///mod/localisation/replace/foo_l_english.yml"
        ));
        assert!(is_loc_file(
            "file:///home/user/My%20Mod/localisation/foo_l_english.yml"
        ));
        assert!(!is_loc_file("file:///mod/localisation.yml"));
    }

    #[test]
    fn is_loc_file_accepts_the_synced_localisation_directory() {
        assert!(is_loc_file(
            "file:///mod/localisation_synced/foo_l_english.yml"
        ));
        assert!(is_loc_file(
            "file:///mod/localisation_synced/replace/foo_l_english.yml"
        ));
        assert!(is_loc_file(
            "file:///MOD/Localisation_Synced/FOO_l_english.YML"
        ));
    }

    #[test]
    fn is_cwt_file_matches_only_cwt() {
        assert!(is_cwt_file("file:///rules/Config/events.cwt"));
        assert!(is_cwt_file("file:///RULES/FOO.CWT")); // case-insensitive (Windows)
        assert!(!is_cwt_file("file:///mod/common/ideas/foo.txt"));
        assert!(!is_cwt_file("file:///mod/localisation/foo_l_english.yml"));
    }

    #[test]
    fn is_script_file_uses_shared_extension_inventory() {
        for ext in cwtools_file_manager::SCRIPT_EXTENSIONS {
            assert!(is_script_file(&format!("file:///mod/test.{ext}")), "{ext}");
            assert!(
                is_script_file(&format!("file:///mod/test.{}", ext.to_uppercase())),
                "{ext}"
            );
        }
        for uri in [
            "file:///mod/icon.dds",
            "file:///mod/localisation/test.yml",
            "file:///rules/test.cwt",
            "file:///mod/readme.md",
            "file:///mod/.txt",
            "file:///mod/notes.txt/LICENSE",
        ] {
            assert!(!is_script_file(uri), "{uri}");
        }
    }

    #[test]
    fn is_resource_file_is_neither_script_localisation_nor_rules() {
        for uri in [
            "file:///mod/gfx/icon.dds",
            "file:///mod/gfx/ICON.DDS",
            "file:///mod/gfx/icon.png",
            "file:///mod/gfx/models/ship.mesh",
            "file:///mod/sound/boom.wav",
        ] {
            assert!(is_resource_file(uri), "{uri}");
        }
        for uri in [
            "file:///mod/common/ideas/foo.txt",
            "file:///mod/interface/foo.gfx",
            "file:///mod/localisation/foo_l_english.yml",
            "file:///rules/Config/events.cwt",
            "file:///RULES/FOO.CWT",
        ] {
            assert!(!is_resource_file(uri), "{uri}");
        }
    }

    #[test]
    fn is_stray_loc_file_is_a_loc_extension_outside_a_localisation_folder() {
        assert!(is_stray_loc_file("file:///repo/.github/workflows/ci.yml"));
        assert!(is_stray_loc_file("file:///mod/map/definition.csv"));
        assert!(!is_stray_loc_file(
            "file:///mod/localisation/foo_l_english.yml"
        ));
        assert!(!is_stray_loc_file("file:///mod/gfx/icon.dds"));
        assert!(!is_stray_loc_file("file:///mod/common/ideas/foo.txt"));
    }

    #[test]
    fn lsp_pos_to_source_clamps_oversized_character() {
        assert_eq!(
            lsp_pos_to_source(tower_lsp::lsp_types::Position::new(2, u16::MAX as u32 + 1,)),
            (3, u16::MAX)
        );
    }

    #[test]
    fn test_line_value_key() {
        let text = "decision = {\n    has_completed_focus = \n}\n";
        assert_eq!(
            value_key(text, 1, 26, &PositionEncodingKind::UTF16).as_deref(),
            Some("has_completed_focus")
        );
        assert_eq!(value_key(text, 1, 10, &PositionEncodingKind::UTF16), None);
        let text2 = "block = {\n    num > \n}\n";
        assert_eq!(
            value_key(text2, 1, 10, &PositionEncodingKind::UTF16).as_deref(),
            Some("num")
        );
    }

    #[test]
    fn test_line_value_key_handles_comparison_operators_in_value() {
        assert_eq!(
            value_key("has_idea = ==", 0, 12, &PositionEncodingKind::UTF16).as_deref(),
            Some("has_idea"),
            "trailing `==` must still resolve to the key"
        );
        assert_eq!(
            value_key("has_idea = =", 0, 11, &PositionEncodingKind::UTF16).as_deref(),
            Some("has_idea"),
            "trailing `= =` (space, single =) must still resolve to the key"
        );
        assert_eq!(
            value_key("num >= ", 0, 6, &PositionEncodingKind::UTF16).as_deref(),
            Some("num"),
            "comparison `>=` must still resolve to the key"
        );
        assert_eq!(
            value_key("flag != ", 0, 8, &PositionEncodingKind::UTF16).as_deref(),
            Some("flag"),
            "comparison `!=` must still resolve to the key"
        );
        assert_eq!(
            value_key("my_block = {", 0, 12, &PositionEncodingKind::UTF16),
            None,
            "`my_block = {{` is an insert position, not a value position"
        );
    }

    #[test]
    fn test_current_token_range() {
        let line = "\tset_variable = { gdpc_conv }";
        let cur = "\tset_variable = { gdpc_conv".chars().count() as u32;
        let r = current_token_range_in_line(line, 0, cur, &PositionEncodingKind::UTF16);
        assert_eq!(
            r.start.character,
            "\tset_variable = { ".chars().count() as u32
        );
        assert_eq!(r.end.character, cur);

        let line2 = "\tvar = ";
        let cur2 = line2.chars().count() as u32;
        let r2 = current_token_range_in_line(line2, 0, cur2, &PositionEncodingKind::UTF16);
        assert_eq!(r2.start.character, cur2, "no token → empty range at cursor");
        assert_eq!(r2.end.character, cur2);

        let line3 = "value = event_target:foo";
        let cur3 = line3.chars().count() as u32;
        let r3 = current_token_range_in_line(line3, 0, cur3, &PositionEncodingKind::UTF16);
        assert_eq!(
            r3.start.character,
            "value = ".chars().count() as u32,
            "the scope is part of the name"
        );
    }

    #[test]
    fn a_name_takes_in_its_scope_target_dashes_and_slashes() {
        for (prefix, name) in [
            ("set_variable = { gdpc_conv", "gdpc_conv"),
            ("country_event = { id = belarus_LTB.", "belarus_LTB."),
            ("x={y=event_target:home.va", "event_target:home.va"),
            ("recruit_character = GER_hans-pet", "GER_hans-pet"),
            ("texturefile = gfx/flags/a", "gfx/flags/a"),
            ("value = -my_va", "my_va"),
            ("value = opinion@GE", "opinion@GE"),
            ("value = my_array^ROOT.in", "my_array^ROOT.in"),
            ("value = @my_const", "@my_const"),
            ("check_variable = { x > ", ""),
        ] {
            assert_eq!(&prefix[name_start(prefix)..], name, "{prefix}");
        }
    }

    #[test]
    fn only_an_open_quote_puts_spaces_in_a_name() {
        for (prefix, name) in [
            ("texturefile = \"gfx/pictures/die Li", "gfx/pictures/die Li"),
            ("division_template = \" Light Inf", "Light Inf"),
            ("name = \"Light Infantry\" fir", "fir"),
            ("log = \"[ROOT.GetNa", "ROOT.GetNa"),
            ("text = \"", ""),
        ] {
            assert_eq!(&prefix[name_start(prefix)..], name, "{prefix}");
        }
    }

    #[test]
    fn current_token_helpers_use_utf16_columns() {
        let line = "😀 value";
        let cursor = utf16_len(line);
        let range = current_token_range_in_line(
            line,
            0,
            cursor,
            &tower_lsp::lsp_types::PositionEncodingKind::UTF16,
        );
        assert_eq!(range.start.character, 3);
        assert_eq!(range.end.character, 8);
        assert_eq!(
            current_token_text_with_encoding(line, 0, cursor, 3, &PositionEncodingKind::UTF16),
            "value"
        );
        assert_eq!(
            line_prefix_with_encoding(line, 0, 2, &PositionEncodingKind::UTF16),
            "😀"
        );
        assert_eq!(
            lsp_pos_to_source_in_text(
                line,
                tower_lsp::lsp_types::Position::new(0, cursor),
                &tower_lsp::lsp_types::PositionEncodingKind::UTF16,
            ),
            (1, 7)
        );
    }

    #[test]
    fn current_token_helpers_use_utf32_columns() {
        let line = "😀 value";
        let encoding = tower_lsp::lsp_types::PositionEncodingKind::UTF32;
        let cursor = line.chars().count() as u32;
        let range = current_token_range_in_line(line, 0, cursor, &encoding);
        assert_eq!(range.start.character, 2);
        assert_eq!(range.end.character, 7);
        assert_eq!(
            current_token_text_with_encoding(line, 0, cursor, 2, &encoding),
            "value"
        );
        assert_eq!(line_prefix_with_encoding(line, 0, 1, &encoding), "😀");
        assert_eq!(
            lsp_pos_to_source_in_text(
                line,
                tower_lsp::lsp_types::Position::new(0, cursor),
                &encoding,
            ),
            (1, 7)
        );
    }

    #[test]
    fn test_current_token_text() {
        let line = "\tset_variable = { gdpc_conv }";
        let start = "\tset_variable = { ".chars().count() as u32;
        let mid = "\tset_variable = { gdpc".chars().count() as u32;
        assert_eq!(
            current_token_text_with_encoding(line, 0, mid, start, &PositionEncodingKind::UTF16),
            "gdpc"
        );

        let line2 = "\tvar = ";
        let cur2 = line2.chars().count() as u32;
        assert_eq!(
            current_token_text_with_encoding(line2, 0, cur2, cur2, &PositionEncodingKind::UTF16),
            ""
        );
    }

    #[test]
    fn test_loc_ref_at_cursor() {
        let line = "  k:0 \"a $FOO$ b\"";
        let (key, start, end) =
            loc_ref_at_cursor_with_encoding(line, 11, &PositionEncodingKind::UTF16)
                .expect("cursor in $FOO$");
        assert_eq!(key, "FOO");
        assert_eq!((start, end), (9, 14));
        assert!(loc_ref_at_cursor_with_encoding(line, 2, &PositionEncodingKind::UTF16).is_none());
    }

    #[test]
    fn test_loc_ref_at_cursor_uses_negotiated_encoding() {
        let line = "  😀 $FOO$";
        let utf16 = tower_lsp::lsp_types::PositionEncodingKind::UTF16;
        let utf32 = tower_lsp::lsp_types::PositionEncodingKind::UTF32;
        assert_eq!(
            loc_ref_at_cursor_with_encoding(line, 7, &utf16),
            Some(("FOO".to_string(), 5, 10))
        );
        assert_eq!(
            loc_ref_at_cursor_with_encoding(line, 6, &utf32),
            Some(("FOO".to_string(), 4, 9))
        );
    }

    #[test]
    fn test_loc_ref_at_cursor_colour_suffix() {
        let line = "x:0 \"$MY_KEY|Y$\"";
        let (key, _, _) = loc_ref_at_cursor_with_encoding(line, 8, &PositionEncodingKind::UTF16)
            .expect("cursor in ref");
        assert_eq!(key, "MY_KEY", "colour suffix must be stripped from the key");
    }

    #[test]
    fn test_loc_ref_at_cursor_currency_not_a_ref() {
        let line = "x:0 \"costs $5 for $ITEM$\"";
        assert!(
            loc_ref_at_cursor_with_encoding(line, 11, &PositionEncodingKind::UTF16).is_none(),
            "currency $5 must not be a ref"
        );
        let (key, _, _) = loc_ref_at_cursor_with_encoding(line, 20, &PositionEncodingKind::UTF16)
            .expect("cursor in $ITEM$");
        assert_eq!(key, "ITEM");
    }

    #[test]
    fn test_logical_path_from_uri_strips_workspace() {
        let ws = Some(workspace_prefix_of("file:///home/user/mod"));
        let lp = logical_path_from_uri("file:///home/user/mod/events/foo.txt", &ws);
        assert_eq!(lp, "events/foo.txt");
    }

    #[test]
    fn a_folder_sharing_the_workspace_name_as_a_prefix_is_outside_it() {
        let ws = Some(workspace_prefix_of("file:///home/user/mod"));
        let lp = logical_path_from_uri("file:///home/user/mod_extra/events/foo.txt", &ws);
        assert_eq!(lp, "/home/user/mod_extra/events/foo.txt");
    }

    #[test]
    fn test_logical_path_fallback() {
        let lp = logical_path_from_uri("file:///some/path/events/foo.txt", &None);
        assert_eq!(lp, "/some/path/events/foo.txt");
    }

    #[test]
    fn test_uri_to_path_percent_decode() {
        // Paths with spaces must round-trip through percent-encoding. The path must be
        // absolute for the platform, or Url::from_file_path rejects it and the
        // non-encoding fallback kicks in.
        #[cfg(not(windows))]
        let path = std::path::Path::new("/home/user/My Mod/events/foo.txt");
        #[cfg(windows)]
        let path = std::path::Path::new(r"C:\Users\user\My Mod\events\foo.txt");
        let uri = path_to_uri(path);
        assert!(
            uri.contains("%20") || uri.contains("+"),
            "expected encoded space in URI, got: {}",
            uri
        );
        let decoded = uri_to_path_str(&uri);
        assert_eq!(
            decoded,
            path.to_str().unwrap(),
            "round-trip failed: {}",
            decoded
        );
    }

    #[test]
    fn test_logical_path_from_uri_percent_decode() {
        let ws = Some(workspace_prefix_of("file:///home/user/My%20Mod"));
        let lp = logical_path_from_uri("file:///home/user/My%20Mod/events/foo.txt", &ws);
        assert_eq!(lp, "events/foo.txt", "got: {}", lp);
    }

    // ── canonical_uri (#319) ──────────────────────────────────────────────

    /// A client's spelling of a file, and the path it names: on Windows what VS Code sends
    /// (lower-case drive, encoded colon), elsewhere an encoded path byte. Expectations use
    /// [`path_to_uri`] rather than a literal, since only the fold onto one key is the contract.
    #[cfg(windows)]
    const CLIENT_URI: &str = "file:///d%3A/a/b.txt";
    #[cfg(not(windows))]
    const CLIENT_URI: &str = "file:///a/%62.txt";

    fn client_uri_canonical() -> String {
        #[cfg(windows)]
        let path = std::path::Path::new(r"d:\a\b.txt");
        #[cfg(not(windows))]
        let path = std::path::Path::new("/a/b.txt");
        path_to_uri(path)
    }

    #[test]
    fn canonical_uri_folds_a_client_spelling_onto_path_to_uri() {
        assert_eq!(
            canonical_uri(CLIENT_URI),
            client_uri_canonical(),
            "the client's spelling must fold onto the path_to_uri spelling"
        );
    }

    #[test]
    fn canonical_uri_is_idempotent_and_matches_path_to_uri() {
        #[cfg(not(windows))]
        let path = std::path::Path::new("/home/user/My Mod/events/foo.txt");
        #[cfg(windows)]
        let path = std::path::Path::new(r"d:\Users\user\My Mod\events\foo.txt");
        let canonical = path_to_uri(path);
        assert_eq!(canonical_uri(&canonical), canonical);
        assert!(canonical.contains("%20"), "got: {canonical}");
    }

    #[test]
    fn canonical_uri_passes_through_what_it_cannot_convert() {
        assert_eq!(canonical_uri("not a uri"), "not a uri");
        assert_eq!(
            canonical_uri("untitled:Untitled-1"),
            "untitled:Untitled-1",
            "untitled buffers have no path and must survive unchanged"
        );
    }

    /// Percent-encoding of an ordinary path byte folds on every platform, which
    /// needs a drive on Windows, where a drive-less one names no path at all.
    #[test]
    fn canonical_uri_decodes_an_encoded_path_letter() {
        #[cfg(windows)]
        let (encoded, decoded) = (
            "file:///d:/a/%64up.txt",
            path_to_uri(std::path::Path::new(r"d:\a\dup.txt")),
        );
        #[cfg(not(windows))]
        let (encoded, decoded) = (
            "file:///a/%64up.txt",
            path_to_uri(std::path::Path::new("/a/dup.txt")),
        );
        assert_eq!(canonical_uri(encoded), decoded);
    }

    /// The fold the double-index bug needed: every way a client can spell the Windows drive
    /// is one key. Which case survives is the round trip's call (today, upper), so assert
    /// they agree rather than naming a winner.
    #[cfg(windows)]
    #[test]
    fn canonical_uri_folds_every_drive_letter_spelling_onto_one_key() {
        let canonical = canonical_uri("file:///d%3A/a/b.txt");
        for spelling in [
            "file:///D%3A/a/b.txt",
            "file:///d:/a/b.txt",
            "file:///D:/a/b.txt",
        ] {
            assert_eq!(
                canonical_uri(spelling),
                canonical,
                "{spelling} must share one index key with file:///d%3A/a/b.txt"
            );
        }
        assert_eq!(canonical_uri(&canonical), canonical);
    }

    #[test]
    fn canonicalize_url_rewrites_in_place() {
        let expected = client_uri_canonical();
        let mut url: Url = CLIENT_URI.parse().unwrap();
        canonicalize_url(&mut url);
        assert_eq!(url.as_str(), expected);
        canonicalize_url(&mut url);
        assert_eq!(url.as_str(), expected);
    }

    #[test]
    fn canonicalize_uri_string_rewrites_in_place() {
        let mut uri = CLIENT_URI.to_string();
        canonicalize_uri_string(&mut uri);
        assert_eq!(uri, client_uri_canonical());
    }

    /// The workspace folder URI has to be folded at the same boundary the documents are:
    /// [`logical_path_from_uri`] strips `workspace_prefix` with a plain compare, and only the
    /// Windows drive-letter case can make it miss.
    #[test]
    fn workspace_prefix_of_a_canonical_folder_uri_strips_a_canonical_document() {
        #[cfg(windows)]
        let (client_folder, doc) = (
            "file:///d%3A/mod",
            path_to_uri(std::path::Path::new(r"d:\mod\events\foo.txt")),
        );
        #[cfg(not(windows))]
        let (client_folder, doc) = (
            "file:///home/user/%6Dod",
            path_to_uri(std::path::Path::new("/home/user/mod/events/foo.txt")),
        );
        let prefix = Some(workspace_prefix_of(&canonical_uri(client_folder)));
        assert_eq!(logical_path_from_uri(&doc, &prefix), "events/foo.txt");
    }

    /// On Windows the prefix and the document URI can disagree on the drive-letter case, and
    /// `strip_prefix` is a byte compare. A miss leaves every logical path absolute, so no open
    /// document resolves a type or a rule.
    #[cfg(windows)]
    #[test]
    fn a_canonical_folder_prefix_strips_a_document_whatever_case_the_client_used() {
        for folder in ["file:///d%3A/mod", "file:///D%3A/mod", "file:///D:/mod"] {
            let prefix = Some(workspace_prefix_of(&canonical_uri(folder)));
            for doc in [
                "file:///d%3A/mod/events/foo.txt",
                "file:///D:/mod/events/foo.txt",
            ] {
                assert_eq!(
                    logical_path_from_uri(&canonical_uri(doc), &prefix),
                    "events/foo.txt",
                    "folder {folder} vs document {doc}"
                );
            }
        }
    }

    // ── strip_loc_comment (#50) ───────────────────────────────────────────

    #[test]
    fn strip_loc_comment_removes_inline_comment_after_quoted_value() {
        assert_eq!(strip_loc_comment(r#""value" # comment"#), r#""value" "#);
    }

    #[test]
    fn strip_loc_comment_preserves_quoted_value_without_comment() {
        assert_eq!(strip_loc_comment(r#""value""#), r#""value""#);
    }

    #[test]
    fn strip_loc_comment_keeps_hash_inside_quotes_as_data() {
        assert_eq!(
            strip_loc_comment(r#""value # not a comment""#),
            r#""value # not a comment""#
        );
    }

    #[test]
    fn strip_loc_comment_strips_first_hash_when_no_quotes() {
        assert_eq!(strip_loc_comment("value # comment"), "value ");
    }

    #[test]
    fn strip_loc_comment_preserves_unquoted_value_without_hash() {
        assert_eq!(strip_loc_comment("value"), "value");
    }

    #[test]
    fn strip_loc_comment_handles_empty_quoted_value_with_comment() {
        assert_eq!(strip_loc_comment(r#""" # comment"#), r#""" "#);
    }

    #[test]
    fn strip_loc_comment_strips_only_first_hash_after_closing_quote() {
        assert_eq!(
            strip_loc_comment(r#""value" # comment # more"#),
            r#""value" "#
        );
    }

    #[test]
    fn strip_loc_comment_handles_empty_string() {
        assert_eq!(strip_loc_comment(""), "");
    }

    #[test]
    fn strip_loc_comment_handles_only_comment() {
        assert_eq!(strip_loc_comment("# just a comment"), "");
    }

    // ── loc_display_text (#50) ────────────────────────────────────────────

    #[test]
    fn loc_display_text_quoted_value_strips_outer_quotes() {
        assert_eq!(loc_display_text(r#""value""#), "value");
    }

    #[test]
    fn loc_display_text_drops_trailing_comment() {
        assert_eq!(loc_display_text(r#""value" # comment"#), "value");
    }

    #[test]
    fn loc_display_text_keeps_hash_inside_quotes() {
        assert_eq!(loc_display_text(r#""value # data""#), "value # data");
    }

    #[test]
    fn loc_display_text_keeps_inner_hash_and_drops_trailing_comment() {
        assert_eq!(
            loc_display_text(r#""value # data" # comment"#),
            "value # data"
        );
    }

    #[test]
    fn loc_display_text_unquoted_value_drops_comment() {
        assert_eq!(loc_display_text("value # comment"), "value");
    }

    #[test]
    fn loc_display_text_unquoted_value_without_comment() {
        assert_eq!(loc_display_text("value"), "value");
    }

    #[test]
    fn loc_display_text_empty_quoted_value() {
        assert_eq!(loc_display_text(r#""""#), "");
    }

    #[test]
    fn loc_display_text_empty_quoted_value_with_comment() {
        assert_eq!(loc_display_text(r#""" # comment"#), "");
    }
}

/// The completion path finds its cursor line once, through the open document's `LineIndex`
/// when it has one. These tests hold that to the helpers it replaced, which walked
/// `text.lines()` once each.
#[cfg(test)]
pub(crate) mod cursor_line_parity {
    use tower_lsp::lsp_types::Position;

    use super::*;

    /// The helpers as they were before the line was resolved once: verbatim bodies, with the
    /// byte-index helpers copied too, so nothing here can be satisfied by the code under test.
    /// Only where a name starts on that line comes from [`name_start`], which has its own tests.
    /// The completion request tests take their expected values from here.
    pub(crate) mod oracle {
        use tower_lsp::lsp_types::{Position, PositionEncodingKind, Range};

        fn utf16_byte_index(text: &str, column: u32) -> usize {
            let mut utf16 = 0_u32;
            for (byte, ch) in text.char_indices() {
                let next = utf16 + ch.len_utf16() as u32;
                if next > column {
                    return byte;
                }
                utf16 = next;
            }
            text.len()
        }

        fn utf32_byte_index(text: &str, column: u32) -> usize {
            text.char_indices()
                .nth(column as usize)
                .map_or(text.len(), |(byte, _)| byte)
        }

        fn position_byte_index(text: &str, column: u32, encoding: &PositionEncodingKind) -> usize {
            if encoding == &PositionEncodingKind::UTF32 {
                utf32_byte_index(text, column)
            } else {
                utf16_byte_index(text, column)
            }
        }

        fn encoded_position_len(text: &str, encoding: &PositionEncodingKind) -> u32 {
            if encoding == &PositionEncodingKind::UTF32 {
                text.chars().count() as u32
            } else {
                text.encode_utf16().count() as u32
            }
        }

        pub(crate) fn line_prefix<'a>(
            text: &'a str,
            line0: u32,
            char0: u32,
            encoding: &PositionEncodingKind,
        ) -> &'a str {
            let line = text.lines().nth(line0 as usize).unwrap_or("");
            let byte = position_byte_index(line, char0, encoding);
            &line[..byte]
        }

        pub(crate) fn lsp_pos_to_source(
            text: &str,
            pos: Position,
            encoding: &PositionEncodingKind,
        ) -> (u32, u16) {
            let column = line_prefix(text, pos.line, pos.character, encoding)
                .chars()
                .count();
            (pos.line + 1, column.min(u16::MAX as usize) as u16)
        }

        pub(crate) fn value_key(
            text: &str,
            line0: u32,
            char0: u32,
            encoding: &PositionEncodingKind,
        ) -> Option<String> {
            text.lines().nth(line0 as usize)?;
            let upto = line_prefix(text, line0, char0, encoding);
            let trimmed = upto.trim_end();
            if !trimmed.ends_with(['=', '<', '>', '!', '?']) {
                return None;
            }
            let op_pos = trimmed.find(['=', '<', '>', '!', '?'])?;
            let key_part = &trimmed[..op_pos];
            let key = key_part
                .rsplit(|c: char| c.is_whitespace() || c == '{')
                .find(|s| !s.is_empty())?;
            if key.is_empty() || key.contains('}') || key.contains('"') {
                return None;
            }
            Some(key.to_string())
        }

        pub(crate) fn token_range(
            text: &str,
            line0: u32,
            char0: u32,
            encoding: &PositionEncodingKind,
        ) -> Range {
            let prefix = line_prefix(text, line0, char0, encoding);
            let start_byte = super::super::name_start(prefix);
            Range {
                start: Position {
                    line: line0,
                    character: encoded_position_len(&prefix[..start_byte], encoding),
                },
                end: Position {
                    line: line0,
                    character: encoded_position_len(prefix, encoding),
                },
            }
        }

        pub(crate) fn token_text(
            text: &str,
            line0: u32,
            char0: u32,
            start_char: u32,
            encoding: &PositionEncodingKind,
        ) -> String {
            let line = text.lines().nth(line0 as usize).unwrap_or("");
            let index = |column| position_byte_index(line, column, encoding);
            let start = index(start_char);
            let end = index(char0);
            line.get(start..end).unwrap_or("").to_string()
        }
    }

    /// Every helper, over every position of `text` from column 0 to past the end of each line
    /// and from line 0 to past the last, in both encodings, once through the `LineIndex` and
    /// once through the text walk. `all_starts` also sweeps the token start over every column
    /// instead of the four that completion passes or could pass.
    fn assert_parity(text: &str, all_starts: bool) {
        let index = LineIndex::new(text);
        let widest = text.lines().map(utf16_len).max().unwrap_or(0);
        let line_count = text.lines().count() as u32;
        for encoding in [PositionEncodingKind::UTF16, PositionEncodingKind::UTF32] {
            for line0 in 0..line_count + 2 {
                let want_line = text.lines().nth(line0 as usize).unwrap_or("");
                let lines = [
                    ("indexed", line_at(text, Some(&index), line0)),
                    ("walked", line_at(text, None, line0)),
                ];
                for (how, line) in lines {
                    assert_eq!(line, want_line, "{how} {text:?} line {line0}");
                }
                for char0 in 0..widest + 3 {
                    let pos = Position::new(line0, char0);
                    let at = format!("{text:?} {encoding:?} line {line0} col {char0}");
                    let want_source = oracle::lsp_pos_to_source(text, pos, &encoding);
                    let want_range = oracle::token_range(text, line0, char0, &encoding);
                    let want_key = oracle::value_key(text, line0, char0, &encoding);
                    let want_prefix = oracle::line_prefix(text, line0, char0, &encoding);
                    let starts: Vec<u32> = if all_starts {
                        (0..widest + 3).collect()
                    } else {
                        vec![0, want_range.start.character, char0, char0 + 1]
                    };
                    for (how, line) in lines {
                        assert_eq!(
                            lsp_pos_to_source_in_line(line, pos, &encoding),
                            want_source,
                            "source {how} {at}"
                        );
                        assert_eq!(
                            current_token_range_in_line(line, line0, char0, &encoding),
                            want_range,
                            "range {how} {at}"
                        );
                        assert_eq!(
                            value_key_in_line(line, char0, &encoding),
                            want_key,
                            "value key {how} {at}"
                        );
                        assert_eq!(
                            prefix_in_line(line, char0, &encoding),
                            want_prefix,
                            "prefix {how} {at}"
                        );
                        for &start in &starts {
                            assert_eq!(
                                current_token_text_in_line(line, char0, start, &encoding),
                                oracle::token_text(text, line0, char0, start, &encoding),
                                "token {how} {at} start {start}"
                            );
                        }
                    }
                    assert_eq!(
                        lsp_pos_to_source_in_text(text, pos, &encoding),
                        want_source,
                        "source wrapper {at}"
                    );
                    assert_eq!(
                        line_prefix_with_encoding(text, line0, char0, &encoding),
                        want_prefix,
                        "prefix wrapper {at}"
                    );
                    for &start in &starts {
                        assert_eq!(
                            current_token_text_with_encoding(text, line0, char0, start, &encoding),
                            oracle::token_text(text, line0, char0, start, &encoding),
                            "token wrapper {at} start {start}"
                        );
                    }
                }
            }
        }
    }

    /// Every string over `alphabet` up to `max_len` characters, the empty one included.
    fn strings_up_to(alphabet: &[char], max_len: usize) -> Vec<String> {
        let mut all = vec![String::new()];
        let mut layer = all.clone();
        for _ in 0..max_len {
            layer = layer
                .iter()
                .flat_map(|text| alphabet.iter().map(move |ch| format!("{text}{ch}")))
                .collect();
            all.extend(layer.iter().cloned());
        }
        all
    }

    #[test]
    fn hand_picked_texts_agree_with_the_walking_oracle() {
        for text in [
            "",
            "single line, no newline",
            "lf\nlines\nhere",
            "crlf\r\nlines\r\nhere",
            "mixed\nlf\r\ncrlf\nend",
            "trailing newline\n",
            "trailing crlf\r\n",
            "final line ends in a lone cr\r",
            "a\nfinal line ends in a lone cr\r",
            "key =\r",
            "lone cr\rmid line\rhere",
            "double cr\r\r\nline",
            "\r\r\n",
            "\n\n\n",
            "\r\n\r\n",
            "blank\n\nlines\n\n\nafter",
            "😀 value = ",
            "\t😀😀 key = 😀x",
            "k = \"😀\" other = ",
            "e\u{301}x = y\r\nz\u{301} = ",
            "has_idea = ",
            "num >= ",
            "flag != ",
            "maybe ? ",
            "x <",
            "a_1 = {",
            "foo{bar = ",
            "{k = ",
            "k = }",
            "\"quoted key\" = ",
            "if = {\r\n\tlimit = {\r\n\t\thas_idea = \r\n\t}\r\n}",
            "a = b\r\n\r\n\r\n   \t \r\nlast_token_ab",
        ] {
            assert_parity(text, true);
        }
    }

    #[test]
    fn every_short_text_over_the_line_break_alphabet_agrees_with_the_walking_oracle() {
        for text in strings_up_to(&['a', '_', '=', '{', ' ', '\r', '\n', '😀'], 4) {
            assert_parity(&text, false);
        }
    }

    #[test]
    fn every_short_text_over_the_operator_alphabet_agrees_with_the_walking_oracle() {
        for text in strings_up_to(&['a', '<', '>', '!', '?', '}', '"', ' ', '\n'], 4) {
            assert_parity(&text, false);
        }
    }

    #[test]
    fn pseudo_random_texts_agree_with_the_walking_oracle() {
        const ALPHABET: [char; 18] = [
            'a', 'Z', '_', '7', '=', '<', '>', '!', '?', '{', '}', ' ', '\t', '\r', '\n', '😀',
            'é', '\u{301}',
        ];
        // A fixed LCG: no dependency, and a failure reproduces.
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize
        };
        for _ in 0..1_500 {
            let len = next() % 31;
            let text: String = (0..len)
                .map(|_| ALPHABET[next() % ALPHABET.len()])
                .collect();
            assert_parity(&text, false);
        }
    }

    #[test]
    fn the_last_line_of_a_long_crlf_document_resolves_without_walking() {
        let text = format!("{}last = {{ fi", "idea = { field_0 = a }\r\n".repeat(5_000));
        let index = LineIndex::new(&text);
        let line0 = 5_000;
        assert_eq!(line_at(&text, Some(&index), line0), "last = { fi");
        assert_eq!(line_at(&text, None, line0), "last = { fi");
        assert_eq!(line_at(&text, Some(&index), line0 + 1), "");
        assert_eq!(line_at(&text, Some(&index), 0), "idea = { field_0 = a }");
    }
}
