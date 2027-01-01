//! Where files use names. A [`FileUses`] holds one file's uses, and [`UseIndex`]
//! finds the files that use a name.
//!
//! A value or a key that the rules read as a `<type>` is stored under that type. A key
//! that no rule names can be an instance of several types or of none, depending on what
//! the mod defines. It is stored as it stands and settled when someone asks, so a
//! definition that comes or goes leaves the index as it was.

use std::borrow::Cow;
use std::sync::Arc;

use cwtools_parser::ast::SourceRange;
use cwtools_string_table::string_table::StringId;
use rustc_hash::FxHashMap;

use crate::{SourceLocation, UseSite};

/// The kind of a key that no rule gives a type. Every other kind is a place in
/// `FileUses::types`.
const KEY: u16 = u16::MAX;

/// Where the key of a use starts, and where the name itself does.
#[derive(Debug, Clone, Copy)]
struct Site {
    key_line: u32,
    value_line: u32,
    key_col: u16,
    value_col: u16,
}

/// One name as one kind. Its name and its sites start where those of the group
/// before it end.
#[derive(Debug, Clone, Copy)]
struct Group {
    name_end: u32,
    sites_end: u32,
    kind: u16,
}

/// The names one file uses, and where. A large mod has over a million uses, so they
/// are packed into a few allocations per file.
#[derive(Debug, Default)]
pub struct FileUses {
    file: Arc<str>,
    types: Box<[Arc<str>]>,
    names: Box<str>,
    groups: Box<[Group]>,
    sites: Box<[Site]>,
}

impl FileUses {
    pub(crate) fn groups(&self) -> impl Iterator<Item = NameUses<'_>> {
        (0..self.groups.len()).map(|index| self.group(index))
    }

    fn group(&self, index: usize) -> NameUses<'_> {
        let group = self.groups[index];
        let (name_start, sites_start) = match index.checked_sub(1) {
            Some(before) => (self.groups[before].name_end, self.groups[before].sites_end),
            None => (0, 0),
        };
        NameUses {
            file: &self.file,
            kind: self.types.get(usize::from(group.kind)).map(|kind| &**kind),
            name: &self.names[name_start as usize..group.name_end as usize],
            sites: &self.sites[sites_start as usize..group.sites_end as usize],
        }
    }
}

/// Every use of one name as one kind in one file.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NameUses<'a> {
    pub(crate) file: &'a Arc<str>,
    /// The type of the name, or `None` for a key that no rule gives one.
    pub(crate) kind: Option<&'a str>,
    pub(crate) name: &'a str,
    sites: &'a [Site],
}

impl<'a> NameUses<'a> {
    /// In file order.
    pub(crate) fn sites(self) -> impl Iterator<Item = UseSite> + use<'a> {
        let at = |line, col| SourceLocation {
            line,
            col,
            end: (line, col),
        };
        self.sites.iter().map(move |site| UseSite {
            file: Arc::clone(self.file),
            key: at(site.key_line, site.key_col),
            value: at(site.value_line, site.value_col),
        })
    }
}

/// Builds a [`FileUses`]. Equal texts have one token in the string table, so a name
/// is read and stored once however often the file repeats it.
#[derive(Default)]
pub(crate) struct UseCollector {
    types: Vec<Arc<str>>,
    names: String,
    groups: Vec<Group>,
    /// The group of a token as a kind and where the name starts in its text, or `None` for
    /// a key that is not kept.
    by_token: FxHashMap<(StringId, u16), Option<(u32, u16)>>,
    sites: Vec<(u32, Site)>,
}

impl UseCollector {
    /// Add the text `token` at `text`, which names an instance of the type `kind`: `name`,
    /// after `skip` other characters. The `key = value` that it stands in starts at `key`.
    pub(crate) fn add_typed(
        &mut self,
        token: StringId,
        kind: &str,
        (skip, name): (usize, &str),
        key: &SourceRange,
        text: &SourceRange,
    ) {
        let known = self.types.iter().position(|known| **known == *kind);
        let kind = known.unwrap_or_else(|| {
            self.types.push(Arc::from(kind));
            self.types.len() - 1
        });
        self.add(token, kind as u16, key, text, || {
            Some((skip, name.to_string()))
        });
    }

