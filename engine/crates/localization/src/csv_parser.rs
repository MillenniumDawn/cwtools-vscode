use crate::commands::{Lang, LocElements, LocEntry};
use crate::loc_string::{LocElement, parse_loc_elements};
use crate::shared_text::{SharedText, TextSlice};
use cwtools_game::constants::Game;
use std::borrow::Cow;

pub const CK2_COLUMN_LANGS: &[Option<Lang>] = &[
    None,                // col 0: key
    Some(Lang::English), // col 1
    Some(Lang::French),  // col 2
    Some(Lang::German),  // col 3
    None,                // col 4: empty column (CK2/VIC2 schema gap)
    Some(Lang::Spanish), // col 5
];

/// The CSV quote and escape convention of the selected game. Without a game
/// (for example, standalone localisation lint), accept either quoted form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CsvDialect {
    Auto,
    Ck2,
    Vic2,
    Plain,
}

impl CsvDialect {
    pub(crate) fn for_game(game: Option<Game>) -> Self {
        match game {
            None => Self::Auto,
            Some(Game::Ck2) => Self::Ck2,
            Some(Game::Vic2) => Self::Vic2,
            Some(_) => Self::Plain,
        }
    }

    fn quoted(self, cell: &str) -> Option<QuotedCell<'_>> {
        let content = cell.trim_start();
        let bytes = content.as_bytes();
        let quote = match (self, bytes.first().copied()?) {
            (Self::Ck2 | Self::Auto, b'"') => b'"',
            (Self::Vic2 | Self::Auto, b'~') => b'~',
            _ => return None,
        };
        let mut i = 1;
        while i < bytes.len() {
            let next = bytes.get(i + 1).copied();
            match bytes[i] {
                b'\\' if quote == b'"' && next.and_then(ck2_escape).is_some() => i += 2,
                b'~' if quote == b'~' && next == Some(b'~') => i += 2,
                b if b == quote => {
                    let tail = content[i + 1..].trim_start();
                    return (tail.is_empty() || tail.starts_with(';')).then(|| QuotedCell {
                        text: &content[1..i],
                        end: cell.len() - tail.len(),
                        quote,
                    });
                }
                _ => i += 1,
            }
        }
        // Don't consume the rest of a broken row as quoted text: keep the old
        // semicolon recovery so later language columns can still be read.
        None
    }

    /// The display/validation value of a CSV field, without the outer delimiters.
    /// The entry itself retains its raw value for source positions and edits.
    pub fn value(self, field: &str) -> Cow<'_, str> {
        match self.quoted(field) {
            Some(cell) if cell.quote == b'"' => decode_ck2(cell.text),
            Some(cell) if cell.text.contains("~~") => Cow::Owned(cell.text.replace("~~", "~")),
            Some(cell) => Cow::Borrowed(cell.text),
            None if self == Self::Ck2 => decode_ck2(field),
            None => Cow::Borrowed(field),
        }
    }

    pub(crate) fn checks_double_quotes(self, field: &str) -> bool {
        match self {
            Self::Vic2 => false,
            Self::Auto if field.trim_start().starts_with('~') => self.quoted(field).is_none(),
            _ => true,
        }
    }
}

struct QuotedCell<'a> {
    text: &'a str,
    end: usize,
    quote: u8,
}

fn ck2_escape(byte: u8) -> Option<char> {
    Some(match byte {
        b'b' => '\u{8}',
        b'f' => '\u{c}',
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        b'"' | b'\\' | b'/' | b',' => char::from(byte),
        _ => return None,
    })
}

fn decode_ck2(text: &str) -> Cow<'_, str> {
    let Some(start) = text
        .as_bytes()
        .windows(2)
        .position(|pair| pair[0] == b'\\' && ck2_escape(pair[1]).is_some())
    else {
        return Cow::Borrowed(text);
    };
    let mut decoded = String::with_capacity(text.len());
    decoded.push_str(&text[..start]);
    let rest = &text[start..];
    let mut chars = rest.char_indices();
    while let Some((i, ch)) = chars.next() {
        if ch == '\\'
            && let Some(escaped) = rest.as_bytes().get(i + 1).copied().and_then(ck2_escape)
        {
            let _ = chars.next();
            decoded.push(escaped);
        } else {
            decoded.push(ch);
        }
    }
    Cow::Owned(decoded)
}

fn next_cell<'a>(
    remaining: &mut Option<&'a str>,
    column: &mut usize,
    dialect: CsvDialect,
) -> (&'a str, usize) {
    let start = *column;
    let Some(rest) = *remaining else {
        return ("", start);
    };
    let end = dialect
        .quoted(rest)
        .map_or_else(|| rest.find(';').unwrap_or(rest.len()), |cell| cell.end);
    let field = &rest[..end];
    *remaining = rest.get(end + 1..);
    *column += field.chars().count() + usize::from(remaining.is_some());
    (field, start)
}

