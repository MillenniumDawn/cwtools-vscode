use std::sync::Arc;

use cwtools_string_table::string_table::{OverlayGuard, StringTokens};

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("{0}:{1}: {2}")]
    Pos(u32, u16, String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Equals,
    GreaterThan,
    LessThan,
    GreaterThanOrEqual,
    LessThanOrEqual,
    NotEqual,
    EqualEqual,
    QuestionEqual,
}

impl Operator {
    pub fn as_str(&self) -> &'static str {
        match self {
            Operator::Equals => "=",
            Operator::GreaterThan => ">",
            Operator::LessThan => "<",
            Operator::GreaterThanOrEqual => ">=",
            Operator::LessThanOrEqual => "<=",
            Operator::NotEqual => "!=",
            Operator::EqualEqual => "==",
            Operator::QuestionEqual => "?=",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourcePos {
    pub line: u32,
    pub col: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceRange {
    pub start: SourcePos,
    pub end: SourcePos,
}

pub type LeafIdx = u32;
pub type LeafValueIdx = u32;
pub type CommentIdx = u32;
pub type ConditionalParamIdx = u32;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    String(StringTokens),
    QString(StringTokens),
    Float(f64),
    Int(i64),
    Bool(bool),
    Clause(Vec<Child>),
}

/// Explicit Paradox color-space marker preceding a clause value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorPrefix {
    Rgb,
    Hsv,
    Hsv360,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Child {
    Leaf(LeafIdx),
    LeafValue(LeafValueIdx),
    Comment(CommentIdx),
    ConditionalParam(ConditionalParamIdx),
}

pub struct Leaf {
    pub key: StringTokens,
    pub value: Value,
    pub op: Operator,
    pub pos: SourceRange,
    pub value_pos: SourceRange,
    /// Color-space keyword parsed before a clause, when present.
    pub color_prefix: Option<ColorPrefix>,
}

pub struct LeafValue {
    pub value: Value,
    pub pos: SourceRange,
    /// Color-space keyword parsed before a clause, when present.
    pub color_prefix: Option<ColorPrefix>,
}

/// Byte range of a comment's text in its parse's comment pool
/// ([`Arena::comment_pool`]); retaining a comment copies no text (#575).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommentRange {
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct Comment {
    pub text: CommentRange,
    pub pos: SourceRange,
}

/// A `[[NAME]` / `[[!NAME]` conditional parameter block boundary at statement
/// level (#1205). The opening header and the `]` that closes it are separate
/// children, and the block's statements stay between them in the surrounding
/// children list, so they validate in their surrounding context.
#[derive(Debug, Clone, PartialEq)]
pub struct ConditionalParam {
    /// The header's name, with a `!` folded into [`Self::negated`]; `None`
    /// marks the closing `]`.
    pub name: Option<StringTokens>,
    /// Whether the header was the `[[!NAME]` negated form (always false on a
    /// closing `]`).
    pub negated: bool,
    /// The boundary token's own source range: the header, or the `]`.
    pub pos: SourceRange,
}

pub struct Arena {
    pub leaves: Vec<Leaf>,
    pub leaf_values: Vec<LeafValue>,
    pub comments: Vec<Comment>,
    pub conditional_params: Vec<ConditionalParam>,
    /// Comment texts; arenas sharing comments share the same handle. `None`
    /// for comment-free files and hand-built arenas.
    pub comment_pool: Option<Arc<String>>,
}

impl Default for Arena {
    fn default() -> Self {
        Self::new()
    }
}

impl Arena {
    pub fn new() -> Self {
        Self {
            leaves: Vec::new(),
            leaf_values: Vec::new(),
            comments: Vec::new(),
            conditional_params: Vec::new(),
            comment_pool: None,
        }
    }

    /// Retained text of a comment, sliced from the comment pool. `None` for
    /// poolless arenas or unresolvable ranges.
    pub fn comment_text(&self, comment: &Comment) -> Option<&str> {
        self.comment_pool
            .as_deref()?
            .get(comment.text.start as usize..comment.text.end as usize)
    }

    /// An empty arena with room for exactly these counts.
    pub fn with_capacity(
        leaves: usize,
        leaf_values: usize,
        comments: usize,
        conditional_params: usize,
    ) -> Self {
        Self {
            leaves: Vec::with_capacity(leaves),
            leaf_values: Vec::with_capacity(leaf_values),
            comments: Vec::with_capacity(comments),
            conditional_params: Vec::with_capacity(conditional_params),
            comment_pool: None,
        }
    }

    /// Drop unused capacity from every node vector.
    pub fn shrink_to_fit(&mut self) {
        self.leaves.shrink_to_fit();
        self.leaf_values.shrink_to_fit();
        self.comments.shrink_to_fit();
        self.conditional_params.shrink_to_fit();
    }

    pub fn push_leaf(&mut self, leaf: Leaf) -> LeafIdx {
        let idx = self.leaves.len() as u32;
        self.leaves.push(leaf);
        idx
    }

    pub fn push_leaf_value(&mut self, lv: LeafValue) -> LeafValueIdx {
        let idx = self.leaf_values.len() as u32;
        self.leaf_values.push(lv);
        idx
    }

    pub fn push_comment(&mut self, comment: Comment) -> CommentIdx {
        let idx = self.comments.len() as u32;
        self.comments.push(comment);
        idx
    }

    pub fn push_conditional_param(&mut self, param: ConditionalParam) -> ConditionalParamIdx {
        let idx = self.conditional_params.len() as u32;
        self.conditional_params.push(param);
        idx
    }
}

pub struct KeyedClause<'a> {
    pub key: StringTokens,
    pub children: &'a [Child],
    pub pos: SourceRange,
}

impl Arena {
    pub fn keyed_clause<'a>(&'a self, child: &Child) -> Option<KeyedClause<'a>> {
        match child {
            Child::Leaf(i) => {
                let l = &self.leaves[*i as usize];
                match &l.value {
                    Value::Clause(ch) => Some(KeyedClause {
                        key: l.key,
                        children: ch,
                        pos: l.pos,
                    }),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

pub struct ParsedFile {
    pub arena: Arena,
    pub root_children: Vec<Child>,
    pub errors: Vec<ParseError>,
    /// Line of the first quoted string parsed in leaf-value position that ran
    /// unclosed with its diagnostic suppressed; the parse cache does not carry it.
    pub(crate) unclosed_leaf_value_quote_line: Option<u32>,
    /// The first character that starts neither a statement nor a value, with its
    /// line. The parser skips it without a diagnostic.
    pub(crate) stray_character: Option<(u32, char)>,
    /// Keeps alive the overlay region this file's ids were interned into, if any.
    /// Private so out-of-crate construction has to go through [`ParsedFile::new`]
    /// rather than silently defaulting it (#475).
    pub(crate) overlay: Option<OverlayGuard>,
}

impl ParsedFile {
    pub fn new(arena: Arena, root_children: Vec<Child>, errors: Vec<ParseError>) -> Self {
        Self {
            arena,
            root_children,
            errors,
            unclosed_leaf_value_quote_line: None,
            stray_character: None,
            overlay: None,
        }
    }

    /// Bind this file to the overlay region its ids came from. The region lives at
    /// least as long as the file, so the ids stay resolvable however long a caller
    /// holds the `ParsedFile`.
    #[must_use]
    pub fn with_overlay(mut self, overlay: Option<OverlayGuard>) -> Self {
        self.overlay = overlay;
        self
    }

    pub fn overlay(&self) -> Option<&OverlayGuard> {
        self.overlay.as_ref()
    }
}