    /// Add the text `token` at `text`, which is a key or names one. `read` gives what
    /// [`add_typed`](Self::add_typed) takes as the name, or `None` when the key is not worth
    /// keeping. It runs the first time the file has the text.
    pub(crate) fn add_key(
        &mut self,
        token: StringId,
        key: &SourceRange,
        text: &SourceRange,
        read: impl FnOnce() -> Option<(usize, String)>,
    ) {
        self.add(token, KEY, key, text, read);
    }

    fn add(
        &mut self,
        token: StringId,
        kind: u16,
        key: &SourceRange,
        text: &SourceRange,
        read: impl FnOnce() -> Option<(usize, String)>,
    ) {
        let group = self.by_token.entry((token, kind)).or_insert_with(|| {
            let (skip, name) = read()?;
            self.names.push_str(&name);
            self.groups.push(Group {
                name_end: self.names.len() as u32,
                sites_end: 0,
                kind,
            });
            Some((self.groups.len() as u32 - 1, skip as u16))
        });
        if let Some((group, skip)) = *group {
            let site = Site {
                key_line: key.start.line,
                value_line: text.start.line,
                key_col: key.start.col,
                value_col: text.start.col.saturating_add(skip),
            };
            self.sites.push((group, site));
        }
    }

    pub(crate) fn finish(mut self, file: &str) -> FileUses {
        for (group, _) in &self.sites {
            self.groups[*group as usize].sites_end += 1;
        }
        let mut end = 0;
        for group in &mut self.groups {
            end += group.sites_end;
            group.sites_end = end;
        }
        self.sites
            .sort_by_key(|(group, site)| (*group, site.key_line, site.key_col));
        FileUses {
            file: Arc::from(file),
            types: self.types.into(),
            names: self.names.into(),
            groups: self.groups.into(),
            sites: self.sites.into_iter().map(|(_, site)| site).collect(),
        }
    }
}

/// The files that use each name, in the order they came.
#[derive(Debug, Default)]
pub(crate) struct UseIndex {
    /// By the name in lower case. A place is a file and one of its groups.
    places: FxHashMap<Box<str>, Vec<(Arc<FileUses>, u32)>>,
}

impl UseIndex {
    pub(crate) fn add(&mut self, uses: &Arc<FileUses>) {
        for (index, group) in uses.groups().enumerate() {
            let place = (Arc::clone(uses), index as u32);
            let name = ascii_lowercase(group.name);
            match self.places.get_mut(&*name) {
                Some(places) => places.push(place),
                None => {
                    self.places.insert(name.into(), vec![place]);
                }
            }
        }
    }

    /// Take out what [`add`](Self::add) put in for `uses`.
    pub(crate) fn remove(&mut self, uses: &Arc<FileUses>) {
        for group in uses.groups() {
            let name = ascii_lowercase(group.name);
            let Some(places) = self.places.get_mut(&*name) else {
                continue;
            };
            places.retain(|(file, _)| !Arc::ptr_eq(file, uses));
            if places.is_empty() {
                self.places.remove(&*name);
            }
        }
    }

    /// The uses of `name` in any spelling, as any kind.
    pub(crate) fn named<'a>(&'a self, name: &str) -> impl Iterator<Item = NameUses<'a>> + use<'a> {
        self.places
            .get(&*ascii_lowercase(name))
            .into_iter()
            .flatten()
            .map(|(file, index)| file.group(*index as usize))
    }
}

