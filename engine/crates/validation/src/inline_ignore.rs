use cwtools_parser::fix::{SpanEdit, line_start_bytes, pos_to_byte};
use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};

const IGNORE_DIRECTIVE: &str = "cwtools-ignore";

pub type InlineIgnoreMap = HashMap<u32, HashSet<String>>;

fn inline_directive_codes(line: &str) -> Option<Vec<String>> {
    // Localization allows embedded unescaped quotes; its literal extends to
    // the final quote, unlike script tokens. Recognize only an entry prefix,
    // excluding script operators, and keep ambiguous quoted notes literal.
    let line = localization_literal_end(line).map_or(line, |end| &line[end..]);
    let comment = &line[script_code_end(line)?..];
    // A later hash in the same comment can introduce a directive.
    let tokens = comment.split('#').skip(1).find_map(after_directive)?;
    Some(
        tokens
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect(),
    )
}

/// Check the source at edit time: cached and batch parses can omit comments entirely.
pub fn preserves_comments(text: &str) -> impl Fn(&SpanEdit) -> bool + '_ {
    let starts = LazyCell::new(|| line_start_bytes(text));
    move |edit| {
        if !edit.replacement.is_empty() {
            return true;
        }
        let start = pos_to_byte(text, &starts, edit.range.start);
        let end = pos_to_byte(text, &starts, edit.range.end);
        text.get(start..end).is_some_and(|deleted| {
            // A quote spanning lines makes a line-local hash ambiguous. Keep the block.
            !deleted.contains('#')
                || deleted
                    .lines()
                    .all(|line| script_code_end(line) == Some(line.len()))
        })
    }
}

/// Byte offset of the first comment or line end. An open quote makes it uncertain.
fn script_code_end(line: &str) -> Option<usize> {
    let mut quoted = false;
    let mut chars = line.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '\\' if quoted => {
                // Match script string escapes: only quote and backslash consume
                // the following character. Quote state is local to this line,
                // so an unclosed string cannot hide a later standalone comment.
                if chars
                    .clone()
                    .next()
                    .is_some_and(|(_, c)| matches!(c, '"' | '\\'))
                {
                    chars.next();
                }
            }
            '"' => quoted = !quoted,
            '#' if !quoted => return Some(idx),
            _ => {}
        }
    }
    (!quoted).then_some(line.len())
}

/// What follows the directive name when `comment`, the text after a `#`, starts
/// with it.
fn after_directive(comment: &str) -> Option<&str> {
    let comment = comment.trim_start();
    comment
        .get(..IGNORE_DIRECTIVE.len())
        .filter(|head| head.eq_ignore_ascii_case(IGNORE_DIRECTIVE))
        .map(|head| &comment[head.len()..])
}

fn localization_literal_end(line: &str) -> Option<usize> {
    let (key, rest) = line.trim_start().split_once(':')?;
    if key.trim().is_empty()
        || key
            .chars()
            .any(|c| matches!(c, '=' | '{' | '}' | '#' | '"' | '<' | '>'))
    {
        return None;
    }
    let rest = rest
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let start = line.len() - rest.len();
    let mut chars = rest.char_indices();
    let mut last_quote = None;
    while let Some((idx, ch)) = chars.next() {
        if ch == '\\'
            && chars
                .clone()
                .next()
                .is_some_and(|(_, next)| matches!(next, '"' | '\\'))
        {
            chars.next();
        } else if ch == '"' {
            last_quote = Some(idx);
        }
    }
    // An opening quote alone leaves the remainder of this malformed line
    // literal. A later line starts fresh and can still contain a directive.
    Some(
        last_quote
            .filter(|idx| *idx > 0)
            .map_or(line.len(), |idx| start + idx + 1),
    )
}

pub fn extract_inline_ignored_codes(text: &str) -> InlineIgnoreMap {
    let mut map = InlineIgnoreMap::new();
    // Hardly any file has a directive, so rule that out before reading lines.
    if !text
        .split('#')
        .skip(1)
        .any(|comment| after_directive(comment).is_some())
    {
        return map;
    }
    for (i, line) in text.lines().enumerate() {
        if let Some(codes) = inline_directive_codes(line) {
            map.insert(i as u32 + 1, codes.into_iter().collect());
        }
    }
    map
}

