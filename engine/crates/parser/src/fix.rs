use crate::ast::{SourcePos, SourceRange};
use smallvec::SmallVec;

pub const EOF_POS: SourcePos = SourcePos { line: 0, col: 0 };

#[derive(Debug, Clone, PartialEq)]
pub struct SpanEdit {
    pub range: SourceRange,
    pub replacement: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SuggestedFix {
    pub title: String,
    pub edits: SmallVec<[SpanEdit; 1]>,
    pub create_loc_key: Option<String>,
    /// Whether a person has to choose it, because it may write something that was not meant.
    /// `cwtools fix` and "Fix all" leave such a fix out.
    pub by_hand: bool,
}

impl SuggestedFix {
    pub fn replace(
        title: impl Into<String>,
        range: SourceRange,
        replacement: impl Into<String>,
    ) -> Self {
        SuggestedFix {
            title: title.into(),
            edits: smallvec::smallvec![SpanEdit {
                range,
                replacement: replacement.into(),
            }],
            create_loc_key: None,
            by_hand: false,
        }
    }

    pub fn delete(title: impl Into<String>, range: SourceRange) -> Self {
        Self::replace(title, range, String::new())
    }

    pub fn create_loc_key(title: impl Into<String>, key: impl Into<String>) -> Self {
        SuggestedFix {
            title: title.into(),
            edits: SmallVec::new(),
            create_loc_key: Some(key.into()),
            by_hand: false,
        }
    }
}

pub fn key_token_range(start: SourcePos, char_len: usize) -> SourceRange {
    SourceRange {
        start,
        end: SourcePos {
            line: start.line,
            col: start.col.saturating_add(char_len as u16),
        },
    }
}

pub fn line_start_bytes(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

/// Resolves source positions to byte offsets while sharing each line's prefix scan.
///
/// Source positions count Unicode scalar values rather than bytes. The parser also
/// saturates columns at `u16::MAX`, so the cache grows lazily only as far as the
/// largest requested column on each line. Calls may be out of order after a line has
/// been scanned; the cached offsets still make those lookups constant time.
pub(crate) struct PositionLookup<'a> {
    text: &'a str,
    line_starts: Vec<usize>,
    lines: Vec<Option<LineOffsets>>,
}

struct LineOffsets {
    offsets: Vec<usize>,
    complete: bool,
}

impl<'a> PositionLookup<'a> {
    pub(crate) fn new(text: &'a str, line_starts: &[usize]) -> Self {
        Self {
            text,
            line_starts: line_starts.to_vec(),
            lines: (0..line_starts.len()).map(|_| None).collect(),
        }
    }

    pub(crate) fn byte_offset(&mut self, pos: SourcePos) -> usize {
        let line_idx = pos.line.saturating_sub(1) as usize;
        let Some(&line_start) = self.line_starts.get(line_idx) else {
            return self.text.len();
        };
        let line = self.lines[line_idx].get_or_insert_with(|| LineOffsets {
            offsets: vec![line_start],
            complete: false,
        });
        line.byte_at(self.text, usize::from(pos.col))
    }

