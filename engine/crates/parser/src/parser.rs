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

/// Whether a quote still open at the end of its line closes later in `rest`. When
/// the next quote opens another string, this one only lost its closing quote.
fn closes_on_a_later_line(rest: &str) -> bool {
    let mut escaped = false;
    let Some(quote) = rest.bytes().position(|b| {
        let closes = b == b'"' && !escaped;
        escaped = b == b'\\' && !escaped;
        closes
    }) else {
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
mod tests {
    use super::*;

    #[test]
    fn simple_key_value() {
        let table = StringTable::new();
        let result = parse_string("foo = bar", &table);
        assert_eq!(result.root_children.len(), 1);
    }

    #[test]
    fn color_prefixes_are_retained_on_clause_values() {
        let table = StringTable::new();
        for (source, expected) in [
            ("color = rgb { 1 2 3 }", ColorPrefix::Rgb),
            ("color = HSV { 0.5 1 1 }", ColorPrefix::Hsv),
            ("color = hsv360 { 340 60 55 }", ColorPrefix::Hsv360),
            ("color = hsv 360 { 340 60 55 }", ColorPrefix::Hsv360),
        ] {
            let parsed = parse_string(source, &table);
            let Child::Leaf(idx) = &parsed.root_children[0] else {
                panic!("expected keyed color clause")
            };
            let leaf = &parsed.arena.leaves[*idx as usize];
            assert_eq!(leaf.color_prefix, Some(expected), "{source}");
            assert!(matches!(leaf.value, Value::Clause(_)), "{source}");
            assert_eq!(
                leaf.value_pos.start.col, 8,
                "range includes the prefix: {source}"
            );
        }
    }

    fn comment_heavy_source(comment_count: usize) -> String {
        use std::fmt::Write;
        let mut input = String::new();
        for i in 0..comment_count {
            let _ = writeln!(input, "# comment {i}");
        }
        input.push_str("last = 1\n");
        input
    }

    #[test]
    fn retained_comments_resolve_from_one_shared_pool() {
        let table = StringTable::new();
        let parsed = parse_string("# first\nnext = 1\n# second\nlast = 2\n", &table);
        let comments = &parsed.arena.comments;
        assert_eq!(comments.len(), 2);
        assert_eq!(parsed.arena.comment_text(&comments[0]), Some("# first"));
        assert_eq!(parsed.arena.comment_text(&comments[1]), Some("# second"));
        assert!(parsed.arena.comment_pool.is_some());
        // A comment-free or discard-mode parse retains no pool buffer at all.
        let no_comments = parse_string_without_comments("# dropped\na = 1\n", &table);
        assert!(no_comments.arena.comments.is_empty());
        assert!(no_comments.arena.comment_pool.is_none());
    }

    #[test]
    fn retained_comments_do_not_intern_into_the_overlay() {
        let base = StringTable::new();
        let overlay = base.with_overlay();
        let guard = overlay
            .overlay_guard()
            .expect("overlay handle has a region");
        let entries_before_comments_only = guard.entries();
        let parsed = parse_string("# uno\ntwo = 2\n# tres\nfour = 4\n", &overlay);
        // Exactly the two leaf keys are interned; the two comments add nothing.
        assert_eq!(
            guard.entries(),
            entries_before_comments_only + 2,
            "comment text must be pooled, not interned"
        );
        assert_eq!(
            parsed.arena.comment_text(&parsed.arena.comments[0]),
            Some("# uno")
        );
    }

    /// Counts allocations made on the calling thread between setup and read,
    /// so concurrent test threads cannot pollute the measurement.
    fn allocations_on_this_thread<T>(work: impl FnOnce() -> T) -> (T, usize) {
        TEST_ALLOC_ON.with(|on| on.set(true));
        TEST_ALLOC_COUNT.with(|count| count.set(0));
        let result = work();
        TEST_ALLOC_ON.with(|on| on.set(false));
        let allocations = TEST_ALLOC_COUNT.with(|count| count.get());
        (result, allocations)
    }

    /// Gate for #575: the identical file except for the comment count may only
    /// grow logarithmically (vec and pool doubling); a per-comment `String`
    /// would add one allocation per extra comment.
    #[test]
    fn retaining_many_comments_does_not_allocate_text_per_comment() {
        let table = StringTable::new();
        let one_source = comment_heavy_source(1);
        let many_source = comment_heavy_source(128);
        // Warm the interner so "last" costs the same in both measured parses.
        let _ = parse_string(&one_source, &table);

        let (_, one) = allocations_on_this_thread(|| parse_string(&one_source, &table));
        let (_, many) = allocations_on_this_thread(|| parse_string(&many_source, &table));

        assert!(
            many.saturating_sub(one) < 64,
            "127 extra comments cost {} allocations; the pool must absorb them without \
             allocating per comment",
            many.saturating_sub(one)
        );
    }

    #[test]
    fn bom_positions_address_the_original_input_for_both_entry_points() {
        let input = "\u{FEFF}first = 1\n  second = 2";
        for parsed in [
            parse_string(input, &StringTable::new()),
            parse_string_without_comments(input, &StringTable::new()),
        ] {
            let Child::Leaf(first) = &parsed.root_children[0] else {
                panic!("expected first leaf");
            };
            let Child::Leaf(second) = &parsed.root_children[1] else {
                panic!("expected second leaf");
            };
            assert_eq!(parsed.arena.leaves[*first as usize].pos.start.col, 1);
            assert_eq!(
                parsed.arena.leaves[*second as usize].pos.start,
                SourcePos { line: 2, col: 2 }
            );
        }
    }

    #[test]
    fn discarding_comments_preserves_statements() {
        let table = StringTable::new();
        let parsed = parse_string_without_comments(
            "# ignored\nfirst = 1\n# also ignored\nsecond = 2",
            &table,
        );
        assert!(parsed.arena.comments.is_empty());
        assert_eq!(parsed.root_children.len(), 2);
    }

    #[test]
    fn nested_clause() {
        let table = StringTable::new();
        let result = parse_string("root = { a = 1 }", &table);
        assert_eq!(result.root_children.len(), 1);
    }

    #[test]
    fn names_file_has_no_false_unclosed_clause() {
        let src = "\
GER = {
    male = {
        names = { \"Hans\" \"Jürgen\" \"O'Brien\" \"José\" }
    }
    female = {
        names = { \"Anna\" \"María\" }
    }
    surnames = { \"Müller\" \"D'Angelo\" \"Schröder\" }
    callsigns = { \"Falke\" \"Adler\" Demon }
}
ENG = {
    male = { names = { \"John\" \"Jack\" } }
    female = { names = { \"Mary\" } }
    surnames = { \"Smith\" }
}
";
        let table = StringTable::new();
        let result = parse_string(src, &table);
        assert!(
            result.errors.is_empty(),
            "expected no parse errors, got: {:?}",
            result.errors
        );
        assert_eq!(result.root_children.len(), 2, "two country blocks");
    }

    #[test]
    fn parse_real_file() {
        let path = cwtools_test_support::testfiles()
            .join("performancetest2/common/static_modifiers/cc_colony_events_static_modifiers.txt");
        let input = std::fs::read_to_string(path).unwrap();
        let table = StringTable::new();
        let result = parse_string(&input, &table);
        assert!(!result.root_children.is_empty());
        assert!(!table.is_empty());
    }

    #[test]
    fn parse_angle_bracket_value() {
        let table = StringTable::new();
        let result = parse_string("ethos = <ethos>", &table);
        assert_eq!(result.root_children.len(), 1);
        if let Child::Leaf(idx) = &result.root_children[0] {
            let leaf = &result.arena.leaves[*idx as usize];
            let key = table.get_string(leaf.key.normal).unwrap_or_default();
            assert_eq!(key, "ethos");
            let val = match &leaf.value {
                Value::String(t) | Value::QString(t) => {
                    table.get_string(t.normal).unwrap_or_default()
                }
                _ => panic!("expected string value, got {:?}", leaf.value),
            };
            assert_eq!(val, "<ethos>");
        } else {
            panic!("expected leaf child");
        }
    }

    fn value_of(result: &ParsedFile, _table: &StringTable, idx: usize) -> Value {
        match &result.root_children[idx] {
            Child::Leaf(i) => result.arena.leaves[*i as usize].value.clone(),
            Child::LeafValue(i) => result.arena.leaf_values[*i as usize].value.clone(),
            _ => panic!("unexpected child kind"),
        }
    }

    #[test]
    fn date_token_is_string() {
        let table = StringTable::new();
        let result = parse_string("start = 1444.11.11", &table);
        match value_of(&result, &table, 0) {
            Value::String(t) => {
                assert_eq!(table.get_string(t.normal).unwrap_or_default(), "1444.11.11");
            }
            v => panic!("expected String, got {:?}", v),
        }
    }

    #[test]
    fn normal_float_parses() {
        let table = StringTable::new();
        let result = parse_string("x = 2.75", &table);
        match value_of(&result, &table, 0) {
            Value::Float(f) => assert!((f - 2.75).abs() < 1e-9),
            v => panic!("expected Float, got {:?}", v),
        }
    }

    #[test]
    fn hex_like_token_is_string() {
        let table = StringTable::new();
        let result = parse_string("x = 0x1A", &table);
        match value_of(&result, &table, 0) {
            Value::String(t) => {
                assert_eq!(table.get_string(t.normal).unwrap_or_default(), "0x1A");
            }
            v => panic!("expected String, got {:?}", v),
        }
    }

    #[test]
    fn scientific_like_token_is_string() {
        let table = StringTable::new();
        let result = parse_string("x = 1e5", &table);
        match value_of(&result, &table, 0) {
            Value::String(t) => {
                assert_eq!(table.get_string(t.normal).unwrap_or_default(), "1e5");
            }
            v => panic!("expected String, got {:?}", v),
        }
    }

    #[test]
    fn leading_plus_parses_as_int() {
        let table = StringTable::new();
        let result = parse_string("x = +5", &table);
        match value_of(&result, &table, 0) {
            Value::Int(5) => {}
            v => panic!("expected Int(5), got {:?}", v),
        }
    }

    #[test]
    fn leading_plus_float() {
        let table = StringTable::new();
        let result = parse_string("x = +2.75", &table);
        match value_of(&result, &table, 0) {
            Value::Float(f) => assert!((f - 2.75).abs() < 1e-9),
            v => panic!("expected Float, got {:?}", v),
        }
    }

    #[test]
    fn qstr_backslash_n_stays_literal() {
        let table = StringTable::new();
        let result = parse_string(r#"x = "hello\nworld""#, &table);
        match value_of(&result, &table, 0) {
            Value::QString(t) => {
                let raw = table.get_string(t.normal).unwrap_or_default();
                let inner = raw.trim_matches('"');
                assert!(
                    !inner.contains('\n'),
                    "\\n should stay as two chars, not a newline; got: {:?}",
                    inner
                );
                assert!(inner.contains('\\'), "backslash should be preserved");
            }
            v => panic!("expected QString, got {:?}", v),
        }
    }

    #[test]
    fn qstr_escaped_quote_is_unescaped() {
        let table = StringTable::new();
        let result = parse_string(r#"x = "say \"hi\"""#, &table);
        match value_of(&result, &table, 0) {
            Value::QString(t) => {
                let raw = table.get_string(t.normal).unwrap_or_default();
                let inner = raw
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(&raw);
                assert_eq!(inner, r#"say "hi""#);
            }
            v => panic!("expected QString, got {:?}", v),
        }
    }

    #[test]
    fn parsed_ast_keeps_no_growth_slack() {
        let table = StringTable::new();
        let source =
            "outer = { a = 1 b = 2 c = 3 inner = { d = 4 e = 5 f = 6 } g = 7 }\nx = 1\ny = 2\n";
        let result = parse_string(source, &table);
        assert_eq!(result.root_children.capacity(), result.root_children.len());
        let arena = &result.arena;
        assert_eq!(arena.leaves.capacity(), arena.leaves.len());
        assert_eq!(arena.leaf_values.capacity(), arena.leaf_values.len());
        assert_eq!(arena.comments.capacity(), arena.comments.len());
        assert_eq!(
            arena.conditional_params.capacity(),
            arena.conditional_params.len()
        );
        let mut clauses = 0;
        for leaf in &arena.leaves {
            if let Value::Clause(children) = &leaf.value {
                clauses += 1;
                assert_eq!(children.capacity(), children.len());
            }
        }
        assert_eq!(clauses, 2);
    }

    #[test]
    fn qstr_double_backslash_collapses() {
        let table = StringTable::new();
        let result = parse_string(r#"x = "a\\b""#, &table);
        match value_of(&result, &table, 0) {
            Value::QString(t) => {
                let raw = table.get_string(t.normal).unwrap_or_default();
                let inner = raw.trim_matches('"');
                assert_eq!(inner, r"a\b");
            }
            v => panic!("expected QString, got {:?}", v),
        }
    }

    fn clause_leafvalues(result: &ParsedFile, table: &StringTable) -> Vec<String> {
        let leaf = match &result.root_children[0] {
            Child::Leaf(i) => &result.arena.leaves[*i as usize],
            _ => panic!("expected leaf"),
        };
        let children = match &leaf.value {
            Value::Clause(c) => c,
            v => panic!("expected clause, got {:?}", v),
        };
        children
            .iter()
            .filter_map(|c| match c {
                Child::LeafValue(i) => {
                    let raw = match &result.arena.leaf_values[*i as usize].value {
                        Value::QString(t) | Value::String(t) => {
                            table.get_string(t.normal).unwrap_or_default()
                        }
                        other => panic!("expected string leafvalue, got {:?}", other),
                    };
                    Some(
                        raw.strip_prefix('"')
                            .and_then(|s| s.strip_suffix('"'))
                            .unwrap_or(&raw)
                            .to_string(),
                    )
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn qstr_interior_quotes_split_and_never_swallow_brace() {
        let table = StringTable::new();
        let result = parse_string(r#"callsigns = { "Sunshine" Demon }"#, &table);
        assert!(
            result.errors.is_empty(),
            "quoted-then-bare must not error: {:?}",
            result.errors
        );
        assert_eq!(
            clause_leafvalues(&result, &table),
            vec!["Sunshine", "Demon"],
            "quoted value then bare value are two separate entries"
        );
        let result = parse_string(r#"n = { "Division "Castillejos"" }"#, &table);
        assert!(
            result.errors.is_empty(),
            "interior-quote name must not error: {:?}",
            result.errors
        );
        assert!(
            clause_leafvalues(&result, &table).len() > 1,
            "interior-quote name splits into multiple values"
        );
    }

    #[test]
    fn qstr_space_separated_strings_still_split() {
        let table = StringTable::new();
        let result = parse_string(
            r#"n = { "light_armor" "medium_armor" "heavy_armor" }"#,
            &table,
        );
        let lvs = clause_leafvalues(&result, &table);
        assert_eq!(
            lvs,
            vec!["light_armor", "medium_armor", "heavy_armor"],
            "space-separated quoted strings must remain separate"
        );
    }

    #[test]
    fn numeric_leafvalues_are_not_interned_as_keys() {
        let table = StringTable::new();
        let result = parse_string("n = { 1 2 3 }", &table);
        let Child::Leaf(root_idx) = &result.root_children[0] else {
            panic!("expected root leaf");
        };
        let Value::Clause(children) = &result.arena.leaves[*root_idx as usize].value else {
            panic!("expected clause");
        };
        let values: Vec<Value> = children
            .iter()
            .map(|c| match c {
                Child::LeafValue(i) => result.arena.leaf_values[*i as usize].value.clone(),
                other => panic!("expected bare leaf values, got {other:?}"),
            })
            .collect();
        assert_eq!(
            values,
            vec![Value::Int(1), Value::Int(2), Value::Int(3)],
            "bare numbers must parse as ints, not strings"
        );
        assert_eq!(table.len(), 1, "only the key `n` is interned");
    }

    #[test]
    fn reparsed_leafvalues_do_not_grow_the_table() {
        let table = StringTable::new();
        let input = "n = { 1 2 3 }";
        for _ in 0..2 {
            assert_eq!(parse_string(input, &table).root_children.len(), 1);
        }
        assert_eq!(table.len(), 1, "no numeric entries across repeats");
    }

    #[test]
    fn boolean_leafvalues_are_not_interned_as_keys() {
        let table = StringTable::new();
        let result = parse_string("n = { yes no }", &table);
        let Child::Leaf(root_idx) = &result.root_children[0] else {
            panic!("expected root leaf");
        };
        let Value::Clause(children) = &result.arena.leaves[*root_idx as usize].value else {
            panic!("expected clause");
        };
        let values: Vec<Value> = children
            .iter()
            .map(|c| match c {
                Child::LeafValue(i) => result.arena.leaf_values[*i as usize].value.clone(),
                other => panic!("expected bare leaf values, got {other:?}"),
            })
            .collect();
        assert_eq!(
            values,
            vec![Value::Bool(true), Value::Bool(false)],
            "bare bools must parse as bools, not strings"
        );
        assert_eq!(table.len(), 1, "only the key `n` is interned");
    }

    #[test]
    fn numeric_key_still_interns_and_binds_its_value() {
        let table = StringTable::new();
        let result = parse_string("123 = 456", &table);
        match &result.root_children[0] {
            Child::Leaf(i) => {
                let leaf = &result.arena.leaves[*i as usize];
                assert_eq!(table.get_string(leaf.key.normal).as_deref(), Some("123"));
                assert_eq!(leaf.value, Value::Int(456));
            }
            other => panic!("expected a keyed leaf, got {other:?}"),
        }
    }

    #[test]
    fn quoted_keys_and_values_still_intern_after_commit() {
        let table = StringTable::new();
        let result = parse_string(r#""first" = "second""#, &table);
        match &result.root_children[0] {
            Child::Leaf(i) => {
                let leaf = &result.arena.leaves[*i as usize];
                let key = table.get_string(leaf.key.normal).unwrap_or_default();
                let Value::QString(value) = &leaf.value else {
                    panic!("expected a quoted value, got {:?}", leaf.value);
                };
                let value = table.get_string(value.normal).unwrap_or_default();
                assert_eq!(key, r#""first""#);
                assert_eq!(value, r#""second""#);
                assert_eq!(table.len(), 2, "both quoted tokens interned once");
            }
            other => panic!("expected a keyed leaf, got {other:?}"),
        }
    }

    #[test]
    fn quoted_key_escape_rules_match_value() {
        let table = StringTable::new();
        let result = parse_string(r#""my\"key" = 1"#, &table);
        if let Child::Leaf(i) = &result.root_children[0] {
            let leaf = &result.arena.leaves[*i as usize];
            let key_raw = table.get_string(leaf.key.normal).unwrap_or_default();
            assert!(key_raw.contains('"'), "key should contain unescaped quote");
        } else {
            panic!("expected leaf");
        }
    }

    #[test]
    fn well_formed_quoted_key_position_unchanged() {
        let table = StringTable::new();
        let result = parse_string("  \"k\" = 5", &table);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        match &result.root_children[0] {
            Child::Leaf(i) => {
                let leaf = &result.arena.leaves[*i as usize];
                assert_eq!(leaf.pos.start.col, 2, "quoted key starts after 2 spaces");
                assert_eq!(leaf.value, Value::Int(5));
            }
            other => panic!("expected a leaf, got {:?}", other),
        }
    }

    #[test]
    fn leaf_value_position_excludes_trailing_whitespace() {
        let table = StringTable::new();
        let result = parse_string("a = # comment\n  \"value\"  # tail\nb = yes", &table);
        let Child::Leaf(i) = &result.root_children[0] else {
            panic!("expected a leaf");
        };
        let leaf = &result.arena.leaves[*i as usize];
        assert_eq!(
            leaf.value_pos,
            SourceRange {
                start: SourcePos { line: 2, col: 2 },
                end: SourcePos { line: 2, col: 9 },
            }
        );
    }

    #[test]
    fn leaf_value_position_stops_before_an_own_line_comment() {
        let table = StringTable::new();
        let result = parse_string("root = {\n    1\n    # comment\n    2\n}\n", &table);
        let Child::Leaf(root_idx) = &result.root_children[0] else {
            panic!("expected root leaf");
        };
        let Value::Clause(children) = &result.arena.leaves[*root_idx as usize].value else {
            panic!("expected root clause");
        };
        let Child::LeafValue(value_idx) = &children[0] else {
            panic!("expected bare leaf value");
        };
        assert_eq!(
            result.arena.leaf_values[*value_idx as usize].pos,
            SourceRange {
                start: SourcePos { line: 2, col: 4 },
                end: SourcePos { line: 2, col: 5 },
            }
        );
    }

    #[test]
    fn leaf_value_position_preserves_a_blank_line_before_the_next_bare_value() {
        let table = StringTable::new();
        let result = parse_string("root = {\n    1\n\n    2\n}\n", &table);
        let Child::Leaf(root_idx) = &result.root_children[0] else {
            panic!("expected root leaf");
        };
        let Value::Clause(children) = &result.arena.leaves[*root_idx as usize].value else {
            panic!("expected root clause");
        };
        let Child::LeafValue(value_idx) = &children[0] else {
            panic!("expected bare leaf value");
        };
        assert_eq!(
            result.arena.leaf_values[*value_idx as usize].pos.end,
            SourcePos { line: 2, col: 5 }
        );
    }

    #[test]
    fn leaf_value_positions_cover_every_rhs_shape() {
        use crate::fix::{SpanEdit, apply_edits};

        let input = r#"plain=bare # trailing
quoted = "a😀\"b" # trailing
integer = +42
boolean= no
block = { nested = value }
shorthand { nested = value }
"#;
        let table = StringTable::new();
        let result = parse_string(input, &table);
        let edits = result
            .root_children
            .iter()
            .filter_map(|child| match child {
                Child::Leaf(idx) => Some(&result.arena.leaves[*idx as usize]),
                Child::Comment(_) => None,
                other => panic!("expected keyed leaf, got {other:?}"),
            })
            .map(|leaf| {
                let key = table.get_string(leaf.key.normal).unwrap();
                SpanEdit {
                    range: leaf.value_pos,
                    replacement: format!("<{key}>"),
                }
            })
            .collect::<Vec<_>>();

        assert_eq!(
            apply_edits(input, &edits),
            "plain=<plain> # trailing\nquoted = <quoted> # trailing\ninteger = <integer>\nboolean= <boolean>\nblock = <block>\nshorthand <shorthand>\n"
        );
    }

    #[test]
    fn missing_leaf_value_has_an_empty_value_span() {
        let table = StringTable::new();
        let result = parse_string("missing = ", &table);
        let Child::Leaf(idx) = result.root_children[0] else {
            panic!("expected a leaf");
        };
        let leaf = &result.arena.leaves[idx as usize];
        assert_eq!(
            leaf.value_pos,
            SourceRange {
                start: SourcePos { line: 1, col: 10 },
                end: SourcePos { line: 1, col: 10 },
            }
        );
    }

    #[test]
    fn bare_string_value_excludes_non_string_forms() {
        assert!(is_bare_string_value("my_key"));
        assert!(is_bare_string_value("YES"));
        assert!(!is_bare_string_value("yes"));
        assert!(!is_bare_string_value("123"));
        assert!(!is_bare_string_value("+token"));
        assert!(!is_bare_string_value("-token"));
        assert!(!is_bare_string_value("foo=bar"));
    }

    // Issue 4: CRLF column tracking — '\r' must not advance col.

    #[test]
    fn crlf_does_not_double_count_column() {
        // Two identical assignments, one with CRLF line ending, one with LF.
        let table = StringTable::new();
        let crlf = parse_string("a = 1\r\nb = 2", &table);
        let lf = parse_string("a = 1\nb = 2", &table);
        let col_crlf = match &crlf.root_children[1] {
            Child::Leaf(i) => crlf.arena.leaves[*i as usize].pos.start.col,
            _ => panic!(),
        };
        let col_lf = match &lf.root_children[1] {
            Child::Leaf(i) => lf.arena.leaves[*i as usize].pos.start.col,
            _ => panic!(),
        };
        assert_eq!(
            col_crlf, col_lf,
            "CRLF should not skew column (crlf={}, lf={})",
            col_crlf, col_lf
        );
    }

    #[test]
    fn columns_count_chars_through_multibyte_keys_values_and_comments() {
        let table = StringTable::new();
        let src = "clé = vàlue # ünï\nnext = \"日本語\" # 😀\r\nlast = 1";
        let result = parse_string(src, &table);
        let range = |start: (u32, u16), end: (u32, u16)| SourceRange {
            start: SourcePos {
                line: start.0,
                col: start.1,
            },
            end: SourcePos {
                line: end.0,
                col: end.1,
            },
        };
        let leaves = &result.arena.leaves;
        assert_eq!(leaves.len(), 3);
        assert_eq!(leaves[0].value_pos, range((1, 6), (1, 11)));
        assert_eq!(leaves[1].pos.start, SourcePos { line: 2, col: 0 });
        assert_eq!(leaves[1].value_pos, range((2, 7), (2, 12)));
        assert_eq!(leaves[2].pos.start, SourcePos { line: 3, col: 0 });
        let comments = &result.arena.comments;
        assert_eq!(comments.len(), 2);
        assert_eq!(result.arena.comment_text(&comments[0]), Some("# ünï"));
        assert_eq!(comments[0].pos, range((1, 12), (1, 17)));
        assert_eq!(result.arena.comment_text(&comments[1]), Some("# 😀\r"));
        assert_eq!(comments[1].pos, range((2, 13), (2, 16)));
    }

    #[test]
    fn crlf_inside_quoted_string_and_comment_is_not_a_column() {
        let table = StringTable::new();
        let result = parse_string("a = \"x\r y\" # c\r\nb = 1", &table);
        let leaf = &result.arena.leaves[0];
        assert_eq!(
            leaf.value_pos,
            SourceRange {
                start: SourcePos { line: 1, col: 4 },
                end: SourcePos { line: 1, col: 9 },
            }
        );
        assert_eq!(
            result.arena.comments[0].pos.end,
            SourcePos { line: 1, col: 13 }
        );
        assert_eq!(
            result.arena.leaves[1].pos.start,
            SourcePos { line: 2, col: 0 }
        );
    }

    #[test]
    fn metaprogramming_prefix() {
        let table = StringTable::new();
        let input = r"x = @\[expr]";
        let result = parse_string(input, &table);
        match value_of(&result, &table, 0) {
            Value::String(t) => {
                let s = table.get_string(t.normal).unwrap_or_default();
                assert_eq!(s, r"@\[expr]");
            }
            v => panic!("expected String, got {:?}", v),
        }
    }

    #[test]
    fn unclosed_metaprogramming_bracket_keeps_the_rest_of_the_file() {
        let table = StringTable::new();
        let input = "a = {\n\tb = @\\[ 1 + 2\n\tc = yes\n}\nd = yes\n";
        let result = parse_string(input, &table);
        assert!(
            result
                .errors
                .iter()
                .any(|e| format!("{e:?}").contains("unclosed metaprogramming bracket")),
            "expected the unclosed-bracket error, got {:?}",
            result.errors
        );
        assert_eq!(
            result.root_children.len(),
            2,
            "the statement after the clause must survive an unclosed bracket"
        );
    }

    #[test]
    fn a_line_of_unclosed_metaprogramming_brackets_is_scanned_once() {
        let table = StringTable::new();
        // 200,000 brackets on one line: rescanning the rest of the line for each
        // is 2 * 10^10 steps and does not finish; one scan is immediate.
        let count = 200_000;
        let mut input = "@\\[ ".repeat(count);
        input.push_str("\nafter = yes\n");
        let started = std::time::Instant::now();
        let result = parse_string(&input, &table);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "took {:?}",
            started.elapsed()
        );
        let unclosed = result
            .errors
            .iter()
            .filter(|e| format!("{e:?}").contains("unclosed metaprogramming bracket"))
            .count();
        assert_eq!(unclosed, count);
        let last = result.root_children.last().expect("the statement after");
        assert!(matches!(last, Child::Leaf(_)), "{last:?}");
    }

    #[test]
    fn a_closed_bracket_after_an_unclosed_line_still_parses() {
        let table = StringTable::new();
        let result = parse_string("a = @\\[ 1\nb = @\\[ 2 ]\n", &table);
        // The unclosed line leaves its fragments as extra statements before `b`.
        match value_of(&result, &table, result.root_children.len() - 1) {
            Value::String(t) => {
                assert_eq!(table.get_string(t.normal).unwrap_or_default(), r"@\[ 2 ]");
            }
            v => panic!("expected String, got {v:?}"),
        }
    }

    #[test]
    fn unclosed_metaprogramming_bracket_does_not_reach_a_later_closing_bracket() {
        let table = StringTable::new();
        let input = "a = {\n\tx = @\\[ 1 + 2\n\ty = 2\n}\nb = { c = yes }\nz = @\\[ 3 ]\nw = 1\n";
        let result = parse_string(input, &table);
        assert_eq!(result.root_children.len(), 4, "a, b, z and w");
        assert_eq!(
            result
                .errors
                .iter()
                .filter(|e| format!("{e:?}").contains("unclosed metaprogramming bracket"))
                .count(),
            1
        );
    }

    #[test]
    fn unclosed_key_rhs_quote_produces_error() {
        let table = StringTable::new();
        let result = parse_string("a = \"oops\nb = 1", &table);
        assert!(
            !result.errors.is_empty(),
            "expected a parse error for the unclosed quoted string"
        );
        assert_eq!(
            result.root_children.len(),
            2,
            "both statements must be present even after an unclosed quote"
        );
    }

    #[test]
    fn a_quoted_value_may_span_lines() {
        let table = StringTable::new();
        for (input, text) in [
            ("a = \"\n\tadd = 1\n\"\nb = 1", "\"\n\tadd = 1\n\""),
            (
                "a = \"owner? = {\n\tx = 1\n}\"\nb = 1",
                "\"owner? = {\n\tx = 1\n}\"",
            ),
            (
                "a = \"\r\n\tname = \\\"X\\\"\r\n}\"\r\nb = 1",
                "\"\r\n\tname = \"X\"\r\n}\"",
            ),
        ] {
            let result = parse_string(input, &table);
            assert!(result.errors.is_empty(), "{input:?}: {:?}", result.errors);
            assert_eq!(result.root_children.len(), 2, "{input:?}");
            let Value::QString(value) = &result.arena.leaves[0].value else {
                panic!("expected a quoted value in {input:?}");
            };
            assert_eq!(table.get_string(value.normal).unwrap_or_default(), text);
            let last_line = input.matches('\n').count() as u32 + 1;
            assert_eq!(result.arena.leaves[1].pos.start.line, last_line);
        }
    }

    #[test]
    fn a_bare_quoted_value_may_span_lines() {
        let table = StringTable::new();
        let result = parse_string("a = {\n\"\n\tx = 1\n\"\n\"\n\ty = 2\n\"\n}", &table);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.unclosed_leaf_value_quote_line, None);
        assert_eq!(result.arena.leaf_values.len(), 2);
    }

    /// The next quote opens another string, so the first one lost its closing quote.
    #[test]
    fn a_missing_closing_quote_does_not_reach_the_next_string() {
        let table = StringTable::new();
        for input in [
            "a = \"oops\nb = \"fine\"\n",
            "a = \"oops\nb = \" fine\"\n",
            "a = \"oops\nb = \"\"\n",
            "a = \"oops\nc = { \"x\" }\nb = 1\n",
        ] {
            let result = parse_string(input, &table);
            let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
            assert_eq!(
                messages,
                ["1:4: unclosed quoted string starting at line 1"],
                "{input:?}"
            );
        }
        let names = parse_string("n = {\n\"Falke\n\"Adler\"\n}", &table);
        assert_eq!(names.unclosed_leaf_value_quote_line, Some(2));
        assert_eq!(names.arena.leaf_values.len(), 2);
    }

    #[test]
    fn unclosed_key_rhs_quote_at_eof_produces_error() {
        let table = StringTable::new();
        let result = parse_string("a = \"unterminated", &table);
        assert!(
            !result.errors.is_empty(),
            "expected a parse error for an unclosed string at EOF"
        );
    }

    #[test]
    fn unclosed_quoted_key_terminates_at_newline_with_error() {
        let table = StringTable::new();
        let result = parse_string("\"foo\n= 5\nbar = 1\n", &table);
        assert!(
            !result.errors.is_empty(),
            "the committed quoted key should report its unclosed string"
        );
        let bar = result
            .root_children
            .iter()
            .find_map(|c| match c {
                Child::Leaf(i) => {
                    let leaf = &result.arena.leaves[*i as usize];
                    (table.get_string(leaf.key.normal).unwrap_or_default() == "bar")
                        .then(|| leaf.value.clone())
                }
                _ => None,
            })
            .expect("`bar = 1` must parse as its own leaf, not be swallowed by the quoted key");
        assert_eq!(bar, Value::Int(1));
    }

    #[test]
    fn unclosed_quoted_key_followed_by_operator_produces_error() {
        let table = StringTable::new();
        let result = parse_string("\"unterminated\n= 5", &table);
        assert!(
            !result.errors.is_empty(),
            "the committed quoted key should report its unclosed string"
        );
    }

    #[test]
    fn unclosed_quoted_key_with_same_line_operator_produces_error() {
        let table = StringTable::new();
        let result = parse_string("\"unterminated = 5", &table);
        assert!(
            !result.errors.is_empty(),
            "an unclosed quoted key before a same-line operator must report an error"
        );
    }

    #[test]
    fn unclosed_quoted_key_swallowing_less_than_produces_error() {
        let table = StringTable::new();
        let result = parse_string("\"foo < 5", &table);
        let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
        assert_eq!(
            messages,
            ["1:0: unclosed quoted string starting at line 1"],
            "an unclosed quoted key swallowing `<` must keep its diagnostic"
        );
    }

    #[test]
    fn unclosed_quoted_key_swallowing_greater_than_produces_error() {
        let table = StringTable::new();
        let result = parse_string("\"foo > 5", &table);
        let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
        assert_eq!(
            messages,
            ["1:0: unclosed quoted string starting at line 1"],
            "an unclosed quoted key swallowing `>` must keep its diagnostic"
        );
    }

    #[test]
    fn unclosed_quoted_key_swallowing_shorthand_brace_produces_error() {
        let table = StringTable::new();
        let result = parse_string("a = {\n  \"foo {\n    x = 1\n  }\n}\n", &table);
        let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
        assert_eq!(
            messages,
            [
                "2:2: unclosed quoted string starting at line 2",
                "5:0: unexpected '}': no open clause to close",
            ],
            "the unclosed quoted key swallowing a `{{` shorthand must keep its \
             diagnostic at the quote"
        );
    }

    #[test]
    fn unclosed_quote_swallowing_closing_brace_produces_error() {
        let table = StringTable::new();
        for (input, expected) in [
            (
                "a = { \"foo }\nb = 1\n",
                [
                    "1:6: unclosed quoted string starting at line 1",
                    "3:0: unclosed clause: expected '}' before end of file",
                ],
            ),
            (
                "a = {\n  b = { \"foo }\n  c = 1\n}\nd = 1\n",
                [
                    "2:8: unclosed quoted string starting at line 2",
                    "6:0: unclosed clause: expected '}' before end of file",
                ],
            ),
        ] {
            let result = parse_string(input, &table);
            let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
            assert_eq!(
                messages, expected,
                "the unclosed quote swallowing a closing `}}` must keep its \
                 diagnostic at the quote in {input:?}"
            );
        }
    }

    #[test]
    fn extra_closing_brace_is_reported_and_the_rest_still_parses() {
        let table = StringTable::new();
        for (input, expected, roots) in [
            ("a = { x = 1 }\n}\nb = 2\n", vec!["2:0"], 2),
            ("a = { x = 1 } }\nb = 2\n", vec!["1:14"], 2),
            ("}\n}\na = 1", vec!["1:0", "2:0"], 1),
            ("a = { # }\n x = \"}\" }\n# }\n", vec![], 1),
            ("a = { b = { } } b = { }", vec![], 2),
        ] {
            let result = parse_string(input, &table);
            let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
            let expected: Vec<String> = expected
                .iter()
                .map(|at| format!("{at}: unexpected '}}': no open clause to close"))
                .collect();
            assert_eq!(messages, expected, "{input:?}");
            let kept = result
                .root_children
                .iter()
                .filter(|c| matches!(c, Child::Leaf(_)))
                .count();
            assert_eq!(kept, roots, "{input:?}");
        }
    }

    #[test]
    fn unclosed_quote_leafvalue_does_not_leak_speculative_key_error() {
        let table = StringTable::new();
        let result = parse_string("n = { \"Falke\n Adler }", &table);
        assert!(
            result.errors.is_empty(),
            "leaf-value quote recovery should discard speculative key errors: {:?}",
            result.errors
        );
        assert_eq!(
            result.unclosed_leaf_value_quote_line,
            Some(1),
            "the parser must record the suppressed unclosed leaf-value quote for the formatter"
        );
    }

    #[test]
    fn unclosed_leaf_value_quote_is_only_recorded_when_a_string_stays_open() {
        let table = StringTable::new();
        // Closed quotes never set the flag, whatever their text contains.
        for input in ["foo = \"bar\"", "foo = \"a< >?\"", "foo\"bar = x"] {
            let result = parse_string(input, &table);
            assert_eq!(
                result.unclosed_leaf_value_quote_line, None,
                "{input:?} must not record an unclosed leaf-value quote"
            );
        }
    }

    fn keyed_clause_key(result: &ParsedFile, table: &StringTable, idx: usize) -> String {
        match &result.root_children[idx] {
            Child::Leaf(i) => {
                let leaf = &result.arena.leaves[*i as usize];
                assert!(
                    matches!(leaf.value, Value::Clause(_)),
                    "expected a keyed clause, got {:?}",
                    leaf.value
                );
                table.get_string(leaf.key.normal).unwrap_or_default()
            }
            other => panic!("expected a keyed-clause Leaf, got {:?}", other),
        }
    }

    #[test]
    fn question_selector_key_is_one_keyed_clause() {
        let table = StringTable::new();
        let result = parse_string("war_propaganda_decision_cost?150 = { value = 150 }", &table);
        assert_eq!(
            result.root_children.len(),
            1,
            "the `?150` selector must not split the key from its clause: {:?}",
            result.root_children
        );
        assert_eq!(
            keyed_clause_key(&result, &table, 0),
            "war_propaganda_decision_cost?150"
        );
    }

    #[test]
    fn question_selector_key_pretaog_leaf_form() {
        let table = StringTable::new();
        let result = parse_string("war_propaganda_decision_cost?150 = 100", &table);
        assert_eq!(result.root_children.len(), 1, "{:?}", result.root_children);
        match &result.root_children[0] {
            Child::Leaf(i) => {
                let leaf = &result.arena.leaves[*i as usize];
                assert_eq!(
                    table.get_string(leaf.key.normal).unwrap_or_default(),
                    "war_propaganda_decision_cost?150"
                );
            }
            other => panic!("expected a single key=value Leaf, got {:?}", other),
        }
    }

    #[test]
    fn caret_selector_key_is_one_keyed_clause() {
        let table = StringTable::new();
        let result = parse_string("war_propaganda_decision_cost^foo = { value = 150 }", &table);
        assert_eq!(result.root_children.len(), 1, "{:?}", result.root_children);
        assert_eq!(
            keyed_clause_key(&result, &table, 0),
            "war_propaganda_decision_cost^foo"
        );
    }

    #[test]
    fn question_equal_operator_still_parses() {
        for src in ["foo ?= bar", "foo?= bar"] {
            let table = StringTable::new();
            let result = parse_string(src, &table);
            assert_eq!(
                result.root_children.len(),
                1,
                "`{}` must be one statement: {:?}",
                src,
                result.root_children
            );
            match &result.root_children[0] {
                Child::Leaf(i) => {
                    let leaf = &result.arena.leaves[*i as usize];
                    assert_eq!(
                        table.get_string(leaf.key.normal).unwrap_or_default(),
                        "foo",
                        "`{}` key must be `foo`, not carry the `?`",
                        src
                    );
                    assert_eq!(
                        leaf.op,
                        Operator::QuestionEqual,
                        "`{}` must keep the `?=` operator",
                        src
                    );
                }
                other => panic!("`{}`: expected a Leaf, got {:?}", src, other),
            }
        }
    }

    #[test]
    fn question_marks_inside_keys_stop_only_at_question_equal() {
        for (src, key, value_col) in [
            ("ключ?= 1", "ключ", 7),
            ("a?b?= 1", "a?b", 6),
            ("a??= 1", "a?", 5),
        ] {
            let table = StringTable::new();
            let result = parse_string(src, &table);
            assert_eq!(result.root_children.len(), 1, "{src}");
            let leaf = &result.arena.leaves[0];
            assert_eq!(
                table.get_string(leaf.key.normal).unwrap_or_default(),
                key,
                "{src}"
            );
            assert_eq!(leaf.op, Operator::QuestionEqual, "{src}");
            assert_eq!(leaf.value_pos.start.col, value_col, "{src}");
        }
    }

    // Clause nesting is bounded. A stack overflow aborts the process instead of
    // unwinding, so an unbounded parser lets a 48 KB file kill the language server
    // on every scan, and the file stays on disk, so it kills it again on every restart.

    /// `root = { a = { a = ... 1 ... } }` nested exactly `depth` clauses deep.
    fn nested_clauses(depth: usize) -> String {
        let mut s = String::with_capacity(depth * 8 + 16);
        s.push_str("root = ");
        for _ in 0..depth {
            s.push_str("{ a = ");
        }
        s.push('1');
        for _ in 0..depth {
            s.push_str(" }");
        }
        s
    }

    fn depth_errors(result: &ParsedFile) -> Vec<String> {
        result
            .errors
            .iter()
            .map(|e| e.to_string())
            .filter(|m| m.contains("nesting"))
            .collect()
    }

    #[test]
    fn nesting_past_the_depth_cap_errors_instead_of_overflowing() {
        // 30,000 levels is the reproducer that aborted with "fatal runtime
        // error: stack overflow" on the default 8 MB main stack.
        let table = StringTable::new();
        let result = parse_string(&nested_clauses(30_000), &table);
        let errs = depth_errors(&result);
        assert_eq!(errs.len(), 1, "one depth error, got: {:?}", result.errors);
        assert!(
            errs[0].contains(&MAX_CLAUSE_DEPTH.to_string()),
            "the error must name the limit, got: {}",
            errs[0]
        );
        assert_eq!(result.root_children.len(), 1, "the root statement survives");
    }

    #[test]
    fn conditional_parameter_blocks_are_statement_level_boundaries() {
        let table = StringTable::new();
        let source = "my_effect = {\n\t[[ONLY_COND] set_country_flag = yes ]\n\t[[!NEGATED]\n\t\tx = 1\n\t]\n}\n";
        let result = parse_string(source, &table);
        let Child::Leaf(root_idx) = result.root_children[0] else {
            panic!("expected a keyed my_effect clause");
        };
        let Value::Clause(children) = &result.arena.leaves[root_idx as usize].value else {
            panic!("expected a my_effect clause");
        };
        let param = |idx: &ConditionalParamIdx| &result.arena.conditional_params[*idx as usize];
        match children.as_slice() {
            [
                Child::ConditionalParam(a),
                Child::Leaf(_),
                Child::ConditionalParam(b),
                Child::ConditionalParam(c),
                Child::Leaf(_),
                Child::ConditionalParam(d),
            ] => {
                let open = param(a);
                assert_eq!(
                    table.get_string(open.name.expect("an opening header").normal),
                    Some("ONLY_COND".to_string())
                );
                assert!(!open.negated);
                assert_eq!(param(b).name, None);
                let open = param(c);
                assert_eq!(
                    table.get_string(open.name.expect("an opening header").normal),
                    Some("NEGATED".to_string())
                );
                assert!(open.negated);
                assert_eq!(param(d).name, None);
            }
            other => panic!("unexpected children: {other:?}"),
        }
        assert!(
            children.iter().all(|c| !matches!(c, Child::LeafValue(_))),
            "block boundaries must not parse as bare values"
        );
    }

    #[test]
    fn nested_and_adjacent_conditional_blocks_pair_by_statement() {
        let table = StringTable::new();
        let source =
            "my_effect = {\n\t[[A] [[B] x = 1 ][[C] y = 2 ] ]\n\t[[D] z = 3 ][[E] w = 4 ]\n}\n";
        let result = parse_string(source, &table);
        let Child::Leaf(root_idx) = result.root_children[0] else {
            panic!("expected a keyed my_effect clause");
        };
        let Value::Clause(children) = &result.arena.leaves[root_idx as usize].value else {
            panic!("expected a my_effect clause");
        };
        let shapes: Vec<String> = children
            .iter()
            .map(|child| match child {
                Child::ConditionalParam(i) => {
                    match result.arena.conditional_params[*i as usize].name {
                        Some(name) => {
                            format!("open:{}", table.get_string(name.normal).unwrap_or_default())
                        }
                        None => "close".to_string(),
                    }
                }
                Child::Leaf(_) => "leaf".to_string(),
                Child::LeafValue(_) => "bare value".to_string(),
                Child::Comment(_) => "comment".to_string(),
            })
            .collect();
        assert_eq!(
            shapes,
            [
                "open:A", "open:B", "leaf", "close", "open:C", "leaf", "close", "close", "open:D",
                "leaf", "close", "open:E", "leaf", "close",
            ]
        );
    }

    #[test]
    fn conditional_blocks_close_glued_to_values_and_to_each_other() {
        let table = StringTable::new();
        let source = "my_effect = {\n\t[[A] count = 3]\n\t[[B] [[C] flag = yes]]\n\t[[D] plain = a]b bracketed = GFX[1]]\n\t[[E] x = 1][[F] y = 2]\n}\n";
        let result = parse_string(source, &table);
        let Child::Leaf(root_idx) = result.root_children[0] else {
            panic!("expected a keyed my_effect clause");
        };
        let Value::Clause(children) = &result.arena.leaves[root_idx as usize].value else {
            panic!("expected a my_effect clause");
        };
        let shapes: Vec<&str> = children
            .iter()
            .map(|child| match child {
                Child::ConditionalParam(_) => "boundary",
                Child::Leaf(_) => "leaf",
                Child::LeafValue(_) => "bare value",
                Child::Comment(_) => "comment",
            })
            .collect();
        assert_eq!(
            shapes,
            [
                "boundary", "leaf", "boundary", "boundary", "boundary", "leaf", "boundary",
                "boundary", "boundary", "leaf", "leaf", "boundary", "boundary", "leaf", "boundary",
                "boundary", "leaf", "boundary",
            ]
        );
        // The glued `]` ends the assignment's value; the bracketed tokens keep
        // their brackets.
        let values: Vec<Value> = children
            .iter()
            .filter_map(|child| match child {
                Child::Leaf(i) => Some(result.arena.leaves[*i as usize].value.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            values,
            [
                Value::Int(3),
                Value::Bool(true),
                Value::String(table.intern("a]b")),
                Value::String(table.intern("GFX[1]")),
                Value::Int(1),
                Value::Int(2),
            ]
        );
    }

    #[test]
    fn an_unclosed_conditional_block_does_not_eat_the_structure_around_it() {
        let table = StringTable::new();
        let result = parse_string("my_effect = {\n\t[[A]\n\tx = 1\n}\nlast = 2\n", &table);
        assert_eq!(result.root_children.len(), 2, "{:?}", result.root_children);
        let Child::Leaf(root_idx) = result.root_children[0] else {
            panic!("expected a keyed my_effect clause");
        };
        let Value::Clause(children) = &result.arena.leaves[root_idx as usize].value else {
            panic!("expected a my_effect clause");
        };
        assert!(
            matches!(
                children.as_slice(),
                [Child::ConditionalParam(_), Child::Leaf(_)]
            ),
            "the block's leaf must stay in the clause: {children:?}"
        );
        let last = value_of(&result, &table, 1);
        assert_eq!(last, Value::Int(2));
    }

    #[test]
    fn ordinary_brackets_and_quoted_text_are_not_conditional_blocks() {
        let table = StringTable::new();
        for source in [
            "foo = [[X]",
            "foo = \"[[X]\"",
            "foo = a[[X]b",
            "list = { [1] [2] }",
            "foo = { ] }",
        ] {
            let result = parse_string(source, &table);
            assert!(
                result.arena.conditional_params.is_empty(),
                "{source} must not open a conditional block"
            );
        }
        for (source, expected) in [
            ("foo = [[X]", Value::String(table.intern("[[X]"))),
            ("foo = \"[[X]\"", Value::QString(table.intern("\"[[X]\""))),
            ("foo = a[[X]b", Value::String(table.intern("a[[X]b"))),
        ] {
            let result = parse_string(source, &table);
            let Child::Leaf(i) = result.root_children[0] else {
                panic!("{source}: expected a keyed leaf");
            };
            assert_eq!(result.arena.leaves[i as usize].value, expected, "{source}");
        }
        for (source, expected) in [("list = { [1] [2] }", 2), ("foo = { ] }", 1)] {
            let result = parse_string(source, &table);
            let Child::Leaf(i) = result.root_children[0] else {
                panic!("{source}: expected a keyed leaf");
            };
            let Value::Clause(children) = &result.arena.leaves[i as usize].value else {
                panic!("{source}: expected a clause");
            };
            assert_eq!(children.len(), expected, "{source}");
            assert!(
                children.iter().all(|c| matches!(c, Child::LeafValue(_))),
                "{source}: bare values must stay bare values"
            );
        }
    }

    #[test]
    fn nesting_at_the_depth_cap_is_unaffected() {
        let table = StringTable::new();
        for depth in [1, 24, MAX_CLAUSE_DEPTH as usize] {
            let result = parse_string(&nested_clauses(depth), &table);
            assert!(
                result.errors.is_empty(),
                "depth {} must parse clean, got: {:?}",
                depth,
                result.errors
            );
            let mut value = value_of(&result, &table, 0);
            for _ in 0..depth {
                let Value::Clause(children) = value else {
                    panic!("depth {}: expected a clause, got {:?}", depth, value);
                };
                match children.as_slice() {
                    [Child::Leaf(i)] => value = result.arena.leaves[*i as usize].value.clone(),
                    other => panic!("depth {}: expected one child, got {:?}", depth, other),
                }
            }
            assert_eq!(value, Value::Int(1), "depth {} bottomed out wrong", depth);
        }
    }

    #[test]
    fn depth_cap_skips_only_the_over_deep_clause() {
        let table = StringTable::new();
        let deep = nested_clauses(MAX_CLAUSE_DEPTH as usize + 1);
        let src = format!("{deep}\n# trailing }} brace\nafter = \"}}{{\"\nlast = 2\n");
        let result = parse_string(&src, &table);
        assert_eq!(depth_errors(&result).len(), 1, "{:?}", result.errors);
        let last = result
            .root_children
            .iter()
            .find_map(|c| match c {
                Child::Leaf(i) => {
                    let leaf = &result.arena.leaves[*i as usize];
                    (table.get_string(leaf.key.normal).unwrap_or_default() == "last")
                        .then(|| leaf.value.clone())
                }
                _ => None,
            })
            .expect("`last = 2` must survive the skipped subtree");
        assert_eq!(last, Value::Int(2));
    }

    #[test]
    fn depth_cap_skips_comments_and_quotes_inside_the_clause() {
        let table = StringTable::new();
        let mut src = String::from("root = ");
        for _ in 0..MAX_CLAUSE_DEPTH {
            src.push_str("{ a = ");
        }
        src.push_str("{ # }}} \"\n \"}\\\"é}\" x }");
        for _ in 0..MAX_CLAUSE_DEPTH {
            src.push_str(" }");
        }
        src.push_str("\nlast = 2");
        let result = parse_string(&src, &table);
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        assert_eq!(depth_errors(&result).len(), 1, "{:?}", result.errors);
        assert_eq!(result.root_children.len(), 2);
        let last = result.arena.leaves.last().expect("`last` leaf");
        assert_eq!(last.value, Value::Int(2));
        assert_eq!(last.pos.start, SourcePos { line: 3, col: 0 });
    }

    #[test]
    fn backslash_before_newline_leaves_the_quote_unclosed() {
        let table = StringTable::new();
        let result = parse_string("a = \"abc\\\nb = 1", &table);
        let messages: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
        assert_eq!(messages, ["1:4: unclosed quoted string starting at line 1"]);
        assert_eq!(result.root_children.len(), 2);
        let Value::QString(value) = &result.arena.leaves[0].value else {
            panic!("expected a quoted value");
        };
        assert_eq!(
            table.get_string(value.normal).unwrap_or_default(),
            "\"abc\\\""
        );
    }

    #[test]
    fn single_line_over_u16_max_chars_does_not_panic() {
        let table = StringTable::new();
        let src = format!("foo = {}", "a".repeat(70_000));
        let result = parse_string(&src, &table);
        assert_eq!(
            result.root_children.len(),
            1,
            "parse must complete without panicking"
        );
    }
}