/// Borrows when `name` has no capital, the common case.
fn ascii_lowercase(name: &str) -> Cow<'_, str> {
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::ast::SourcePos;

    fn at(line: u32, col: u16) -> SourceRange {
        let pos = SourcePos { line, col };
        SourceRange {
            start: pos,
            end: pos,
        }
    }

    /// A file whose uses stand on one line each: a quoted value of a type, or a key.
    fn file(uri: &str, uses: &[(Option<&str>, &str)]) -> Arc<FileUses> {
        let mut texts: Vec<&str> = uses.iter().map(|(_, name)| *name).collect();
        texts.sort();
        let mut collector = UseCollector::default();
        for ((kind, name), line) in uses.iter().zip(1..) {
            let token = StringId(texts.binary_search(name).unwrap() as u32);
            let key = at(line, 2);
            match kind {
                Some(kind) => collector.add_typed(token, kind, (1, name), &key, &at(line, 8)),
                None => collector.add_key(token, &key, &key, || Some((0, name.to_string()))),
            }
        }
        Arc::new(collector.finish(uri))
    }

    /// Kind, name, file and the lines of the uses.
    fn found<'a>(
        uses: impl Iterator<Item = NameUses<'a>>,
    ) -> Vec<(Option<&'a str>, &'a str, &'a str, Vec<u32>)> {
        uses.map(|uses| {
            let lines = uses.sites().map(|site| site.key.line).collect();
            (uses.kind, uses.name, &**uses.file, lines)
        })
        .collect()
    }

    #[test]
    fn a_file_groups_its_uses_by_name_and_kind_in_file_order() {
        let uses = file(
            "a.txt",
            &[
                (Some("idea"), "x"),
                (None, "x"),
                (Some("focus"), "x"),
                (Some("idea"), "X"),
                (Some("idea"), "x"),
                (None, "y"),
                (None, "x"),
            ],
        );
        assert_eq!(
            found(uses.groups()),
            [
                (Some("idea"), "x", "a.txt", vec![1, 5]),
                (None, "x", "a.txt", vec![2, 7]),
                (Some("focus"), "x", "a.txt", vec![3]),
                (Some("idea"), "X", "a.txt", vec![4]),
                (None, "y", "a.txt", vec![6]),
            ]
        );
        let columns: Vec<_> = uses
            .groups()
            .flat_map(NameUses::sites)
            .map(|site| (site.key.col, site.value.col))
            .collect();
        assert_eq!(
            columns,
            [(2, 9), (2, 9), (2, 2), (2, 2), (2, 9), (2, 9), (2, 2)]
        );
    }

    #[test]
    fn a_key_that_is_not_kept_is_read_once() {
        let mut reads = 0;
        let mut collector = UseCollector::default();
        for line in 1..4 {
            collector.add_key(StringId(7), &at(line, 2), &at(line, 2), || {
                reads += 1;
                None
            });
        }
        assert_eq!(reads, 1);
        assert_eq!(collector.finish("a.txt").groups().count(), 0);
    }

    #[test]
    fn a_name_is_found_in_every_spelling_in_the_order_the_files_came() {
        let mut index = UseIndex::default();
        let a = file("a.txt", &[(Some("idea"), "Shared"), (None, "SHARED")]);
        let b = file("b.txt", &[(Some("idea"), "shared"), (None, "only_b")]);
        let c = file("c.txt", &[(Some("idea"), "shared")]);
        for uses in [&a, &b, &c] {
            index.add(uses);
        }
        let shared = [
            (Some("idea"), "Shared", "a.txt", vec![1]),
            (None, "SHARED", "a.txt", vec![2]),
            (Some("idea"), "shared", "b.txt", vec![1]),
            (Some("idea"), "shared", "c.txt", vec![1]),
        ];
        assert_eq!(found(index.named("sHaReD")), shared);
        assert_eq!(found(index.named("other")), []);

        // Another version of the file takes its place at the end.
        index.remove(&b);
        index.add(&file("b.txt", &[(Some("idea"), "shared")]));
        assert_eq!(found(index.named("only_b")), []);
        let files: Vec<_> = index.named("shared").map(|uses| &**uses.file).collect();
        assert_eq!(files, ["a.txt", "a.txt", "c.txt", "b.txt"]);
    }

    #[test]
    fn removing_every_file_leaves_nothing() {
        let mut index = UseIndex::default();
        let files = [
            file("a.txt", &[(Some("idea"), "x"), (None, "X"), (None, "y")]),
            file("b.txt", &[(Some("idea"), "x")]),
        ];
        for uses in &files {
            index.add(uses);
        }
        for uses in &files {
            index.remove(uses);
        }
        assert!(index.places.is_empty(), "{:?}", index.places);
        assert!(files.iter().all(|uses| Arc::strong_count(uses) == 1));
    }
}
