use crate::commands::{Lang, LocElements, LocEntry, LocFile, LocParseError, key_to_language};
use crate::loc_string::{LocElement, parse_loc_elements};
use crate::shared_text::SharedText;
use std::num::NonZeroU32;
use std::sync::Arc;

pub const MAX_LOC_VALUE_BYTES: usize = 64 * 1024;

// ---- UTF-8 BOM check -------------------------------------------------------

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Diagnostic produced when a `.yml` loc file is missing the UTF-8 BOM.
#[derive(Debug, Clone, PartialEq)]
pub struct MissingBomDiagnostic {
    pub file: String,
}

/// Check whether `bytes` starts with the UTF-8 BOM (0xEF 0xBB 0xBF).
/// Returns `Ok(())` when the BOM is present, `Err(MissingBomDiagnostic)`
pub fn check_utf8_bom(bytes: &[u8], file: &str) -> Result<(), MissingBomDiagnostic> {
    if bytes.len() >= 3 && bytes[..3] == UTF8_BOM {
        Ok(())
    } else {
        Err(MissingBomDiagnostic {
            file: file.to_string(),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum LangHeaderDiagnostic {
    MissingLocFileLangHeader {
        file: String,
    },
    MissingLocFileLang {
        file: String,
    },
    LocFileLangMismatch {
        file: String,
        filename_lang: Lang,
        header_lang: Lang,
    },
}

pub fn lang_from_filename(stem: &str) -> Option<Lang> {
    let lower = stem.to_ascii_lowercase();
    if lower.contains("l_english") {
        Some(Lang::English)
    } else if lower.contains("l_french") {
        Some(Lang::French)
    } else if lower.contains("l_german") {
        Some(Lang::German)
    } else if lower.contains("l_spanish") {
        Some(Lang::Spanish)
    } else if lower.contains("l_russian") {
        Some(Lang::Russian)
    } else if lower.contains("l_polish") {
        Some(Lang::Polish)
    } else if lower.contains("l_braz_por") {
        Some(Lang::BrazPor)
    } else if lower.contains("l_simp_chinese") {
        Some(Lang::SimpChinese)
    } else if lower.contains("l_japanese") {
        Some(Lang::Japanese)
    } else if lower.contains("l_korean") {
        Some(Lang::Korean)
    } else if lower.contains("l_turkish") {
        Some(Lang::Turkish)
    } else if lower.contains("l_default") {
        Some(Lang::Default)
    } else {
        None
    }
}

pub fn check_loc_file_lang(file: &str, header_key: &str) -> Option<LangHeaderDiagnostic> {
    let stem = std::path::Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file);

    if stem.eq_ignore_ascii_case("languages") {
        return None;
    }

    let header_lang = key_to_language(header_key);

    // `l_default` in the header is always OK (mirrors F# `STLLang.Default` branch).
    if header_key.eq_ignore_ascii_case("l_default") {
        return None;
    }

    let header_lang = match header_lang {
        Some(l) => l,
        None => {
            return Some(LangHeaderDiagnostic::MissingLocFileLangHeader {
                file: file.to_string(),
            });
        }
    };

    let filename_lang = match lang_from_filename(stem) {
        Some(l) => l,
        None => {
            return Some(LangHeaderDiagnostic::MissingLocFileLang {
                file: file.to_string(),
            });
        }
    };

    if filename_lang != header_lang {
        return Some(LangHeaderDiagnostic::LocFileLangMismatch {
            file: file.to_string(),
            filename_lang,
            header_lang,
        });
    }

    None
}

/// Per-entry lenient failures are `LocParseError` on the file instead.
#[derive(Debug, Clone, PartialEq)]
pub enum LocFileParseError {
    EmptyFile,
    MissingColon { header: String },
}

impl std::fmt::Display for LocFileParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyFile => f.write_str("empty file after stripping comments"),
            Self::MissingColon { header } => {
                write!(f, "missing ':' in language header: {header:?}")
            }
        }
    }
}

impl std::error::Error for LocFileParseError {}

pub fn parse_loc_text(text: &str, name: &str) -> Result<LocFile, LocFileParseError> {
    parse_shared_loc_text(&SharedText::from(text), name)
}

