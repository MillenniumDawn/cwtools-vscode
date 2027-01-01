//! The script formatter. It refuses a file that does not parse rather than guess.

use crate::ast::{Arena, Child, ColorPrefix, Leaf, ParsedFile, SourcePos, SourceRange, Value};
use crate::fix::{EOF_POS, PositionLookup, SpanEdit, line_start_bytes, plan_file_edits};
use crate::parser::{closing_quote, parse_string};
use cwtools_string_table::string_table::StringTable;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndentStyle {
    /// What the file already has.
    Auto,
    Space,
    Tab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatOptions {
    pub indent_style: IndentStyle,
    pub indent_size: u32,
    pub max_line_width: usize,
    pub trim_trailing_whitespace: bool,
    pub insert_final_newline: bool,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            indent_style: IndentStyle::Auto,
            indent_size: 4,
            max_line_width: 120,
            trim_trailing_whitespace: true,
            insert_final_newline: true,
        }
    }
}

impl FormatOptions {
    pub fn with_editor(mut self, tab_size: u32, insert_spaces: bool) -> Self {
        self.indent_style = if insert_spaces {
            IndentStyle::Space
        } else {
            IndentStyle::Tab
        };
        self.indent_size = tab_size.clamp(1, 16);
        self
    }

    fn unit(&self, input: &str) -> String {
        match self.indent_style {
            IndentStyle::Auto => indent_of(input),
            IndentStyle::Tab => "\t".to_string(),
            IndentStyle::Space => " ".repeat(self.indent_size.clamp(1, 16) as usize),
        }
    }
}

/// One level of the indentation that most indented lines of `input` have. A tab, as in the
/// games' own script, when there are none.
fn indent_of(input: &str) -> String {
    let (mut tabs, mut spaces) = (0usize, 0usize);
    // How many lines are indented by this many spaces more than the line above.
    let mut steps = [0usize; 9];
    let mut above = 0;
    for line in input.lines() {
        let text = line.trim_start_matches([' ', '\t']);
        if text.is_empty() {
            continue;
        }
        let indent = &line[..line.len() - text.len()];
        if indent.contains('\t') {
            tabs += 1;
            continue;
        }
        spaces += usize::from(!indent.is_empty());
        if let Some(step) = steps.get_mut(indent.len().saturating_sub(above)) {
            *step += 1;
        }
        above = indent.len();
    }
    // The smaller of two steps that are as common: the other can be two levels at once.
    match (2..steps.len()).rev().max_by_key(|size| steps[*size]) {
        Some(size) if spaces > tabs && steps[size] > 0 => " ".repeat(size),
        _ => "\t".to_string(),
    }
}

/// Why the formatter left a file alone. All but parse errors are in files that parse
/// clean, so no diagnostic explains the refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FormatRefusal {
    ParseErrors,
    UnclosedQuote { line: u32 },
    StrayCharacter { line: u32, character: char },
    LongLine { line: u32 },
}

impl std::fmt::Display for FormatRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ParseErrors => f.write_str("parse errors"),
            Self::UnclosedQuote { line } => write!(f, "unclosed quote on line {line}"),
            Self::StrayCharacter { line, character } => {
                write!(f, "unexpected {character:?} on line {line}")
            }
            Self::LongLine { line } => {
                write!(f, "line {line} is longer than {} characters", u16::MAX)
            }
        }
    }
}

pub fn format_text(
    input: &str,
    table: &StringTable,
    opts: &FormatOptions,
) -> Result<String, FormatRefusal> {
    let bom = input.starts_with('\u{FEFF}');
    let body = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let parsed = parse_ok(body, table)?;
    let mut printed = print_file(body, table, &parsed, opts);
    if opts.insert_final_newline || body.ends_with('\n') {
        printed.push_str(newline_of(body));
    }
    if bom {
        printed.insert(0, '\u{FEFF}');
    }
    let formatted_body = printed.strip_prefix('\u{FEFF}').unwrap_or(&printed);
    parse_ok(formatted_body, table)?;
    Ok(printed)
}

pub fn format_edits(
    input: &str,
    table: &StringTable,
    opts: &FormatOptions,
) -> Result<Vec<SpanEdit>, FormatRefusal> {
    let formatted = format_text(input, table, opts)?;
    Ok(format_edits_from_formatted_text(input, formatted))
}

pub fn format_edits_from_formatted_text(input: &str, formatted: String) -> Vec<SpanEdit> {
    if formatted == input {
        return Vec::new();
    }
    vec![whole_file_edit(formatted)]
}

pub fn format_range_edits(
    input: &str,
    table: &StringTable,
    opts: &FormatOptions,
    range: SourceRange,
) -> Result<Vec<SpanEdit>, FormatRefusal> {
    let parsed = parse_ok(input, table)?;
    let mut positions = PositionLookup::new(input, &line_start_bytes(input));
    let range_start = positions.byte_offset(range.start);
    let range_end = positions.byte_offset(range.end);
    if range_start == 0 && range_end >= input.len() {
        return format_edits(input, table, opts);
    }
    let (indent, slice) = select_span(
        &parsed.arena,
        &parsed.root_children,
        0,
        range_start,
        range_end,
        input,
        &mut positions,
    );
    if slice.is_empty() {
        return Ok(Vec::new());
    }
    let first = child_span(&parsed.arena, &slice[0]);
    let last = child_span(&parsed.arena, &slice[slice.len() - 1]);
    let start = SourcePos {
        line: first.start.line,
        col: if input.starts_with('\u{FEFF}') && first.start.line == 1 {
            1
        } else {
            0
        },
    };
    let replace_from = positions.byte_offset(start);
    let replace_to = positions.byte_offset(last.end);
    let mut printer = Printer::new(input, table, &parsed.arena, opts, indent);
    printer.emit_children(slice);
    let mut replacement = printer.out;
    if opts.trim_trailing_whitespace {
        while replacement.ends_with(' ') || replacement.ends_with('\t') {
            replacement.pop();
        }
    }
    let original = input.get(replace_from..replace_to).unwrap_or("");
    if replacement == original {
        return Ok(Vec::new());
    }
    let mut formatted = String::with_capacity(input.len() + replacement.len());
    formatted.push_str(input.get(..replace_from).unwrap_or(""));
    formatted.push_str(&replacement);
    formatted.push_str(input.get(replace_to..).unwrap_or(""));
    let formatted_body = formatted.strip_prefix('\u{FEFF}').unwrap_or(&formatted);
    parse_ok(formatted_body, table)?;
    let (kept, _) = plan_file_edits(
        input,
        vec![(
            (),
            SpanEdit {
                range: SourceRange {
                    start,
                    end: last.end,
                },
                replacement,
            },
        )],
    );
    Ok(kept)
}

fn parse_ok(input: &str, table: &StringTable) -> Result<ParsedFile, FormatRefusal> {
    let parsed = parse_string(input, table);
    if !parsed.errors.is_empty() {
        return Err(FormatRefusal::ParseErrors);
    }
    // Printing would join the unclosed leaf-value quote into the next lines;
    // refuse rather than corrupt.
    if let Some(line) = parsed.unclosed_leaf_value_quote_line {
        return Err(FormatRefusal::UnclosedQuote { line });
    }
    // The tree does not hold it, so printing would delete it.
    if let Some((line, character)) = parsed.stray_character {
        return Err(FormatRefusal::StrayCharacter { line, character });
    }
    if let Some(line) = line_past_the_last_column(&parsed.arena) {
        return Err(FormatRefusal::LongLine { line });
    }
    Ok(parsed)
}

