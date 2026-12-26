//! [`TypeIndex`]: every type instance, variable and scripted name the mod and base game define.
//! Files are merged and removed one at a time, and names are counted so a removal only drops
//! what no other file defines.

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::derived::DerivedIndex;
use crate::dynamic_values;
use crate::{
    DerivedNames, NameOrigin, PROVINCES_ENUM, ProvinceLists, ProvinceTable, SourceLocation,
    base_type_name, dec_ref, is_subtype_key,
};

/// How many derivations one lookup follows: a renamed copy of a variant that
/// inherits its subtype is two.
const DERIVATION_DEPTH: u8 = 4;

#[inline]
fn ascii_lowercase_if_needed(value: &str) -> Cow<'_, str> {
    if value.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(value.to_ascii_lowercase())
    } else {
        Cow::Borrowed(value)
    }
}

#[derive(Debug, Clone)]
pub struct TypeInstance {
    pub name: String,
    pub location: SourceLocation,
    /// The loc key for the type's `## primary` localisation when taken from an explicit
    /// field (e.g. an event's `title = <key>`), captured so hover can show the localized
    /// title for a reference in another file.
    pub primary_loc_key: Option<String>,
    /// Loc keys this instance must provide that a `## required` localisation
    /// entry takes from a child field's value (`## required title = title`).
    /// Resolved here because the node body is gone by the time CW100 runs off the index.
    pub required_loc_keys: Vec<String>,
}

/// An index of every file path under the game roots, used to check that `filepath` references
/// resolve (CW113). Case-insensitive by default (Windows-authored mods); exact on-disk case
/// after [`FileIndex::set_case_sensitive`], so a case-only mismatch is caught.
#[derive(Debug, Clone, Default)]
pub struct FileIndex {
    files: FxHashSet<String>,
    files_exact: FxHashMap<String, String>,
    case_sensitive: bool,
    /// Keys the primary workspace supplies; a watched delete drops these first (#1067).
    owned: FxHashSet<String>,
    /// Owned keys a parent mod or the base game also provides, which survive a delete.
    overridden: FxHashSet<String>,
}

