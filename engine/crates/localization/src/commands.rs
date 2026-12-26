use crate::loc_string::JominiCommand;
use crate::shared_text::TextSlice;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;

/// Supported languages across all games.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lang {
    English,
    French,
    German,
    Spanish,
    Russian,
    Polish,
    BrazPor,
    SimpChinese,
    Japanese,
    Korean,
    Turkish,
    /// `l_default` — used by Stellaris / Custom as a wildcard language.
    Default,
}

impl fmt::Display for Lang {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Lang::English => write!(f, "english"),
            Lang::French => write!(f, "french"),
            Lang::German => write!(f, "german"),
            Lang::Spanish => write!(f, "spanish"),
            Lang::Russian => write!(f, "russian"),
            Lang::Polish => write!(f, "polish"),
            Lang::BrazPor => write!(f, "braz_por"),
            Lang::SimpChinese => write!(f, "simp_chinese"),
            Lang::Japanese => write!(f, "japanese"),
            Lang::Korean => write!(f, "korean"),
            Lang::Turkish => write!(f, "turkish"),
            Lang::Default => write!(f, "default"),
        }
    }
}

impl Lang {
    /// Parse a plain language name (`english`, `simp_chinese`, …) into a `Lang`.
    /// Tolerant of case and of an optional `l_` prefix, so both the loc-file
    /// header form (`l_english`) and a bare setting value (`English`) resolve.
    /// Also accepts the editor-setting spellings (`Chinese`, `Braz_Por`).
    pub fn from_name(name: &str) -> Option<Lang> {
        let lower = name.trim().to_ascii_lowercase();
        // Editor-facing aliases that differ from the `l_xxx` loc-file keys.
        match lower.as_str() {
            "chinese" | "simp_chinese" => return Some(Lang::SimpChinese),
            "braz_por" | "brazilian" | "brazilian_portuguese" => return Some(Lang::BrazPor),
            _ => {}
        }
        let key = if lower.starts_with("l_") {
            lower
        } else {
            format!("l_{lower}")
        };
        key_to_language(&key)
    }
}

/// Parse an `l_xxx` prefix into a Lang variant.
///
/// Accepts all known language keys including `l_default`. Case-insensitive like
/// `Lang::from_name` and `yaml_parser::lang_from_filename`: a file headed
/// `L_English:` would otherwise resolve to no language and drop every one of its
/// keys from the index.
pub(crate) fn key_to_language(prefix: &str) -> Option<Lang> {
    match prefix.to_ascii_lowercase().as_str() {
        "l_english" => Some(Lang::English),
        "l_french" => Some(Lang::French),
        "l_german" => Some(Lang::German),
        "l_spanish" => Some(Lang::Spanish),
        "l_russian" => Some(Lang::Russian),
        "l_polish" => Some(Lang::Polish),
        "l_braz_por" => Some(Lang::BrazPor),
        "l_simp_chinese" => Some(Lang::SimpChinese),
        "l_japanese" => Some(Lang::Japanese),
        "l_korean" => Some(Lang::Korean),
        "l_turkish" => Some(Lang::Turkish),
        "l_default" => Some(Lang::Default),
        _ => None,
    }
}

/// A localized entry. A mod can have millions, so what few of them need is kept apart.
#[derive(Debug, Clone, PartialEq)]
pub struct LocEntry {
    pub key: TextSlice,
    pub desc: TextSlice,
    /// 1-based line.
    pub line: u32,
    /// 0-based char column where `desc` starts on its line, for a span-precise fix
    /// (CW268 quote-wrapping). See `yaml_parser::parse_entry`.
    pub desc_column: u32,
    /// 1-based column of the first character that a value may not hold (CW275).
    pub invalid_char_column: Option<NonZeroU32>,
    /// `None` for a value of plain text, as most are.
    pub(crate) elements: Option<Arc<LocElements>>,
}

impl LocEntry {
    pub fn elements(&self) -> &LocElements {
        static PLAIN_TEXT: LocElements = LocElements {
            refs: Vec::new(),
            commands: Vec::new(),
            jomini_commands: Vec::new(),
        };
        self.elements.as_deref().unwrap_or(&PLAIN_TEXT)
    }
}

/// What a value holds besides plain text. The index shares it with the entry.
#[derive(Debug, PartialEq)]
pub struct LocElements {
    pub refs: Vec<String>,
    pub commands: Vec<String>,
    /// Each inner Vec is one `[...]` bracket's command chain.
    /// `[overlord.owner.GetName]` → `vec![vec!["overlord", "owner", "GetName"]]`.
    /// Multiple brackets produce multiple inner Vecs.
    pub jomini_commands: Vec<Vec<JominiCommand>>,
}

