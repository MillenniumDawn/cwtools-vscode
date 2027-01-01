//! [`FileIndex`]: the files that script can name by their path.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};

use rustc_hash::FxHashSet;

/// A path below a game root, spelled as on disk. All spellings of a path are equal.
#[derive(Debug, Clone)]
struct AnyCase(String);

impl AnyCase {
    /// `path` with one `/` between its parts, however script writes it.
    fn of(path: &str) -> Self {
        let mut joined = String::with_capacity(path.len());
        for part in path.trim().split(['/', '\\']).filter(|p| !p.is_empty()) {
            if !joined.is_empty() {
                joined.push('/');
            }
            joined.push_str(part);
        }
        Self(joined)
    }
}

impl PartialEq for AnyCase {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl Eq for AnyCase {}

impl Hash for AnyCase {
    fn hash<H: Hasher>(&self, state: &mut H) {
        for chunk in self.0.as_bytes().chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            // Sets the bit that a capital letter lacks.
            state.write_u64(u64::from_le_bytes(word) | u64::from_le_bytes([b' '; 8]));
        }
    }
}

/// Every file of the mod, its parent mods and the base game, each spelled as on disk. Used to
/// check that a `filepath` exists (CW113) and to complete one. Letter case only counts after
/// [`FileIndex::set_case_sensitive`], because many mods are made on Windows.
#[derive(Debug, Clone, Default)]
pub struct FileIndex {
    /// The files of the primary workspace, which a watched delete drops (#1067).
    workspace: FxHashSet<AnyCase>,
    /// The files of the parent mods and the base game, also those the workspace overrides.
    below: FxHashSet<AnyCase>,
    /// Other spellings of a path in `below`, as in two DLC packs that both bring a picture.
    other_cases: FxHashSet<String>,
    case_sensitive: bool,
    lacks_base_game: bool,
}