impl FileIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_root(&mut self, root: &std::path::Path) {
        Self::walk(
            root,
            root,
            &mut self.files,
            self.case_sensitive.then_some(&mut self.files_exact),
        );
    }

    fn walk(
        root: &std::path::Path,
        dir: &std::path::Path,
        out: &mut FxHashSet<String>,
        mut out_exact: Option<&mut FxHashMap<String, String>>,
    ) {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => {
                tracing::warn!("FileIndex::walk: cannot read {}: {e}", dir.display());
                return;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                Self::walk(root, &path, out, out_exact.as_deref_mut());
            } else if let Ok(rel) = path.strip_prefix(root)
                && let Some(s) = rel.to_str()
            {
                let norm = s.replace('\\', "/");
                out.insert(norm.to_ascii_lowercase());
                if let Some(exact) = out_exact.as_deref_mut() {
                    exact.insert(norm.to_ascii_lowercase(), norm);
                }
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Whether a game-relative path exists. Case-insensitive by default;
    /// case-sensitive for live-walked files after [`FileIndex::set_case_sensitive`].
    pub fn contains(&self, path: &str) -> bool {
        if self.case_sensitive {
            self.contains_exact(path)
        } else {
            self.contains_ci(path)
        }
    }

    /// Case-insensitive membership (the default; tolerant of Windows-authored mods).
    fn contains_ci(&self, path: &str) -> bool {
        thread_local! {
            static NORM_BUF: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
        }
        NORM_BUF.with(|buf| {
            let mut norm = buf.borrow_mut();
            norm.clear();
            let mut first = true;
            for seg in path.trim().split(['/', '\\']).filter(|s| !s.is_empty()) {
                if !first {
                    norm.push('/');
                }
                first = false;
                norm.extend(seg.chars().map(|c| c.to_ascii_lowercase()));
            }
            self.files.contains(norm.as_str())
        })
    }

    /// Exact-case membership: a reference matching a known path only case-insensitively
    /// counts as absent (it would fail to load on a case-sensitive filesystem). Falls back
    /// to case-insensitive membership for a path whose on-disk case was never recorded.
    fn contains_exact(&self, path: &str) -> bool {
        thread_local! {
            static NORM_BUF: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
        }
        NORM_BUF.with(|buf| {
            let mut norm = buf.borrow_mut();
            norm.clear();
            let mut first = true;
            for seg in path.trim().split(['/', '\\']).filter(|s| !s.is_empty()) {
                if !first {
                    norm.push('/');
                }
                first = false;
                norm.push_str(seg);
            }
            let norm_ci = norm.to_ascii_lowercase();
            match self.files_exact.get(&norm_ci) {
                Some(orig) => orig.as_str() == norm.as_str(),
                None => self.files.contains(norm_ci.as_str()),
            }
        })
    }

    pub fn on_disk_case(&self, path: &str) -> Option<&str> {
        let norm: String = path
            .trim()
            .split(['/', '\\'])
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("/");
        let orig = self.files_exact.get(&norm.to_ascii_lowercase())?;
        (orig.as_str() != norm).then_some(orig.as_str())
    }

    pub fn insert(&mut self, path: &str) {
        let norm = path.replace('\\', "/");
        let ci = norm.to_ascii_lowercase();
        self.files.insert(ci.clone());
        if self.case_sensitive {
            self.files_exact.insert(ci, norm);
        }
    }

    /// Mark `path` as supplied by the primary workspace. Idempotent for an already-claimed
    /// key; `true` when the index changed: a new key, or (case-sensitive mode) an exact
    /// spelling that replaces the previous one.
    pub fn claim_workspace(&mut self, path: &str) -> bool {
        let spelling = path.replace('\\', "/");
        let norm = spelling.to_ascii_lowercase();
        let fresh = self.files.insert(norm.clone());
        // A key already present without a workspace claim came from a lower layer.
        if !fresh && !self.owned.contains(&norm) {
            self.overridden.insert(norm.clone());
        }
        self.owned.insert(norm.clone());
        if self.case_sensitive && self.files_exact.get(&norm) != Some(&spelling) {
            self.files_exact.insert(norm, spelling);
            true
        } else {
            fresh
        }
    }

    /// Whether the primary workspace supplies `path`, so `release_workspace` would change
    /// something. A read-only check lets callers skip the index clone otherwise (#1067).
    pub fn is_workspace_owned(&self, path: &str) -> bool {
        self.owned
            .contains(&path.replace('\\', "/").to_ascii_lowercase())
    }

    /// The keys the primary workspace supplies inside any of the folders `dirs`, for a
    /// folder delete (#1092). Matches whole path segments, so `foo` never reaches
    /// `foobar/x.dds`; a folder is not a key of its own.
    pub fn workspace_owned_under(&self, dirs: &[String]) -> Vec<String> {
        let dirs: FxHashSet<String> = dirs
            .iter()
            .map(|dir| {
                dir.replace('\\', "/")
                    .trim_matches('/')
                    .to_ascii_lowercase()
            })
            .filter(|dir| !dir.is_empty())
            .collect();
        self.owned
            .iter()
            .filter(|key| {
                let mut parent = key.as_str();
                while let Some((head, _)) = parent.rsplit_once('/') {
                    if dirs.contains(head) {
                        return true;
                    }
                    parent = head;
                }
                false
            })
            .cloned()
            .collect()
    }

    /// Whether `path` is already workspace-owned with the spelling a claim keeps, so
    /// `claim_workspace` would change nothing (#1067).
    pub fn is_workspace_claimed(&self, path: &str) -> bool {
        let spelling = path.replace('\\', "/");
        let norm = spelling.to_ascii_lowercase();
        if !self.owned.contains(&norm) {
            return false;
        }
        !self.case_sensitive || self.files_exact.get(&norm) == Some(&spelling)
    }

    /// Drop the workspace's own contribution of `path`: a watched delete (#1067). A key
    /// a lower layer still provides stays in the index; returns whether the key left it.
    pub fn release_workspace(&mut self, path: &str) -> bool {
        let norm = path.replace('\\', "/").to_ascii_lowercase();
        if !self.owned.remove(&norm) {
            return false;
        }
        // The lower layer's exact case is not kept, so a case-sensitive index stops
        // checking case for the key instead of keeping the deleted file's spelling.
        self.files_exact.remove(&norm);
        if self.overridden.remove(&norm) {
            return false;
        }
        self.files.remove(&norm);
        true
    }

    /// Release every primary-workspace claim while preserving lower-layer paths.
    pub fn release_all_workspace(&mut self) -> bool {
        let owned = std::mem::take(&mut self.owned);
        let changed = !owned.is_empty();
        for norm in owned {
            self.files_exact.remove(&norm);
            if !self.overridden.remove(&norm) {
                self.files.remove(&norm);
            }
        }
        changed
    }

    /// Add paths a parent mod or the base game provides, after the workspace's claims.
    /// A claimed key keeps the workspace spelling and survives its release (#1067).
    /// A borrowed spelling is copied only when a new exact spelling is inserted (#1154).
    pub fn add_paths<'a, I: IntoIterator<Item: Into<Cow<'a, str>>>>(&mut self, paths: I) {
        for path in paths {
            let path = path.into();
            let ci = path.as_ref().to_ascii_lowercase();
            if self.owned.contains(&ci) {
                self.overridden.insert(ci.clone());
            }
            if self.case_sensitive {
                self.files_exact
                    .entry(ci.clone())
                    .or_insert_with(move || path.into_owned());
            }
            self.files.insert(ci);
        }
    }

    /// Toggle exact-case matching. Off by default (Windows-authored mods); enable for mods
    /// that also target case-sensitive filesystems (Linux/Mac), so a reference differing from
    /// the file only by case is flagged. Call before building the index.
    pub fn set_case_sensitive(&mut self, case_sensitive: bool) {
        self.case_sensitive = case_sensitive;
    }

    pub fn paths(&self) -> impl Iterator<Item = &String> {
        self.files.iter()
    }

    /// The on-disk-case relative paths, for persisting to the vanilla cache so a later
    /// case-sensitive run can restore exact case. Empty unless
    /// [`FileIndex::set_case_sensitive`] was set before the paths were added.
    pub fn paths_exact(&self) -> impl Iterator<Item = &String> {
        self.files_exact.values()
    }

    pub fn resolve_relative(&self, referencing_file: &str, value: &str) -> bool {
        let segs: Vec<String> = referencing_file
            .split(['/', '\\'])
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
            .collect();
        if segs.len() < 2 {
            return false;
        }
        for start in 0..segs.len() - 1 {
            let self_path = segs[start..].join("/");
            if self.files.contains(&self_path) {
                let dir = &segs[start..segs.len() - 1];
                let sibling = if dir.is_empty() {
                    value.to_string()
                } else {
                    format!("{}/{}", dir.join("/"), value)
                };
                // Stays case-insensitive even in case-sensitive mode: the directory
                // segments come from the lowercased referencing path, so an exact
                // compare cannot be trusted.
                return self.contains_ci(&sibling);
            }
        }
        false
    }
}

#[derive(Debug, Clone, Default)]
pub struct VarIndex {
    names: HashMap<String, usize>,
    /// Base-game variables staged from the vanilla cache or a live walk. Kept apart
    /// from `names` so a `clear_file` on a mod file sharing a name does not strip the
    /// base-game definition, and a re-merge replaces the previous contribution (#306).
    vanilla_names: FxHashSet<String>,
}

impl VarIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.vanilla_names.is_empty()
    }

    pub fn len(&self) -> usize {
        let mut len = self.names.len();
        for v in &self.vanilla_names {
            if !self.names.contains_key(v.as_str()) {
                len += 1;
            }
        }
        len
    }

    /// Normalized lookup key for a raw variable token: lowercased, unquoted, the base
    /// before any `@`-concatenation, the last `.`- or `:`-segment of that base, and before
    /// any `?`/`^` selector. Mirrors F# `getVariableFromString` plus the read-side split:
    /// `GER.x`, `var:x` and `my_card:x` all name `x`, in a scope read another way.
    pub fn normalize(raw: &str) -> String {
        let mut buf = String::new();
        Self::normalize_into(raw, &mut buf);
        buf
    }

    pub fn normalize_into(raw: &str, buf: &mut String) {
        let s = raw.trim().trim_matches('"');
        let before_amp = s.split('@').next().unwrap_or(s);
        let last_seg = before_amp.rsplit(['.', ':']).next().unwrap_or(before_amp);
        let core = last_seg.split(['?', '^']).next().unwrap_or(last_seg);
        buf.clear();
        buf.extend(core.trim().chars().map(|c| c.to_ascii_lowercase()));
    }

    pub fn add_name(&mut self, raw: &str) {
        let n = Self::normalize(raw);
        if !n.is_empty() {
            *self.names.entry(n).or_insert(0) += 1;
        }
    }

    pub fn remove_name(&mut self, raw: &str) {
        let n = Self::normalize(raw);
        dec_ref(&mut self.names, n.as_str());
    }

    pub fn contains(&self, raw: &str) -> bool {
        thread_local! {
            static NORM_BUF: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
        }
        NORM_BUF.with(|buf| {
            let mut buf = buf.borrow_mut();
            Self::normalize_into(raw, &mut buf);
            let known =
                |name: &str| self.names.contains_key(name) || self.vanilla_names.contains(name);
            // `area_@GER` is kept as `area_`, and the game reads it back as `area_GER`.
            known(&buf) || buf.rfind('_').is_some_and(|i| known(&buf[..=i]))
        })
    }

    /// Replace the base-game contribution with `names` (normalized). A re-merge drops
    /// the previous set, and a name the mod also defines survives a `clear_file` (#306).
    pub fn set_vanilla_names(&mut self, names: &[String]) {
        self.vanilla_names.clear();
        for raw in names {
            let n = Self::normalize(raw);
            if !n.is_empty() {
                self.vanilla_names.insert(n);
            }
        }
    }

    pub fn clear_vanilla_names(&mut self) {
        self.vanilla_names.clear();
    }

    pub fn merge(&mut self, other: &VarIndex) {
        for (name, count) in &other.names {
            *self.names.entry(name.clone()).or_insert(0) += count;
        }
    }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.names.keys()
    }

    #[cfg(test)]
    pub(crate) fn vanilla_names_iter(&self) -> impl Iterator<Item = &String> {
        self.vanilla_names.iter()
    }

    pub(crate) fn all_names(&self) -> impl Iterator<Item = &String> {
        self.names.keys().chain(
            self.vanilla_names
                .iter()
                .filter(|k| !self.names.contains_key(k.as_str())),
        )
    }
}