pub(crate) fn parse_shared_loc_text(
    shared: &SharedText,
    name: &str,
) -> Result<LocFile, LocFileParseError> {
    // Strip leading UTF-8 BOM(s). Loc files are required to be UTF-8-with-BOM
    // (see CW254) and the disk reader keeps the BOM in the string, so without
    // Some real files in the wild carry a doubled BOM (`\u{FEFF}\u{FEFF}`);
    // F# tolerates it via a substring match, so strip every leading BOM.
    let text = shared.trim_start_matches('\u{feff}');
    let mut lines = text.lines().enumerate();

    let header_line = loop {
        match lines.next() {
            Some((_, line)) => {
                let trimmed = line.trim_start();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                break line;
            }
            None => return Err(LocFileParseError::EmptyFile),
        }
    };

    let header = header_line;
    let colon = header
        .find(':')
        .ok_or_else(|| LocFileParseError::MissingColon {
            header: header.to_string(),
        })?;
    let language_key = header[..colon].trim();
    let lang = key_to_language(language_key);

    let mut entries = Vec::new();
    let mut parse_errors: Vec<LocParseError> = Vec::new();

    for (i, line) in lines {
        match parse_entry(line, i, shared) {
            Ok(Some(entry)) => entries.push(entry),
            Ok(None) => continue, // blank / comment line
            Err(pe) => parse_errors.push(pe),
        }
    }
    entries.shrink_to_fit();

    Ok(LocFile {
        path: name.to_string(),
        language_prefix: language_key.to_string(),
        lang,
        csv_dialect: None,
        entries,
        parse_errors,
        encoding: None,
    })
}

/// Parse one entry `line` of `text` into a `LocEntry`; `line_idx` is the 0-based stream
/// index. Returns `Ok(None)` for a blank or comment line, and `Err` for a malformed line
/// (no `:`), which the caller records as CW001 and keeps recovering (lenient parser).
fn parse_entry(
    line: &str,
    line_idx: usize,
    text: &SharedText,
) -> Result<Option<LocEntry>, LocParseError> {
    let trimmed = line.trim_start();

    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Ok(None);
    }

    let Some(colon_pos) = trimmed.find(':') else {
        // Malformed line: no colon separator. Record a CW001 parse error and
        // continue recovering (lenient parser; mirrors F# `Failure` path).
        return Err(LocParseError {
            line: line_idx + 1,
            message: format!("unexpected content (no ':' separator): {:?}", trimmed),
        });
    };
    let key = trimmed[..colon_pos].trim_end();

    // The digits are a version number that nothing here needs.
    let remainder = trimmed[colon_pos + 1..].trim_start_matches(|c: char| c.is_ascii_digit());

    // Strip one leading space (the convention after `:`) but keep everything else,
    // including `#` comments, because in F# `#` is a valid `isLocValueChar`.
    let desc = remainder.strip_prefix(' ').unwrap_or(remainder);

    let leading_ws = line.len() - trimmed.len();
    let desc_column = leading_ws + (trimmed.len() - desc.len());

    let invalid_char_column = find_invalid_loc_char(desc).and_then(|byte_off| {
        let column = desc_column + desc[..byte_off].chars().count() + 1;
        NonZeroU32::new(column as u32)
    });

    let elements = if desc.len() > MAX_LOC_VALUE_BYTES {
        tracing::warn!(
            key,
            bytes = desc.len(),
            cap = MAX_LOC_VALUE_BYTES,
            "localisation value past the length cap; its refs and commands are not read"
        );
        None
    } else {
        elements_of(value_without_trailing_comment(desc))
    };

    Ok(Some(LocEntry {
        key: text.slice(key),
        desc: text.slice(desc),
        line: line_idx as u32 + 1,
        desc_column: desc_column as u32,
        invalid_char_column,
        elements,
    }))
}

fn elements_of(value: &str) -> Option<Arc<LocElements>> {
    let mut refs = Vec::new();
    let mut commands = Vec::new();
    let mut jomini_commands = Vec::new();
    for element in parse_loc_elements(value) {
        match element {
            LocElement::Ref(name) => refs.push(name.to_string()),
            LocElement::Command(name) => commands.push(name.to_string()),
            LocElement::JominiCommand(chain) => jomini_commands.push(chain),
            LocElement::Chars(_) => {}
        }
    }
    LocElements::new(refs, commands, jomini_commands)
}

