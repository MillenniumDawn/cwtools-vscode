//! Which strategic regions and states list which provinces.
//!
//! The workspace's files are kept per index key, like the other per-file data. What a load
//! saw on disk, including the parents' and base game's files, is a [`ProvinceSnapshot`].
//! Nothing here is cached on disk.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::ProvinceKind;

/// The two kinds of definition that take provinces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProvinceGroup {
    Region,
    State,
}

impl ProvinceGroup {
    pub const ALL: [Self; 2] = [Self::Region, Self::State];

    /// The folder under a mod root whose files define the group.
    pub fn folder(self) -> [&'static str; 2] {
        match self {
            Self::Region => ["map", "strategicregions"],
            Self::State => ["history", "states"],
        }
    }

    /// The group whose folder directly holds the `.txt` file at `path`, which is
    /// `/`-separated and relative to its mod root.
    pub fn of(path: &str) -> Option<Self> {
        let (dir, name) = path.rsplit_once('/')?;
        let (_, extension) = name.rsplit_once('.')?;
        let (parent, folder) = dir.split_once('/')?;
        Self::ALL.into_iter().find(|group| {
            let [wanted_parent, wanted_folder] = group.folder();
            extension.eq_ignore_ascii_case("txt")
                && parent.eq_ignore_ascii_case(wanted_parent)
                && folder.eq_ignore_ascii_case(wanted_folder)
        })
    }

    /// The key of a top-level definition in the folder's files.
    pub fn block_key(self) -> &'static str {
        match self {
            Self::Region => "strategic_region",
            Self::State => "state",
        }
    }

    /// Whether a province of `kind` must be in one.
    pub fn requires(self, kind: ProvinceKind) -> bool {
        match self {
            Self::Region => true,
            Self::State => kind == ProvinceKind::Land,
        }
    }

    fn slot(self) -> usize {
        match self {
            Self::Region => 0,
            Self::State => 1,
        }
    }
}

/// One province written in a `provinces` block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProvinceEntry {
    pub id: u32,
    pub line: u32,
    pub col: u16,
    pub end: (u32, u16),
}

/// The provinces one region or state file lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvinceList {
    /// Lowercased, `/`-separated, relative to its mod root: what files are matched by.
    pub path: String,
    /// The same path as spelled on disk, for messages.
    pub name: String,
    pub group: ProvinceGroup,
    /// The `id` of the one region or state the file defines.
    pub id: Option<u32>,
    pub entries: Vec<ProvinceEntry>,
    /// Where the first `provinces` block starts, for a report about the whole file.
    pub anchor: (u32, u16),
    /// Whether `entries` is everything the game reads from the file.
    pub certain: bool,
}

impl ProvinceList {
    /// Whether `other` differs at most in where its entries are written.
    fn same_members(&self, other: &Self) -> bool {
        self.name == other.name
            && self.group == other.group
            && self.id == other.id
            && self.certain == other.certain
            && self
                .entries
                .iter()
                .map(|entry| entry.id)
                .eq(other.entries.iter().map(|entry| entry.id))
    }
}

/// A parent mod's or the base game's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LowerList {
    pub list: ProvinceList,
    /// A higher layer's `replace_path` covers the file, so the game does not load it.
    pub hidden: bool,
}

/// What one load saw on disk, which the per-file lists are judged against.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProvinceSnapshot {
    /// The `definition.csv` in effect, when it is the workspace's own.
    pub workspace_map: Option<PathBuf>,
    /// Lowercased paths of the workspace's files in the two folders.
    pub workspace_files: FxHashSet<String>,
    /// The highest parent's or base game's file for each path, sorted by path.
    pub lower: Vec<LowerList>,
    /// Per group, whether the two above name every file the game loads.
    pub found: [bool; 2],
}

impl ProvinceSnapshot {
    pub fn set_found(&mut self, group: ProvinceGroup, found: bool) {
        self.found[group.slot()] = found;
    }

    /// The parent or base-game file the workspace file at `path` takes the place of.
    pub fn lower_list(&self, path: &str) -> Option<&ProvinceList> {
        self.lower
            .binary_search_by(|lower| lower.list.path.as_str().cmp(path))
            .ok()
            .map(|at| &self.lower[at].list)
    }
}