/// Scripted-loc names (`defined_text = { name = X }`) or scripted-GUI callback names read
/// off the files in their folder. The HOI4 config types `scripted_loc` under Stellaris's
/// folder, so every use read as an unknown command (#348). Lowercased and refcounted per
/// file, like [`VarIndex`]. [`TypeIndex`] keeps a separate instance per namespace.
#[derive(Debug, Clone, Default)]
pub struct ScriptedNameIndex {
    names: FxHashMap<Arc<str>, usize>,
    per_file: FxHashMap<Arc<str>, Vec<Arc<str>>>,
    vanilla_names: FxHashSet<Arc<str>>,
}

impl ScriptedNameIndex {
    pub fn merge_file(&mut self, file_uri: &str, names: Vec<String>) {
        self.remove_file(file_uri);
        if names.is_empty() {
            return;
        }
        let mut flat: Vec<Arc<str>> = Vec::with_capacity(names.len());
        for name in names {
            let key: Arc<str> = Arc::from(name.to_ascii_lowercase().as_str());
            *self.names.entry(Arc::clone(&key)).or_insert(0) += 1;
            flat.push(key);
        }
        self.per_file.insert(Arc::from(file_uri), flat);
    }

    pub fn remove_file(&mut self, file_uri: &str) {
        let Some(flat) = self.per_file.remove(file_uri) else {
            return;
        };
        for name in flat {
            dec_ref(&mut self.names, name.as_ref());
        }
    }