/// The first line with a key or a value past the last column a [`SourcePos`] can name, so
/// that its text cannot be copied.
fn line_past_the_last_column(arena: &Arena) -> Option<u32> {
    let leaves = arena
        .leaves
        .iter()
        .flat_map(|leaf| [leaf.pos.start, leaf.value_pos.start, leaf.value_pos.end]);
    let values = arena.leaf_values.iter().map(|value| value.pos.end);
    let params = arena.conditional_params.iter().map(|param| param.pos.end);
    leaves
        .chain(values)
        .chain(params)
        .find(|pos| pos.col == u16::MAX)
        .map(|pos| pos.line)
}

fn newline_of(input: &str) -> &'static str {
    if input.contains("\r\n") { "\r\n" } else { "\n" }
}

fn whole_file_edit(formatted: String) -> SpanEdit {
    SpanEdit {
        range: SourceRange {
            start: SourcePos { line: 1, col: 0 },
            end: EOF_POS,
        },
        replacement: formatted,
    }
}

fn print_file(
    input: &str,
    table: &StringTable,
    parsed: &ParsedFile,
    opts: &FormatOptions,
) -> String {
    let mut printer = Printer::new(input, table, &parsed.arena, opts, 0);
    printer.emit_children(&parsed.root_children);
    printer.keep_trailing_whitespace_after(parsed.root_children.last());
    if opts.trim_trailing_whitespace {
        while printer.out.ends_with(' ') || printer.out.ends_with('\t') {
            printer.out.pop();
        }
    }
    printer.out
}

fn select_span<'a>(
    arena: &'a Arena,
    children: &'a [Child],
    indent: u32,
    range_start: usize,
    range_end: usize,
    input: &str,
    positions: &mut PositionLookup<'_>,
) -> (u32, &'a [Child]) {
    for child in children {
        let Some(clause) = arena.keyed_clause(child) else {
            continue;
        };
        let Child::Leaf(i) = child else { continue };
        let leaf = &arena.leaves[*i as usize];
        let Some(open) = find_open_brace(input, leaf.value_pos, positions) else {
            continue;
        };
        let close = positions.byte_offset(leaf.pos.end);
        if range_start > open && range_end <= close {
            let (indent, inside) = select_span(
                arena,
                clause.children,
                indent + 1,
                range_start,
                range_end,
                input,
                positions,
            );
            let Some(first) = inside.first() else {
                return (indent, inside);
            };
            let start = positions.byte_offset(child_span(arena, first).start);
            // Otherwise the edit has to reprint this block too, see below.
            if input[open..start].contains('\n') {
                return (indent, inside);
            }
        }
    }
    let mut first = None;
    let mut last = 0usize;
    for (i, child) in children.iter().enumerate() {
        let span = child_span(arena, child);
        let s = positions.byte_offset(span.start);
        let e = positions.byte_offset(span.end);
        if s < range_end && range_start < e {
            if first.is_none() {
                first = Some(i);
            }
            last = i;
        }
    }
    let Some(mut first) = first else {
        return (indent, &[]);
    };
    // The edit starts at column 0, so it has to reprint everything on that line.
    while first > 0 && on_one_line(arena, &children[first - 1], &children[first]) {
        first -= 1;
    }
    (indent, &children[first..=last])
}

fn on_one_line(arena: &Arena, prev: &Child, next: &Child) -> bool {
    child_span(arena, prev).end.line == child_span(arena, next).start.line
}

fn child_span(arena: &Arena, child: &Child) -> SourceRange {
    match child {
        Child::Leaf(i) => {
            let leaf = &arena.leaves[*i as usize];
            SourceRange {
                start: leaf.pos.start,
                end: leaf.value_pos.end,
            }
        }
        Child::LeafValue(i) => arena.leaf_values[*i as usize].pos,
        Child::Comment(i) => arena.comments[*i as usize].pos,
        Child::ConditionalParam(i) => arena.conditional_params[*i as usize].pos,
    }
}

fn find_open_brace(
    input: &str,
    value_pos: SourceRange,
    positions: &mut PositionLookup<'_>,
) -> Option<usize> {
    let s = positions.byte_offset(value_pos.start);
    let e = positions.byte_offset(value_pos.end).min(input.len());
    let s = s.min(e);
    input[s..e].find('{').map(|i| s + i)
}

fn source_slice<'a>(
    input: &'a str,
    positions: &mut PositionLookup<'_>,
    range: SourceRange,
) -> &'a str {
    let s = positions.byte_offset(range.start);
    let e = positions.byte_offset(range.end).min(input.len());
    let s = s.min(e);
    input[s..e].trim()
}

/// The parser skips a comment that stands between an operator and its value.
fn comments_between_tokens(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .filter_map(|line| line.find('#').map(|start| &line[start..]))
}

fn advance_char(width: usize, ch: char, tab_size: usize) -> usize {
    if ch == '\t' {
        width + tab_size - width % tab_size
    } else if ch == '\n' {
        0
    } else {
        width + 1
    }
}

fn advance_text(mut width: usize, text: &str, tab_size: usize) -> usize {
    for ch in text.chars() {
        width = advance_char(width, ch, tab_size);
    }
    width
}

struct Printer<'a> {
    input: &'a str,
    table: &'a StringTable,
    arena: &'a Arena,
    opts: &'a FormatOptions,
    out: String,
    indent: u32,
    newline: &'static str,
    positions: PositionLookup<'a>,
    unit: String,
    tab_size: usize,
    line_width: usize,
    /// Set while `emit_one_line_block` tries a block on one line.
    one_line: bool,
}

impl<'a> Printer<'a> {
    fn new(
        input: &'a str,
        table: &'a StringTable,
        arena: &'a Arena,
        opts: &'a FormatOptions,
        indent: u32,
    ) -> Self {
        Self {
            input,
            table,
            arena,
            opts,
            out: String::new(),
            indent,
            newline: newline_of(input),
            positions: PositionLookup::new(input, &line_start_bytes(input)),
            unit: opts.unit(input),
            tab_size: opts.indent_size.clamp(1, 16) as usize,
            line_width: 0,
            one_line: false,
        }
    }

    fn emit_children(&mut self, children: &[Child]) {
        for (i, child) in children.iter().enumerate() {
            if self.is_eol_comment(children, i)
                || (i > 0 && self.continues_row(&children[i - 1], child))
            {
                self.push_char(' ');
                self.emit_child(child);
                continue;
            }
            if i > 0 {
                let previous = &children[i - 1];
                self.keep_trailing_whitespace_after(Some(previous));
                self.push_newline();
                if self.had_blank_line(previous, child) {
                    let blank_line = SourcePos {
                        line: child_span(self.arena, previous).end.line + 1,
                        col: 0,
                    };
                    let blank_line = self.positions.byte_offset(blank_line);
                    self.keep_trailing_whitespace(blank_line);
                    self.push_newline();
                }
            }
            self.write_indent();
            self.emit_child(child);
        }
    }

    fn emit_child(&mut self, child: &Child) {
        match child {
            Child::Leaf(i) => self.emit_leaf(*i),
            Child::LeafValue(i) => self.emit_leaf_value(*i),
            Child::ConditionalParam(i) => {
                self.emit_from_range(self.arena.conditional_params[*i as usize].pos);
            }
            Child::Comment(i) => {
                let arena = self.arena;
                if let Some(text) = arena.comment_text(&arena.comments[*i as usize]) {
                    // The text runs up to the `\n`, so it holds the `\r` of a CRLF.
                    self.push_str(text.trim_end_matches('\r'));
                }
            }
        }
    }