/// Which of the files the game loads list each province.
#[derive(Debug, Default)]
pub struct ProvinceCoverage {
    files: Vec<ListingFile>,
    groups: [GroupCoverage; 2],
}

#[derive(Debug)]
struct ListingFile {
    name: String,
    /// See [`ProvinceList::id`].
    id: Option<u32>,
}

#[derive(Debug, Default)]
struct GroupCoverage {
    /// Per province ID, the index in `files` of each place it is written.
    listings: FxHashMap<u32, SmallVec<[u32; 2]>>,
    /// The regions or states that the files define.
    ids: FxHashSet<u32>,
    known: bool,
}

impl ProvinceCoverage {
    /// The name of the file, once for each time it puts province `id` in the group.
    pub fn listings(&self, group: ProvinceGroup, id: u32) -> impl Iterator<Item = &str> {
        self.groups[group.slot()]
            .listings
            .get(&id)
            .into_iter()
            .flatten()
            .map(|&file| self.files[file as usize].name.as_str())
    }

    /// The region or state that province `id` is in, `None` unless exactly one lists it.
    pub fn place_of(&self, group: ProvinceGroup, id: u32) -> Option<u32> {
        match self.groups[group.slot()].listings.get(&id)?.as_slice() {
            &[file] => self.files[file as usize].id,
            _ => None,
        }
    }

    /// Whether a file defines the region or state `id`.
    pub fn defines(&self, group: ProvinceGroup, id: u32) -> bool {
        self.groups[group.slot()].ids.contains(&id)
    }

    pub fn listed(&self, group: ProvinceGroup, id: u32) -> bool {
        self.groups[group.slot()].listings.contains_key(&id)
    }

    /// Whether every list of the group is in and certain, so a province in none is missing.
    pub fn known(&self, group: ProvinceGroup) -> bool {
        self.groups[group.slot()].known
    }
}

/// The province lists of an index.
#[derive(Debug, Clone, Default)]
pub struct ProvinceLists {
    files: FxHashMap<Arc<str>, Arc<ProvinceList>>,
    snapshot: Option<Arc<ProvinceSnapshot>>,
    revision: u64,
    coverage: OnceLock<Arc<ProvinceCoverage>>,
    replacing: Option<Replacing>,
}

/// The state before a file replacement, kept so the same list again changes nothing.
#[derive(Debug, Clone)]
struct Replacing {
    file: String,
    list: Option<Arc<ProvinceList>>,
    revision: u64,
    coverage: OnceLock<Arc<ProvinceCoverage>>,
}

impl ProvinceLists {
    /// The list of the workspace file the index calls `file`.
    pub fn get(&self, file: &str) -> Option<&ProvinceList> {
        self.files.get(file).map(Arc::as_ref)
    }

    pub fn merge_file(&mut self, file: &str, list: ProvinceList) {
        self.files.insert(Arc::from(file), Arc::new(list));
        self.changed();
    }

    pub fn remove_file(&mut self, file: &str) {
        if self.files.remove(file).is_some() {
            self.changed();
        }
    }

    /// Start of one file's remove-and-add, ended by [`Self::finish_replacement`].
    pub fn begin_replacement(&mut self, file: &str) {
        self.replacing = Some(Replacing {
            file: file.to_string(),
            list: self.files.get(file).cloned(),
            revision: self.revision,
            coverage: self.coverage.clone(),
        });
    }

    pub fn finish_replacement(&mut self) {
        let Some(Replacing {
            file,
            list,
            revision,
            coverage,
        }) = self.replacing.take()
        else {
            return;
        };
        let unchanged = match (self.files.get(file.as_str()), &list) {
            (Some(new), Some(old)) => new.same_members(old),
            (new, old) => new.is_none() && old.is_none(),
        };
        if unchanged {
            self.revision = revision;
            self.coverage = coverage;
        }
    }

    pub fn snapshot(&self) -> Option<&ProvinceSnapshot> {
        self.snapshot.as_deref()
    }

    pub fn set_snapshot(&mut self, snapshot: Option<ProvinceSnapshot>) {
        if self.snapshot.as_deref() != snapshot.as_ref() {
            self.snapshot = snapshot.map(Arc::new);
            self.changed();
        }
    }