    pub fn set_vanilla_names(&mut self, names: &[String]) {
        self.vanilla_names = names
            .iter()
            .filter(|n| !n.is_empty())
            .map(|n| Arc::from(n.to_ascii_lowercase().as_str()))
            .collect();
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.vanilla_names.is_empty()
    }

    pub fn contains(&self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        self.names.contains_key(lower.as_str()) || self.vanilla_names.contains(lower.as_str())
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.names.keys().map(Arc::as_ref)
    }
}

#[derive(Debug, Default, Clone)]
struct NameRefs {
    total: usize,
    workspace: usize,
    /// Where this name's instances sit in the type's `map` entry, unordered.
    /// Most names occur once, so two inline slots avoid a heap allocation.
    positions: SmallVec<[usize; 2]>,
}

/// Record the shared name and position invariants without changing how each merge
/// path groups input by file or registers its reverse file positions.
fn record_instance_name(
    counts: &mut FxHashMap<Arc<str>, usize>,
    set: &mut FxHashMap<Arc<str>, NameRefs>,
    added_names: &mut Vec<Arc<str>>,
    name: &str,
    subtype_key: bool,
    base_game: bool,
    position: usize,
) {
    let lower = Arc::<str>::from(name.to_ascii_lowercase());
    let lower = if subtype_key {
        lower
    } else {
        match counts.entry(lower) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                *entry.get_mut() += 1;
                Arc::clone(entry.key())
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                let lower = Arc::clone(entry.key());
                entry.insert(1);
                lower
            }
        }
    };
    let refs = set.entry(Arc::clone(&lower)).or_default();
    if refs.total == 0 {
        added_names.push(lower);
    }
    refs.add(base_game, position);
}

fn release_name(set: &mut FxHashMap<Arc<str>, NameRefs>, name: &str, base_game: bool) -> bool {
    if let Some(refs) = set.get_mut(name)
        && refs.release(base_game)
    {
        set.remove(name);
        return true;
    }
    false
}

/// [`release_name`] for one instance whose `map` position is known.
fn release_name_at(
    set: &mut FxHashMap<Arc<str>, NameRefs>,
    name: &str,
    base_game: bool,
    position: usize,
) -> bool {
    let Some(refs) = set.get_mut(name) else {
        return false;
    };
    if let Some(slot) = refs.positions.iter().position(|&p| p == position) {
        refs.positions.swap_remove(slot);
    }
    let gone = refs.release(base_game);
    if gone {
        set.remove(name);
    }
    gone
}

impl NameRefs {
    fn add(&mut self, base_game: bool, position: usize) {
        self.total += 1;
        if !base_game {
            self.workspace += 1;
        }
        self.positions.push(position);
    }

    fn release(&mut self, base_game: bool) -> bool {
        self.total = self.total.saturating_sub(1);
        if !base_game {
            self.workspace = self.workspace.saturating_sub(1);
        }
        self.total == 0
    }
}

#[derive(Debug, Clone, Default)]
pub struct TypeIndex {
    /// Private because `instance_sets`, `name_counts` and `file_positions` are
    /// derived from it; read it through [`TypeIndex::map`].
    map: FxHashMap<String, Vec<(Arc<str>, TypeInstance)>>,
    name_counts: FxHashMap<Arc<str>, usize>,
    instance_sets: FxHashMap<String, FxHashMap<Arc<str>, NameRefs>>,
    /// Membership changes since the alias-key consumer last drained them.
    /// Shared and lockable so draining through `&self` never copy-on-writes
    /// an `Arc<TypeIndex>` that a snapshot still holds.
    instance_name_changes: Arc<std::sync::Mutex<InstanceNameChanges>>,
    /// Names touched by the current atomic file replacement, paired with their
    /// membership before its first transition.
    file_replacement: Option<FileReplacementChanges>,
    base_game_uris: FxHashSet<Arc<str>>,
    file_positions: FxHashMap<Arc<str>, FxHashMap<String, Vec<usize>>>,
    derived: DerivedIndex,
    pub file_index: FileIndex,
    pub var_index: VarIndex,
    pub scripted_loc_index: ScriptedNameIndex,
    pub scripted_gui_index: ScriptedNameIndex,
    pub complete: bool,
    pub complex_enum_values: dynamic_values::NamedValueIndex,
    pub value_set_values: dynamic_values::NamedValueIndex,
    /// From the effective `map/definition.csv`. Replaces the collected members of
    /// `enum[provinces]`, so read those through [`TypeIndex::complex_enum_members`].
    pub provinces: Option<Arc<ProvinceTable>>,
    /// The provinces each strategic region and state file takes.
    pub province_lists: ProvinceLists,
}

#[derive(Debug, Clone, Default)]
struct FileReplacementChanges {
    file_uri: String,
    touched: FxHashMap<(String, Arc<str>), bool>,
}