pub(crate) fn parse_csv_loc_per_lang(
    shared: &SharedText,
    column_langs: Option<&[Option<Lang>]>,
    dialect: CsvDialect,
) -> Vec<(TextSlice, Lang, LocEntry)> {
    let column_langs = column_langs.unwrap_or(CK2_COLUMN_LANGS);
    let mut out = Vec::new();
    let has_bom = shared.starts_with('\u{feff}');
    let text = shared.strip_prefix('\u{feff}').unwrap_or(shared);

    for (line_num, line) in text.lines().enumerate() {
        let row = line.trim_start();
        if row.is_empty() || row.starts_with('#') {
            continue;
        }

        let mut remaining = Some(row.trim_end());
        let mut column =
            line[..line.len() - row.len()].chars().count() + usize::from(has_bom && line_num == 0);
        let (raw_key, _) = next_cell(&mut remaining, &mut column, dialect);
        let key = shared.slice(raw_key).with(dialect.value(raw_key));
        let key = key.slice(key.trim());
        if key.is_empty() {
            continue;
        }

        for &maybe_lang in column_langs.iter().skip(1) {
            let (desc, desc_column) = next_cell(&mut remaining, &mut column, dialect);
            let Some(lang) = maybe_lang else { continue };

            // Collect references without enabling YAML/Jomini command validation.
            let refs = if desc.len() > crate::yaml_parser::MAX_LOC_VALUE_BYTES {
                Vec::new()
            } else {
                parse_loc_elements(&dialect.value(desc))
                    .into_iter()
                    .filter_map(|e| match e {
                        LocElement::Ref(r) => Some(r.to_string()),
                        _ => None,
                    })
                    .collect()
            };

            out.push((
                key.clone(),
                lang,
                LocEntry {
                    key: key.clone(),
                    desc: shared.slice(desc),
                    line: line_num as u32 + 1,
                    desc_column: desc_column as u32,
                    invalid_char_column: None,
                    elements: LocElements::new(refs, Vec::new(), Vec::new()),
                },
            ));
        }
    }

    out
}

#[cfg(test)]
fn parse_csv_loc_for_lang(text: &str, lang: Lang) -> Vec<LocEntry> {
    parse_csv_loc_per_lang(&text.into(), None, CsvDialect::Auto)
        .into_iter()
        .filter_map(|(_, l, e)| if l == lang { Some(e) } else { None })
        .collect()
}