impl FileIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.workspace.is_empty() && self.below.is_empty()
    }

    pub fn len(&self) -> usize {
        self.paths().count()
    }

    /// Whether a path that is not in the index names no file. Without the files of the base
    /// game it may well name one of those.
    pub fn is_exhaustive(&self) -> bool {
        !self.lacks_base_game && !self.is_empty()
    }

    /// Say that the files of the base game are not in the index.
    pub fn set_lacks_base_game(&mut self) {
        self.lacks_base_game = true;
    }

    /// Make letter case count, for mods that also run on Linux and macOS.
    pub fn set_case_sensitive(&mut self, case_sensitive: bool) {
        self.case_sensitive = case_sensitive;
    }

    /// The spelling on disk. The workspace's file is the one the game reads.
    fn spelling(&self, path: &AnyCase) -> Option<&str> {
        let file = self.workspace.get(path).or_else(|| self.below.get(path))?;
        Some(&file.0)
    }

    pub fn contains(&self, path: &str) -> bool {
        let path = AnyCase::of(path);
        self.spelling(&path).is_some_and(|spelling| {
            !self.case_sensitive || spelling == path.0 || self.other_cases.contains(&path.0)
        })
    }

    /// How a file is spelled on disk, if that is not how `path` spells it.
    pub fn on_disk_case(&self, path: &str) -> Option<&str> {
        let path = AnyCase::of(path);
        self.spelling(&path).filter(|spelling| *spelling != path.0)
    }

    /// Every path once, spelled as on disk.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        let below = self.below.iter();
        self.workspace
            .iter()
            .chain(below.filter(|path| !self.workspace.contains(path)))
            .map(|path| path.0.as_str())
    }

    /// Every spelling of every path, for the base game cache.
    pub fn spellings(&self) -> impl Iterator<Item = &str> {
        self.paths()
            .chain(self.other_cases.iter().map(String::as_str))
    }

    /// Add the primary workspace's file `path`. Returns whether a lookup can now answer
    /// differently.
    pub fn claim_workspace(&mut self, path: &str) -> bool {
        let path = AnyCase::of(path);
        let changed = self
            .spelling(&path)
            .is_none_or(|spelling| self.case_sensitive && spelling != path.0);
        self.workspace.replace(path);
        changed
    }

    /// Whether the primary workspace supplies `path`, so `release_workspace` would change
    /// something. A read-only check lets callers skip the index clone otherwise (#1067).
    pub fn is_workspace_owned(&self, path: &str) -> bool {
        self.workspace.contains(&AnyCase::of(path))
    }

    /// Whether the workspace supplies `path` in this spelling, so `claim_workspace` would
    /// change nothing (#1067).
    pub fn is_workspace_claimed(&self, path: &str) -> bool {
        let path = AnyCase::of(path);
        self.workspace
            .get(&path)
            .is_some_and(|known| known.0 == path.0)
    }

    /// Whether a parent mod or the base game has `path` too, so the workspace's own file takes
    /// the place of theirs.
    pub fn is_below_workspace(&self, path: &str) -> bool {
        self.below.contains(&AnyCase::of(path))
    }

    /// The files the primary workspace supplies inside any of the folders `dirs`, for a
    /// folder delete (#1092). Matches whole path segments, so `foo` never reaches
    /// `foobar/x.dds`; a folder is not a file of its own.
    pub fn workspace_owned_under(&self, dirs: &[String]) -> Vec<String> {
        let dirs: FxHashSet<String> = dirs
            .iter()
            .map(|dir| AnyCase::of(dir).0.to_ascii_lowercase())
            .collect();
        if dirs.is_empty() {
            return Vec::new();
        }
        self.workspace
            .iter()
            .filter(|path| {
                let path = path.0.to_ascii_lowercase();
                let mut parent = path.as_str();
                while let Some((head, _)) = parent.rsplit_once('/') {
                    if dirs.contains(head) {
                        return true;
                    }
                    parent = head;
                }
                false
            })
            .map(|path| path.0.clone())
            .collect()
    }

    /// Drop the workspace's own file `path`: a watched delete (#1067). A file that a lower
    /// layer also has stays in the index. Returns whether it left it.
    pub fn release_workspace(&mut self, path: &str) -> bool {
        let path = AnyCase::of(path);
        self.workspace.remove(&path) && !self.below.contains(&path)
    }

    /// Drop every file of the primary workspace and keep those of the lower layers.
    pub fn release_all_workspace(&mut self) -> bool {
        !std::mem::take(&mut self.workspace).is_empty()
    }

    /// Add files of a parent mod or the base game, higher layers first: a path is spelled as in
    /// the first of them. Owned paths move in without a copy (#1154).
    pub fn add_paths<'a, I: IntoIterator<Item: Into<Cow<'a, str>>>>(&mut self, paths: I) {
        for path in paths {
            let path = AnyCase(path.into().into_owned());
            match self.below.get(&path) {
                None => {
                    self.below.insert(path);
                }
                Some(known) if known.0 != path.0 => {
                    self.other_cases.insert(path.0);
                }
                Some(_) => {}
            }
        }
    }

    /// Whether `value` is a file in the folder of `referencing_file`, a path that may start
    /// above the game root. Letter case never counts, because that path can be lowercase.
    pub fn resolve_relative(&self, referencing_file: &str, value: &str) -> bool {
        let AnyCase(file) = AnyCase::of(referencing_file);
        let starts = std::iter::once(0).chain(file.match_indices('/').map(|(at, _)| at + 1));
        starts
            .map(|at| AnyCase(file[at..].to_string()))
            .find(|file| self.spelling(file).is_some())
            .and_then(|AnyCase(file)| {
                let (folder, _) = file.rsplit_once('/')?;
                self.spelling(&AnyCase::of(&format!("{folder}/{value}")))
            })
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(workspace: &[&str], below: &[&str]) -> FileIndex {
        let mut index = FileIndex::new();
        for path in workspace {
            index.claim_workspace(path);
        }
        index.add_paths(below.iter().copied());
        index
    }

    fn sorted_paths(index: &FileIndex) -> Vec<&str> {
        let mut paths: Vec<&str> = index.paths().collect();
        paths.sort_unstable();
        paths
    }

    #[test]
    fn any_separator_reaches_a_file() {
        let index = index(&["gfx/interface/x.dds"], &["gfx/interface/y.dds"]);
        for path in [
            "gfx/interface/x.dds",
            "gfx//interface/x.dds",
            "gfx\\interface\\x.dds",
            " /gfx/interface/y.dds ",
        ] {
            assert!(index.contains(path), "{path}");
        }
        assert!(!index.contains("gfx/interface"));
        assert!(!index.contains(""));
    }

    #[test]
    fn letter_case_counts_only_when_asked_for() {
        let mut index = index(&["gfx/interface/X.dds"], &["gfx/Base.dds"]);
        for path in ["GFX/interface/x.DDS", "gfx/base.dds"] {
            assert!(index.contains(path), "{path}");
        }
        index.set_case_sensitive(true);
        for path in ["GFX/interface/x.DDS", "gfx/base.dds"] {
            assert!(!index.contains(path), "{path}");
        }
        assert!(index.contains("gfx/interface/X.dds"));
        assert!(index.contains("gfx/Base.dds"));
    }

    /// Two DLC packs of Hearts of Iron IV have the same pictures, but not in the same case.
    #[test]
    fn a_file_of_two_dlc_packs_has_both_spellings() {
        let tanks = ["gfx/CZE_tank.dds", "gfx/cze_tank.dds", "gfx/cze_tank.dds"];
        let mut index = index(&[], &tanks);
        index.set_case_sensitive(true);
        assert!(index.contains("gfx/CZE_tank.dds"));
        assert!(index.contains("gfx/cze_tank.dds"));
        assert!(!index.contains("gfx/Cze_tank.dds"));
        assert_eq!(sorted_paths(&index), ["gfx/CZE_tank.dds"]);
        let mut spellings: Vec<_> = index.spellings().collect();
        spellings.sort_unstable();
        assert_eq!(spellings, ["gfx/CZE_tank.dds", "gfx/cze_tank.dds"]);
    }

    /// Only ASCII letters have two cases for the game, whatever stands next to them.
    #[test]
    fn letter_case_is_ascii_only() {
        let index = index(&["gfx/é_Ünit.dds"], &[]);
        assert!(index.contains("GFX/é_ÜNIT.dds"));
        assert!(!index.contains("gfx/É_ünit.dds"));
        assert!(!index.contains("gfx/é_ünit.dds"));
    }

    #[test]
    fn a_mismatch_reports_the_spelling_on_disk() {
        let index = index(&["gfx/interface/x.dds"], &["gfx/Base.dds"]);
        assert_eq!(
            index.on_disk_case("GFX/interface/X.dds"),
            Some("gfx/interface/x.dds")
        );
        assert_eq!(index.on_disk_case("gfx//base.dds"), Some("gfx/Base.dds"));
        assert_eq!(
            index.on_disk_case("gfx/interface/x.dds"),
            None,
            "a reference that already matches has nothing to report"
        );
        assert_eq!(index.on_disk_case("gfx/interface/missing.dds"), None);
    }

    /// A path that two layers have is listed once, as the workspace spells it.
    #[test]
    fn paths_lists_each_file_once_as_on_disk() {
        let mut index = index(
            &["gfx/Shared.DDS", "gfx/Solo.dds"],
            &["gfx/shared.dds", "gfx/Base.dds", "gfx/BASE.dds"],
        );
        assert_eq!(
            sorted_paths(&index),
            ["gfx/Base.dds", "gfx/Shared.DDS", "gfx/Solo.dds"]
        );
        assert_eq!(index.len(), 3);

        index.release_workspace("gfx/shared.dds");
        assert_eq!(
            sorted_paths(&index),
            ["gfx/Base.dds", "gfx/Solo.dds", "gfx/shared.dds"]
        );
    }

    /// Without the base game's files, a path the index lacks may still exist.
    #[test]
    fn an_index_without_the_base_game_proves_nothing_missing() {
        assert!(!FileIndex::new().is_exhaustive());
        let mut index = index(&["gfx/x.dds"], &[]);
        assert!(index.is_exhaustive());
        index.set_lacks_base_game();
        assert!(!index.is_exhaustive());
        assert!(index.contains("gfx/x.dds"));
    }

    /// Renaming a file so that only its letter case changes gives the index the new spelling.
    #[test]
    fn a_claim_takes_over_the_new_spelling() {
        let mut index = index(&["gfx/thing.dds"], &[]);
        assert!(index.is_workspace_claimed("gfx/thing.dds"));
        assert!(!index.is_workspace_claimed("gfx/Thing.dds"));
        assert!(
            !index.claim_workspace("gfx/Thing.dds"),
            "every lookup answers as before"
        );
        assert!(index.is_workspace_claimed("gfx/Thing.dds"));
        assert_eq!(sorted_paths(&index), ["gfx/Thing.dds"]);

        index.set_case_sensitive(true);
        assert!(index.claim_workspace("gfx/THING.dds"));
        assert!(!index.contains("gfx/Thing.dds"));
        assert!(!index.claim_workspace("gfx/THING.dds"));
    }

    /// A release drops a workspace-only file and keeps one a lower layer also provides,
    /// whether the workspace claimed it before or after that layer (#1067).
    #[test]
    fn release_keeps_the_files_of_lower_layers() {
        let mut index = FileIndex::new();
        assert!(index.claim_workspace("GFX/Solo.dds"));
        assert!(index.claim_workspace("gfx/shared.dds"));
        index.add_paths(["gfx/Shared.DDS", "gfx/base.dds"]);
        assert!(index.is_below_workspace("GFX/shared.dds"));
        assert!(!index.is_below_workspace("gfx/solo.dds"));

        assert!(index.release_workspace("gfx/solo.DDS"));
        assert!(!index.contains("gfx/solo.dds"));
        assert!(!index.release_workspace("gfx/shared.dds"));
        assert!(index.contains("gfx/shared.dds"));
        assert!(!index.release_workspace("gfx/base.dds"), "never claimed");

        assert!(!index.claim_workspace("gfx/Base.dds"), "no new file");
        assert!(index.is_workspace_owned("gfx/base.dds"));
        assert!(!index.release_workspace("gfx/base.dds"));
        assert!(index.contains("gfx/base.dds"));
        assert!(!index.is_workspace_owned("gfx/base.dds"));
    }

    #[test]
    fn release_all_keeps_the_files_of_lower_layers() {
        let mut index = index(
            &["gfx/workspace-only.dds", "gfx/shared.dds"],
            &["gfx/shared.dds", "gfx/base.dds"],
        );
        assert!(index.release_all_workspace());
        assert_eq!(sorted_paths(&index), ["gfx/base.dds", "gfx/shared.dds"]);
        assert!(!index.is_workspace_owned("gfx/shared.dds"));
        assert!(!index.release_all_workspace());
    }

    /// Case-sensitive: the workspace's spelling counts while its file exists, then that of the
    /// lower layer (#1067).
    #[test]
    fn a_case_sensitive_release_brings_back_the_lower_spelling() {
        let mut index = index(&["gfx/Shared.DDS"], &["gfx/shared.dds"]);
        index.set_case_sensitive(true);
        assert!(index.contains("gfx/Shared.DDS"));
        assert!(!index.contains("gfx/shared.dds"));

        assert!(!index.release_workspace("gfx/Shared.DDS"));
        assert!(index.contains("gfx/shared.dds"));
        assert!(!index.contains("gfx/Shared.DDS"));
    }

    /// A folder delete reaches every workspace file below it, at any depth, on whole path
    /// segments, and never a file that a lower layer alone provides (#1092).
    #[test]
    fn workspace_owned_under_matches_whole_segments() {
        let index = index(
            &[
                "gfx/Pack/a.dds",
                "gfx/pack/deep/er/b.dds",
                "gfx/packed/c.dds",
                "gfx/pack.dds",
                "gfx/other/d.dds",
            ],
            &["gfx/pack/base.dds"],
        );
        let under = |dirs: &[&str]| {
            let dirs: Vec<String> = dirs.iter().map(ToString::to_string).collect();
            let mut found = index.workspace_owned_under(&dirs);
            found.sort();
            found
        };
        assert_eq!(
            under(&["GFX\\pack/"]),
            ["gfx/Pack/a.dds", "gfx/pack/deep/er/b.dds"]
        );
        for none in [&["gfx/pack/a.dds"][..], &["gfx/pac"], &["", "/"], &[]] {
            assert!(under(none).is_empty(), "{none:?}");
        }
    }

    #[test]
    fn a_name_resolves_beside_the_file_that_uses_it() {
        let mut index = index(
            &["sound/zom/zom_vo.asset", "sound/zom/Zom_idle_001.wav"],
            &["sound/other.wav"],
        );
        index.set_case_sensitive(true);
        let asset = "/home/user/Millennium-Dawn/sound/zom/zom_vo.asset";
        assert!(index.resolve_relative(asset, "zom_idle_001.wav"));
        assert!(!index.resolve_relative(asset, "ku_move_007.wav"));
        assert!(!index.resolve_relative(asset, "other.wav"));
        assert!(!index.resolve_relative("/elsewhere/new.asset", "zom_idle_001.wav"));
    }

    #[test]
    fn a_clone_is_independent() {
        let index = index(&["gfx/a.dds"], &[]);
        let mut changed = index.clone();
        changed.claim_workspace("gfx/b.dds");
        assert!(!index.contains("gfx/b.dds"));
        assert!(changed.contains("gfx/b.dds"));
    }
}