#[derive(Debug, Default)]
struct InstanceNameChanges {
    /// Net membership changes. Opposing transitions coalesce within a file
    /// replacement, so an unchanged export set causes no refresh work.
    changed: FxHashMap<String, FxHashSet<Arc<str>>>,
    /// Names whose alias classification became dirty while absent. Unlike
    /// `changed`, these survive a later add/remove parity cancellation.
    dirty: FxHashMap<String, FxHashSet<Arc<str>>>,
}

impl TypeIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every indexed instance, keyed by type name.
    pub fn map(&self) -> &FxHashMap<String, Vec<(Arc<str>, TypeInstance)>> {
        &self.map
    }

    pub fn into_map(self) -> FxHashMap<String, Vec<(Arc<str>, TypeInstance)>> {
        self.map
    }

    /// The province map, when it supplies the members of `enum_name`.
    pub fn province_map(&self, enum_name: &str) -> Option<&ProvinceTable> {
        self.provinces
            .as_deref()
            .filter(|_| enum_name == PROVINCES_ENUM)
    }

    /// The members the game files give `enum_name`: the province map's IDs where it has
    /// them, else the values collected for the complex enum.
    pub fn complex_enum_members(&self, enum_name: &str) -> impl Iterator<Item = &str> {
        let map = self.province_map(enum_name);
        let collected = map
            .is_none()
            .then(|| self.complex_enum_values.values(enum_name));
        map.into_iter()
            .flat_map(ProvinceTable::names)
            .chain(collected.into_iter().flatten())
    }

    pub fn contains(&self, type_name: &str, instance: &str) -> bool {
        self.contains_lower(
            type_name,
            &ascii_lowercase_if_needed(instance),
            DERIVATION_DEPTH,
        )
    }

    fn contains_declared(&self, type_name: &str, lower: &str) -> bool {
        self.instance_sets
            .get(type_name)
            .is_some_and(|names| names.contains_key(lower))
    }

    fn contains_lower(&self, type_name: &str, lower: &str, depth: u8) -> bool {
        self.contains_declared(type_name, lower)
            || (depth > 0
                && !self.derived.is_empty()
                && self.derived.contains(type_name, lower, |t, n| {
                    self.contains_lower(t, n, depth - 1)
                }))
    }

    /// The members of `type_name` that no file declares as such: the game derives them from
    /// other definitions.
    pub fn derived_members(&self, type_name: &str) -> Vec<NameOrigin> {
        let mut seen = FxHashSet::default();
        self.derived
            .candidates(type_name, self.instances(base_type_name(type_name)))
            .filter(|member| {
                let lower = member.name.to_ascii_lowercase();
                !self.contains_declared(type_name, &lower)
                    && self.contains_lower(type_name, &lower, DERIVATION_DEPTH)
                    && seen.insert(lower)
            })
            .collect()
    }

    /// The definitions behind a name that HOI4's `duplicate_archetypes` makes: the variant
    /// it was copied from, then the entry that copies it. Empty for any other name.
    pub fn copied_from(&self, type_name: &str, name: &str) -> Vec<NameOrigin> {
        let name = ascii_lowercase_if_needed(name);
        let mut origins = Vec::new();
        for (entry, source) in self.derived.duplicate_entries(type_name, &name) {
            if self.contains(type_name, &source) {
                let variants = self.instances_named(base_type_name(type_name), &source);
                origins.extend(variants.into_iter().map(|(uri, variant)| NameOrigin {
                    name: variant.name.clone(),
                    uri: Arc::clone(uri),
                    location: variant.location,
                }));
                origins.push(entry);
            }
        }
        origins
    }

    /// Store every derived membership as a plain instance, for an index that
    /// is about to lose its derivation records (the base-game cache keeps only
    /// instances).
    pub fn materialize_derived(&mut self) {
        let type_names: FxHashSet<&str> = self
            .instance_sets
            .keys()
            .map(String::as_str)
            .chain(self.derived.inherited_subtypes())
            .collect();
        let mut per_file: FxHashMap<Arc<str>, HashMap<String, Vec<TypeInstance>>> =
            FxHashMap::default();
        for type_name in type_names {
            for member in self.derived_members(type_name) {
                per_file
                    .entry(member.uri)
                    .or_default()
                    .entry(type_name.to_string())
                    .or_default()
                    .push(TypeInstance {
                        name: member.name,
                        location: member.location,
                        primary_loc_key: None,
                        required_loc_keys: Vec::new(),
                    });
            }
        }
        for (uri, per_type) in per_file {
            self.merge(&uri, per_type);
        }
    }

    pub fn workspace_definition_count(&self, type_name: &str, instance: &str) -> usize {
        let Some(names) = self.instance_sets.get(type_name) else {
            return 0;
        };
        let refs = if instance.bytes().any(|b| b.is_ascii_uppercase()) {
            names.get(instance.to_ascii_lowercase().as_str())
        } else {
            names.get(instance)
        };
        refs.map(|r| r.workspace).unwrap_or(0)
    }

    pub fn is_any_instance(&self, name: &str) -> bool {
        if name.bytes().any(|b| b.is_ascii_uppercase()) {
            let lower = name.to_ascii_lowercase();
            self.name_counts.contains_key(lower.as_str())
        } else {
            self.name_counts.contains_key(name)
        }
    }

    pub fn instances(&self, type_name: &str) -> &[(Arc<str>, TypeInstance)] {
        self.map.get(type_name).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// The instances of `type_name` named `name` (ASCII case-insensitive), in
    /// definition order. Reads the per-type name index instead of scanning the type.
    pub fn instances_named(&self, type_name: &str, name: &str) -> Vec<&(Arc<str>, TypeInstance)> {
        let name = ascii_lowercase_if_needed(name);
        let (Some(entries), Some(refs)) = (
            self.map.get(type_name),
            self.instance_sets
                .get(type_name)
                .and_then(|names| names.get(name.as_ref())),
        ) else {
            return Vec::new();
        };
        let mut positions = refs.positions.clone();
        positions.sort_unstable();
        positions
            .into_iter()
            .map(|position| &entries[position])
            .collect()
    }

    /// Drain the names whose membership changed or was marked dirty since the
    /// last drain, sorted and deduplicated.
    pub fn take_instance_name_changes(&self) -> Vec<(String, Arc<str>)> {
        let mut changes = self.instance_name_changes.lock().unwrap();
        let InstanceNameChanges { changed, dirty } = std::mem::take(&mut *changes);
        let mut out: Vec<(String, Arc<str>)> = changed
            .into_iter()
            .chain(dirty)
            .flat_map(|(type_name, names)| {
                names.into_iter().map(move |name| (type_name.clone(), name))
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Whether [`TypeIndex::take_instance_name_changes`] would return anything.
    pub fn has_instance_name_changes(&self) -> bool {
        let changes = self.instance_name_changes.lock().unwrap();
        !changes.changed.is_empty() || !changes.dirty.is_empty()
    }

    /// Whether one specific name is waiting for alias reclassification.
    pub fn has_pending_instance_name_change(&self, type_name: &str, lower_name: &str) -> bool {
        let changes = self.instance_name_changes.lock().unwrap();
        changes
            .changed
            .get(type_name)
            .is_some_and(|names| names.contains(lower_name))
            || changes
                .dirty
                .get(type_name)
                .is_some_and(|names| names.contains(lower_name))
    }

    /// Mark a name for reclassification when an alias candidate was indexed
    /// while the export was absent. This survives a later restore of the name.
    pub fn mark_instance_name_dirty(&self, type_name: &str, lower_name: Arc<str>) {
        self.instance_name_changes
            .lock()
            .unwrap()
            .dirty
            .entry(type_name.to_string())
            .or_default()
            .insert(lower_name);
    }

    /// Begin an atomic remove/reindex/merge operation for one file. Membership
    /// changes are diffed at the end so unchanged exports coalesce locally.
    pub fn begin_file_replacement(&mut self, file_uri: &str) {
        debug_assert!(self.file_replacement.is_none());
        self.province_lists.begin_replacement(file_uri);
        self.file_replacement = Some(FileReplacementChanges {
            file_uri: file_uri.to_string(),
            touched: FxHashMap::default(),
        });
    }

    /// End the current atomic file replacement and journal only names whose
    /// global membership differs from its starting state.
    pub fn finish_file_replacement(&mut self, file_uri: &str) {
        self.province_lists.finish_replacement();
        let Some(replacement) = self.file_replacement.take() else {
            return;
        };
        debug_assert_eq!(replacement.file_uri, file_uri);
        let mut changes = self.instance_name_changes.lock().unwrap();
        for ((type_name, name), was_present) in replacement.touched {
            if self.contains(&type_name, &name) != was_present {
                changes.changed.entry(type_name).or_default().insert(name);
            }
        }
    }

    /// Record that `lower_name` entered (`added`) or left the type's name set.
    fn toggle_instance_name(&mut self, type_name: &str, lower_name: Arc<str>, added: bool) {
        if let Some(touched) = self.file_replacement.as_mut() {
            touched
                .touched
                .entry((type_name.to_string(), lower_name))
                .or_insert(!added);
        } else {
            self.instance_name_changes
                .lock()
                .unwrap()
                .changed
                .entry(type_name.to_string())
                .or_default()
                .insert(lower_name);
        }
    }

    pub fn is_instance_at(
        &self,
        type_name: &str,
        uri: &str,
        name: &str,
        line: u32,
        col: u16,
    ) -> bool {
        let Some(positions) = self
            .file_positions
            .get(uri)
            .and_then(|types| types.get(type_name))
        else {
            return false;
        };
        let Some(entries) = self.map.get(type_name) else {
            return false;
        };
        positions.iter().any(|&idx| {
            let (_, inst) = &entries[idx];
            inst.location.line == line
                && inst.location.col == col
                && inst.name.eq_ignore_ascii_case(name)
        })
    }

    pub fn instance_locations(&self, name: &str) -> Vec<(Arc<str>, SourceLocation)> {
        let name = ascii_lowercase_if_needed(name);
        let mut locations = Vec::new();
        // One name lookup per type, in map order, instead of every instance.
        for (type_name, entries) in &self.map {
            let Some(refs) = self
                .instance_sets
                .get(type_name)
                .and_then(|names| names.get(name.as_ref()))
            else {
                continue;
            };
            let mut positions = refs.positions.clone();
            positions.sort_unstable();
            locations.extend(positions.into_iter().map(|position| {
                let (uri, instance) = &entries[position];
                (Arc::clone(uri), instance.location)
            }));
        }
        locations
    }

    /// The explicit-field primary loc key captured for `name`'s instance of `type_name`
    /// (e.g. an event's `title`), if any. Lets hover show the localized title.
    pub fn primary_loc_key(&self, type_name: &str, name: &str) -> Option<&str> {
        let name = ascii_lowercase_if_needed(name);
        let entries = self.map.get(type_name)?;
        self.instance_sets
            .get(type_name)?
            .get(name.as_ref())?
            .positions
            .iter()
            .filter_map(|&position| {
                entries[position]
                    .1
                    .primary_loc_key
                    .as_deref()
                    .map(|key| (position, key))
            })
            .min_by_key(|(position, _)| *position)
            .map(|(_, key)| key)
    }

    pub fn loc_bindable_names(&self) -> impl Iterator<Item = String> + '_ {
        self.loc_bindable_names_iter().map(str::to_string)
    }

    pub(crate) fn loc_bindable_names_iter(&self) -> impl Iterator<Item = &str> + '_ {
        self.name_counts
            .keys()
            .map(AsRef::as_ref)
            .chain(self.var_index.all_names().map(String::as_str))
    }

    pub fn instances_in_file<'a>(&'a self, file_uri: &str) -> Vec<(&'a str, &'a TypeInstance)> {
        let Some(type_positions) = self.file_positions.get(file_uri) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(type_positions.values().map(Vec::len).sum());
        for (type_name, positions) in type_positions {
            if is_subtype_key(type_name) {
                continue;
            }
            let Some(entries) = self.map.get(type_name.as_str()) else {
                continue;
            };
            for &pos in positions {
                let (_, inst) = &entries[pos];
                out.push((type_name.as_str(), inst));
            }
        }
        out
    }

    /// Find one instance through the per-file position index without
    /// materializing every instance in the file.
    pub fn instance_at(
        &self,
        file_uri: &str,
        type_name: &str,
        name: &str,
        line: u32,
        col: u16,
    ) -> Option<&TypeInstance> {
        let positions = self.file_positions.get(file_uri)?.get(type_name)?;
        let entries = self.map.get(type_name)?;
        positions.iter().find_map(|&idx| {
            let instance = &entries[idx].1;
            (instance.location.line == line
                && instance.location.col == col
                && instance.name == name)
                .then_some(instance)
        })
    }

    pub fn instance_type_names_in_file<'a>(
        &'a self,
        file_uri: &str,
        base_type_name: &str,
        name: &str,
        location: SourceLocation,
    ) -> Vec<&'a str> {
        let Some(type_positions) = self.file_positions.get(file_uri) else {
            return Vec::new();
        };
        let mut type_names = Vec::new();
        for (type_name, positions) in type_positions {
            if type_name != base_type_name
                && !type_name
                    .strip_prefix(base_type_name)
                    .is_some_and(|suffix| suffix.starts_with('.'))
            {
                continue;
            }
            let Some(entries) = self.map.get(type_name.as_str()) else {
                continue;
            };
            if positions.iter().any(|&pos| {
                let (_, instance) = &entries[pos];
                instance.name == name
                    && instance.location.line == location.line
                    && instance.location.col == location.col
            }) {
                type_names.push(type_name.as_str());
            }
        }
        type_names
    }

    #[tracing::instrument(skip_all, fields(types = per_type.len()))]
    pub fn merge(&mut self, file_uri: &str, per_type: HashMap<String, Vec<TypeInstance>>) {
        self.merge_from(file_uri, per_type, false);
    }

    pub fn merge_base_game(
        &mut self,
        file_uri: &str,
        per_type: HashMap<String, Vec<TypeInstance>>,
    ) {
        self.merge_from(file_uri, per_type, true);
    }

    pub(crate) fn merge_from(
        &mut self,
        file_uri: &str,
        per_type: HashMap<String, Vec<TypeInstance>>,
        base_game: bool,
    ) {
        let uri: Arc<str> = Arc::from(file_uri);
        if base_game {
            self.base_game_uris.insert(Arc::clone(&uri));
        }
        for (type_name, instances) in per_type {
            let subtype_key = is_subtype_key(&type_name);
            let set = self.instance_sets.entry(type_name.clone()).or_default();
            let entry = self.map.entry(type_name.clone()).or_default();
            let positions = self
                .file_positions
                .entry(Arc::clone(&uri))
                .or_default()
                .entry(type_name.clone())
                .or_default();
            let mut added_names = Vec::new();
            for inst in instances {
                let position = entry.len();
                record_instance_name(
                    &mut self.name_counts,
                    set,
                    &mut added_names,
                    &inst.name,
                    subtype_key,
                    base_game,
                    position,
                );
                positions.push(position);
                entry.push((Arc::clone(&uri), inst));
            }
            for name in added_names {
                self.toggle_instance_name(&type_name, name, true);
            }
        }
    }

    pub fn merge_derived(&mut self, file_uri: &str, names: DerivedNames) {
        self.derived.merge(file_uri, names);
    }

    pub fn merge_base_game_with_uris(
        &mut self,
        per_type: impl IntoIterator<Item = (String, Vec<(Arc<str>, TypeInstance)>)>,
    ) {
        for (type_name, instances) in per_type {
            let subtype_key = is_subtype_key(&type_name);
            let set = self.instance_sets.entry(type_name.clone()).or_default();
            let entry = self.map.entry(type_name.clone()).or_default();
            let mut added_names = Vec::new();
            for (uri, inst) in instances {
                let pos = entry.len();
                record_instance_name(
                    &mut self.name_counts,
                    set,
                    &mut added_names,
                    &inst.name,
                    subtype_key,
                    true,
                    pos,
                );
                self.base_game_uris.insert(Arc::clone(&uri));
                let type_positions = self.file_positions.entry(Arc::clone(&uri)).or_default();
                match type_positions.get_mut(type_name.as_str()) {
                    Some(positions) => positions.push(pos),
                    None => {
                        type_positions.insert(type_name.clone(), vec![pos]);
                    }
                }
                entry.push((uri, inst));
            }
            for name in added_names {
                self.toggle_instance_name(&type_name, name, true);
            }
        }
    }

    pub fn remove_files(&mut self, file_uris: &HashSet<Arc<str>>) {
        if file_uris.is_empty() {
            return;
        }
        self.derived.remove_files(|uri| file_uris.contains(uri));
        let mut membership_changes = Vec::new();
        for (type_name, v) in self.map.iter_mut() {
            let subtype_key = is_subtype_key(type_name);
            v.retain(|(uri, inst)| {
                let keep = !file_uris.contains(uri);
                if !keep {
                    let base_game = self.base_game_uris.contains(uri);
                    let lower = inst.name.to_ascii_lowercase();
                    if !subtype_key {
                        dec_ref(&mut self.name_counts, lower.as_str());
                    }
                    if let Some(set) = self.instance_sets.get_mut(type_name)
                        && release_name(set, lower.as_str(), base_game)
                    {
                        membership_changes.push((type_name.clone(), Arc::<str>::from(lower)));
                    }
                }
                keep
            });
        }
        for uri in file_uris {
            self.base_game_uris.remove(uri);
        }
        self.map.retain(|_, v| !v.is_empty());
        self.instance_sets.retain(|_, names| !names.is_empty());
        for (type_name, lower_name) in membership_changes {
            self.toggle_instance_name(&type_name, lower_name, false);
        }
        // `retain` shifted the survivors, so both position indexes start over.
        self.file_positions.clear();
        for (type_name, entries) in &self.map {
            let mut names = self.instance_sets.get_mut(type_name);
            for refs in names.iter_mut().flat_map(|names| names.values_mut()) {
                refs.positions.clear();
            }
            for (i, (uri, inst)) in entries.iter().enumerate() {
                self.file_positions
                    .entry(Arc::clone(uri))
                    .or_default()
                    .entry(type_name.clone())
                    .or_default()
                    .push(i);
                if let Some(refs) = names
                    .as_mut()
                    .and_then(|names| names.get_mut(ascii_lowercase_if_needed(&inst.name).as_ref()))
                {
                    refs.positions.push(i);
                }
            }
        }
    }

    pub fn remove_file(&mut self, file_uri: &str) {
        self.complex_enum_values.remove_file(file_uri);
        self.value_set_values.remove_file(file_uri);
        self.scripted_loc_index.remove_file(file_uri);
        self.scripted_gui_index.remove_file(file_uri);
        self.province_lists.remove_file(file_uri);
        self.derived.remove_files(|uri| uri == file_uri);
        let Some(type_positions) = self.file_positions.remove(file_uri) else {
            return;
        };
        let base_game = self.base_game_uris.remove(file_uri);
        for (type_name, mut positions) in type_positions {
            let subtype_key = is_subtype_key(&type_name);
            positions.sort_unstable_by(|a, b| b.cmp(a));
            for index in positions {
                let Some(v) = self.map.get(type_name.as_str()) else {
                    continue;
                };
                let lower = v[index].1.name.to_ascii_lowercase();
                if !subtype_key {
                    dec_ref(&mut self.name_counts, lower.as_str());
                }
                let removed_name = self
                    .instance_sets
                    .get_mut(&type_name)
                    .is_some_and(|set| release_name_at(set, lower.as_str(), base_game, index));
                if removed_name {
                    self.toggle_instance_name(&type_name, Arc::from(lower), false);
                }
                self.swap_remove_instance(&type_name, index);
            }
            if self.map.get(type_name.as_str()).is_some_and(Vec::is_empty) {
                self.map.remove(&type_name);
                self.instance_sets.remove(&type_name);
            }
        }
    }

    fn swap_remove_instance(&mut self, type_name: &str, index: usize) {
        let Some(v) = self.map.get_mut(type_name) else {
            return;
        };
        let last = v.len() - 1;
        v.swap_remove(index);
        if index == last {
            return;
        }
        // The former last entry now sits at `index`; repoint both indexes.
        let (moved_uri, moved) = &v[index];
        if let Some(slot) = self
            .file_positions
            .get_mut(moved_uri)
            .and_then(|by_type| by_type.get_mut(type_name))
            .and_then(|positions| positions.iter_mut().find(|p| **p == last))
        {
            *slot = index;
        }
        if let Some(slot) = self
            .instance_sets
            .get_mut(type_name)
            .and_then(|names| names.get_mut(ascii_lowercase_if_needed(&moved.name).as_ref()))
            .and_then(|refs| refs.positions.iter_mut().find(|p| **p == last))
        {
            *slot = index;
        }
    }
}

#[cfg(test)]
mod tests;
