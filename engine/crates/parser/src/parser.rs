//! The script parser: text to a [`ParsedFile`]. It recovers from errors, so a broken file still
//! gives a tree along with its [`ParseError`]s.

use std::borrow::Cow;
use std::mem;
use std::str::Chars;
use std::sync::Arc;

use crate::ast::*;
use cwtools_string_table::string_table::StringTable;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentMode {
    Preserve,
    Discard,
}

struct Parser<'a> {
    input: &'a str,
    chars: Chars<'a>,
    line: u32,
    col: u16,
    table: &'a StringTable,
    arena: Arena,
    errors: Vec<ParseError>,
    comment_mode: CommentMode,
    /// Clauses currently open, bounded by [`MAX_CLAUSE_DEPTH`].
    depth: u32,
    /// Conditional parameter blocks open in the statement list being parsed
    /// (#1205). A statement-list boundary: a nested clause counts its own.
    open_conditional_params: u32,
    /// Line of the first leaf-value quote read to end of line unclosed; the
    /// formatter refuses files carrying one.
    unclosed_leaf_value_quote_line: Option<u32>,
    /// See [`ParsedFile::stray_character`].
    stray_character: Option<(u32, char)>,
    /// Line and byte offset of an `@\[` whose line has no `]` after it. A later
    /// `@\[` on that line cannot close either, so it is not scanned again.
    unclosed_meta_from: Option<(u32, usize)>,
    /// Pooled comment text; comments store only a [`CommentRange`] into it
    /// (#575). Grows like any `Vec`, so retaining a comment allocates nothing
    /// of its own.
    comment_pool: String,
}

#[derive(Clone)]
struct Cursor<'a> {
    chars: Chars<'a>,
    line: u32,
    col: u16,
    errors_len: usize,
}

impl<'a> Parser<'a> {
    fn new(
        input: &'a str,
        table: &'a StringTable,
        comment_mode: CommentMode,
        initial_col: u16,
    ) -> Self {
        Self {
            input,
            chars: input.chars(),
            line: 1,
            col: initial_col,
            table,
            arena: Arena::new(),
            errors: Vec::new(),
            comment_mode,
            depth: 0,
            open_conditional_params: 0,
            unclosed_leaf_value_quote_line: None,
            stray_character: None,
            unclosed_meta_from: None,
            comment_pool: String::new(),
        }
    }

    fn pos(&self) -> SourcePos {
        SourcePos {
            line: self.line,
            col: self.col,
        }
    }

    fn byte_pos(&self) -> usize {
        self.input.len() - self.chars.as_str().len()
    }