    fn emit_leaf(&mut self, idx: u32) {
        let leaf = &self.arena.leaves[idx as usize];
        let (key, before_value) = self.leaf_head(leaf);
        for comment in comments_between_tokens(before_value) {
            self.push_str(comment);
            self.push_newline();
            self.write_indent();
        }
        self.push_str(key);
        self.push_char(' ');
        self.push_str(leaf.op.as_str());
        self.push_char(' ');
        self.emit_value(&leaf.value, leaf.value_pos, leaf.color_prefix);
    }

    /// The key as written, and the text between it and the value.
    fn leaf_head(&mut self, leaf: &Leaf) -> (&'a str, &'a str) {
        let start = self.positions.byte_offset(leaf.pos.start);
        let end = self.positions.byte_offset(leaf.value_pos.start);
        let head = &self.input[start..end];
        let key_len = match head.strip_prefix('"') {
            Some(rest) => 1 + closing_quote(rest).map_or(rest.len(), |quote| quote + 1),
            None => self
                .table
                .with_string(leaf.key.normal, str::len)
                .unwrap_or_default(),
        };
        head.split_at(key_len)
    }

    fn emit_leaf_value(&mut self, idx: u32) {
        let lv = &self.arena.leaf_values[idx as usize];
        self.emit_value(&lv.value, lv.pos, lv.color_prefix);
    }

    fn emit_value(&mut self, value: &Value, pos: SourceRange, color_prefix: Option<ColorPrefix>) {
        match value {
            Value::Clause(children) => self.emit_clause(children, pos, color_prefix),
            _ => self.emit_from_range(pos),
        }
    }

    fn emit_clause(
        &mut self,
        children: &[Child],
        pos: SourceRange,
        color_prefix: Option<ColorPrefix>,
    ) {
        let prefix = color_prefix.map(|prefix| match prefix {
            ColorPrefix::Rgb => "rgb",
            ColorPrefix::Hsv => "hsv",
            ColorPrefix::Hsv360 => "hsv360",
        });
        if let Some(prefix) = prefix {
            self.push_str(prefix);
            self.push_char(' ');
        }
        self.push_char('{');
        if children.is_empty() {
            self.push_str(" }");
            return;
        }
        let rendered_values = self
            .are_bare_values(children)
            .then(|| self.rendered_values(children));
        if let Some(values) = rendered_values.as_deref()
            && self.can_inline(values)
        {
            self.push_char(' ');
            for (i, value) in values.iter().enumerate() {
                if i > 0 {
                    self.push_char(' ');
                }
                self.push_str(value);
            }
            self.push_str(" }");
            return;
        }
        if rendered_values.is_none() && self.emit_one_line_block(children, pos) {
            return;
        }
        if let Some(open) = find_open_brace(self.input, pos, &mut self.positions) {
            self.keep_trailing_whitespace(open + 1);
        }
        self.push_newline();
        if self.one_line {
            // The newline rejects the enclosing block; expanding here too costs 2^depth.
            return;
        }
        self.indent += 1;
        if let Some(values) = rendered_values {
            self.emit_wrapped_values(&values);
        } else {
            self.emit_children(children);
        }
        self.indent -= 1;
        self.keep_trailing_whitespace_after(children.last());
        self.push_newline();
        self.write_indent();
        self.push_char('}');
    }

    /// Keeps `{ x = 2000 y = 1100 }` on one line when the source has it on one
    /// line, it holds no comments and it still fits the width. Nested blocks
    /// were on that line too, so they stay inline the same way.
    fn emit_one_line_block(&mut self, children: &[Child], pos: SourceRange) -> bool {
        if pos.start.line != pos.end.line
            || !children
                .iter()
                .all(|child| matches!(child, Child::Leaf(_) | Child::LeafValue(_)))
        {
            return false;
        }
        let (mark, width) = (self.out.len(), self.line_width);
        let enclosing = std::mem::replace(&mut self.one_line, true);
        for child in children {
            self.push_char(' ');
            self.emit_child(child);
        }
        self.one_line = enclosing;
        self.push_str(" }");
        if self.line_width <= self.opts.max_line_width && !self.out[mark..].contains('\n') {
            return true;
        }
        self.out.truncate(mark);
        self.line_width = width;
        false
    }

    fn can_inline(&self, values: &[&str]) -> bool {
        let mut width = advance_char(self.line_width, ' ', self.tab_size);
        for (i, value) in values.iter().enumerate() {
            if i > 0 {
                width = advance_char(width, ' ', self.tab_size);
            }
            width = advance_text(width, value, self.tab_size);
        }
        width = advance_text(width, " }", self.tab_size);
        width <= self.opts.max_line_width
    }

    fn are_bare_values(&self, children: &[Child]) -> bool {
        children
            .windows(2)
            .all(|pair| !self.had_blank_line(&pair[0], &pair[1]))
            && children.iter().all(|c| match c {
                Child::LeafValue(i) => {
                    !matches!(self.arena.leaf_values[*i as usize].value, Value::Clause(_))
                }
                // A conditional boundary renders like the bare value it used
                // to parse as, so value lists keep their inline shape.
                Child::ConditionalParam(_) => true,
                _ => false,
            })
    }