    /// Changes when what is listed where does, or the snapshot. Positions moving inside a
    /// file do not count.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The coverage of the current lists, built on first use.
    pub fn coverage(&self) -> &ProvinceCoverage {
        self.coverage
            .get_or_init(|| Arc::new(self.build_coverage()))
    }

    fn changed(&mut self) {
        self.revision += 1;
        self.coverage = OnceLock::new();
    }

    fn build_coverage(&self) -> ProvinceCoverage {
        let snapshot = self.snapshot.as_deref();
        // One list per path: an open file can also sit under a second index key.
        let mut workspace: Vec<&ProvinceList> = self.files.values().map(Arc::as_ref).collect();
        workspace.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        workspace.dedup_by(|a, b| a.path == b.path);
        let indexed: FxHashSet<&str> = workspace.iter().map(|list| list.path.as_str()).collect();
        // A workspace file shadows a lower one even when it was not indexed.
        let shadowed = |path: &str| {
            indexed.contains(path)
                || snapshot.is_some_and(|snapshot| snapshot.workspace_files.contains(path))
        };
        let lower = snapshot
            .into_iter()
            .flat_map(|snapshot| &snapshot.lower)
            .filter(|lower| !lower.hidden && !shadowed(&lower.list.path))
            .map(|lower| &lower.list);
        let effective: Vec<&ProvinceList> = lower.chain(workspace.iter().copied()).collect();

        let mut coverage = ProvinceCoverage {
            files: Vec::with_capacity(effective.len()),
            groups: Default::default(),
        };
        for (file, list) in (0..).zip(&effective) {
            coverage.files.push(ListingFile {
                name: list.name.clone(),
                id: list.id,
            });
            let group = &mut coverage.groups[list.group.slot()];
            group.ids.extend(list.id);
            for entry in &list.entries {
                group.listings.entry(entry.id).or_default().push(file);
            }
        }
        for group in ProvinceGroup::ALL {
            coverage.groups[group.slot()].known = snapshot.is_some_and(|snapshot| {
                let mut lists = effective
                    .iter()
                    .filter(|list| list.group == group)
                    .peekable();
                snapshot.found[group.slot()]
                    && snapshot
                        .workspace_files
                        .iter()
                        .filter(|path| ProvinceGroup::of(path) == Some(group))
                        .all(|path| indexed.contains(path.as_str()))
                    && lists.peek().is_some()
                    && lists.all(|list| list.certain)
            });
        }
        coverage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(path: &str, ids: &[u32]) -> ProvinceList {
        ProvinceList {
            path: path.to_string(),
            name: path.to_string(),
            group: ProvinceGroup::of(path).unwrap(),
            id: None,
            entries: ids
                .iter()
                .map(|&id| ProvinceEntry {
                    id,
                    line: 1,
                    col: 0,
                    end: (1, 1),
                })
                .collect(),
            anchor: (1, 0),
            certain: true,
        }
    }

    #[test]
    fn only_a_text_file_directly_in_a_folder_belongs_to_a_group() {
        for (path, group) in [
            ("map/strategicregions/a.txt", Some(ProvinceGroup::Region)),
            ("History/States/a.TXT", Some(ProvinceGroup::State)),
            ("history/states/sub/a.txt", None),
            ("dlc/x/history/states/a.txt", None),
            ("/abs/history/states/a.txt", None),
            ("history/states/README.md", None),
            ("history/units/a.txt", None),
        ] {
            assert_eq!(ProvinceGroup::of(path), group, "{path}");
        }
    }

    #[test]
    fn a_group_is_known_only_with_every_list_in_and_certain() {
        let path = "history/states/a.txt";
        let snapshot = ProvinceSnapshot {
            workspace_files: [path.to_string()].into_iter().collect(),
            found: [true; 2],
            ..ProvinceSnapshot::default()
        };
        let known = |lists: &ProvinceLists| lists.coverage().known(ProvinceGroup::State);

        let mut lists = ProvinceLists::default();
        lists.set_snapshot(Some(snapshot.clone()));
        assert!(!known(&lists), "the listed file is not indexed");
        lists.merge_file("a", list(path, &[1]));
        assert!(known(&lists));
        assert!(
            !lists.coverage().known(ProvinceGroup::Region),
            "no region file is in effect"
        );
        let uncertain = ProvinceList {
            certain: false,
            ..list(path, &[1])
        };
        lists.merge_file("a", uncertain);
        assert!(!known(&lists));
        lists.merge_file("a", list(path, &[1]));
        lists.set_snapshot(Some(ProvinceSnapshot {
            found: [true, false],
            ..snapshot
        }));
        assert!(!known(&lists), "some of the files were not found");
        lists.set_snapshot(None);
        assert!(!known(&lists));
    }

    #[test]
    fn a_lower_file_counts_until_a_workspace_file_or_replace_path_hides_it() {
        let mine = "history/states/mine.txt";
        let snapshot = |hidden| ProvinceSnapshot {
            workspace_files: [mine.to_string()].into_iter().collect(),
            lower: vec![LowerList {
                list: list("history/states/theirs.txt", &[7]),
                hidden,
            }],
            found: [true; 2],
            ..ProvinceSnapshot::default()
        };
        let mut lists = ProvinceLists::default();
        lists.merge_file("m", list(mine, &[1]));

        lists.set_snapshot(Some(snapshot(false)));
        assert!(lists.coverage().listed(ProvinceGroup::State, 7));
        lists.set_snapshot(Some(snapshot(true)));
        assert!(!lists.coverage().listed(ProvinceGroup::State, 7));
        lists.set_snapshot(Some(snapshot(false)));
        lists.merge_file("t", list("history/states/theirs.txt", &[8]));
        assert!(!lists.coverage().listed(ProvinceGroup::State, 7));
        lists.remove_file("t");
        assert!(lists.coverage().listed(ProvinceGroup::State, 7));
    }

    #[test]
    fn a_province_belongs_to_the_one_state_that_lists_it() {
        let state = |name: &str, id, provinces: &[u32]| ProvinceList {
            id,
            ..list(&format!("history/states/{name}.txt"), provinces)
        };
        let region = ProvinceList {
            id: Some(8),
            ..list("map/strategicregions/r.txt", &[1, 2])
        };
        let mut lists = ProvinceLists::default();
        lists.merge_file("a", state("a", Some(40), &[1, 3]));
        lists.merge_file("b", state("b", Some(50), &[2, 3]));
        lists.merge_file("c", state("c", None, &[4]));
        lists.merge_file("r", region);

        let coverage = lists.coverage();
        let place = |id| coverage.place_of(ProvinceGroup::State, id);
        assert_eq!(
            [1, 2, 3, 4, 5].map(place),
            [Some(40), Some(50), None, None, None]
        );
        assert_eq!(coverage.place_of(ProvinceGroup::Region, 1), Some(8));
        let defines = |id| coverage.defines(ProvinceGroup::State, id);
        assert_eq!([40, 50, 8, 1].map(defines), [true, true, false, false]);
    }

    #[test]
    fn replacing_a_list_with_itself_keeps_the_revision() {
        let path = "history/states/a.txt";
        let mut lists = ProvinceLists::default();
        lists.merge_file("a", list(path, &[1]));
        let revision = lists.revision();

        let mut replace = |ids: &[u32]| {
            lists.begin_replacement("a");
            lists.remove_file("a");
            lists.merge_file("a", list(path, ids));
            lists.finish_replacement();
            lists.revision()
        };

        assert_eq!(replace(&[1]), revision);
        assert_ne!(replace(&[2]), revision);
        let mut moved = list(path, &[2]);
        moved.entries[0].line = 9;
        let revision = lists.revision();
        lists.begin_replacement("a");
        lists.merge_file("a", moved);
        lists.finish_replacement();
        assert_eq!(lists.revision(), revision);
        assert_eq!(lists.get("a").unwrap().entries[0].line, 9);

        // The same provinces in another state.
        let renumbered = ProvinceList {
            id: Some(7),
            ..list(path, &[2])
        };
        lists.begin_replacement("a");
        lists.merge_file("a", renumbered);
        lists.finish_replacement();
        assert_ne!(lists.revision(), revision);
    }
}