    fn save(&self) -> Cursor<'a> {
        Cursor {
            chars: self.chars.clone(),
            line: self.line,
            col: self.col,
            errors_len: self.errors.len(),
        }
    }

    fn restore(&mut self, c: Cursor<'a>) {
        self.errors.truncate(c.errors_len);
        self.chars = c.chars;
        self.line = c.line;
        self.col = c.col;
    }

    fn advance(&mut self) -> Option<char> {
        let c = self.chars.next()?;
        self.step(c);
        Some(c)
    }

    /// Consume the next char only if `pred` accepts it, decoding it once.
    fn next_if(&mut self, pred: impl FnOnce(char) -> bool) -> Option<char> {
        let mut rest = self.chars.clone();
        let c = rest.next().filter(|&c| pred(c))?;
        self.chars = rest;
        self.step(c);
        Some(c)
    }

    fn advance_while(&mut self, mut pred: impl FnMut(char) -> bool) {
        while self.next_if(&mut pred).is_some() {}
    }

    fn step(&mut self, c: char) {
        if c == '\n' {
            self.line += 1;
            self.col = 0;
        } else if c != '\r' {
            // '\r' is not counted toward column (CRLF line endings: \r\n is one newline).
            self.col = self.col.saturating_add(1);
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.clone().next()
    }

    fn peek_n<const N: usize>(&self) -> ([char; N], usize) {
        let mut buf = ['\0'; N];
        let mut count = 0;
        for c in self.chars.clone().take(N) {
            buf[count] = c;
            count += 1;
        }
        (buf, count)
    }

    fn skip_whitespace(&mut self) {
        self.advance_while(char::is_whitespace);
    }

    fn consume_comment(&mut self) -> Option<Comment> {
        if self.peek() == Some('#') {
            let start = self.pos();
            let start_byte = self.byte_pos();
            self.advance_while(|c| c != '\n');
            let end = self.pos();
            let text_start = self.comment_pool.len() as u32;
            self.comment_pool
                .push_str(&self.input[start_byte..self.byte_pos()]);
            return Some(Comment {
                text: CommentRange {
                    start: text_start,
                    end: self.comment_pool.len() as u32,
                },
                pos: SourceRange { start, end },
            });
        }
        None
    }

    fn skip_comment(&mut self) -> bool {
        if self.peek() == Some('#') {
            self.advance_while(|c| c != '\n');
            return true;
        }
        false
    }

    /// Skip a quoted string whose opening `"` is already consumed.
    fn skip_quoted_body(&mut self) {
        while let Some(c) = self.next_if(|c| c != '\n') {
            if c == '"' {
                break;
            }
            if c == '\\' {
                self.next_if(|n| n == '"' || n == '\\');
            }
        }
    }

    fn parse_operator(&mut self) -> Option<Operator> {
        // Operators are ASCII, so their bytes match without decoding.
        let op = match self.chars.as_str().as_bytes() {
            [b'<', b'=', ..] => Operator::LessThanOrEqual,
            [b'>', b'=', ..] => Operator::GreaterThanOrEqual,
            [b'!', b'=', ..] => Operator::NotEqual,
            [b'=', b'=', ..] => Operator::EqualEqual,
            [b'?', b'=', ..] => Operator::QuestionEqual,
            [b'=', ..] => Operator::Equals,
            [b'>', ..] => Operator::GreaterThan,
            [b'<', ..] => Operator::LessThan,
            _ => return None,
        };
        for _ in 0..op.as_str().len() {
            self.advance();
        }
        self.skip_whitespace();
        Some(op)
    }

    fn read_key(&mut self) -> Option<Cow<'a, str>> {
        if self.peek() == Some('"') {
            let raw = self.read_quoted(true);
            self.skip_whitespace();
            Some(raw)
        } else {
            let input = self.input;
            let start = self.byte_pos();
            loop {
                self.advance_while(|c| c != '?' && is_key_char(c));
                let rest = self.chars.as_str();
                if !rest.starts_with('?') || rest.starts_with("?=") {
                    break;
                }
                self.advance();
            }
            let s = &input[start..self.byte_pos()];
            if s.is_empty() {
                return None;
            }
            self.skip_whitespace();
            Some(Cow::Borrowed(s))
        }
    }

    fn parse_value(
        &mut self,
        leafvalue: bool,
    ) -> Option<(Value, SourceRange, Option<ColorPrefix>)> {
        self.skip_whitespace();
        while self.skip_comment() {
            self.skip_whitespace();
        }
        let start = self.pos();
        let first = self.peek();

        if first == Some('{') {
            return self
                .parse_clause()
                .map(|value| self.finish_value(start, value, None));
        }

        if first == Some('"') {
            let value = self.parse_quoted_value(leafvalue);
            return Some(self.finish_value(start, value, None));
        }

        let (peek7, peek7_len) = match first {
            Some('r' | 'R' | 'h' | 'H' | 'y' | 'n' | '@') => self.peek_n::<7>(),
            _ => (['\0'; 7], 0),
        };
        let is_rgb = peek7_len >= 3
            && peek7[0].eq_ignore_ascii_case(&'r')
            && peek7[1].eq_ignore_ascii_case(&'g')
            && peek7[2].eq_ignore_ascii_case(&'b');
        let is_hsv = peek7_len >= 3
            && peek7[0].eq_ignore_ascii_case(&'h')
            && peek7[1].eq_ignore_ascii_case(&'s')
            && peek7[2].eq_ignore_ascii_case(&'v');
        if is_rgb {
            let kw_len = if peek7_len >= 6 && peek7[3] == '3' && peek7[4] == '6' && peek7[5] == '0'
            {
                6
            } else {
                3
            };
            let after = if peek7_len > kw_len {
                Some(peek7[kw_len])
            } else {
                None
            };
            if after.is_none_or(|c| !c.is_alphanumeric()) {
                let saved = self.save();
                if let Some((v, _)) = self.parse_color_clause() {
                    return Some(self.finish_value(start, v, Some(ColorPrefix::Rgb)));
                }
                self.restore(saved);
            }
        }
        if is_hsv {
            let kw_len = if peek7_len >= 6 && peek7[3] == '3' && peek7[4] == '6' && peek7[5] == '0'
            {
                6
            } else {
                3
            };
            let after = if peek7_len > kw_len {
                Some(peek7[kw_len])
            } else {
                None
            };
            if after.is_none_or(|c| !c.is_alphanumeric()) {
                let saved = self.save();
                if let Some((v, has_360_suffix)) = self.parse_color_clause() {
                    let prefix = if has_360_suffix {
                        ColorPrefix::Hsv360
                    } else {
                        ColorPrefix::Hsv
                    };
                    return Some(self.finish_value(start, v, Some(prefix)));
                }
                self.restore(saved);
            }
        }
        if let Some(b) = self.parse_bool_keyword(&peek7, peek7_len) {
            return Some(self.finish_value(start, b, None));
        }
        if peek7_len >= 3 && peek7[0] == '@' && peek7[1] == '\\' && peek7[2] == '[' {
            // An unclosed bracket leaves the cursor on the `@`, so the text is
            // read as an ordinary token below.
            if let Some(value) = self.parse_metaprogramming() {
                return Some(self.finish_value(start, value, None));
            }
        }

        self.parse_number_or_string()
            .map(|value| self.finish_value(start, value, None))
    }

    fn finish_value(
        &mut self,
        start: SourcePos,
        value: Value,
        color_prefix: Option<ColorPrefix>,
    ) -> (Value, SourceRange, Option<ColorPrefix>) {
        let end = self.pos();
        self.skip_whitespace();
        (value, SourceRange { start, end }, color_prefix)
    }

    fn parse_quoted_value(&mut self, leafvalue: bool) -> Value {
        let raw = self.read_quoted(!leafvalue);
        Value::QString(self.table.intern(&raw))
    }

    fn read_quoted(&mut self, report_unclosed: bool) -> Cow<'a, str> {
        let input = self.input;
        let quote_start = self.pos();
        let start_byte = self.byte_pos();
        self.advance(); // opening '"'
        let mut unescaped: Option<String> = None;
        let mut seg_start = self.byte_pos();
        let mut closed = false;
        let mut spans_lines = false;
        loop {
            let Some(c) = self.next_if(|c| c != '\n' || spans_lines) else {
                if spans_lines || !closes_on_a_later_line(self.chars.as_str()) {
                    break;
                }
                spans_lines = true;
                continue;
            };
            if c == '\\' {
                let esc_start = self.byte_pos() - c.len_utf8();
                if let Some(e) = self.next_if(|e| matches!(e, '"' | '\\')) {
                    let buf = unescaped.get_or_insert_with(|| String::from('"'));
                    buf.push_str(&input[seg_start..esc_start]);
                    buf.push(e);
                    seg_start = self.byte_pos();
                }
            } else if c == '"' {
                closed = true;
                break;
            }
        }
        if !closed {
            if report_unclosed {
                self.errors.push(ParseError::Pos(
                    quote_start.line,
                    quote_start.col,
                    format!(
                        "unclosed quoted string starting at line {}",
                        quote_start.line
                    ),
                ));
            } else {
                self.unclosed_leaf_value_quote_line
                    .get_or_insert(quote_start.line);
            }
        }
        let end_byte = self.byte_pos();
        let body_end = if closed { end_byte - 1 } else { end_byte };
        match unescaped {
            Some(mut buf) => {
                buf.push_str(&input[seg_start..body_end]);
                buf.push('"');
                Cow::Owned(buf)
            }
            None if closed => Cow::Borrowed(&input[start_byte..end_byte]),
            None => {
                let mut buf = String::with_capacity(body_end - start_byte + 1);
                buf.push_str(&input[start_byte..body_end]);
                buf.push('"');
                Cow::Owned(buf)
            }
        }
    }

    fn parse_bool_keyword(&mut self, peek7: &[char; 7], peek7_len: usize) -> Option<Value> {
        if peek7_len >= 3 && peek7[0] == 'y' && peek7[1] == 'e' && peek7[2] == 's' {
            let saved = self.save();
            for _ in 0..3 {
                self.advance();
            }
            if self.bare_value_token_ends() {
                return Some(Value::Bool(true));
            }
            self.restore(saved);
        }
        if peek7_len >= 2 && peek7[0] == 'n' && peek7[1] == 'o' {
            let saved = self.save();
            for _ in 0..2 {
                self.advance();
            }
            if self.bare_value_token_ends() {
                return Some(Value::Bool(false));
            }
            self.restore(saved);
        }
        None
    }

    fn parse_number_or_string(&mut self) -> Option<Value> {
        let num_saved = self.save();

        let num_start = self.byte_pos();
        let mut had_dot = false;

        self.next_if(|c| matches!(c, '-' | '+'));
        while let Some(c) = self.next_if(|c| c.is_ascii_digit() || (c == '.' && !had_dot)) {
            had_dot |= c == '.';
        }
        let num_str = &self.input[num_start..self.byte_pos()];

        let num_token_ends = self.bare_value_token_ends();

        if num_token_ends && !num_str.is_empty() && num_str != "-" && num_str != "+" {
            if let Ok(i) = num_str.parse::<i64>() {
                return Some(Value::Int(i));
            }
            if let Ok(f) = num_str.parse::<f64>() {
                return Some(Value::Float(f));
            }
        }

        self.restore(num_saved);

        let start = self.byte_pos();
        self.advance_bare_value();
        let s = &self.input[start..self.byte_pos()];
        if s.is_empty() {
            return None;
        }
        let tokens = self.table.intern(s);
        Some(Value::String(tokens))
    }

    /// Whether the bare value token at the cursor ends here: the next character
    /// is not a value character, or it starts the `]` run that closes this
    /// statement list's conditional blocks (#1205) — at the run's end there is
    /// either no more token text or a `[[NAME]` header.
    fn bare_value_token_ends(&self) -> bool {
        match self.peek() {
            None => true,
            Some(']') if self.open_conditional_params > 0 => {
                let after = self.chars.as_str().trim_start_matches(']');
                !after.chars().next().is_some_and(is_value_char)
                    || conditional_header_len(after).is_some()
            }
            Some(c) => !is_value_char(c),
        }
    }

    /// Consume one bare value token. With conditional blocks open in this
    /// statement list, the token stops before a `]` run at its end so the
    /// statements after it can close them (#1205), and such a run is also a
    /// boundary when a `[[NAME]` header follows (`x = 1][[B] y = 2]`). Every
    /// other bracket is token text as always (`a]b`, `GFX[1]`).
    fn advance_bare_value(&mut self) {
        if self.open_conditional_params == 0 {
            self.advance_while(is_value_char);
            return;
        }
        let mut open_brackets = 0usize;
        let mut close_run: Option<Cursor> = None;
        while let Some(c) = self.peek() {
            if !is_value_char(c) {
                break;
            }
            if c == ']' {
                if open_brackets == 0 {
                    close_run.get_or_insert_with(|| self.save());
                } else {
                    open_brackets -= 1;
                    close_run = None;
                }
                self.advance();
                continue;
            }
            // The first non-`]` after a run decides its fate: the run stays
            // token text unless a `[[NAME]` header starts here.
            if close_run.is_some() && conditional_header_len(self.chars.as_str()).is_some() {
                break;
            }
            close_run = None;
            if c == '[' {
                open_brackets += 1;
            }
            self.advance();
        }
        if let Some(run) = close_run {
            self.restore(run);
        }
    }

    fn parse_clause(&mut self) -> Option<Value> {
        if self.peek() != Some('{') {
            return None;
        }
        if self.depth >= MAX_CLAUSE_DEPTH {
            let start = self.pos();
            self.errors.push(ParseError::Pos(
                start.line,
                start.col,
                format!(
                    "clause nesting deeper than the limit of {MAX_CLAUSE_DEPTH}; this subtree was skipped"
                ),
            ));
            self.skip_clause();
            return Some(Value::Clause(Vec::new()));
        }
        self.advance(); // '{'
        self.skip_whitespace();

        self.depth += 1;
        // A conditional block closes in the statement list that opened it, so a
        // nested clause's `]`s close its own blocks (#1205).
        let outer_open_conditional_params = mem::replace(&mut self.open_conditional_params, 0);
        let mut children = Vec::new();
        loop {
            self.skip_whitespace();
            match self.peek() {
                Some('}') => {
                    self.advance();
                    break;
                }
                None => {
                    self.errors.push(ParseError::Pos(
                        self.pos().line,
                        self.pos().col,
                        "unclosed clause: expected '}' before end of file".to_string(),
                    ));
                    break;
                }
                Some(_) => self.parse_statement(&mut children),
            }
        }
        self.depth -= 1;
        self.open_conditional_params = outer_open_conditional_params;

        children.shrink_to_fit();
        Some(Value::Clause(children))
    }

    /// Consume a `{ ... }` that [`MAX_CLAUSE_DEPTH`] refused to descend into, iteratively so
    /// the skip cannot overflow. Comments and strings are lexed, so a hidden `}` can't end it.
    fn skip_clause(&mut self) {
        self.advance(); // '{'
        let mut open = 1u32;
        while open > 0 {
            match self.advance() {
                None => {
                    self.errors.push(ParseError::Pos(
                        self.pos().line,
                        self.pos().col,
                        "unclosed clause: expected '}' before end of file".to_string(),
                    ));
                    return;
                }
                Some('#') => self.advance_while(|c| c != '\n'),
                Some('"') => self.skip_quoted_body(),
                Some('{') => open += 1,
                Some('}') => open -= 1,
                Some(_) => {}
            }
        }
    }

    fn parse_statement(&mut self, out: &mut Vec<Child>) {
        self.skip_whitespace();

        if self.peek() == Some('#') {
            if self.comment_mode == CommentMode::Preserve {
                if let Some(comment) = self.consume_comment() {
                    let idx = self.arena.push_comment(comment);
                    out.push(Child::Comment(idx));
                }
            } else {
                self.skip_comment();
            }
            return;
        }

        if self.parse_conditional_boundary(out) {
            return;
        }

        let saved = self.pos();
        let saved_cursor = self.save();
        let mut unclosed_key_eats_structure = false;
        if let Some(raw_key) = self.read_key() {
            unclosed_key_eats_structure = self.errors.len() > saved_cursor.errors_len
                && raw_key
                    .chars()
                    .any(|c| matches!(c, '=' | '<' | '>' | '!' | '?' | '{' | '}'));
            if let Some(op) = self.parse_operator() {
                let key = self.table.intern(&raw_key);
                if let Some((value, value_pos, color_prefix)) = self.parse_value(false) {
                    let end = self.pos();
                    let leaf = Leaf {
                        key,
                        value,
                        op,
                        pos: SourceRange { start: saved, end },
                        value_pos,
                        color_prefix,
                    };
                    let idx = self.arena.push_leaf(leaf);
                    out.push(Child::Leaf(idx));
                    return;
                }
                let end = self.pos();
                let leaf = Leaf {
                    key,
                    value: Value::String(self.table.intern("")),
                    op,
                    pos: SourceRange { start: saved, end },
                    value_pos: SourceRange { start: end, end },
                    color_prefix: None,
                };
                let idx = self.arena.push_leaf(leaf);
                out.push(Child::Leaf(idx));
                self.errors.push(ParseError::Pos(
                    saved.line,
                    saved.col,
                    format!(
                        "key '{}' has no value after '='",
                        self.table.get_string(key.normal).unwrap_or_default()
                    ),
                ));
                return;
            }
            self.skip_whitespace();
            if let Some('{') = self.peek() {
                let key = self.table.intern(&raw_key);
                let value_start = self.pos();
                if let Some(value) = self.parse_clause() {
                    let value_end = self.pos();
                    self.skip_whitespace();
                    let end = self.pos();
                    let leaf = Leaf {
                        key,
                        value,
                        op: Operator::Equals,
                        pos: SourceRange { start: saved, end },
                        value_pos: SourceRange {
                            start: value_start,
                            end: value_end,
                        },
                        color_prefix: None,
                    };
                    let idx = self.arena.push_leaf(leaf);
                    out.push(Child::Leaf(idx));
                    return;
                }
            }
            self.restore(saved_cursor);
        }

        if let Some((value, value_pos, color_prefix)) = self.parse_value(true) {
            if unclosed_key_eats_structure {
                self.errors.push(ParseError::Pos(
                    saved.line,
                    saved.col,
                    format!("unclosed quoted string starting at line {}", saved.line),
                ));
            }
            let lv = LeafValue {
                value,
                pos: value_pos,
                color_prefix,
            };
            let idx = self.arena.push_leaf_value(lv);
            out.push(Child::LeafValue(idx));
            return;
        }

        // A clause consumes its own `}`, so one that starts a statement closes nothing.
        if self.peek() == Some('}') {
            let pos = self.pos();
            self.errors.push(ParseError::Pos(
                pos.line,
                pos.col,
                "unexpected '}': no open clause to close".to_string(),
            ));
        } else if let Some(c) = self.peek() {
            self.stray_character.get_or_insert((self.line, c));
        }
        self.advance();
    }

    /// Handle a statement-level conditional parameter block boundary (#1205):
    /// a `[[NAME]` / `[[!NAME]` header opens a block, and one `]` closes the
    /// innermost open block of this statement list. Consuming one `]` per
    /// statement matches `]]` and `][[` runs, and a `]` with no block open here
    /// stays the ordinary bare value it has always been. A bare value before
    /// the run refuses to swallow it; see [`Parser::advance_bare_value`].
    fn parse_conditional_boundary(&mut self, out: &mut Vec<Child>) -> bool {
        if let Some(param) = self.parse_conditional_param_open() {
            let idx = self.arena.push_conditional_param(param);
            out.push(Child::ConditionalParam(idx));
            self.open_conditional_params += 1;
            return true;
        }
        if self.open_conditional_params > 0 && self.peek() == Some(']') {
            let start = self.pos();
            self.advance(); // ']'
            let idx = self.arena.push_conditional_param(ConditionalParam {
                name: None,
                negated: false,
                pos: SourceRange {
                    start,
                    end: self.pos(),
                },
            });
            out.push(Child::ConditionalParam(idx));
            self.open_conditional_params -= 1;
            return true;
        }
        false
    }

    /// A statement-level `[[NAME]` / `[[!NAME]` header (#1205), as recognized
    /// by [`conditional_header_len`].
    fn parse_conditional_param_open(&mut self) -> Option<ConditionalParam> {
        let input = self.input;
        let header_start = self.byte_pos();
        let len = conditional_header_len(self.chars.as_str())?;
        let end_byte = header_start + len;
        let negated = input[header_start + 2..].starts_with('!');
        let name_start = header_start + 2 + if negated { 1 } else { 0 };
        let start = self.pos();
        while self.byte_pos() < end_byte {
            self.advance();
        }
        let name = self.table.intern(&input[name_start..end_byte - 1]);
        Some(ConditionalParam {
            name: Some(name),
            negated,
            pos: SourceRange {
                start,
                end: self.pos(),
            },
        })
    }

    fn parse_color_clause(&mut self) -> Option<(Value, bool)> {
        for _ in 0..3 {
            self.advance();
        }
        self.skip_whitespace();
        let mut has_360_suffix = false;
        if self.peek() == Some('3') {
            let (p3, _) = self.peek_n::<3>();
            if p3 == ['3', '6', '0'] {
                has_360_suffix = true;
                self.advance();
                self.advance();
                self.advance();
                self.skip_whitespace();
            }
        }
        if self.peek() == Some('=') {
            self.advance();
            self.skip_whitespace();
        }
        self.parse_clause().map(|value| (value, has_360_suffix))
    }

    fn parse_metaprogramming(&mut self) -> Option<Value> {
        if self.peek() != Some('@') {
            return None;
        }
        let start = self.byte_pos();
        // Each unclosed bracket falls back to a short token, so a line of them
        // would otherwise scan its own remainder once per bracket.
        if self
            .unclosed_meta_from
            .is_some_and(|(line, from)| line == self.line && start >= from)
        {
            self.push_unclosed_meta_error();
            return None;
        }
        let saved = self.save();
        self.advance(); // '@'
        if self.peek() != Some('\\') {
            return None;
        }
        self.advance(); // '\'
        if self.peek() != Some('[') {
            return None;
        }
        self.advance(); // '['

        // The expression ends on its own line. Scanning further would take a `]`
        // from a later statement, and rescanning to the end of the input for each
        // unclosed bracket is quadratic.
        self.advance_while(|c| c != ']' && c != '\n');
        if self.next_if(|c| c == ']').is_none() {
            // Rewind, or everything after the bracket, closing braces included,
            // is lost from the tree while the expression is being typed.
            self.restore(saved);
            self.unclosed_meta_from = Some((self.line, start));
            self.push_unclosed_meta_error();
            return None;
        }
        let s = &self.input[start..self.byte_pos()];
        let tokens = self.table.intern(s);
        Some(Value::String(tokens))
    }

    fn push_unclosed_meta_error(&mut self) {
        self.errors.push(ParseError::Pos(
            self.pos().line,
            self.pos().col,
            "unclosed metaprogramming bracket: expected ']'".to_string(),
        ));
    }

    fn parse(mut self) -> ParsedFile {
        self.skip_whitespace();
        let mut root_children = Vec::new();
        while self.peek().is_some() {
            self.parse_statement(&mut root_children);
        }
        // Every file's AST can outlive the parse by a whole scan, so it keeps
        // no growth slack (#1679).
        root_children.shrink_to_fit();
        self.arena.shrink_to_fit();
        // Empty pool (Discard mode or comment-free file) keeps no buffer.
        let comment_pool =
            (!self.comment_pool.is_empty()).then(|| Arc::new(mem::take(&mut self.comment_pool)));
        self.arena.comment_pool = comment_pool;
        ParsedFile {
            arena: self.arena,
            root_children,
            errors: self.errors,
            unclosed_leaf_value_quote_line: self.unclosed_leaf_value_quote_line,
            stray_character: self.stray_character,
            overlay: self.table.overlay_guard(),
        }
    }
}