/// Match the existing last-quote convention for embedded quotes. An unclosed
/// quoted value is left intact so a hash inside it is not mistaken for a comment.
fn value_without_trailing_comment(desc: &str) -> &str {
    let search = if desc.trim_start().starts_with('"') {
        let mut escaped = false;
        let mut quotes = 0;
        let mut last_quote = 0;
        // `"` and `\` are ASCII, so a byte walk sees the same positions as a char walk.
        for (pos, byte) in desc.bytes().enumerate() {
            if byte == b'"' && !escaped {
                quotes += 1;
                last_quote = pos;
            }
            escaped = byte == b'\\' && !escaped;
        }
        if quotes < 2 {
            return desc;
        }
        last_quote + 1
    } else {
        0
    };
    desc[search..]
        .find('#')
        .map_or(desc, |offset| &desc[..search + offset])
}

/// Whether `c` may appear in a localization value.
pub fn is_loc_value_char(c: char) -> bool {
    if c.is_ascii() {
        return matches!(c, ' '..='~');
    }
    let u = c as u32;
    let first_not_below = NON_ASCII_VALUE_RANGES.partition_point(|&(_, last)| last < u);
    NON_ASCII_VALUE_RANGES
        .get(first_not_below)
        .is_some_and(|&(first, _)| first <= u)
}

/// Inclusive ranges of the non-ASCII code points a value may hold. Sorted and
/// disjoint, with touching blocks merged into one row, as the search needs.
const NON_ASCII_VALUE_RANGES: &[(u32, u32)] = &[
    (0x00A0, 0x052F), // Latin, IPA, combining marks, Greek, Cyrillic
    (0x0531, 0x058F), // Armenian
    (0x0600, 0x06FF), // Arabic
    (0x0750, 0x077F), // Arabic Supplement
    (0x0900, 0x097F), // Devanagari
    (0x1100, 0x137F), // Hangul Jamo, Ethiopic
    (0x1E00, 0x1EFF), // Latin Extended Additional
    (0x2010, 0x2044), // dashes, quotes, general punctuation
    (0x20A0, 0x20CF), // currency symbols
    (0x2100, 0x21FF), // letterlike symbols, number forms, arrows
    (0x2460, 0x24FF), // enclosed alphanumerics
    (0x2D30, 0x2D7F), // Tifinagh
    (0x3000, 0x30FF), // CJK punctuation, Hiragana, Katakana
    (0x3130, 0x318F), // Hangul Compatibility Jamo
    (0x3400, 0x4DBF), // CJK Extension A
    (0x4E00, 0x9FFF), // CJK Unified Ideographs
    (0xAC00, 0xD7A3), // Hangul Syllables
    (0xFB50, 0xFDFF), // Arabic Presentation Forms-A
    (0xFE30, 0xFE4F), // CJK Compatibility Forms
    (0xFE70, 0xFFEF), // Arabic Presentation Forms-B, halfwidth and fullwidth forms
];

pub fn find_invalid_loc_char(desc: &str) -> Option<usize> {
    let mut rest = desc;
    loop {
        // A run of ASCII bytes is whole chars, so this split is on a char boundary.
        rest = &rest[printable_ascii_len(rest.as_bytes())..];
        let mut chars = rest.chars();
        let c = chars.next()?;
        if !is_loc_value_char(c) {
            return Some(desc.len() - rest.len());
        }
        rest = chars.as_str();
    }
}

/// Length of the leading run of printable ASCII (0x20 to 0x7E) in `bytes`.
fn printable_ascii_len(bytes: &[u8]) -> usize {
    // Skip the word test at a non-ASCII char, where runs between chars are short.
    if !bytes.first().is_some_and(|&b| is_printable_ascii(b)) {
        return 0;
    }
    let (words, _) = bytes.as_chunks::<8>();
    let skipped = words
        .iter()
        .take_while(|&&word| is_printable_ascii_word(u64::from_le_bytes(word)))
        .count()
        * 8;
    let tail = bytes[skipped..]
        .iter()
        .take_while(|&&b| is_printable_ascii(b))
        .count();
    skipped + tail
}

fn is_printable_ascii(b: u8) -> bool {
    matches!(b, 0x20..=0x7E)
}

/// Whether all eight bytes of `word` are printable ASCII, tested a lane at a time.
fn is_printable_ascii_word(word: u64) -> bool {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let low = word & !HIGH;
    // The high bit of a lane is set when its low seven bits are below 0x20 or equal 0x7F.
    // Neither sum can carry out of a lane.
    let below_space = !(low + 0x6060_6060_6060_6060);
    let del = low + 0x0101_0101_0101_0101;
    (word | below_space | del) & HIGH == 0
}

