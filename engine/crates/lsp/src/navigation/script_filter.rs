//! Per-file word filters for localization reference lookups (#1432).
//!
//! A lookup that scans every script for one key reads each closed file from disk. Each
//! scan leaves behind a small hashed filter of the words the file holds, stamped with
//! the file's size and modification time. Later lookups drop a closed file whose stamp
//! still matches and whose filter rules the keys out. Open buffers never use or feed
//! the cache, so they always win over disk.

use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::iter::once;
use std::time::{Duration, SystemTime};

use super::helpers::is_ident_char;

/// A file modified this recently could change again without its stamp moving
/// (coarse timestamps), so its filter is not kept.
const SETTLE: Duration = Duration::from_secs(2);

/// Filter bits per distinct word. Two bits are set per word.
const BITS_PER_WORD: usize = 10;

/// What a cached filter was built against. A different size or time is a miss.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    len: u64,
    modified: SystemTime,
}

impl FileStamp {
    pub(crate) fn of(meta: &Metadata) -> Option<Self> {
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
        })
    }

    /// Whether the file is old enough that an edit would move its stamp.
    pub(crate) fn settled(&self) -> bool {
        self.modified
            .checked_add(SETTLE)
            .is_some_and(|stamp| stamp < SystemTime::now())
    }
}

/// A Bloom filter over the identifier-character runs of one file and the words between
/// their dots, folded to ASCII lowercase. It can say "maybe" for a word the file lacks,
/// never "no" for one it holds.
#[derive(Debug)]
pub(crate) struct WordFilter {
    bits: Box<[u64]>,
}

impl WordFilter {
    /// Includes words in comments and strings: the lookup's own scan decides those.
    pub(crate) fn from_text(text: &str) -> Self {
        let mut hashes: Vec<u64> = text
            .split(|c: char| !is_ident_char(c))
            // `ROOT.my_var` holds the variable `my_var`.
            .flat_map(|run| once(run).chain(run.split('.').filter(|_| run.contains('.'))))
            .filter(|word| !word.is_empty())
            .map(word_hash)
            .collect();
        hashes.sort_unstable();
        hashes.dedup();
        let words = (hashes.len() * BITS_PER_WORD).max(64).next_power_of_two();
        let mut bits = vec![0u64; words / 64].into_boxed_slice();
        for hash in hashes {
            for index in bit_indexes(hash, words) {
                bits[index / 64] |= 1 << (index % 64);
            }
        }
        Self { bits }
    }

    fn may_contain(&self, word: &str) -> bool {
        let total = self.bits.len() * 64;
        bit_indexes(word_hash(word), total)
            .into_iter()
            .all(|index| self.bits[index / 64] & (1 << (index % 64)) != 0)
    }
}

fn word_hash(word: &str) -> u64 {
    let hash = word.chars().fold(0xcbf2_9ce4_8422_2325u64, |hash, c| {
        (hash ^ u64::from(c.to_ascii_lowercase())).wrapping_mul(0x0100_0000_01b3)
    });
    hash ^ (hash >> 29)
}

fn bit_indexes(hash: u64, total: usize) -> [usize; 2] {
    let mask = (total - 1) as u64;
    [
        (hash & mask) as usize,
        (hash.rotate_right(32) & mask) as usize,
    ]
}

/// A key the filter can rule out: a whole identifier run, so it can only match a
/// word the file holds. Anything else (spaces, punctuation) is always scanned.
fn is_word_key(key: &str) -> bool {
    !key.is_empty() && key.chars().all(is_ident_char)
}

/// Filters for closed script files, by URI.
#[derive(Debug, Default)]
pub(crate) struct ScriptWordFilters {
    entries: HashMap<String, (FileStamp, WordFilter)>,
}

impl ScriptWordFilters {
    /// True when the file is unchanged since its filter was built and holds none of
    /// the `keys`.
    pub(crate) fn rules_out(&self, uri: &str, stamp: &FileStamp, keys: &[String]) -> bool {
        let Some((built, filter)) = self.entries.get(uri) else {
            return false;
        };
        built == stamp
            && keys
                .iter()
                .all(|key| is_word_key(key) && !filter.may_contain(key))
    }

    pub(crate) fn is_current(&self, uri: &str, stamp: FileStamp) -> bool {
        self.entries
            .get(uri)
            .is_some_and(|(built, _)| *built == stamp)
    }

    pub(crate) fn insert(&mut self, uri: String, stamp: FileStamp, filter: WordFilter) {
        self.entries.insert(uri, (stamp, filter));
    }

    /// Drop filters for files the workspace no longer lists.
    pub(crate) fn retain_listed(&mut self, listed: &HashSet<&str>) {
        self.entries.retain(|uri, _| listed.contains(uri.as_str()));
    }

    /// Heap bytes held by the filters and their URIs.
    #[cfg(test)]
    pub(crate) fn retained_bytes(&self) -> usize {
        self.entries
            .iter()
            .map(|(uri, (_, filter))| uri.capacity() + filter.bits.len() * 8)
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_keeps_every_word_it_was_built_from() {
        let text = "Alpha_Key = { x = \"beta.key\" } # gamma_key\nDELTA=ROOT.my_var^1";
        let filter = WordFilter::from_text(text);
        for word in [
            "alpha_key",
            "ALPHA_KEY",
            "beta.key",
            "beta",
            "gamma_key",
            "delta",
            "my_var",
            "x",
            "1",
        ] {
            assert!(filter.may_contain(word), "{word}");
        }
    }

    #[test]
    fn filter_rejects_most_absent_words_and_stays_small() {
        let text: String = (0..500).map(|i| format!("word_{i} = 1\n")).collect();
        let filter = WordFilter::from_text(&text);
        let false_hits = (0..2000)
            .filter(|i| filter.may_contain(&format!("absent_{i}")))
            .count();
        assert!(false_hits < 100, "{false_hits}");
        assert!(filter.bits.len() * 8 <= 1024);
    }

    #[test]
    fn punctuated_keys_are_never_ruled_out() {
        let filter = WordFilter::from_text("nothing here");
        let mut filters = ScriptWordFilters::default();
        let stamp = FileStamp {
            len: 1,
            modified: SystemTime::UNIX_EPOCH,
        };
        filters.insert("u".into(), stamp, filter);
        assert!(filters.rules_out("u", &stamp, &["absent".to_string()]));
        assert!(!filters.rules_out("u", &stamp, &["ab-sent".to_string()]));
        assert!(!filters.rules_out("u", &stamp, &["absent".to_string(), "a b".to_string()]));
        let moved = FileStamp { len: 2, ..stamp };
        assert!(!filters.rules_out("u", &moved, &["absent".to_string()]));
    }
}