const fn ascii_class(extra: &[u8]) -> [bool; 128] {
    let mut table = [false; 128];
    let mut i = 0u8;
    while i < 128 {
        let b = i;
        if b.is_ascii_alphanumeric() {
            table[i as usize] = true;
        }
        i += 1;
    }
    let mut j = 0;
    while j < extra.len() {
        table[extra[j] as usize] = true;
        j += 1;
    }
    table
}

static VALUE_CHAR: [bool; 128] = ascii_class(b"_.-:;'[]@+`%/!,<>?$\\|^*&()");

static KEY_CHAR: [bool; 128] = ascii_class(b"_:@.\"-'[]!<>$^&|()?");

fn is_value_char(c: char) -> bool {
    if c.is_ascii() {
        VALUE_CHAR[c as usize]
    } else {
        c.is_alphanumeric() || c == 'š' || c == 'Š' || c == '’'
    }
}

/// Parameter names in a `[[NAME]` header: value characters except the bracket
/// and `!` delimiters, so the name cannot swallow the header's `]`, its own
/// negation mark, or a bracket pair.
fn is_conditional_param_name_char(c: char) -> bool {
    is_value_char(c) && c != '[' && c != ']' && c != '!'
}

/// The byte length of the `[[NAME]` / `[[!NAME]` header at the start of `text`,
/// or `None` when the text there is not one (#1205). The name runs to its `]`
/// and must look like a parameter name, so ordinary bracketed text (`[[ X]`,
/// `[]`, `[[a b]`, `[[X` mid-token) is never a header.
fn conditional_header_len(text: &str) -> Option<usize> {
    let rest = text.strip_prefix("[[")?;
    let (negated_len, rest) = match rest.strip_prefix('!') {
        Some(rest) => (1usize, rest),
        None => (0usize, rest),
    };
    let name = rest.trim_start_matches(is_conditional_param_name_char);
    let name_len = rest.len() - name.len();
    (name_len > 0 && name.starts_with(']')).then_some(2 + negated_len + name_len + 1)
}