/* ======================================================================== */
/* Tests                                                                   */
/* ======================================================================== */

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "key1;English text;French text;German text;;Spanish text\n\
                          key2;More English;More French;;;\n\
                          # comment\n\
                          key3;Last entry;;;;";

    #[test]
    fn ck2_quoted_semicolons_and_backslash_escapes_preserve_language_columns() {
        let dialect = CsvDialect::Ck2;
        let raw_english = r#""é; say \"hello\" and \\next""#;
        let prefix = format!("\u{feff}  key;{raw_english};");
        let row = format!("{prefix}$missing_fr$;DE;;ES\r\n");
        let entries = parse_csv_loc_per_lang(&row.as_str().into(), None, dialect);

        assert_eq!(entries[0].2.desc, raw_english);
        assert_eq!(
            dialect.value(&entries[0].2.desc),
            r#"é; say "hello" and \next"#
        );
        assert_eq!(entries[1].1, Lang::French);
        assert_eq!(entries[1].2.desc_column as usize, prefix.chars().count());
        assert_eq!(entries[1].2.elements().refs, ["missing_fr"]);
        assert_eq!(entries[2].2.desc, "DE");
        assert_eq!(entries[3].2.desc, "ES");
    }

    #[test]
    fn vic2_tildes_and_empty_columns_are_not_ck2_double_quotes() {
        let dialect = CsvDialect::Vic2;
        let entries = parse_csv_loc_per_lang(
            &"key;~Café; a ~~ sign~;;\"german literal\";;~spanish; text~".into(),
            None,
            dialect,
        );
        assert_eq!(dialect.value(&entries[0].2.desc), "Café; a ~ sign");
        assert_eq!(entries[1].1, Lang::French);
        assert!(entries[1].2.desc.is_empty());
        assert_eq!(dialect.value(&entries[2].2.desc), "\"german literal\"");
        assert_eq!(dialect.value(&entries[3].2.desc), "spanish; text");
    }

    #[test]
    fn malformed_quote_recovers_at_the_next_cell_and_next_row() {
        let src = "broken;\"not closed;\"French\";;;\nnext;ok;also ok;;;\n";
        let entries = parse_csv_loc_per_lang(&src.into(), None, CsvDialect::Ck2);
        assert_eq!(entries[0].2.desc, "\"not closed");
        assert_eq!(entries[1].2.desc, "\"French\"");
        assert_eq!(entries[4].0, "next");
        assert_eq!(entries[4].2.line, 2);
        assert_eq!(entries[5].2.desc, "also ok");
    }

    #[test]
    fn the_other_games_dialect_does_not_group_semicolons() {
        let src = "key;~ck2;literal~;German;;Spanish";
        let ck2 = parse_csv_loc_per_lang(&src.into(), None, CsvDialect::Ck2);
        let auto = parse_csv_loc_per_lang(&src.into(), None, CsvDialect::Auto);
        assert_eq!(ck2[0].2.desc, "~ck2");
        assert_eq!(ck2[1].2.desc, "literal~");
        assert_eq!(auto[1].2.desc, "German");
    }

    #[test]
    fn leading_bom_is_not_part_of_key_or_header() {
        let entries = parse_csv_loc_for_lang(
            "\u{feff}key;Text;;;;\nnext\u{feff};Other;;;;",
            Lang::English,
        );
        assert_eq!(entries[0].key, "key");
        assert_eq!(entries[0].desc_column, 5);
        assert_eq!(entries[1].key, "next\u{feff}");
        let header = parse_csv_loc_for_lang("\u{feff}#CODE;ENGLISH\nkey;Text;;;;", Lang::English);
        assert_eq!(header.len(), 1);
        assert_eq!(header[0].key, "key");
    }

    #[test]
    fn spaces_around_a_key_are_not_part_of_it() {
        let entries = parse_csv_loc_for_lang(" key ;Text;;;;", Lang::English);
        assert_eq!(entries[0].key, "key");
        assert_eq!(entries[0].desc_column, 6);
    }

    #[test]
    fn test_per_lang_english() {
        let entries = parse_csv_loc_for_lang(SAMPLE, Lang::English);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].key, "key1");
        assert_eq!(entries[0].desc, "English text");
        assert_eq!(entries[1].key, "key2");
        assert_eq!(entries[1].desc, "More English");
        assert_eq!(entries[2].key, "key3");
        assert_eq!(entries[2].desc, "Last entry");
    }

    #[test]
    fn test_per_lang_french() {
        let entries = parse_csv_loc_for_lang(SAMPLE, Lang::French);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].desc, "French text");
        assert_eq!(entries[1].desc, "More French");
        assert_eq!(entries[2].desc, "");
    }

    #[test]
    fn test_per_lang_spanish() {
        let entries = parse_csv_loc_for_lang(SAMPLE, Lang::Spanish);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].desc, "Spanish text");
    }

    #[test]
    fn dollar_references_are_extracted_but_commands_stay_empty() {
        let text = "# ignored;$comment$;;;;\nkey1;$en$ [GetName] [Scope.Owner.GetName];$fr$;$de$;$gap$;$es$\n";
        let all = parse_csv_loc_per_lang(&text.into(), None, CsvDialect::Auto);
        assert_eq!(all.len(), 4);
        for ((_, _, entry), expected) in all.iter().zip(["en", "fr", "de", "es"]) {
            assert_eq!(entry.elements().refs, [expected], "{}", entry.desc);
            assert!(
                entry.elements().commands.is_empty(),
                "CSV brackets are not commands: {}",
                entry.desc
            );
            assert!(
                entry.elements().jomini_commands.is_empty(),
                "CSV brackets are not commands: {}",
                entry.desc
            );
        }
    }

    #[test]
    fn dollar_reference_extraction_respects_the_value_size_limit() {
        let cap = crate::yaml_parser::MAX_LOC_VALUE_BYTES;
        for (len, expected) in [
            (cap - 1, vec!["ref"]),
            (cap, vec!["ref"]),
            (cap + 1, vec![]),
        ] {
            let desc = format!("$ref${}", "x".repeat(len - "$ref$".len()));
            let text = format!("key;{desc};;;;\n");
            let entries = parse_csv_loc_for_lang(&text, Lang::English);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].elements().refs, expected, "value length: {len}");
            assert_eq!(*entries[0].desc, *desc);
        }
    }

    #[test]
    fn malformed_dollar_runs_are_not_references() {
        let text = "key1;costs 100$ and $5 [x];F;;S\n";
        let all = parse_csv_loc_per_lang(&text.into(), None, CsvDialect::Auto);
        assert!(
            all.iter()
                .all(|(_, _, entry)| entry.elements().refs.is_empty())
        );
    }

    #[test]
    fn test_comment_lines_skipped() {
        let text = "# this is a comment\nkey1;val;;;\n";
        let all = parse_csv_loc_per_lang(&text.into(), None, CsvDialect::Auto);
        assert!(all.iter().all(|(k, _, _)| k == "key1"));
    }

    #[test]
    fn test_hash_code_header_skipped() {
        let text = "#CODE;ENGLISH;FRENCH;GERMAN;;SPANISH\nkey1;val;;;\n";
        let entries = parse_csv_loc_for_lang(text, Lang::English);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key, "key1");
    }

    #[test]
    fn test_empty_lines_skipped() {
        let entries = parse_csv_loc_for_lang("\n\n#comment\n\n", Lang::English);
        assert!(entries.is_empty());
    }

    #[test]
    fn test_per_lang_all_languages() {
        let text = "key1;E;F;G;;S\n";
        let all = parse_csv_loc_per_lang(&text.into(), None, CsvDialect::Auto);
        let langs: Vec<Lang> = all.iter().map(|(_, l, _)| *l).collect();
        assert!(langs.contains(&Lang::English));
        assert!(langs.contains(&Lang::French));
        assert!(langs.contains(&Lang::German));
        assert!(langs.contains(&Lang::Spanish));
        assert_eq!(langs.len(), 4);
    }
}
