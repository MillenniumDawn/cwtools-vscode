//! A file's text kept once, and the pieces of it that entries hold.
//!
//! Millennium Dawn has 2.5 million localisation entries. A `String` for the key and one
//! for the value of each would copy the whole text a second time, in 5 million small
//! allocations. A piece takes 16 bytes and keeps the text it was cut from alive.

use std::borrow::Cow;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

/// The text of a whole file. The `Box` keeps the pointer in a [`TextSlice`] at 8 bytes.
#[derive(Clone)]
pub(crate) struct SharedText(Arc<Box<str>>);

impl SharedText {
    /// `piece`, which must lie in this text, as a slice of it.
    pub(crate) fn slice(&self, piece: &str) -> TextSlice {
        let (start, len) = position_in(&self.0, piece);
        TextSlice {
            text: Arc::clone(&self.0),
            start,
            len,
        }
    }
}

impl From<&str> for SharedText {
    fn from(text: &str) -> Self {
        Self(Arc::new(text.into()))
    }
}

impl From<String> for SharedText {
    fn from(text: String) -> Self {
        Self(Arc::new(text.into_boxed_str()))
    }
}

impl Deref for SharedText {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// A piece of a text, read like a `&str`.
#[derive(Clone)]
pub struct TextSlice {
    text: Arc<Box<str>>,
    start: u32,
    len: u32,
}

impl TextSlice {
    pub fn as_str(&self) -> &str {
        let start = self.start as usize;
        &self.text[start..start + self.len as usize]
    }

    /// `piece`, which must lie in this slice, as a slice of the same text.
    pub fn slice(&self, piece: &str) -> Self {
        let (start, len) = position_in(self, piece);
        Self {
            text: Arc::clone(&self.text),
            start: self.start + start,
            len,
        }
    }

    /// `value` as a slice of the same text, or as a text of its own when it had to be
    /// written anew, for example without its escapes.
    pub fn with(&self, value: Cow<'_, str>) -> Self {
        match value {
            Cow::Borrowed(piece) => self.slice(piece),
            Cow::Owned(text) => text.into(),
        }
    }
}

/// Where `piece` starts in `text` and how long it is. An empty one may come from anywhere.
///
/// Panics when it is not a part of `text`, or when either number passes 4 GiB, which is
/// 64 times the largest file that a scan reads.
fn position_in(text: &str, piece: &str) -> (u32, u32) {
    if piece.is_empty() {
        return (0, 0);
    }
    let start = (piece.as_ptr() as usize).wrapping_sub(text.as_ptr() as usize);
    assert!(
        start <= text.len() && piece.len() <= text.len() - start,
        "not a piece of this text"
    );
    let to_u32 = |n: usize| u32::try_from(n).expect("localisation text over 4 GiB");
    (to_u32(start), to_u32(piece.len()))
}

impl From<String> for TextSlice {
    fn from(text: String) -> Self {
        let text = SharedText::from(text);
        text.slice(&text)
    }
}

impl From<&str> for TextSlice {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

impl Deref for TextSlice {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for TextSlice {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<str> for TextSlice {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for TextSlice {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl fmt::Debug for TextSlice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for TextSlice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slice_reads_its_piece_and_shares_the_text() {
        let text = SharedText::from("key: \"Größe\"");
        let value = text.slice(&text[5..]);
        assert_eq!(value, "\"Größe\"");
        let inner = value.slice(value.trim_matches('"'));
        assert_eq!(inner, "Größe");
        assert_eq!(format!("{inner} {inner:?}"), "Größe \"Größe\"");
        assert!(Arc::ptr_eq(&text.0, &inner.text));
        assert_eq!(std::mem::size_of_val(&inner), 16);

        // The text lives as long as any piece of it.
        drop((text, value));
        assert_eq!(inner, "Größe");
        assert_eq!(Arc::strong_count(&inner.text), 1);
    }

    #[test]
    fn a_rewritten_value_gets_a_text_of_its_own() {
        let cell = SharedText::from("say \\\"hi\\\"");
        let cell = cell.slice(&cell);
        let kept = cell.with(Cow::Borrowed(&cell[..3]));
        let rewritten = cell.with(Cow::Owned("say \"hi\"".to_string()));
        assert_eq!(kept, "say");
        assert_eq!(rewritten, "say \"hi\"");
        assert!(Arc::ptr_eq(&cell.text, &kept.text));
        assert!(!Arc::ptr_eq(&cell.text, &rewritten.text));
    }

    #[test]
    fn an_empty_piece_may_come_from_anywhere() {
        let text = SharedText::from("abc");
        for empty in [&text[..0], &text[3..], ""] {
            assert_eq!(text.slice(empty), "");
            assert_eq!(text.slice(&text[1..]).slice(empty), "");
        }
        assert_eq!(TextSlice::from(String::new()), "");
    }

    #[test]
    #[should_panic(expected = "not a piece of this text")]
    fn a_slice_refuses_text_from_elsewhere() {
        let whole = String::from("one two");
        let text = TextSlice::from(whole.clone());
        text.slice(&whole[4..]);
    }

    #[test]
    #[should_panic(expected = "not a piece of this text")]
    fn a_slice_refuses_what_lies_outside_it() {
        let text = SharedText::from("one two");
        text.slice(&text[..3]).slice(&text[4..]);
    }
}