pub fn inline_suppressed(map: &InlineIgnoreMap, line: u32, code: &str) -> bool {
    if map.is_empty() || line == 0 || code.is_empty() {
        return false;
    }
    let code = code.to_ascii_lowercase();
    let mut candidate = line.saturating_sub(1);
    let ceiling = line.saturating_add(1);
    while candidate <= ceiling {
        if map
            .get(&candidate)
            .is_some_and(|codes| codes.contains(&code))
        {
            return true;
        }
        candidate += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_directive_examples_do_not_suppress_diagnostics() {
        for text in [
            r#"example = "literal # cwtools-ignore CW100 example""#,
            r#" KEY:0 "literal # cwtools-ignore CW100 example""#,
            r#"example = "escaped \" # cwtools-ignore CW100 example""#,
            r#" KEY:0 "escaped \" # cwtools-ignore CW100 example""#,
            r#"example = "unclosed # cwtools-ignore CW100"#,
            r#" KEY:0 "unclosed # cwtools-ignore CW100"#,
        ] {
            let map = extract_inline_ignored_codes(text);
            for line in 1..=2 {
                assert!(
                    !inline_suppressed(&map, line, "CW100"),
                    "{text:?}, line {line}"
                );
            }
        }
    }

    #[test]
    fn real_comments_after_quoted_hashes_and_escapes_still_suppress() {
        for text in [
            r#"example = "literal # hash" # CWTOOLS-IGNORE cw100 CW246"#,
            r#" KEY:0 "literal # hash" # CWTOOLS-IGNORE cw100 CW246"#,
            r#"example = "escaped \" quote" # cwtools-ignore CW100 CW246"#,
            r#" KEY:0 "escaped \" quote" # cwtools-ignore CW100 CW246"#,
            r#"example = "backslash \\" # cwtools-ignore CW100 CW246"#,
            r#"# note with "unclosed quote # cwtools-ignore CW100 CW246"#,
        ] {
            let map = extract_inline_ignored_codes(text);
            assert!(inline_suppressed(&map, 1, "CW100"), "{text:?}");
            assert!(inline_suppressed(&map, 2, "CW246"), "{text:?}");
        }
    }

    #[test]
    fn unclosed_quotes_recover_at_newlines_for_raw_source_directives() {
        let text = "bad = \"unclosed # cwtools-ignore CW100\n# cwtools-ignore CW246\nnext = {\n";
        let map = extract_inline_ignored_codes(text);
        assert!(!inline_suppressed(&map, 1, "CW100"));
        assert!(inline_suppressed(&map, 1, "CW246"));
        assert!(inline_suppressed(&map, 3, "CW246"));
    }

    #[test]
    fn localization_embedded_quotes_and_quoted_notes_are_literal() {
        for line in [
            r#" KEY:0 "text "quoted # cwtools-ignore CW100 example" rest""#,
            r#" invalid key:0 "text "quoted # cwtools-ignore CW100 example" rest""#,
            r#" KEY:0 "value" # cwtools-ignore CW100 # "note""#,
            r#" KEY:0 "escaped \" # cwtools-ignore CW100 example""#,
        ] {
            assert!(extract_inline_ignored_codes(line).is_empty(), "{line}");
        }
    }

    #[test]
    fn valid_localization_embedded_quotes_keep_undefined_reference_diagnostics() {
        let text =
            "l_english:\n KEY:0 \"$missing_key$ \"quoted # cwtools-ignore CW225 example\" rest\"\n";
        let file = cwtools_localization::parse_loc_text(text, "test_l_english.yml").unwrap();
        assert!(file.parse_errors.is_empty());
        let errors = cwtools_localization::validate_loc_file(
            &file,
            &["key".into()].into_iter().collect(),
            &HashSet::new(),
            &[] as &[&str],
        );
        assert!(
            !errors
                .iter()
                .any(|error| error.kind == cwtools_localization::LocErrorKind::LocMissingQuote)
        );
        let error = errors
            .iter()
            .find(|error| {
                matches!(
                    error.kind,
                    cwtools_localization::LocErrorKind::UndefinedLocReference { .. }
                )
            })
            .expect("undefined reference diagnostic");
        let map = extract_inline_ignored_codes(text);
        assert!(!inline_suppressed(&map, error.line as u32, "CW225"));
    }

    #[test]
    fn plain_text_yields_no_directives() {
        let map = extract_inline_ignored_codes("foo = 1\nbar = 2\n");
        assert!(map.is_empty());
    }

    #[test]
    fn same_line_directive_names_its_codes() {
        let map = extract_inline_ignored_codes("foo = 1 # cwtools-ignore CW100 CW246\n");
        assert!(inline_suppressed(&map, 1, "CW100"));
        assert!(inline_suppressed(&map, 1, "CW246"));
        assert!(!inline_suppressed(&map, 1, "CW107"));
    }

    #[test]
    fn standalone_directive_covers_the_adjacent_lines() {
        let text = "foo = 1\n# cwtools-ignore CW100\nbar = 2\n";
        let map = extract_inline_ignored_codes(text);
        assert!(inline_suppressed(&map, 1, "CW100"), "line above");
        assert!(inline_suppressed(&map, 2, "CW100"), "own line");
        assert!(inline_suppressed(&map, 3, "CW100"), "line below");
        assert!(!inline_suppressed(&map, 4, "CW100"), "two lines away");
    }

    #[test]
    fn codes_match_case_insensitively() {
        let map = extract_inline_ignored_codes("foo = 1 # CWTOOLS-IGNORE cw100\n");
        assert!(inline_suppressed(&map, 1, "CW100"));
        assert!(inline_suppressed(&map, 1, "cw100"));
    }

    #[test]
    fn trailing_note_after_a_second_marker_is_not_a_code() {
        let map = extract_inline_ignored_codes("foo = 1 # cwtools-ignore CW100 # not a code\n");
        assert!(inline_suppressed(&map, 1, "CW100"));
        assert!(!inline_suppressed(&map, 1, "not"));
        assert!(!inline_suppressed(&map, 1, "a"));
        assert!(!inline_suppressed(&map, 1, "code"));
    }

    #[test]
    fn directive_without_codes_suppresses_nothing() {
        let map = extract_inline_ignored_codes("foo = 1 # cwtools-ignore\n");
        assert!(map.contains_key(&1));
        assert!(!inline_suppressed(&map, 1, "CW100"));
    }

    #[test]
    fn empty_code_is_never_suppressed() {
        let map = extract_inline_ignored_codes("foo = 1 # cwtools-ignore CW100\n");
        assert!(!inline_suppressed(&map, 1, ""));
    }

    #[test]
    fn line_zero_is_not_suppressed_by_line_one() {
        let map = extract_inline_ignored_codes("# cwtools-ignore CW100\nfoo = 1\n");
        assert!(!inline_suppressed(&map, 0, "CW100"));
    }
}