/// The first quote in `rest` that no backslash escapes.
pub(crate) fn closing_quote(rest: &str) -> Option<usize> {
    let mut escaped = false;
    rest.bytes().position(|b| {
        let closes = b == b'"' && !escaped;
        escaped = b == b'\\' && !escaped;
        closes
    })
}

/// Whether a quote still open at the end of its line closes later in `rest`. When
/// the next quote opens another string, this one only lost its closing quote.
fn closes_on_a_later_line(rest: &str) -> bool {
    let Some(quote) = closing_quote(rest) else {
        return false;
    };
    let before = rest[..quote].trim_end_matches([' ', '\t']);
    let after = rest.as_bytes().get(quote + 1);
    !before.ends_with(['=', '<', '>', '{'])
        && after.is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'}' | b'#'))
}

pub fn is_bare_string_value(value: &str) -> bool {
    !value.is_empty()
        && value != "yes"
        && value != "no"
        && value
            .chars()
            .next()
            .is_some_and(|c| !matches!(c, '+' | '-') && !c.is_ascii_digit())
        && value.chars().all(is_value_char)
}

fn is_key_char(c: char) -> bool {
    if c.is_ascii() {
        KEY_CHAR[c as usize]
    } else {
        c.is_alphanumeric()
    }
}

/// A stack overflow aborts the process rather than unwinding, so an unbounded
pub const MAX_CLAUSE_DEPTH: u32 = 256;