    fn rendered_values(&mut self, children: &[Child]) -> Vec<&'a str> {
        children
            .iter()
            .map(|child| {
                source_slice(
                    self.input,
                    &mut self.positions,
                    child_span(self.arena, child),
                )
            })
            .collect()
    }

    fn emit_wrapped_values(&mut self, values: &[&str]) {
        for (i, value) in values.iter().enumerate() {
            if i == 0 {
                self.write_indent();
            } else {
                let next_width = advance_text(
                    advance_char(self.line_width, ' ', self.tab_size),
                    value,
                    self.tab_size,
                );
                if next_width <= self.opts.max_line_width {
                    self.push_char(' ');
                } else {
                    self.push_newline();
                    self.write_indent();
                }
            }
            self.push_str(value);
        }
    }

    fn emit_from_range(&mut self, range: SourceRange) {
        let slice = source_slice(self.input, &mut self.positions, range);
        self.push_str(slice);
    }

    fn write_indent(&mut self) {
        for _ in 0..self.indent {
            self.out.push_str(&self.unit);
            self.line_width = advance_text(self.line_width, &self.unit, self.tab_size);
        }
    }

    fn push_char(&mut self, ch: char) {
        self.out.push(ch);
        self.line_width = advance_char(self.line_width, ch, self.tab_size);
    }

    fn push_str(&mut self, text: &str) {
        self.out.push_str(text);
        self.line_width = advance_text(self.line_width, text, self.tab_size);
    }

    /// With trimming off, prints the whitespace from the byte `start` of the source up to the
    /// end of that line, if there is nothing else.
    fn keep_trailing_whitespace(&mut self, start: usize) {
        if self.opts.trim_trailing_whitespace {
            return;
        }
        let rest = self.input[start..].split('\n').next().unwrap_or_default();
        if rest.trim().is_empty() {
            self.push_str(rest.trim_end_matches('\r'));
        }
    }

    fn keep_trailing_whitespace_after(&mut self, child: Option<&Child>) {
        if let Some(child) = child {
            let end = self
                .positions
                .byte_offset(child_span(self.arena, child).end);
            self.keep_trailing_whitespace(end);
        }
    }

    fn push_newline(&mut self) {
        if self.opts.trim_trailing_whitespace {
            while self.out.ends_with(' ') || self.out.ends_with('\t') {
                self.out.pop();
            }
            let line = self
                .out
                .rsplit_once('\n')
                .map_or(self.out.as_str(), |(_, line)| line);
            self.line_width = advance_text(0, line, self.tab_size);
        }
        self.push_str(self.newline);
    }

    fn is_eol_comment(&self, children: &[Child], i: usize) -> bool {
        if i == 0 {
            return false;
        }
        let Child::Comment(_) = children[i] else {
            return false;
        };
        on_one_line(self.arena, &children[i - 1], &children[i])
    }

    /// Whether `next` belongs to a top-level row of values such as `1 2 3030 3133` in HOI4
    /// `map/railways.txt`, where each line is a record.
    fn continues_row(&self, prev: &Child, next: &Child) -> bool {
        self.indent == 0
            && (matches!(prev, Child::LeafValue(_)) || matches!(next, Child::LeafValue(_)))
            && on_one_line(self.arena, prev, next)
    }

    fn had_blank_line(&self, prev: &Child, next: &Child) -> bool {
        let prev = child_span(self.arena, prev);
        let next = child_span(self.arena, next);
        next.start.line > prev.end.line.saturating_add(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Child, Operator};

    #[derive(Debug, PartialEq)]
    enum AstChild {
        Comment(String),
        ConditionalParam {
            name: Option<String>,
            negated: bool,
        },
        LeafValue {
            color: Option<ColorPrefix>,
            value: AstValue,
        },
        Leaf {
            key: String,
            operator: Operator,
            color: Option<ColorPrefix>,
            value: AstValue,
        },
    }

    #[derive(Debug, PartialEq)]
    enum AstValue {
        String(String),
        QuotedString(String),
        Float(u64),
        Int(i64),
        Bool(bool),
        Clause(Vec<AstChild>),
    }

    fn table() -> StringTable {
        StringTable::new()
    }

    /// The defaults with a fixed indentation, because most sources here have none.
    fn spaces() -> FormatOptions {
        FormatOptions {
            indent_style: IndentStyle::Space,
            ..FormatOptions::default()
        }
    }

    fn fmt(input: &str) -> String {
        format_text(input, &table(), &spaces()).expect("parse")
    }

    fn fmt_opts(input: &str, opts: FormatOptions) -> String {
        format_text(input, &table(), &opts).expect("parse")
    }

    #[test]
    fn conditional_blocks_with_glued_closers_keep_their_ast_through_formatting() {
        let input = "my_effect = {\n\t[[A] count = 3]\n\t[[B] [[C] flag = yes]]\n}\n";
        let formatted = fmt(input);
        assert_eq!(ast_signature(&formatted), ast_signature(input));
        assert_eq!(fmt(&formatted), formatted);
    }

    #[test]
    fn unclosed_quote_leafvalue_that_would_break_a_clause_is_not_formatable() {
        let input = "n = { \"Falke\n Adler }";
        assert_eq!(
            format_text(input, &table(), &FormatOptions::default()),
            Err(FormatRefusal::UnclosedQuote { line: 1 }),
            "the formatter must refuse output that reparses with errors"
        );
        assert_eq!(
            format_range_edits(
                input,
                &table(),
                &FormatOptions::default(),
                SourceRange {
                    start: SourcePos { line: 1, col: 5 },
                    end: SourcePos { line: 2, col: 7 },
                },
            ),
            Err(FormatRefusal::UnclosedQuote { line: 1 })
        );

        let paired = "n = {\n \"a\n \"b\n \"c\n \"d\n}";
        assert_eq!(
            format_text(paired, &table(), &FormatOptions::default()),
            Err(FormatRefusal::UnclosedQuote { line: 2 }),
            "unclosed quotes must not be paired by the printer into different values, \
             and the refusal names the first one"
        );
    }

    #[test]
    fn a_character_the_parser_skips_is_not_deleted() {
        for (source, line, character) in [
            ("a = b = c\n", 1, '='),
            ("a # why\n= 1\n", 2, '='),
            ("a = b\u{2013}c\n", 1, '\u{2013}'),
        ] {
            assert_eq!(
                format_text(source, &table(), &FormatOptions::default()),
                Err(FormatRefusal::StrayCharacter { line, character }),
                "{source:?}"
            );
        }
        let refusal = FormatRefusal::StrayCharacter {
            line: 2,
            character: '=',
        };
        assert_eq!(refusal.to_string(), "unexpected '=' on line 2");
    }

    /// A column stops at `u16::MAX`, so the ends of such a value would be guesses.
    #[test]
    fn a_line_with_a_value_past_the_last_column_is_not_formatable() {
        let long = format!("a = 1\nb = {{ {}c = 1.50 }}\n", "x ".repeat(33_000));
        assert_eq!(
            format_text(&long, &table(), &FormatOptions::default()),
            Err(FormatRefusal::LongLine { line: 2 })
        );
    }

    /// The lines inside belong to the string, so they keep their own indent.
    #[test]
    fn a_quoted_value_that_spans_lines_is_printed_as_written() {
        let input = "a = {\nb = \"\n  add = \\\"x\\\"\n\t\ty = 1\n\"\n}\n";
        let expected = "a = {\n    b = \"\n  add = \\\"x\\\"\n\t\ty = 1\n\"\n}\n";
        assert_eq!(fmt(input), expected);
        assert_eq!(fmt(expected), expected);
    }

    #[test]
    fn quoted_key_characters_are_not_unclosed_quotes_to_the_formatter() {
        // `KEY_CHAR` includes `"`, so `foo"bar` is one bare key that never
        // opens a string literal; a quote scanner would wrongly refuse it.
        let input = "foo\"bar = x\nother = 1\n";
        assert_eq!(fmt(input), input);
    }

    fn display_width(line: &str, tab_size: usize) -> usize {
        line.chars()
            .fold(0, |width, ch| advance_char(width, ch, tab_size))
    }

    fn ast_signature(input: &str) -> Vec<AstChild> {
        let table = table();
        let parsed = parse_string(input, &table);
        ast_children(&parsed.arena, &parsed.root_children, &table)
    }

    fn ast_children(arena: &Arena, children: &[Child], table: &StringTable) -> Vec<AstChild> {
        children
            .iter()
            .map(|child| ast_child(arena, child, table))
            .collect()
    }

    fn ast_child(arena: &Arena, child: &Child, table: &StringTable) -> AstChild {
        match child {
            Child::Comment(i) => AstChild::Comment(
                arena
                    .comment_text(&arena.comments[*i as usize])
                    .unwrap_or_default()
                    .to_string(),
            ),
            Child::ConditionalParam(i) => {
                let param = &arena.conditional_params[*i as usize];
                AstChild::ConditionalParam {
                    name: param
                        .name
                        .map(|name| table.get_string(name.normal).unwrap_or_default()),
                    negated: param.negated,
                }
            }
            Child::LeafValue(i) => {
                let leaf_value = &arena.leaf_values[*i as usize];
                AstChild::LeafValue {
                    color: leaf_value.color_prefix,
                    value: ast_value(arena, &leaf_value.value, table),
                }
            }
            Child::Leaf(i) => {
                let leaf = &arena.leaves[*i as usize];
                let key = table.get_string(leaf.key.normal).unwrap_or_default();
                AstChild::Leaf {
                    key,
                    operator: leaf.op,
                    color: leaf.color_prefix,
                    value: ast_value(arena, &leaf.value, table),
                }
            }
        }
    }

    fn ast_value(arena: &Arena, value: &Value, table: &StringTable) -> AstValue {
        match value {
            Value::Clause(children) => AstValue::Clause(ast_children(arena, children, table)),
            Value::String(t) => AstValue::String(table.get_string(t.normal).unwrap_or_default()),
            Value::QString(t) => {
                AstValue::QuotedString(table.get_string(t.normal).unwrap_or_default())
            }
            Value::Float(f) => AstValue::Float(f.to_bits()),
            Value::Int(i) => AstValue::Int(*i),
            Value::Bool(value) => AstValue::Bool(*value),
        }
    }

    #[test]
    fn badly_indented_file_normalizes_and_keeps_ast() {
        let src = "root={\n a=1\n\tb = {\n x=2\n}\n}\n";
        let out = fmt(src);
        assert_eq!(
            out,
            "root = {\n    a = 1\n    b = {\n        x = 2\n    }\n}\n"
        );
        assert_eq!(ast_signature(src), ast_signature(&out));
    }

    #[test]
    fn format_twice_is_idempotent() {
        let once = fmt("foo={\nbar=1\n}\n");
        let twice = fmt(&once);
        assert_eq!(once, twice);
    }

    #[test]
    fn formatting_preserves_float_and_integer_variants() {
        let input = "fraction = 1.0\ninteger = 1\n";
        let formatted = fmt(input);

        assert_eq!(formatted, input);
        assert_eq!(ast_signature(input), ast_signature(&formatted));
        assert_ne!(
            ast_signature("number = 1.0\n"),
            ast_signature("number = 1\n")
        );
    }

    fn generated_round_trip_input(seed: u64) -> String {
        let mut state = seed.wrapping_add(1);
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let newline = "\n";
        let mut input = format!("# generated seed {seed}{newline}");
        let operators = ["=", "==", "?=", ">="];

        for index in 0..24 {
            let choice = next() % 7;
            let key = format!("key_{index}");
            let op = operators[(next() as usize) % operators.len()];
            match choice {
                0 => input.push_str(&format!("{key} {op} yes{newline}")),
                1 => input.push_str(&format!("{key} {op} {}{newline}", next() % 1000)),
                2 => input.push_str(&format!(
                    "{key} {op} {}.{}{newline}",
                    next() % 1000,
                    next() % 10
                )),
                3 => input.push_str(&format!("{key} {op} \"value_{:x}\"{newline}", next())),
                4 => input.push_str(&format!(
                    "{key} {op} {{ nested = {}; flag = no }}{newline}",
                    next() % 100
                )),
                5 => {
                    let color = ["rgb", "hsv", "hsv360"][(next() as usize) % 3];
                    input.push_str(&format!(
                        "{key} {op} {color} {{ {} {} {} }}{newline}",
                        next() % 256,
                        next() % 256,
                        next() % 256
                    ));
                }
                _ => input.push_str(&format!("{key} {op} bare_value{newline}")),
            }
        }

        input
    }

    #[test]
    fn generated_format_parse_round_trip_preserves_ast() {
        for seed in 0..128 {
            let input = generated_round_trip_input(seed);
            let parsed = parse_string(&input, &table());
            assert!(
                parsed.errors.is_empty(),
                "generated input for seed {seed}: {input}"
            );

            let formatted = fmt(&input);
            let reparsed = parse_string(&formatted, &table());
            assert!(
                reparsed.errors.is_empty(),
                "formatted input for seed {seed}: {formatted}"
            );
            assert_eq!(
                ast_signature(&input),
                ast_signature(&formatted),
                "seed {seed}"
            );
        }
    }

    /// The formatter adds a missing `=` before a block and moves a comment that stands before a
    /// value. Every other character it accepts stays, but for whitespace.
    #[test]
    fn formatting_random_tokens_loses_nothing() {
        const TOKENS: [&str; 34] = [
            "a",
            "b_1",
            "1.50",
            "-2",
            "yes",
            "=",
            "=",
            "=",
            "=",
            "==",
            "!=",
            "<",
            "?=",
            "{",
            "{",
            "{",
            "}",
            "}",
            "}",
            "\"q\"",
            "\"q # r\"",
            "\"",
            "\\\"",
            "#",
            "# c",
            "\n",
            "\r\n",
            "\t",
            "rgb {",
            "[[P]",
            "[[!P]",
            "]",
            "@\\[",
            "\u{2013}",
        ];
        let mut formatted = 0;
        for seed in 1..=4_000u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut next = |limit: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state % limit as u64) as usize
            };
            let comments = next(2) == 0;
            let mut input = String::new();
            let mut open = 0;
            for _ in 0..next(24) + 1 {
                let token = TOKENS[next(TOKENS.len())];
                if (token == "}" && open == 0) || (token.starts_with('#') && !comments) {
                    continue;
                }
                open += token.matches('{').count();
                open -= token.matches('}').count();
                input.push_str(token);
                input.push_str(["", " ", " ", "\n"][next(4)]);
            }
            input.push_str(&"\n}".repeat(open));
            let options = FormatOptions {
                indent_style: [IndentStyle::Auto, IndentStyle::Space, IndentStyle::Tab][next(3)],
                max_line_width: [8, 120][next(2)],
                trim_trailing_whitespace: next(2) == 0,
                insert_final_newline: next(2) == 0,
                ..FormatOptions::default()
            };
            let Ok(output) = format_text(&input, &table(), &options) else {
                continue;
            };
            formatted += 1;
            assert_eq!(
                format_text(&output, &table(), &options).as_ref(),
                Ok(&output),
                "{input:?}, formatted twice"
            );

            let lines = input.matches('\n').count() + 1;
            let first = next(lines) + 1;
            let last = first + next(lines - first + 1);
            let [start, end] = [first, last].map(|line| SourcePos {
                line: line as u32,
                col: next(8) as u16,
            });
            let range = SourceRange { start, end };
            let edits = format_range_edits(&input, &table(), &options, range).expect("parse");
            let text_of = |text: &str| {
                let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                if !comments {
                    return text.replace("={", "{");
                }
                let mut characters: Vec<char> = text.replace('=', "").chars().collect();
                characters.sort_unstable();
                characters.into_iter().collect()
            };
            for result in [output, crate::fix::apply_edits(&input, &edits)] {
                assert_eq!(text_of(&result), text_of(&input), "{input:?}, {range:?}");
            }
        }
        assert!(formatted > 400, "only {formatted} inputs parse");
    }

    #[test]
    fn tabs_vs_spaces() {
        let src = "a = {\n b = 1\n}\n";
        let spaces = fmt_opts(src, spaces());
        let tabs = fmt_opts(
            src,
            FormatOptions {
                indent_style: IndentStyle::Tab,
                ..FormatOptions::default()
            },
        );
        assert!(spaces.contains("    b = 1"));
        assert!(tabs.contains("\tb = 1"));
        assert_ne!(spaces, tabs);
    }

    #[test]
    fn auto_indent_is_the_one_most_lines_have() {
        let auto = FormatOptions {
            indent_style: IndentStyle::Auto,
            ..FormatOptions::default()
        };
        for (source, unit) in [
            ("a = {\n\tb = {\n\t\tc=1\n    }\n}\n", "\t"),
            ("a = {\n  b = {\n    c=1\n  }\n\td=1\n}\n", "  "),
            (
                "a = {\n    b = {\n        c=1\n      # note\n    }\n}\n",
                "    ",
            ),
            ("a = {\n  b = {\n      c=1\n  }\n}\n", "  "),
            ("a = {\nb = {\nc=1\n}\n}\n", "\t"),
            ("a = {\n b = {\n\n  c=1\n }\n}\n", "\t"),
        ] {
            let formatted = fmt_opts(source, auto);
            for (level, key) in ["a =", "b =", "c ="].into_iter().enumerate() {
                let line = format!("{}{key}", unit.repeat(level));
                assert!(
                    formatted.lines().any(|l| l.starts_with(&line)),
                    "{source:?} became {formatted:?}"
                );
            }
            assert_eq!(fmt_opts(&formatted, auto), formatted, "{source:?}");
        }
    }

    #[test]
    fn indent_size() {
        let src = "a = {\n b = 1\n}\n";
        let two = fmt_opts(
            src,
            FormatOptions {
                indent_size: 2,
                ..spaces()
            },
        );
        assert!(two.contains("  b = 1"));
        assert!(!two.contains("    b = 1"));
    }

    #[test]
    fn trailing_whitespace_goes_only_when_it_is_to_be_trimmed() {
        let keep = FormatOptions {
            trim_trailing_whitespace: false,
            ..spaces()
        };
        for newline in ["\n", "\r\n"] {
            let src = "a = { \n\tx = 1\t \n  \n\n\ty = { z = 1 }  \n\tb = 1 \n\t# note \n\tc = rgb {  \n\t\td = 2  \n\t} \n\n\te = 3\n}  \nf = 4 "
                .replace('\n', newline);
            let kept = "a = { \n    x = 1\t \n  \n    y = { z = 1 }  \n    b = 1 \n    # note \n    c = rgb {  \n        d = 2  \n    } \n\n    e = 3\n}  \nf = 4 \n"
                .replace('\n', newline);
            assert_eq!(fmt_opts(&src, keep), kept);
            assert_eq!(fmt_opts(&kept, keep), kept, "formatting is idempotent");

            let trimmed = fmt(&src);
            assert_eq!(
                trimmed.lines().map(str::trim_end).collect::<Vec<_>>(),
                trimmed.lines().collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn insert_final_newline() {
        let src = "foo = 1";
        let with = fmt_opts(src, FormatOptions::default());
        let without = fmt_opts(
            src,
            FormatOptions {
                insert_final_newline: false,
                ..FormatOptions::default()
            },
        );
        assert_eq!(with, "foo = 1\n");
        assert_eq!(without, "foo = 1");
        let options = FormatOptions {
            insert_final_newline: false,
            ..FormatOptions::default()
        };
        assert_eq!(fmt_opts("foo=1\r\n", options), "foo = 1\r\n", "not removed");
    }

    #[test]
    fn parse_error_is_refused() {
        let table = table();
        assert_eq!(
            format_text("foo = {", &table, &FormatOptions::default()),
            Err(FormatRefusal::ParseErrors)
        );
        assert_eq!(
            format_edits("foo = {", &table, &FormatOptions::default()),
            Err(FormatRefusal::ParseErrors)
        );
    }

    #[test]
    fn comments_stay_in_sibling_order() {
        let src = "# head\nfoo = 1 # eol\nbar = 2\n";
        let out = fmt(src);
        assert!(out.contains("# head"));
        assert!(out.contains("foo = 1 # eol"));
        assert_eq!(ast_signature(src), ast_signature(&out));
    }

    /// The parser skips a comment there, so the tree does not hold it.
    #[test]
    fn a_comment_between_a_key_and_its_value_moves_above_the_entry() {
        for (source, expected) in [
            ("a = # why\n1\n", "# why\na = 1\n"),
            (
                "a = # one\n\n\t# two\n{\n\tb = 1\n}\n",
                "# one\n# two\na = {\n    b = 1\n}\n",
            ),
            (
                "root = {\n\ta = 1 b = # why\n\t{ 1 2 }\n}\n",
                "root = {\n    a = 1\n    # why\n    b = { 1 2 }\n}\n",
            ),
            (
                "c = # why\nrgb { 1 2 3 } # end\n",
                "# why\nc = rgb { 1 2 3 } # end\n",
            ),
            (
                "\"a # b\" = # why\n\"c # d\"\n",
                "# why\n\"a # b\" = \"c # d\"\n",
            ),
            ("a = # why\r\n1\r\n", "# why\r\na = 1\r\n"),
        ] {
            assert_eq!(fmt(source), expected, "{source:?}");
            assert_eq!(fmt(expected), expected, "formatting is idempotent");
        }
    }

    #[test]
    fn range_format_keeps_a_comment_between_a_key_and_its_value() {
        let src = "root = {\nfoo=1\nbar= # why\n2\n}\n";
        let range = SourceRange {
            start: SourcePos { line: 3, col: 0 },
            end: SourcePos { line: 4, col: 1 },
        };
        let edits = format_range_edits(src, &table(), &spaces(), range).expect("parse");
        assert_eq!(
            crate::fix::apply_edits(src, &edits),
            "root = {\nfoo=1\n    # why\n    bar = 2\n}\n"
        );
    }

    /// The edit starts at column 0, so it has to print what stands before the selection.
    #[test]
    fn range_format_keeps_a_block_that_opens_on_the_first_line() {
        let src = "a = {\n\tx=1\n} b = { y=2\n\tz=3\n}\nc=4\n";
        let range = SourceRange {
            start: SourcePos { line: 3, col: 8 },
            end: SourcePos { line: 4, col: 4 },
        };
        let edits = format_range_edits(src, &table(), &spaces(), range).expect("parse");
        assert_eq!(
            crate::fix::apply_edits(src, &edits),
            "a = {\n    x = 1\n}\nb = {\n    y = 2\n    z = 3\n}\nc=4\n"
        );
    }

    #[test]
    fn a_quoted_key_keeps_its_escapes() {
        let src = "\"a \\\"b\\\" # c\" = 1\n";
        assert_eq!(fmt(src), src);
    }

    #[test]
    fn own_line_comment_after_a_bare_value_stays_on_its_line() {
        let src = "root = {\n    1\n    # comment\n    2\n}\n";
        assert_eq!(fmt(src), src);
    }

    #[test]
    fn blank_line_between_bare_values_is_preserved() {
        let src = "root = {\n    1\n\n    2\n}\n";
        assert_eq!(fmt(src), src);
    }

    #[test]
    fn rgb_prefix_is_kept() {
        let src = "color = rgb { 255 0 0 }\n";
        let out = fmt(src);
        assert!(out.contains("rgb { 255 0 0 }"), "{out}");
        assert_eq!(ast_signature(src), ast_signature(&out));
    }

    #[test]
    fn color_prefix_is_printed_from_ast_metadata() {
        let src = "color = HSV360 { 340 60 55 }\n";
        let out = fmt(src);
        assert_eq!(out, "color = hsv360 { 340 60 55 }\n");
        assert_eq!(ast_signature(src), ast_signature(&out));
    }

    #[test]
    fn spaced_hsv360_prefix_is_normalized_without_losing_its_color_space() {
        let src = "color = hsv 360 { 340 60 55 }\n";
        let out = fmt(src);
        assert_eq!(out, "color = hsv360 { 340 60 55 }\n");
        assert_eq!(ast_signature(src), ast_signature(&out));
    }

    #[test]
    fn already_formatted_yields_no_edits() {
        let table = table();
        let src = "foo = 1\n";
        assert_eq!(
            format_edits(src, &table, &FormatOptions::default()),
            Ok(Vec::new())
        );
        assert!(format_edits_from_formatted_text(src, src.to_string()).is_empty());
    }

    #[test]
    fn formatted_text_edits_match_normal_format_edits() {
        let table = table();
        let src = "foo={\nbar=1\n}\n";
        let opts = FormatOptions::default();
        let formatted = format_text(src, &table, &opts).expect("parse");
        let expected = vec![whole_file_edit(formatted.clone())];

        assert_eq!(format_edits_from_formatted_text(src, formatted), expected);
        assert_eq!(format_edits(src, &table, &opts), Ok(expected));
    }

    #[test]
    fn formatted_text_edit_preserves_unicode_bom_and_crlf_when_applied() {
        let table = table();
        let opts = FormatOptions::default();
        for src in [
            "title = \"café 世界\"\nfoo=1\n",
            "\u{FEFF}foo={\r\n bar=1\r\n}\r\n",
        ] {
            let formatted = format_text(src, &table, &opts).expect("parse");
            let edits = format_edits_from_formatted_text(src, formatted.clone());
            assert_eq!(edits, vec![whole_file_edit(formatted.clone())]);
            let applied = crate::fix::apply_edits(src, &edits);
            assert_eq!(applied, formatted);
            assert_eq!(format_edits(&applied, &table, &opts), Ok(Vec::new()));
        }
    }

    #[test]
    fn state_provinces_stay_inline_and_formatting_is_idempotent() {
        let src = "state = {\n    id = 123\n    provinces = { 3242 3243 3244 3245 3246 }\n}\n";
        let out = fmt(src);
        assert!(out.contains("provinces = { 3242 3243 3244 3245 3246 }"));
        assert_eq!(out.lines().count(), 4);
        assert_eq!(fmt(&out), out);
    }

    #[test]
    fn bare_value_lists_wrap_to_the_configured_width() {
        let values = (1..=300)
            .map(|value| value.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let src = format!("state = {{\n    provinces = {{ {values} }}\n}}\n");
        let out = fmt_opts(
            &src,
            FormatOptions {
                max_line_width: 80,
                ..FormatOptions::default()
            },
        );
        assert!(out.contains("    provinces = {\n        "), "{out}");
        assert!(out.lines().count() < 100);
        assert!(out.lines().all(|line| line.chars().count() <= 80), "{out}");
        assert_eq!(
            fmt_opts(
                &out,
                FormatOptions {
                    max_line_width: 80,
                    ..FormatOptions::default()
                },
            ),
            out
        );
    }

    #[test]
    fn long_bare_value_list_preserves_output_with_shared_position_offsets() {
        let values = (0..10_000)
            .map(|value| value.to_string())
            .collect::<Vec<_>>();
        let source_values = values.join(" ");
        let src = format!("provinces = {{ {source_values} }}\n");
        let opts = FormatOptions {
            max_line_width: 80,
            ..FormatOptions::default()
        };
        let out = fmt_opts(&src, opts);

        assert_eq!(ast_signature(&src), ast_signature(&out));
        assert_eq!(fmt_opts(&out, opts), out);

        let parsed = parse_string(&src, &table());
        let Child::Leaf(root) = parsed.root_children[0] else {
            panic!("expected keyed clause");
        };
        let Value::Clause(children) = &parsed.arena.leaves[root as usize].value else {
            panic!("expected value clause");
        };
        let mut positions = PositionLookup::new(&src, &line_start_bytes(&src));
        let rendered = children
            .iter()
            .map(|child| {
                let Child::LeafValue(i) = child else {
                    panic!("expected bare value");
                };
                source_slice(
                    &src,
                    &mut positions,
                    parsed.arena.leaf_values[*i as usize].pos,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(rendered, values);
        let last = parsed.arena.leaf_values.last().expect("last value");
        assert_eq!(
            positions.cached_columns(1).expect("cached line"),
            usize::from(last.pos.end.col) + 1
        );
    }

    #[test]
    fn bare_value_list_at_width_limit_stays_inline() {
        let src = "root = { 1 2 }\n";
        let opts = FormatOptions {
            max_line_width: 14,
            ..FormatOptions::default()
        };
        assert_eq!(fmt_opts(src, opts), src);
    }

    #[test]
    fn long_bare_values_do_not_overflow_an_inline_clause() {
        let value = "\"a_very_long_province_name_that_needs_room\"";
        let src = format!("names = {{ {value} {value} {value} {value} }}\n");
        let out = fmt(&src);
        assert!(out.contains("names = {\n"), "{out}");
        assert!(out.lines().all(|line| line.chars().count() <= 120), "{out}");
    }

    #[test]
    fn tab_indentation_and_embedded_tabs_use_configured_stops() {
        let src = "root={\n\titems={\n\t\tvalues={ \"a\tb\" \"cdef\" }\n\t}\n}\n";
        let opts = FormatOptions {
            indent_style: IndentStyle::Tab,
            indent_size: 4,
            max_line_width: 20,
            ..FormatOptions::default()
        };
        let out = fmt_opts(src, opts);
        assert!(out.contains("\t\tvalues = {\n\t\t\t"), "{out:?}");
        assert!(
            out.lines().all(|line| display_width(line, 4) <= 20),
            "{out:?}"
        );
        assert_eq!(fmt_opts(&out, opts), out);
    }

    #[test]
    fn irregular_spacing_keeps_custom_width_formatting_idempotent() {
        let src = "root={\n    values={ 1   22\t333    }\n}\n";
        let opts = FormatOptions {
            max_line_width: 20,
            ..FormatOptions::default()
        };
        let out = fmt_opts(src, opts);
        assert!(
            out.lines().all(|line| display_width(line, 4) <= 20),
            "{out:?}"
        );
        assert_eq!(fmt_opts(&out, opts), out);
    }

    #[test]
    fn range_format_touches_only_the_selected_statement() {
        let table = table();
        let src = "foo=1\nbar=2\n";
        let range = SourceRange {
            start: SourcePos { line: 2, col: 0 },
            end: SourcePos { line: 2, col: 5 },
        };
        let edits =
            format_range_edits(src, &table, &FormatOptions::default(), range).expect("parse");
        assert_eq!(edits.len(), 1);
        let out = crate::fix::apply_edits(src, &edits);
        assert!(out.starts_with("foo=1\n"));
        assert!(out.contains("bar = 2"));
    }

    #[test]
    fn editor_options_override_indent() {
        let opts = FormatOptions::default().with_editor(2, true);
        assert_eq!(opts.indent_size, 2);
        assert_eq!(opts.indent_style, IndentStyle::Space);
        let tabs = FormatOptions::default().with_editor(4, false);
        assert_eq!(tabs.indent_style, IndentStyle::Tab);
    }

    #[test]
    fn empty_file_gets_a_final_newline() {
        assert_eq!(fmt(""), "\n");
        let without = fmt_opts(
            "",
            FormatOptions {
                insert_final_newline: false,
                ..FormatOptions::default()
            },
        );
        assert_eq!(without, "");
    }

    #[test]
    fn empty_clause_is_padded() {
        assert_eq!(fmt("foo={}\n"), "foo = { }\n");
        assert_eq!(fmt("foo={ }\n"), "foo = { }\n");
    }

    #[test]
    fn shorthand_clause_gets_an_equals() {
        assert_eq!(fmt("foo { a = 1 }\n"), "foo = { a = 1 }\n");
        assert_eq!(fmt("foo {\na = 1 }\n"), "foo = {\n    a = 1\n}\n");
    }

    #[test]
    fn a_block_on_one_line_stays_on_one_line() {
        let source = "focus = {\n\tcontinuous_focus_position = { x = 2000 y = 1100 }\n\tallow_branch = { NOT = { has_country_flag = flag } }\n\tprerequisite = {focus=a   focus = b}\n\tavailable = {\n\t\thas_war = no\n\t}\n}\n";
        let expected = "focus = {\n    continuous_focus_position = { x = 2000 y = 1100 }\n    allow_branch = { NOT = { has_country_flag = flag } }\n    prerequisite = { focus = a focus = b }\n    available = {\n        has_war = no\n    }\n}\n";
        assert_eq!(fmt(source), expected);
        assert_eq!(fmt(expected), expected, "formatting is idempotent");
    }

    #[test]
    fn a_one_line_block_past_the_width_limit_is_expanded() {
        let opts = FormatOptions {
            max_line_width: 20,
            ..spaces()
        };
        let format = |source: &str| fmt_opts(source, opts);
        assert_eq!(format("a = { b = c }\n"), "a = { b = c }\n");
        assert_eq!(
            format("a = { bbbb = cccc dddd = eeee }\n"),
            "a = {\n    bbbb = cccc\n    dddd = eeee\n}\n"
        );
        // The outer block no longer fits, but the inner one does on its own line.
        assert_eq!(
            format("a = { b = { c = d } e = { f = g } }\n"),
            "a = {\n    b = { c = d }\n    e = { f = g }\n}\n"
        );
    }

    #[test]
    fn top_level_rows_of_values_stay_on_their_line() {
        // HOI4 `map/railways.txt` holds one record per line.
        let rows = "# level count provinces\r\n1 4 3277 11251 317 6389\r\n1 2 3030 3133 # note\r\n\r\n3 2 13202 741\r\n";
        assert_eq!(fmt(rows), rows);
        assert_eq!(fmt("1  2\t3030 3133 \n1 70\n"), "1 2 3030 3133\n1 70\n");
        assert_eq!(fmt("1 1 4=5 6\n1 1 7\n"), "1 1 4 = 5 6\n1 1 7\n");

        let narrow = FormatOptions {
            max_line_width: 10,
            ..FormatOptions::default()
        };
        assert_eq!(fmt_opts(rows, narrow), rows, "a long row is not wrapped");
        assert_eq!(fmt("a=1 b=2\n"), "a = 1\nb = 2\n", "statements still split");
    }

    #[test]
    fn range_format_keeps_what_precedes_the_selection_on_its_line() {
        let table = table();
        for (src, line, cols, expected) in [
            ("1 4 3277 11251\n", 1, (4, 8), "1 4 3277 11251\n"),
            ("1 70\n1  4  3277\n", 2, (6, 10), "1 70\n1 4 3277\n"),
            ("a=1 b=2\n", 1, (4, 7), "a = 1\nb = 2\n"),
            (
                "root = {\n    a=1 b=2\n}\n",
                2,
                (8, 11),
                "root = {\n    a = 1\n    b = 2\n}\n",
            ),
        ] {
            let range = SourceRange {
                start: SourcePos { line, col: cols.0 },
                end: SourcePos { line, col: cols.1 },
            };
            let edits =
                format_range_edits(src, &table, &FormatOptions::default(), range).expect("parse");
            assert_eq!(crate::fix::apply_edits(src, &edits), expected, "{src:?}");
        }
    }

    #[test]
    fn deeply_nested_one_line_blocks_past_the_limit_do_not_blow_up() {
        // Trying each level inline and then expanded took 2^depth steps.
        let depth = 64;
        let wide = "w".repeat(130);
        let source = format!(
            "{}x = {wide}{}\n",
            "a = { ".repeat(depth),
            " }".repeat(depth)
        );
        let formatted = fmt(&source);
        assert_eq!(formatted.lines().count(), 2 * depth + 1);
        assert!(formatted.contains(&format!("{}x = {wide}\n", "    ".repeat(depth))));
        assert_eq!(fmt(&formatted), formatted, "formatting is idempotent");
    }

    #[test]
    fn comparison_and_question_equal_keep_their_operator() {
        assert_eq!(fmt("a >= 1\n"), "a >= 1\n");
        assert_eq!(fmt("a ?= b\n"), "a ?= b\n");
    }

    #[test]
    fn glued_greater_equal_is_tokenized_as_key_then_equals() {
        assert_eq!(fmt("a>=1\n"), "a> = 1\n");
    }

    #[test]
    fn quoted_key_keeps_its_quotes() {
        assert_eq!(fmt("\"a b\"=1\n"), "\"a b\" = 1\n");
    }

    #[test]
    fn crlf_stays_crlf_and_is_idempotent() {
        let src = "a={\r\n b=1\r\n}\r\n";
        let out = fmt(src);
        assert!(out.contains("\r\n"), "{out:?}");
        assert!(!out.replace("\r\n", "").contains('\n'), "{out:?}");
        assert_eq!(fmt(&out), out);
    }

    #[test]
    fn bom_is_kept_on_a_whole_file_format() {
        let mangled = "\u{FEFF}foo=1\n";
        let out = fmt(mangled);
        assert!(out.starts_with('\u{FEFF}'), "{out:?}");
        assert_eq!(out, "\u{FEFF}foo = 1\n");
        let table = table();
        assert_eq!(
            format_edits(&out, &table, &FormatOptions::default()),
            Ok(Vec::new())
        );
    }

    #[test]
    fn hsv360_prefix_is_kept() {
        let src = "color = hsv360 { 0 100 50 }\n";
        let out = fmt(src);
        assert!(out.contains("hsv360 { 0 100 50 }"), "{out}");
        assert_eq!(ast_signature(src), ast_signature(&out));
    }

    #[test]
    fn range_format_inside_a_clause_leaves_siblings() {
        let table = table();
        let src = "root = {\nfoo=1\nbar=2\n}\n";
        let range = SourceRange {
            start: SourcePos { line: 3, col: 0 },
            end: SourcePos { line: 3, col: 5 },
        };
        let edits =
            format_range_edits(src, &table, &FormatOptions::default(), range).expect("parse");
        let out = crate::fix::apply_edits(src, &edits);
        assert!(
            out.contains("foo=1"),
            "sibling must stay unformatted: {out}"
        );
        assert!(out.contains("bar = 2"), "{out}");
        assert!(!out.contains("foo = 1"), "{out}");
    }

    #[test]
    fn range_format_keeps_a_leading_bom() {
        let table = table();
        let src = "\u{FEFF}foo=1\nbar=2\n";
        let range = SourceRange {
            start: SourcePos { line: 2, col: 0 },
            end: SourcePos { line: 2, col: 5 },
        };
        let edits =
            format_range_edits(src, &table, &FormatOptions::default(), range).expect("parse");
        let out = crate::fix::apply_edits(src, &edits);
        assert!(out.starts_with('\u{FEFF}'), "bom dropped: {out:?}");
        assert!(out.contains("foo=1"), "{out}");
        assert!(out.contains("bar = 2"), "{out}");
    }

    #[test]
    fn range_format_of_the_first_statement_keeps_a_leading_bom() {
        let table = table();
        let src = "\u{FEFF}foo=1\n";
        let range = SourceRange {
            start: SourcePos { line: 1, col: 0 },
            end: SourcePos { line: 1, col: 5 },
        };
        let edits =
            format_range_edits(src, &table, &FormatOptions::default(), range).expect("parse");
        let out = crate::fix::apply_edits(src, &edits);
        assert!(out.starts_with('\u{FEFF}'), "bom dropped: {out:?}");
        assert_eq!(out, "\u{FEFF}foo = 1\n");
    }

    #[test]
    fn format_edits_is_idempotent_after_apply() {
        let table = table();
        let src = "foo={\nbar=1\n}\n";
        let edits = format_edits(src, &table, &FormatOptions::default()).expect("parse");
        let once = crate::fix::apply_edits(src, &edits);
        assert_eq!(
            format_edits(&once, &table, &FormatOptions::default()),
            Ok(Vec::new())
        );
    }

    #[test]
    fn whole_file_format_replaces_a_saturated_last_line() {
        let table = table();
        let comment = format!("#{}", "x".repeat(69_999));
        let src = format!("foo=1\n{comment}");
        let expected = format!("foo = 1\n{comment}\n");
        let edits = format_edits(&src, &table, &FormatOptions::default()).expect("parse");
        let once = crate::fix::apply_edits(&src, &edits);
        assert_eq!(once, expected);
        assert_eq!(
            format_edits(&once, &table, &FormatOptions::default()),
            Ok(Vec::new())
        );
    }
}
