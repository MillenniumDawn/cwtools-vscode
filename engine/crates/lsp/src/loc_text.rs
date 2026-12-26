//! The display text behind every loc key, for hover, inlay titles and graph
//! labels, kept per file so an edit to one loc file can subtract exactly what
//! that file contributed (#476). Keys are the `LocIndex`'s interned `Arc<str>`s.
//!
//! Entries are kept per key in the order the scan first saw their files,
//! with the base game's behind every workspace one, so the first entry is
//! the mod's own text while the mod defines the key and the base game's once
//! it does not. A file keeps its rank across a removal, so an edit that
//! re-inserts it lands where the scan put it instead of behind the other
//! files' translations of the same key, which the inlay and graph readers
//! would show as a label flipping while typing. Removing a file tombstones
//! its id the way `LocLocations` does: readers skip entries of a dead file,
//! and the sweep that drops them runs once the dead entries are a noticeable
//! share of the map, not once per keystroke.

use std::sync::Arc;

use cwtools_localization::{Lang, TextSlice};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

/// Sweep when the dead entries exceed this share of all recorded entries.
const SWEEP_DEAD_SHARE: u32 = 8;

/// The one file id every base-game entry is recorded under; never removed.
const VANILLA_URI: &str = "<vanilla>";

#[derive(Debug)]
struct Entry {
    file: u32,
    lang: Lang,
    text: TextSlice,
}

#[derive(Debug)]
struct File {
    vanilla: bool,
    /// Where the file's entries sort among the other files' of a key: the
    /// order the file was first seen in, kept across removals.
    rank: u32,
    /// Removed; its entries are skipped by readers until the next sweep.
    dead: bool,
    /// Entries recorded for this file, so a removal knows what it tombstoned.
    entries: u32,
}

#[derive(Default, Debug)]
pub(crate) struct LocText {
    files: Vec<File>,
    file_ids: FxHashMap<Arc<str>, u32>,
    /// Removed IDs whose entries still need to be swept.
    retired: Vec<u32>,
    /// IDs with no remaining entries; safe to reuse.
    free: Vec<u32>,
    /// Never cleared: a removed uri that comes back gets its old rank.
    ranks: FxHashMap<Arc<str>, u32>,
    /// Most keys have one text, which then needs no allocation of its own.
    by_key: FxHashMap<Arc<str>, SmallVec<[Entry; 1]>>,
    total_entries: u32,
    dead_entries: u32,
}

impl LocText {
    /// Makes room for this many keys, so that a scan does not grow the map step by step.
    pub(crate) fn reserve(&mut self, keys: usize) {
        self.by_key.reserve(keys);
    }

    fn file_id(&mut self, uri: &str, vanilla: bool) -> u32 {
        if let Some(&id) = self.file_ids.get(uri) {
            return id;
        }
        let uri: Arc<str> = Arc::from(uri);
        let next_rank = self.ranks.len() as u32;
        let rank = *self.ranks.entry(Arc::clone(&uri)).or_insert(next_rank);
        let file = File {
            vanilla,
            rank,
            dead: false,
            entries: 0,
        };
        let id = if let Some(id) = self.free.pop() {
            self.files[id as usize] = file;
            id
        } else {
            let id = u32::try_from(self.files.len()).expect("too many localisation files");
            self.files.push(file);
            id
        };
        self.file_ids.insert(uri, id);
        id
    }

    fn entry(&mut self, uri: &str, vanilla: bool, lang: Lang, text: TextSlice) -> Entry {
        let file = self.file_id(uri, vanilla);
        self.files[file as usize].entries += 1;
        self.total_entries += 1;
        Entry { file, lang, text }
    }

    fn live(&self, entry: &Entry) -> bool {
        !self.files[entry.file as usize].dead
    }

    /// Records a workspace translation at its file's place among the key's
    /// entries: behind the files seen before it, ahead of the ones seen after
    /// and of any base-game one.
    pub(crate) fn insert(&mut self, key: Arc<str>, uri: &str, lang: Lang, text: TextSlice) {
        let entry = self.entry(uri, false, lang, text);
        let files = &self.files;
        let rank = files[entry.file as usize].rank;
        let entries = self.by_key.entry(key).or_default();
        let at = entries
            .iter()
            .position(|e| {
                let file = &files[e.file as usize];
                file.vanilla || file.rank > rank
            })
            .unwrap_or(entries.len());
        entries.insert(at, entry);
    }