/// Strip UTF-8 BOM if present, then parse with comments preserved.
///
/// Positions retain the BOM's column so they address the original input.
#[tracing::instrument(skip_all)]
pub fn parse_string(input: &str, table: &StringTable) -> ParsedFile {
    parse_string_with_comment_mode(input, table, CommentMode::Preserve)
}

/// Strip UTF-8 BOM if present, then parse without retaining comment text.
///
/// Positions retain the BOM's column so they address the original input.
#[tracing::instrument(skip_all)]
pub fn parse_string_without_comments(input: &str, table: &StringTable) -> ParsedFile {
    parse_string_with_comment_mode(input, table, CommentMode::Discard)
}

/// Parse script that begins at `start` of its file, such as the text in a field.
pub fn parse_string_at(input: &str, table: &StringTable, start: SourcePos) -> ParsedFile {
    let mut parser = Parser::new(input, table, CommentMode::Discard, start.col);
    parser.line = start.line;
    parser.parse()
}

fn parse_string_with_comment_mode(
    input: &str,
    table: &StringTable,
    comment_mode: CommentMode,
) -> ParsedFile {
    let has_bom = input.starts_with('\u{FEFF}');
    let stripped = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    Parser::new(stripped, table, comment_mode, u16::from(has_bom)).parse()
}

/// Counting allocator, per-thread via TLS so concurrent test threads cannot
/// pollute the per-comment allocation gate.
#[cfg(test)]
struct CountingAlloc;

#[cfg(test)]
thread_local! {
    static TEST_ALLOC_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_ALLOC_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
unsafe impl std::alloc::GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        // try_with skips defunct threads; const-init Cells never allocate.
        let _ = TEST_ALLOC_ON.try_with(|on| {
            if on.get() {
                TEST_ALLOC_COUNT.with(|count| count.set(count.get() + 1));
            }
        });
        unsafe { std::alloc::System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(ptr, layout) }
    }
}

#[cfg(test)]
#[global_allocator]
static TEST_ALLOCATOR: CountingAlloc = CountingAlloc;

#[cfg(test)]
mod tests;