    #[cfg(test)]
    pub(crate) fn cached_columns(&self, line: u32) -> Option<usize> {
        self.lines
            .get(line.saturating_sub(1) as usize)
            .and_then(|line| line.as_ref())
            .map(|line| line.offsets.len())
    }
}

impl LineOffsets {
    fn byte_at(&mut self, text: &str, col: usize) -> usize {
        while self.offsets.len() <= col && !self.complete {
            let byte = self.offsets[self.offsets.len() - 1];
            let Some(ch) = text[byte..].chars().next() else {
                self.complete = true;
                break;
            };
            if ch == '\n' {
                self.complete = true;
                break;
            }
            self.offsets.push(byte + ch.len_utf8());
        }
        self.offsets[col.min(self.offsets.len() - 1)]
    }
}

pub fn pos_to_byte(text: &str, line_starts: &[usize], pos: SourcePos) -> usize {
    let line_idx = pos.line.saturating_sub(1) as usize;
    let Some(&line_start) = line_starts.get(line_idx) else {
        return text.len();
    };
    let mut byte = line_start;
    for (col, ch) in (0usize..).zip(text[line_start..].chars()) {
        if col >= usize::from(pos.col) || ch == '\n' {
            break;
        }
        byte += ch.len_utf8();
    }
    byte
}

fn edit_pos_to_byte(lookup: &mut PositionLookup<'_>, pos: SourcePos) -> usize {
    if pos == EOF_POS {
        lookup.text.len()
    } else {
        lookup.byte_offset(pos)
    }
}

/// An edit kept by [`plan_resolved_edits`], with the byte range it covers in the planned text.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedEdit {
    pub start: usize,
    pub end: usize,
    pub edit: SpanEdit,
}

pub fn plan_file_edits<T>(text: &str, planned: Vec<(T, SpanEdit)>) -> (Vec<SpanEdit>, Vec<T>) {
    let (kept, skipped) = plan_resolved_edits(text, planned);
    (kept.into_iter().map(|p| p.edit).collect(), skipped)
}

/// Plans like [`plan_file_edits`], keeping each edit's resolved byte range so that
/// [`apply_planned_edits`] and previews need not resolve positions again.
pub fn plan_resolved_edits<T>(
    text: &str,
    planned: Vec<(T, SpanEdit)>,
) -> (Vec<PlannedEdit>, Vec<T>) {
    let starts = line_start_bytes(text);
    let mut lookup = PositionLookup::new(text, &starts);
    let mut resolved: Vec<(usize, usize, T, SpanEdit)> = planned
        .into_iter()
        .map(|(tag, edit)| {
            let start = edit_pos_to_byte(&mut lookup, edit.range.start);
            let end = edit_pos_to_byte(&mut lookup, edit.range.end);
            (start, end, tag, edit)
        })
        .collect();
    resolved.sort_by_key(|&(start, ..)| start);
    let mut kept: Vec<PlannedEdit> = Vec::new();
    let mut skipped: Vec<T> = Vec::new();
    let mut last_end = 0usize;
    let mut first = true;
    for (start, end, tag, edit) in resolved {
        if !first && start < last_end {
            skipped.push(tag);
            continue;
        }
        last_end = end;
        first = false;
        kept.push(PlannedEdit { start, end, edit });
    }
    (kept, skipped)
}

/// Applies edits against the original text in source order.
///
/// Invalid ranges and ranges overlapping an earlier accepted edit are skipped.
/// Edits sharing a start position are ordered by end position, then replacement
/// text, so the result is independent of input order. Edits touching at a
/// boundary are both applied.
pub fn apply_edits(text: &str, edits: &[SpanEdit]) -> String {
    let starts = line_start_bytes(text);
    let mut lookup = PositionLookup::new(text, &starts);
    let ranges = edits
        .iter()
        .map(|e| {
            (
                edit_pos_to_byte(&mut lookup, e.range.start),
                edit_pos_to_byte(&mut lookup, e.range.end),
                e.replacement.as_str(),
            )
        })
        .collect();
    apply_ranges(text, ranges)
}

/// Applies edits from [`plan_resolved_edits`] to the text they were planned against.
///
/// Gives the same result as [`apply_edits`] on those edits, including the checks
/// that skip ranges before the cursor or off a character boundary.
pub fn apply_planned_edits(text: &str, planned: &[PlannedEdit]) -> String {
    let ranges = planned
        .iter()
        .map(|p| (p.start, p.end, p.edit.replacement.as_str()))
        .collect();
    apply_ranges(text, ranges)
}