    /// A base-game translation, kept behind every workspace one of the key.
    pub(crate) fn insert_fallback(&mut self, key: &Arc<str>, lang: Lang, text: TextSlice) {
        let entry = self.entry(VANILLA_URI, true, lang, text);
        self.by_key.entry(Arc::clone(key)).or_default().push(entry);
    }

    /// The live translations of `key`, workspace ones first; `None` when the
    /// key has none left.
    pub(crate) fn get<'a>(
        &'a self,
        key: &str,
    ) -> Option<impl Iterator<Item = (Lang, &'a str)> + use<'a>> {
        Some(
            self.get_with_origin(key)?
                .map(|(lang, text, _)| (lang, text)),
        )
    }

    /// Live translations with whether they came from the synthetic fallback
    /// bucket. Fallback entries do not retain whether they came from a parent
    /// workspace or the base game.
    pub(crate) fn get_with_origin<'a>(
        &'a self,
        key: &str,
    ) -> Option<impl Iterator<Item = (Lang, &'a str, bool)> + use<'a>> {
        let entries = self.by_key.get(key)?;
        entries.iter().any(|e| self.live(e)).then(|| {
            entries
                .iter()
                .filter(|e| self.live(e))
                .map(|e| (e.lang, e.text.as_str(), self.files[e.file as usize].vanilla))
        })
    }

    /// Every live translation, in no particular order.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (&Arc<str>, Lang, &TextSlice)> {
        self.by_key.iter().flat_map(|(key, entries)| {
            entries
                .iter()
                .filter(|e| self.live(e))
                .map(move |e| (key, e.lang, &e.text))
        })
    }

    /// The uri of every file with live translations.
    pub(crate) fn uris(&self) -> impl Iterator<Item = &Arc<str>> {
        self.file_ids.keys()
    }

    /// Live translations.
    pub(crate) fn len(&self) -> usize {
        (self.total_entries - self.dead_entries) as usize
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drops every translation `uri` contributed, the way an edit or a watched
    /// change re-reads that one file before inserting its entries again. The
    /// file id is tombstoned, so the call is O(1); it cannot be reused until
    /// the map has been swept and all of its dead entries have been removed.
    pub(crate) fn remove_file(&mut self, uri: &str) {
        let Some(id) = self.file_ids.remove(uri) else {
            return;
        };
        let file = &mut self.files[id as usize];
        file.dead = true;
        self.dead_entries += file.entries;
        self.retired.push(id);
        if self.dead_entries.saturating_mul(SWEEP_DEAD_SHARE) > self.total_entries {
            self.sweep();
        }
    }

    /// Move translations without changing their rank, retiring any replaced destination.
    pub(crate) fn rename_file(&mut self, old_uri: &str, new_uri: &str) {
        if old_uri == new_uri {
            return;
        }
        self.remove_file(new_uri);
        let Some(id) = self.file_ids.remove(old_uri) else {
            return;
        };
        self.file_ids.insert(Arc::from(new_uri), id);
        self.ranks
            .insert(Arc::from(new_uri), self.files[id as usize].rank);
    }

    /// Drops the entries of every removed file and the keys left without one.
    fn sweep(&mut self) {
        let files = &self.files;
        self.by_key.retain(|_, entries| {
            entries.retain(|e| !files[e.file as usize].dead);
            !entries.is_empty()
        });
        self.total_entries -= self.dead_entries;
        self.dead_entries = 0;
        // Only recycle after every reference to each retired ID is gone.
        self.free.append(&mut self.retired);
    }

    /// Keys in the map, tombstoned ones included.
    #[cfg(test)]
    fn raw_len(&self) -> usize {
        self.by_key.len()
    }
}

