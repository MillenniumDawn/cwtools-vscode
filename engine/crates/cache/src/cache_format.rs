/// Self-contained cached AST for a single file.
/// Strings are stored once in [`CachedFile::strings`] (not as StringTable IDs)
/// so the cache can be loaded without an external string table.
#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
pub struct CachedFile {
    pub root_children: Vec<CachedChild>,
    pub leaves: Vec<CachedLeaf>,
    pub leaf_values: Vec<CachedLeafValue>,
    pub comments: Vec<CachedComment>,
    pub conditional_params: Vec<CachedConditionalParam>,
    /// Every [`CachedComment`] ranges into this one pooled buffer, mirroring
    /// the arena's comment pool (#575).
    pub comment_text_pool: String,
    /// Each distinct key and string value once, in first-use order. Leaves,
    /// values and conditional params hold an index into it.
    pub strings: Vec<String>,
}

#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
pub struct CachedErrors {
    pub errors: Vec<CachedParseError>,
    pub source: Option<CachedSource>,
}

/// What a scan needs from a source's text besides its parse, so a metadata hit
/// can skip reading the file. Ignore lines and codes are sorted.
#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
pub struct CachedSource {
    pub content_hash: u64,
    pub inline_ignored: Vec<(u32, Vec<String>)>,
}

#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
#[repr(u8)]
pub enum CachedParseError {
    Pos(u32, u16, String),
}

#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
#[repr(u8)]
pub enum CachedChild {
    Leaf(u32),
    LeafValue(u32),
    Comment(u32),
    ConditionalParam(u32),
}

#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
pub struct CachedLeaf {
    /// Index into [`CachedFile::strings`].
    pub key: u32,
    pub value: CachedValue,
    pub op: CachedOperator,
    pub start_line: u32,
    pub start_col: u16,
    pub end_line: u32,
    pub end_col: u16,
    pub value_start_line: u32,
    pub value_start_col: u16,
    pub value_end_line: u32,
    pub value_end_col: u16,
    pub color_prefix: Option<CachedColorPrefix>,
}

#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
pub struct CachedLeafValue {
    pub value: CachedValue,
    pub start_line: u32,
    pub start_col: u16,
    pub end_line: u32,
    pub end_col: u16,
    pub color_prefix: Option<CachedColorPrefix>,
}

#[derive(Debug, Clone, Copy, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
#[repr(u8)]
pub enum CachedColorPrefix {
    Rgb,
    Hsv,
    Hsv360,
}

#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
pub struct CachedComment {
    /// Byte range into [`CachedFile::comment_text_pool`], the pooled comment
    /// text of this entry (#575).
    pub text_start: u32,
    pub text_end: u32,
    pub start_line: u32,
    pub start_col: u16,
    pub end_line: u32,
    pub end_col: u16,
}

/// A `[[NAME]` / `[[!NAME]` header or its closing `]` (#1205).
#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
pub struct CachedConditionalParam {
    /// The header's name as an index into [`CachedFile::strings`]; `None` marks
    /// the closing `]`.
    pub name: Option<u32>,
    pub negated: bool,
    pub start_line: u32,
    pub start_col: u16,
    pub end_line: u32,
    pub end_col: u16,
}

#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
#[repr(u8)]
pub enum CachedValue {
    /// `String` and `QString` carry an index into [`CachedFile::strings`]; a
    /// quoted value keeps its quotes in the pooled text.
    String(u32),
    QString(u32),
    Float(f64),
    Int(i64),
    Bool(bool),
    Clause(Vec<CachedChild>),
}

#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
#[repr(u8)]
pub enum CachedOperator {
    Equals,
    GreaterThan,
    LessThan,
    GreaterThanOrEqual,
    LessThanOrEqual,
    NotEqual,
    EqualEqual,
    QuestionEqual,
}