fn apply_ranges(text: &str, mut ranges: Vec<(usize, usize, &str)>) -> String {
    ranges.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(b.2))
    });

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, replacement) in ranges {
        if start < cursor {
            continue;
        }
        let (Some(unchanged), Some(_)) = (text.get(cursor..start), text.get(start..end)) else {
            continue;
        };
        out.push_str(unchanged);
        out.push_str(replacement);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(line: u32, col: u16) -> SourcePos {
        SourcePos { line, col }
    }

    #[test]
    fn pos_to_byte_walks_chars_including_multibyte() {
        let text = "ab\ncafé x\n";
        let starts = line_start_bytes(text);
        assert_eq!(pos_to_byte(text, &starts, pos(1, 2)), 2);
        assert_eq!(pos_to_byte(text, &starts, pos(2, 4)), 3 + 5);
        assert_eq!(pos_to_byte(text, &starts, pos(1, 99)), 2);
    }

    #[test]
    fn position_lookup_reuses_cached_unicode_line_offsets() {
        let text = "aé界z\n";
        let starts = line_start_bytes(text);
        let mut lookup = PositionLookup::new(text, &starts);

        assert_eq!(lookup.byte_offset(pos(1, 3)), "aé界".len());
        assert_eq!(lookup.byte_offset(pos(1, 1)), "a".len());
        assert_eq!(lookup.byte_offset(pos(1, 4)), "aé界z".len());
        assert_eq!(lookup.lines[0].as_ref().unwrap().offsets.len(), 5);
    }

    #[test]
    fn exact_maximum_column_stays_at_that_column() {
        let text = format!("prefix\n{}", "x".repeat(70_000));
        let starts = line_start_bytes(&text);
        let expected = starts[1] + usize::from(u16::MAX);
        assert_eq!(pos_to_byte(&text, &starts, pos(2, u16::MAX)), expected);
        let mut lookup = PositionLookup::new(&text, &starts);
        assert_eq!(lookup.byte_offset(pos(2, u16::MAX)), expected);
    }

    #[test]
    fn apply_eof_edit_replaces_a_70k_last_line() {
        let text = format!("prefix\n{}", "x".repeat(70_000));
        let edit = span_to_eof(1, 0, "replacement");
        assert_eq!(apply_edits(&text, &[edit]), "replacement");
    }

    #[test]
    fn apply_single_replacement() {
        let text = "set_empire_name = { }\n";
        let edit = SpanEdit {
            range: key_token_range(pos(1, 0), "set_empire_name".len()),
            replacement: "set_name".to_string(),
        };
        assert_eq!(apply_edits(text, &[edit]), "set_name = { }\n");
    }

    #[test]
    fn apply_multiple_edits_is_order_independent() {
        let text = "aaaa bbbb\n";
        let e1 = SpanEdit {
            range: SourceRange {
                start: pos(1, 0),
                end: pos(1, 4),
            },
            replacement: "X".to_string(),
        };
        let e2 = SpanEdit {
            range: SourceRange {
                start: pos(1, 5),
                end: pos(1, 9),
            },
            replacement: "Y".to_string(),
        };
        assert_eq!(apply_edits(text, &[e1.clone(), e2.clone()]), "X Y\n");
        assert_eq!(apply_edits(text, &[e2, e1]), "X Y\n");
    }

    #[test]
    fn apply_overlapping_edits_skips_later_range_without_panicking() {
        let text = "abcdefghij";
        let earlier = span(1, 0, 1, 8, "X");
        let overlapping = span(1, 5, 1, 9, "Y");
        assert_eq!(
            apply_edits(text, &[earlier.clone(), overlapping.clone()]),
            "Xij"
        );
        assert_eq!(apply_edits(text, &[overlapping, earlier]), "Xij");
    }

    #[test]
    fn apply_adjacent_multibyte_edits_and_eof_edit() {
        let text = "é中x\n尾🙂";
        let edits = [
            span(1, 0, 1, 1, "E"),
            span(1, 1, 1, 2, "C"),
            span_to_eof(2, 1, "!"),
        ];
        assert_eq!(apply_edits(text, &edits), "ECx\n尾!");
        assert_eq!(
            apply_edits(
                text,
                &[edits[2].clone(), edits[1].clone(), edits[0].clone()]
            ),
            "ECx\n尾!"
        );
    }

    fn span(sl: u32, sc: u16, el: u32, ec: u16, repl: &str) -> SpanEdit {
        SpanEdit {
            range: SourceRange {
                start: pos(sl, sc),
                end: pos(el, ec),
            },
            replacement: repl.to_string(),
        }
    }

    fn span_to_eof(sl: u32, sc: u16, repl: &str) -> SpanEdit {
        SpanEdit {
            range: SourceRange {
                start: pos(sl, sc),
                end: EOF_POS,
            },
            replacement: repl.to_string(),
        }
    }

    #[test]
    fn plan_keeps_disjoint_edits_regardless_of_input_order() {
        let text = "aaaa bbbb\n";
        let forward = vec![("A", span(1, 0, 1, 4, "X")), ("B", span(1, 5, 1, 9, "Y"))];
        let reversed = vec![("B", span(1, 5, 1, 9, "Y")), ("A", span(1, 0, 1, 4, "X"))];
        for planned in [forward, reversed] {
            let (kept, skipped) = plan_file_edits(text, planned);
            assert!(skipped.is_empty());
            assert_eq!(kept.len(), 2);
            assert_eq!(apply_edits(text, &kept), "X Y\n");
        }
    }

    #[test]
    fn plan_skips_the_later_of_two_overlapping_edits() {
        let text = "aaaa bbbb\n";
        let planned = vec![("A", span(1, 0, 1, 6, "X")), ("B", span(1, 5, 1, 9, "Y"))];
        let (kept, skipped) = plan_file_edits(text, planned);
        assert_eq!(kept.len(), 1);
        assert_eq!(skipped, vec!["B"], "the overlapping edit is reported back");
        assert_eq!(apply_edits(text, &kept), "Xbbb\n");
    }

    #[test]
    fn plan_keeps_edits_that_only_touch_at_a_boundary() {
        let text = "aaaabbbb\n";
        let planned = vec![("A", span(1, 0, 1, 4, "X")), ("B", span(1, 4, 1, 8, "Y"))];
        let (kept, skipped) = plan_file_edits(text, planned);
        assert!(skipped.is_empty());
        assert_eq!(apply_edits(text, &kept), "XY\n");
    }

    #[test]
    fn plan_orders_across_lines_by_byte_offset() {
        let text = "one\ntwo\nthree\n";
        let planned = vec![("C", span(3, 0, 3, 5, "3")), ("A", span(1, 0, 1, 3, "1"))];
        let (kept, skipped) = plan_file_edits(text, planned);
        assert!(skipped.is_empty());
        assert_eq!(kept[0].replacement, "1");
        assert_eq!(kept[1].replacement, "3");
        assert_eq!(apply_edits(text, &kept), "1\ntwo\n3\n");
    }

    #[test]
    fn plan_of_an_empty_list_is_empty() {
        let (kept, skipped) = plan_file_edits::<&str>("x = y\n", Vec::new());
        assert!(kept.is_empty() && skipped.is_empty());
    }

    #[test]
    fn create_loc_key_fix_carries_the_key_with_no_span_edits() {
        let fix =
            SuggestedFix::create_loc_key("Create localisation key my_thing_desc", "my_thing_desc");
        assert_eq!(fix.title, "Create localisation key my_thing_desc");
        assert!(fix.edits.is_empty());
        assert_eq!(fix.create_loc_key.as_deref(), Some("my_thing_desc"));
    }

    #[test]
    fn span_edit_fixes_leave_create_loc_key_unset() {
        let replace = SuggestedFix::replace("x", key_token_range(pos(1, 0), 1), "y");
        let delete = SuggestedFix::delete("x", key_token_range(pos(1, 0), 1));
        assert_eq!(replace.create_loc_key, None);
        assert_eq!(delete.create_loc_key, None);
    }
}