#[cfg(test)]
impl FromIterator<(Arc<str>, Vec<(Lang, String)>)> for LocText {
    /// A map from `(key, translations)` pairs under one test file, for the
    /// readers' tests, which only care about what a key resolves to.
    fn from_iter<I: IntoIterator<Item = (Arc<str>, Vec<(Lang, String)>)>>(iter: I) -> Self {
        let mut out = Self::default();
        for (key, translations) in iter {
            for (lang, text) in translations {
                out.insert(Arc::clone(&key), "file:///test.yml", lang, text.into());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Arc<str> {
        Arc::from(s)
    }

    fn texts(map: &LocText, key: &str) -> Option<Vec<(Lang, String)>> {
        map.get(key)
            .map(|it| it.map(|(lang, text)| (lang, text.to_string())).collect())
    }

    #[test]
    fn recycled_file_slots_stay_bounded_and_never_revive_removed_entries() {
        let mut map = LocText::default();
        // Keep the dead share below the sweep threshold for several edits, so
        // IDs must not be reused until their entries have actually been swept.
        for i in 0..100 {
            map.insert(
                a(&format!("anchor{i}")),
                "file:///anchor.yml",
                Lang::English,
                "anchor".into(),
            );
        }
        map.insert(
            a("shared"),
            "file:///first.yml",
            Lang::English,
            "first".into(),
        );
        map.insert(
            a("shared"),
            "file:///second.yml",
            Lang::English,
            "second".into(),
        );
        map.insert_fallback(&a("shared"), Lang::English, "vanilla".into());
        for i in 0..1_000 {
            map.remove_file("file:///first.yml");
            assert_eq!(map.get("shared").unwrap().next().unwrap().1, "second");
            map.insert(
                a("shared"),
                "file:///first.yml",
                Lang::English,
                format!("first{i}").into(),
            );
            map.insert(
                a(&format!("old{i}")),
                "file:///first.yml",
                Lang::English,
                "old".into(),
            );
            if i > 0 {
                assert!(map.get(&format!("old{}", i - 1)).is_none());
            }
            let order: Vec<_> = map
                .get("shared")
                .unwrap()
                .map(|(_, text)| text.to_string())
                .collect();
            assert_eq!(
                order,
                [format!("first{i}"), "second".into(), "vanilla".into()]
            );
        }
        assert!(
            map.files.len() <= 20,
            "file slots grew to {}",
            map.files.len()
        );
        map.remove_file("file:///first.yml");
        map.remove_file("file:///second.yml");
        assert_eq!(map.get("shared").unwrap().next().unwrap().1, "vanilla");
        assert!(map.get("old999").is_none());
    }

    #[test]
    fn remove_file_touches_only_that_file() {
        let mut map = LocText::default();
        map.insert(a("k"), "file:///en.yml", Lang::English, "Hello".into());
        map.insert(a("k"), "file:///fr.yml", Lang::French, "Bonjour".into());
        map.insert(a("gone"), "file:///en.yml", Lang::English, "Gone".into());
        map.remove_file("file:///en.yml");
        assert_eq!(
            texts(&map, "k"),
            Some(vec![(Lang::French, "Bonjour".to_string())])
        );
        assert!(map.get("gone").is_none());
        // Re-inserting the removed uri records only the fresh entries.
        map.insert(a("k"), "file:///en.yml", Lang::English, "Hi".into());
        map.insert(a("fresh"), "file:///en.yml", Lang::English, "Fresh".into());
        assert_eq!(
            texts(&map, "k"),
            Some(vec![
                (Lang::English, "Hi".to_string()),
                (Lang::French, "Bonjour".to_string())
            ])
        );
        assert_eq!(
            texts(&map, "fresh"),
            Some(vec![(Lang::English, "Fresh".to_string())])
        );
        assert!(map.get("gone").is_none());
        map.remove_file("file:///never-seen.yml");
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn rename_file_over_an_existing_target_replaces_it() {
        let mut map = LocText::default();
        map.insert(a("k"), "file:///a.yml", Lang::English, "from_a".into());
        map.insert(a("k"), "file:///b.yml", Lang::French, "from_b".into());
        map.rename_file("file:///a.yml", "file:///b.yml");
        assert_eq!(
            texts(&map, "k"),
            Some(vec![(Lang::English, "from_a".to_string())]),
            "the replaced target's entry must not survive the rename"
        );
        map.remove_file("file:///b.yml");
        assert!(map.get("k").is_none(), "no phantom entry after removal");
    }

    #[test]
    fn rename_file_to_the_same_uri_is_a_no_op() {
        let mut map = LocText::default();
        map.insert(a("k"), "file:///a.yml", Lang::English, "hi".into());
        map.rename_file("file:///a.yml", "file:///a.yml");
        assert_eq!(
            texts(&map, "k"),
            Some(vec![(Lang::English, "hi".to_string())])
        );
        map.remove_file("file:///a.yml");
        assert!(map.get("k").is_none());
    }

    #[test]
    fn vanilla_fallback_sits_behind_the_workspace_and_takes_over_when_it_goes() {
        let mut map = LocText::default();
        map.insert_fallback(&a("k"), Lang::English, "Vanilla".into());
        map.insert(a("k"), "file:///mod.yml", Lang::English, "Mod".into());
        assert_eq!(
            texts(&map, "k"),
            Some(vec![
                (Lang::English, "Mod".to_string()),
                (Lang::English, "Vanilla".to_string())
            ])
        );
        map.remove_file("file:///mod.yml");
        assert_eq!(
            texts(&map, "k"),
            Some(vec![(Lang::English, "Vanilla".to_string())])
        );
        // And a re-added workspace translation goes back in front of it.
        map.insert(a("k"), "file:///mod.yml", Lang::English, "Mod again".into());
        assert_eq!(map.get("k").unwrap().next().unwrap().1, "Mod again");
    }

    #[test]
    fn reinserted_file_keeps_its_place_among_the_others() {
        let mut map = LocText::default();
        for file in ["a", "b", "c"] {
            map.insert(
                a("k"),
                &format!("file:///{file}.yml"),
                Lang::English,
                file.into(),
            );
        }
        // An edit re-reads b.yml: its entry goes back between a's and c's,
        // not behind them, so the first entry does not change under the edit.
        map.remove_file("file:///b.yml");
        map.insert(a("k"), "file:///b.yml", Lang::English, "b2".into());
        let order = |map: &LocText| -> Vec<String> {
            map.get("k").unwrap().map(|(_, t)| t.to_string()).collect()
        };
        assert_eq!(order(&map), ["a", "b2", "c"]);
        // A file never seen before sorts after every known one, and the base
        // game after that.
        map.insert_fallback(&a("k"), Lang::English, "vanilla".into());
        map.insert(a("k"), "file:///z.yml", Lang::English, "z".into());
        assert_eq!(order(&map), ["a", "b2", "c", "z", "vanilla"]);
        // The rank survives a sweep too.
        map.remove_file("file:///a.yml");
        map.remove_file("file:///c.yml");
        assert_eq!(map.dead_entries, 0, "sweep expected");
        map.insert(a("k"), "file:///a.yml", Lang::English, "a2".into());
        map.insert(a("k"), "file:///c.yml", Lang::English, "c2".into());
        assert_eq!(order(&map), ["a2", "b2", "c2", "z", "vanilla"]);
    }

    #[test]
    fn removed_entries_are_invisible_before_the_sweep_and_gone_after() {
        let mut map = LocText::default();
        for i in 0..100 {
            map.insert(
                a(&format!("k{i}")),
                "file:///big.yml",
                Lang::English,
                i.to_string().into(),
            );
        }
        map.insert(a("s"), "file:///small.yml", Lang::English, "S".into());
        map.insert(a("k0"), "file:///small.yml", Lang::French, "Zero".into());
        assert_eq!(map.len(), 102);
        // Two entries of a hundred: tombstoned, not swept.
        map.remove_file("file:///small.yml");
        assert_eq!(map.raw_len(), 101);
        assert_eq!(map.len(), 100);
        assert!(map.get("s").is_none());
        assert!(map.entries().all(|(k, _, _)| k.as_ref() != "s"));
        assert_eq!(
            texts(&map, "k0"),
            Some(vec![(Lang::English, "0".to_string())])
        );
        // Most of the map dead: swept, the ghosts and their keys dropped.
        map.insert(a("s"), "file:///small.yml", Lang::English, "S2".into());
        map.remove_file("file:///big.yml");
        assert_eq!(map.raw_len(), 1);
        assert_eq!(map.len(), 1);
        assert_eq!(map.dead_entries, 0);
        assert_eq!(map.total_entries, 1);
        assert_eq!(
            texts(&map, "s"),
            Some(vec![(Lang::English, "S2".to_string())])
        );
        assert!(!map.is_empty());
        map.remove_file("file:///small.yml");
        assert!(map.is_empty());
        assert!(map.get("s").is_none());
    }
}