impl LocElements {
    /// `None` when there is nothing to keep.
    pub(crate) fn new(
        mut refs: Vec<String>,
        mut commands: Vec<String>,
        mut jomini_commands: Vec<Vec<JominiCommand>>,
    ) -> Option<Arc<Self>> {
        if refs.is_empty() && commands.is_empty() && jomini_commands.is_empty() {
            return None;
        }
        refs.shrink_to_fit();
        commands.shrink_to_fit();
        jomini_commands.shrink_to_fit();
        Some(Arc::new(Self {
            refs,
            commands,
            jomini_commands,
        }))
    }

    pub(crate) fn has_commands(&self) -> bool {
        !self.commands.is_empty() || !self.jomini_commands.is_empty()
    }
}

/// A line-level parse failure recorded during lenient recovery.
///
/// The parser skips malformed lines rather than aborting; each skip
/// produces one of these so the pipeline can emit CW001.
#[derive(Debug, Clone, PartialEq)]
pub struct LocParseError {
    /// 1-based line number where the malformed line was found.
    pub line: usize,
    /// Human-readable description of the problem.
    pub message: String,
}

/// A parsed localization file.
#[derive(Debug, Clone, PartialEq)]
pub struct LocFile {
    /// Source path (or logical name) this file was parsed from.
    pub path: String,
    pub language_prefix: String,
    pub lang: Option<Lang>,
    pub entries: Vec<LocEntry>,
    /// Line-level parse errors collected during lenient recovery (CW001).
    /// Empty for well-formed files.
    pub parse_errors: Vec<LocParseError>,
    /// On-disk encoding (used to enforce the UTF-8-BOM rule, CW254). The parsers only see
    /// decoded text and leave it `None`; whoever knows the file sets it.
    pub encoding: Option<cwtools_file_manager::FileEncoding>,
}

/* ======================================================================== */
/* Tests                                                                   */
/* ======================================================================== */

#[cfg(test)]
mod tests {
    use super::*;

    /// All languages of Millennium Dawn are 2.5 million entries, so 8 bytes are 20 MB.
    #[test]
    fn an_entry_stays_small() {
        assert!(std::mem::size_of::<LocEntry>() <= 56);
    }

    #[test]
    fn test_key_to_language_default() {
        assert_eq!(key_to_language("l_default"), Some(Lang::Default));
    }

    #[test]
    fn test_key_to_language_all_known() {
        assert_eq!(key_to_language("l_english"), Some(Lang::English));
        assert_eq!(key_to_language("l_turkish"), Some(Lang::Turkish));
        assert_eq!(key_to_language("l_unknown"), None);
    }

    #[test]
    fn test_key_to_language_case_insensitive() {
        // Real loc files ship `L_English:` headers; the siblings
        // (`Lang::from_name`, `lang_from_filename`) already ignore case.
        assert_eq!(key_to_language("L_English"), Some(Lang::English));
        assert_eq!(key_to_language("L_SIMP_CHINESE"), Some(Lang::SimpChinese));
        assert_eq!(key_to_language("L_Default"), Some(Lang::Default));
        assert_eq!(key_to_language("L_Klingon"), None);
    }

    #[test]
    fn test_lang_from_name_tolerant() {
        // Bare name, case-insensitive, and the l_ prefix all resolve.
        assert_eq!(Lang::from_name("english"), Some(Lang::English));
        assert_eq!(Lang::from_name("English"), Some(Lang::English));
        assert_eq!(Lang::from_name("  German "), Some(Lang::German));
        assert_eq!(Lang::from_name("simp_chinese"), Some(Lang::SimpChinese));
        assert_eq!(Lang::from_name("l_french"), Some(Lang::French));
        // Editor-setting spellings.
        assert_eq!(Lang::from_name("Chinese"), Some(Lang::SimpChinese));
        assert_eq!(Lang::from_name("Braz_Por"), Some(Lang::BrazPor));
        assert_eq!(Lang::from_name("klingon"), None);
    }

    #[test]
    fn test_lang_display() {
        assert_eq!(format!("{}", Lang::Default), "default");
        for name in [
            "english",
            "french",
            "german",
            "spanish",
            "russian",
            "polish",
            "braz_por",
            "simp_chinese",
            "japanese",
            "korean",
            "turkish",
        ] {
            let lang = Lang::from_name(name).expect(name);
            assert_eq!(lang.to_string(), name);
        }
    }
}