/* ======================================================================== */
/* Tests                                                                   */
/* ======================================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::Lang;

    // The pre-optimization implementations, kept as oracles for the fast paths.

    fn reference_is_loc_value_char(c: char) -> bool {
        let u = c as u32;
        c.is_ascii_alphabetic()
            || (0x0020..=0x007E).contains(&u)
            || (0x00A0..=0x024F).contains(&u)
            || (0x0400..=0x052F).contains(&u)
            || (0x1E00..=0x1EFF).contains(&u)
            || (0x2010..=0x2044).contains(&u)
            || (0x2460..=0x24FF).contains(&u)
            || (0x4E00..=0x9FFF).contains(&u)
            || (0x3000..=0x30FF).contains(&u)
            || (0x3400..=0x4DBF).contains(&u)
            || (0xFE30..=0xFE4F).contains(&u)
            || (0xFF00..=0xFFEF).contains(&u)
            || (0x1100..=0x11FF).contains(&u)
            || (0x3130..=0x318F).contains(&u)
            || (0xAC00..=0xD7A3).contains(&u)
            || (0x0600..=0x06FF).contains(&u)
            || (0x0750..=0x077F).contains(&u)
            || (0xFB50..=0xFDFF).contains(&u)
            || (0xFE70..=0xFEFF).contains(&u)
            || (0x0250..=0x02FF).contains(&u)
            || (0x0300..=0x036F).contains(&u)
            || (0x0370..=0x03FF).contains(&u)
            || (0x0531..=0x058F).contains(&u)
            || (0x0900..=0x097F).contains(&u)
            || (0x1200..=0x137F).contains(&u)
            || (0x20A0..=0x20CF).contains(&u)
            || (0x2100..=0x218F).contains(&u)
            || (0x2190..=0x21FF).contains(&u)
            || (0x2D30..=0x2D7F).contains(&u)
    }

    fn reference_find_invalid_loc_char(desc: &str) -> Option<usize> {
        desc.char_indices()
            .find(|&(_, c)| !reference_is_loc_value_char(c))
            .map(|(offset, _)| offset)
    }

    fn reference_value_without_trailing_comment(desc: &str) -> &str {
        let search = if desc.trim_start().starts_with('"') {
            let mut escaped = false;
            let mut quotes = 0;
            let mut last_quote = 0;
            for (pos, ch) in desc.char_indices() {
                if ch == '"' && !escaped {
                    quotes += 1;
                    last_quote = pos;
                }
                escaped = ch == '\\' && !escaped;
            }
            if quotes < 2 {
                return desc;
            }
            last_quote + 1
        } else {
            0
        };
        desc[search..]
            .find('#')
            .map_or(desc, |offset| &desc[..search + offset])
    }

    #[test]
    fn is_loc_value_char_matches_the_original_ranges_for_every_char() {
        for c in '\0'..=char::MAX {
            assert_eq!(
                is_loc_value_char(c),
                reference_is_loc_value_char(c),
                "char U+{:04X}",
                c as u32
            );
        }
    }

    #[test]
    fn find_invalid_loc_char_matches_the_reference_around_chunk_boundaries() {
        // Each filler is cycled char by char, so prefixes put the probe at every char
        // position across several chunk widths in ASCII, Cyrillic, CJK, Hangul and a mix.
        let fillers = ["a", "ж", "日", "한", "ab ж日한é"];
        let probes = [
            '\t',
            '\0',
            '\u{1F}',
            '\u{7F}',
            '\u{80}',
            '\u{9F}',
            '\u{530}',
            '\u{200B}',
            '\u{FE0F}',
            '\u{FFFD}',
            '\u{1F600}',
            '\u{A0}',
            '\u{FEFF}',
            '~',
            ' ',
        ];
        for filler in fillers {
            for before_len in 0..=40 {
                let before: String = filler.chars().cycle().take(before_len).collect();
                for probe in probes {
                    for after_len in [0, 9] {
                        let after: String = filler.chars().cycle().take(after_len).collect();
                        // The second invalid char checks that the first one wins.
                        for tail in ["", "\u{200B}"] {
                            let text = format!("{before}{probe}{after}{tail}");
                            assert_eq!(
                                find_invalid_loc_char(&text),
                                reference_find_invalid_loc_char(&text),
                                "{text:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn printable_ascii_len_stops_at_every_byte_in_every_lane() {
        // The fill bytes sit at both ends of the printable range.
        for &fill in b" a~" {
            for len in [0, 1, 7, 8, 9, 16, 17, 24] {
                for lane in 0..len {
                    for byte in 0..=u8::MAX {
                        let mut bytes = vec![fill; len];
                        bytes[lane] = byte;
                        let expected = if matches!(byte, 0x20..=0x7E) {
                            len
                        } else {
                            lane
                        };
                        assert_eq!(printable_ascii_len(&bytes), expected, "{bytes:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn value_without_trailing_comment_matches_the_reference_for_short_strings() {
        // Every string up to six chars over quotes, escapes, hashes, spaces, and one-,
        // two- and three-byte chars (including U+3000, which `trim_start` strips).
        let alphabet = ['"', '\\', '#', 'a', ' ', 'é', '中', '\u{3000}'];
        let check = |layer: &[String]| {
            for desc in layer {
                assert_eq!(
                    value_without_trailing_comment(desc),
                    reference_value_without_trailing_comment(desc),
                    "{desc:?}"
                );
            }
        };
        let mut layer = vec![String::new()];
        for _ in 0..6 {
            check(&layer);
            layer = layer
                .iter()
                .flat_map(|desc| alphabet.map(|c| format!("{desc}{c}")))
                .collect();
        }
        check(&layer);
    }

    #[test]
    fn error_column_counts_chars_before_the_invalid_one() {
        let text = "l_english:\n key: \"жа\tb\"\n";
        let file = parse_loc_text(text, "test.yml").unwrap();
        let entry = &file.entries[0];
        // One leading space, `key: ` (5), then `"жа` (3 chars, 5 bytes) before the tab.
        assert_eq!(
            (entry.line, entry.invalid_char_column),
            (2, NonZeroU32::new(10))
        );
    }

    #[test]
    fn test_loc_value_char_accepts_supported_scripts() {
        for c in [
            '한', 'ᄀ', 'ㄱ', // Korean
            'م', 'ا', // Arabic
            'あ', 'カ', '日', // Japanese
            '中', '文', '㐀', // Chinese (㐀 = U+3400, Ext A)
        ] {
            assert!(
                is_loc_value_char(c),
                "char {c:?} (U+{:04X}) should be valid",
                c as u32
            );
        }
    }

    #[test]
    fn loc_value_char_accepts_additional_legit_scripts_and_symbols() {
        for c in [
            '\u{2116}', // № numero sign
            '\u{2192}', // → rightwards arrow
            '\u{20AC}', // € euro sign
            '\u{2011}', // non-breaking hyphen
            '\u{2161}', // Ⅱ roman numeral two
            '\u{0301}', // combining acute accent
            '\u{0307}', // combining dot above
            '\u{0259}', // ə latin schwa (IPA)
            '\u{02BC}', // ʼ modifier letter apostrophe
            '\u{02BF}', // modifier letter left half ring
            '\u{0540}', // Հ Armenian
            '\u{0531}', // Ա Armenian
            '\u{03BF}', // ο Greek
            '\u{050C}', // Ԍ Cyrillic (Komi)
            '\u{049B}', // қ Cyrillic (Kazakh)
            '\u{2D63}', // Tifinagh yaz
            '\u{12E8}', // Ethiopic
            '\u{0915}', // क Devanagari ka
        ] {
            assert!(
                is_loc_value_char(c),
                "char U+{:04X} should be valid",
                c as u32
            );
        }
    }

    #[test]
    fn loc_value_char_still_rejects_invisible_junk() {
        for c in [
            '\u{200B}', // zero width space
            '\u{2007}', // figure space
            '\u{200E}', // left-to-right mark
            '\u{0009}', // tab
            '\u{FFFD}', // replacement char (mojibake)
        ] {
            assert!(
                !is_loc_value_char(c),
                "char U+{:04X} should remain invalid",
                c as u32
            );
        }
    }

    #[test]
    fn test_loc_value_char_finds_no_invalid_in_korean_value() {
        assert_eq!(
            find_invalid_loc_char("\"전쟁이 시작되었다 [USA.GetName]\""),
            None
        );
    }

    #[test]
    fn test_parse_language() {
        assert_eq!(key_to_language("l_english"), Some(Lang::English));
        assert_eq!(key_to_language("l_french"), Some(Lang::French));
        assert_eq!(key_to_language("l_unknown"), None);
    }

    #[test]
    fn test_hoi4_cursed_quotes() {
        let text = "l_english:\n loc_key1: \"this is valid loc\"\n loc_key2: \"this is \"also\" valid loc\"\n loc_key3: \"this is \\\"also\\\" valid loc\"\n loc_key4: \"this is \\\"also valid loc\"\n loc_key5: \"this is \"also valid loc\"\n loc_key6: \"this is invalid loc\n loc_key7: this is invalid loc\"\n loc_key8: this is invalid loc\n loc_key9: \"this is valid loc\" but with invalid stuff outside\n loc_key10: \"this is valid loc\" #but with comment\n";

        let file = parse_loc_text(text, "test.yml").unwrap();
        assert_eq!(file.lang, Some(Lang::English));
        assert_eq!(file.entries.len(), 10);

        assert_eq!(file.entries[0].key, "loc_key1");
        assert_eq!(file.entries[0].desc, "\"this is valid loc\"");

        assert_eq!(file.entries[1].key, "loc_key2");
        assert_eq!(file.entries[1].desc, "\"this is \"also\" valid loc\"");

        assert_eq!(file.entries[2].key, "loc_key3");
        assert_eq!(file.entries[2].desc, "\"this is \\\"also\\\" valid loc\"");

        assert_eq!(file.entries[3].key, "loc_key4");
        assert_eq!(file.entries[3].desc, "\"this is \\\"also valid loc\"");

        assert_eq!(file.entries[4].key, "loc_key5");
        assert_eq!(file.entries[4].desc, "\"this is \"also valid loc\"");

        assert_eq!(file.entries[5].key, "loc_key6");
        assert_eq!(file.entries[5].desc, "\"this is invalid loc");

        assert_eq!(file.entries[6].key, "loc_key7");
        assert_eq!(file.entries[6].desc, "this is invalid loc\"");

        assert_eq!(file.entries[7].key, "loc_key8");
        assert_eq!(file.entries[7].desc, "this is invalid loc");

        assert_eq!(file.entries[8].key, "loc_key9");
        assert_eq!(
            file.entries[8].desc,
            "\"this is valid loc\" but with invalid stuff outside"
        );

        assert_eq!(file.entries[9].key, "loc_key10");
        assert_eq!(
            file.entries[9].desc,
            "\"this is valid loc\" #but with comment"
        );
    }

    #[test]
    fn entries_point_into_one_copy_of_the_text() {
        let text = "\u{feff}l_english:\n first:0 \"one\"\n second:0 \"two [GetName]\"\n";
        let file = parse_loc_text(text, "test.yml").unwrap();
        let [first, second] = &file.entries[..] else {
            panic!("two entries expected");
        };
        let offset = |piece: &str| piece.as_ptr() as usize - first.key.as_ptr() as usize;
        for piece in [&first.desc, &second.key, &second.desc] {
            let expected = text.find(&**piece).unwrap() - text.find("first").unwrap();
            assert_eq!(offset(piece), expected, "{piece}");
        }
        assert_eq!(
            first.elements().commands.len() + first.elements().refs.len(),
            0
        );
        assert!(first.elements.is_none() && second.elements.is_some());
    }

    #[test]
    fn test_version_number() {
        let text = "l_english:\n key:0 \"desc\" \n";
        let file = parse_loc_text(text, "test.yml").unwrap();
        assert_eq!(file.entries[0].key, "key");
        assert_eq!(file.entries[0].desc, "\"desc\" ");
    }

    #[test]
    fn test_comments_in_desc() {
        let text = "l_english:\n key: \"a\"#comment\n";
        let file = parse_loc_text(text, "test.yml").unwrap();
        assert_eq!(file.entries[0].desc, "\"a\"#comment");
    }

    #[test]
    fn trailing_comments_do_not_produce_value_elements() {
        let text = "l_english:\n outside:0 \"Okay\" # $missing$ [GetName]\n inside:0 \"# $inside$ [GetName]\" # $ignored$\n escaped:0 \"say \\\"hello\\\" # $kept$\" # $ignored$\n malformed line\n after:0 \"$after$\"\n";
        let file = parse_loc_text(text, "test.yml").unwrap();
        assert!(file.entries[0].elements().refs.is_empty());
        assert!(file.entries[0].elements().commands.is_empty());
        assert_eq!(file.entries[1].elements().refs, ["inside"]);
        assert_eq!(file.entries[1].elements().commands, ["GetName"]);
        assert_eq!(file.entries[2].elements().refs, ["kept"]);
        assert_eq!(file.entries[3].elements().refs, ["after"]);
        assert_eq!(file.parse_errors.len(), 1);
    }

    #[test]
    fn comments_keep_existing_last_quote_and_unclosed_value_rules() {
        let file = parse_loc_text("l_english:\n embedded:0 \"a\" # $still_value$ \"b\"\n unclosed:0 \"a # $still_value$\n", "test.yml").unwrap();
        assert_eq!(file.entries[0].elements().refs, ["still_value"]);
        assert_eq!(file.entries[1].elements().refs, ["still_value"]);
        let file = parse_loc_text("l_english:\n escaped_comment:0 \"ok\" # \\\" $ignored$\n unquoted:0 value # \"$ignored$\"\n", "test.yml").unwrap();
        assert!(file.entries[0].elements().refs.is_empty());
        assert!(file.entries[1].elements().refs.is_empty());
    }

    #[test]
    fn test_loc_key11_complex() {
        let text = "l_english:\n loc_key11: \"this is valid loc\" #but this is also valid and read as part of the string due to quote after\n";
        let file = parse_loc_text(text, "test.yml").unwrap();
        assert_eq!(file.entries[0].key, "loc_key11");
    }

    #[test]
    fn test_empty_file() {
        assert!(parse_loc_text("", "test.yml").is_err());
    }

    #[test]
    fn loc_file_parse_error_empty_file_variant_and_display() {
        let err = parse_loc_text("", "test.yml").unwrap_err();
        assert_eq!(err, LocFileParseError::EmptyFile);
        assert_eq!(err.to_string(), "empty file after stripping comments");
        let err2 = parse_loc_text("# just a comment\n\n", "test.yml").unwrap_err();
        assert_eq!(err2, LocFileParseError::EmptyFile);
    }

    #[test]
    fn loc_file_parse_error_missing_colon_variant_and_display() {
        let err = parse_loc_text("l_english\n key:0 \"v\"\n", "test.yml").unwrap_err();
        match &err {
            LocFileParseError::MissingColon { header } => assert_eq!(header, "l_english"),
            other => panic!("expected MissingColon, got {other:?}"),
        }
        assert_eq!(
            err.to_string(),
            "missing ':' in language header: \"l_english\""
        );
    }

    #[test]
    fn loc_file_parse_error_propagates_through_service_boundary() {
        let err = crate::service::parse_loc_files("bad.yml", "no colon here\n", None).unwrap_err();
        assert!(matches!(err, LocFileParseError::MissingColon { .. }));
        assert!(err.to_string().contains("missing ':'"));
        let svc = crate::service::LocService::from_files(vec![(
            "bad.yml".to_string(),
            "no colon here\n".to_string(),
        )]);
        assert_eq!(svc.files().len(), 0);
        assert!(!svc.errors().is_empty());
        assert!(svc.errors()[0].1.contains("missing ':'"));
    }

    // ---- UTF-8 BOM tests ---------------------------------------------------

    #[test]
    fn test_bom_present() {
        let bytes: &[u8] = &[0xEF, 0xBB, 0xBF, b'l', b'_'];
        assert!(check_utf8_bom(bytes, "test.yml").is_ok());
    }

    #[test]
    fn test_bom_missing() {
        let bytes: &[u8] = b"l_english:\n";
        let result = check_utf8_bom(bytes, "test.yml");
        assert!(result.is_err());
        let diag = result.unwrap_err();
        assert_eq!(diag.file, "test.yml");
    }

    #[test]
    fn test_bom_too_short() {
        let bytes: &[u8] = &[0xEF, 0xBB];
        assert!(check_utf8_bom(bytes, "short.yml").is_err());
    }

    #[test]
    fn test_bom_wrong_bytes() {
        // UTF-16 LE BOM — not a UTF-8 BOM
        let bytes: &[u8] = &[0xFF, 0xFE, 0x00];
        assert!(check_utf8_bom(bytes, "utf16.yml").is_err());
    }

    #[test]
    fn test_lang_header_default_is_ok() {
        assert_eq!(
            check_loc_file_lang("events_l_english.yml", "l_default"),
            None
        );
    }

    #[test]
    fn test_bom_prefixed_header_resolves_language() {
        // Loc files are UTF-8-with-BOM and the disk reader keeps the BOM in the string.
        // The header must still resolve to a language (else the loc-key index silently
        // empties and every CW100 is a false positive). See the BOM-strip in parse_loc_text.
        let text = "\u{feff}l_english:\n KEY_A: \"value\"\n";
        let file = parse_loc_text(text, "abilities_l_english.yml").unwrap();
        assert_eq!(file.lang, Some(Lang::English), "BOM must not hide the lang");
        assert_eq!(file.entries.len(), 1);
        assert_eq!(file.entries[0].key, "KEY_A");
    }

    #[test]
    fn test_leading_space_header_resolves_language() {
        // `<BOM> l_english:` — a leading space before the language token. F#
        let text = "\u{feff} l_english:\n KEY_A: \"value\"\n";
        let file = parse_loc_text(text, "factions_l_english.yml").unwrap();
        assert_eq!(file.lang, Some(Lang::English));
        assert_eq!(file.language_prefix, "l_english");
        assert_eq!(
            check_loc_file_lang("factions_l_english.yml", &file.language_prefix),
            None
        );
    }

    #[test]
    fn test_double_bom_header_resolves_language() {
        // `<BOM><BOM>l_french:` — a doubled BOM. F# matches the language as a
        // substring and tolerates it; strip every leading BOM.
        let text = "\u{feff}\u{feff}l_french:\n KEY_A: \"value\"\n";
        let file = parse_loc_text(text, "lockeys_l_french.yml").unwrap();
        assert_eq!(file.lang, Some(Lang::French));
        assert_eq!(
            check_loc_file_lang("lockeys_l_french.yml", &file.language_prefix),
            None
        );
    }

    #[test]
    fn test_languages_yml_exempt() {
        assert_eq!(check_loc_file_lang("languages.yml", "l_english"), None);
    }

    #[test]
    fn test_commands_in_desc() {
        let text = "l_english:\n key: \"Hello $TITLE$ [GetName]\"\n";
        let file = parse_loc_text(text, "test.yml").unwrap();
        let entry = &file.entries[0];
        assert_eq!(entry.desc, "\"Hello $TITLE$ [GetName]\"");
        assert_eq!(entry.elements().refs, vec!["TITLE"]);
        assert_eq!(entry.elements().commands, vec!["GetName"]);
    }

    #[test]
    fn test_event_target_command() {
        let text = "l_english:\n key: \"[event_target:foo]\"\n";
        let file = parse_loc_text(text, "test.yml").unwrap();
        assert_eq!(
            file.entries[0].elements().commands,
            vec!["event_target:foo"]
        );
    }

    #[test]
    fn test_lone_quote_in_jomini_param_does_not_panic() {
        let text = "l_english:\n TEST_KEY:0 \"[GetName(')]\"\n";
        let file = parse_loc_text(text, "test_l_english.yml").unwrap();
        assert_eq!(file.entries.len(), 1);
        assert_eq!(file.entries[0].key, "TEST_KEY");
    }

    #[test]
    fn test_mixed_case_header_resolves_language() {
        let text = "L_English:\n KEY_A: \"value\"\n";
        let file = parse_loc_text(text, "events_l_english.yml").unwrap();
        assert_eq!(file.lang, Some(Lang::English));
        assert_eq!(file.entries.len(), 1);
        assert_eq!(file.entries[0].key, "KEY_A");
        assert_eq!(
            check_loc_file_lang("events_l_english.yml", "L_English"),
            None
        );
    }

    #[test]
    fn test_question_variable() {
        let text = "l_english:\n key: \"[?my_var]\"\n";
        let file = parse_loc_text(text, "test.yml").unwrap();
        assert_eq!(file.entries[0].elements().commands, vec!["?my_var"]);
    }

    #[test]
    fn value_past_the_cap_keeps_its_key_and_skips_command_parsing() {
        let long = "[GetName]".repeat(MAX_LOC_VALUE_BYTES / 9 + 1);
        assert!(long.len() > MAX_LOC_VALUE_BYTES);
        let text = format!("l_english:\n KEY_LONG: \"{long}\"\n");
        let file = parse_loc_text(&text, "test_l_english.yml").unwrap();

        assert_eq!(file.entries.len(), 1);
        assert_eq!(file.entries[0].key, "KEY_LONG");
        assert!(file.entries[0].desc.len() > MAX_LOC_VALUE_BYTES);
        assert!(file.entries[0].elements().commands.is_empty());
        assert!(
            file.parse_errors.is_empty(),
            "the cap is not a parse error: {:?}",
            file.parse_errors
        );
    }

    #[test]
    fn value_under_the_cap_still_reads_its_commands() {
        let filler = "x".repeat(MAX_LOC_VALUE_BYTES - 32);
        let text = format!("l_english:\n KEY_BIG: \"{filler}[GetName]\"\n");
        let file = parse_loc_text(&text, "test_l_english.yml").unwrap();
        assert_eq!(file.entries[0].elements().commands, vec!["GetName"]);
    }
}
