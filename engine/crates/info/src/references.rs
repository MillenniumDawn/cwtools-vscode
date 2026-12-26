//! Where each type instance is used. Collects the uses in one file and keeps them in a
//! [`ReferenceIndex`] for find references, rename and code lenses.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use cwtools_index::{TypeIndex, base_type_name};
use cwtools_parser::ast::{Arena, Child, ParsedFile, SourceRange, Value};
use cwtools_rules::rules_types::{
    NewField, NewRule, PatternKind, RootRule, RuleSet, RuleType, TypeType, nested_type_references,
};
use cwtools_string_table::string_table::{StringTable, StringTokens};
use cwtools_validation::Prepared;
use cwtools_validation::position::{FilePositionResolver, RuleBodyMatcher};
use rustc_hash::FxHashMap;

use crate::{SourceLocation, path_matcher};

/// One recorded reference to a type instance: the file it appears in, the
/// referenced instance name, the leaf's KEY location, and where the referenced
/// name itself starts. Both positions come from the parser, so a caller that
/// wants the name rather than the enclosing key needs no file text (#472).
#[derive(Debug, Clone)]
struct ReferenceSite {
    file: Arc<str>,
    name: String,
    location: SourceLocation,
    value: SourceLocation,
}

/// Every site that names one instance, whatever its ASCII case, in merge order.
/// `key` is the lowercased name the bucket is filed under, kept so `merge` can
/// hand the same allocation to `file_keys`.
#[derive(Debug)]
struct NameSites {
    key: Arc<str>,
    sites: Vec<ReferenceSite>,
}

/// Where a [`NameSites`] is filed: the referenced type and the lowercased name.
#[derive(Debug)]
struct BucketKey {
    ref_type: Arc<str>,
    name: Arc<str>,
}

/// One use site handed back to a caller: the file, the `key = value` leaf's key
/// position, and the position of the referenced name itself — inside the quotes
/// for a quoted value, matching what a text scan for the name would find.
#[derive(Debug, Clone)]
pub struct UseSite {
    pub file: Arc<str>,
    pub key: SourceLocation,
    pub value: SourceLocation,
}

/// A use site with its lookup key, used to snapshot one open document's
/// references alongside the parsed AST that produced them.
#[derive(Debug, Clone)]
pub struct IndexedUseSite {
    pub type_name: String,
    pub name: String,
    /// Alias-key references are matched without regard to ASCII case; ordinary
    /// type references retain the exact-spelling behavior of `references`.
    pub case_insensitive: bool,
    pub site: UseSite,
}

/// A reference collected from one file's AST, before it is filed under its
/// referenced type. A named struct rather than a tuple so the collector's
/// output stays readable as it grows.
#[derive(Debug, Clone)]
pub(crate) struct CollectedRef {
    pub(crate) ref_type: Arc<str>,
    pub(crate) name: String,
    pub(crate) key: SourceLocation,
    pub(crate) value: SourceLocation,
}

/// Workspace-wide reverse index of type-instance USE sites (as opposed to the
/// definition sites in [`crate::TypeIndex`]). Lets `references`/`rename` find
/// where an instance is used across files that aren't open in the editor. Keyed
/// by the referenced type name, then by the referenced name lowercased (ASCII),
/// so a lookup or a removal visits the sites of one name rather than every use
/// of the type. The `Arc<str>` type/file keys are shared, so only the
/// referenced identifier is stored per site.
#[derive(Debug, Default)]
pub struct ReferenceIndex {
    map: FxHashMap<Arc<str>, FxHashMap<Arc<str>, NameSites>>,
    /// file_uri → the `(type, lowercased name)` keys of `map` that file has use
    /// sites under, each once. Lets [`remove_file`](Self::remove_file) visit
    /// only the file's own keys instead of scanning the whole workspace.
    file_keys: FxHashMap<Arc<str>, Vec<BucketKey>>,
}

impl ReferenceIndex {
    pub(crate) fn merge(&mut self, file_uri: &str, refs: Vec<CollectedRef>) {
        if refs.is_empty() {
            return;
        }
        let uri: Arc<str> = Arc::from(file_uri);
        let file_keys = self.file_keys.entry(Arc::clone(&uri)).or_default();
        for CollectedRef {
            ref_type,
            name,
            key,
            value,
        } in refs
        {
            let into_site = |name: String| ReferenceSite {
                file: Arc::clone(&uri),
                name,
                location: key,
                value,
            };
            let lower = ascii_lowercase(&name);
            let by_name = self.map.entry(Arc::clone(&ref_type)).or_default();
            match by_name.get_mut(&*lower) {
                Some(bucket) => {
                    // A file's sites for a name are merged back to back, so the
                    // last one tells whether `file_keys` already has this key.
                    if !bucket.sites.last().is_some_and(|s| s.file == uri) {
                        file_keys.push(BucketKey {
                            ref_type,
                            name: Arc::clone(&bucket.key),
                        });
                    }
                    bucket.sites.push(into_site(name));
                }
                None => {
                    let bucket_key: Arc<str> = Arc::from(&*lower);
                    file_keys.push(BucketKey {
                        ref_type,
                        name: Arc::clone(&bucket_key),
                    });
                    // Capacity 4, as a plain push gives; `vec![site]` regrows on the second use.
                    let mut sites = Vec::with_capacity(4);
                    sites.push(into_site(name));
                    by_name.insert(
                        Arc::clone(&bucket_key),
                        NameSites {
                            key: bucket_key,
                            sites,
                        },
                    );
                }
            }
        }
    }

    /// Remove every site contributed by `file_uri` (called on reindex/close).
    ///
    /// Visits only the `(type, name)` buckets `file_keys` records for this
    /// file, so the cost is the file's own sites plus the other uses of the
    /// names it references, never the rest of the type. Same reverse-map
    /// removal as `TypeIndex::remove_file`.
    pub(crate) fn remove_file(&mut self, file_uri: &str) {
        let Some(keys) = self.file_keys.remove(file_uri) else {
            return;
        };
        for BucketKey { ref_type, name } in keys {
            let Some(by_name) = self.map.get_mut(&*ref_type) else {
                continue;
            };
            if let Some(bucket) = by_name.get_mut(&*name) {
                bucket.sites.retain(|s| s.file.as_ref() != file_uri);
                if bucket.sites.is_empty() {
                    by_name.remove(&*name);
                }
            }
            if by_name.is_empty() {
                self.map.remove(&*ref_type);
            }
        }
    }

    /// Remove one case-insensitive `(type, name)` bucket, keeping the
    /// per-file reverse keys in sync. Used when an exported type name leaves
    /// or enters the workspace without rebuilding unrelated references.
    pub(crate) fn remove_name(&mut self, ref_type: &str, name: &str) {
        let lower = ascii_lowercase(name);
        let Some(by_name) = self.map.get_mut(ref_type) else {
            return;
        };
        let Some(bucket) = by_name.remove(lower.as_ref()) else {
            return;
        };
        let mut files = HashSet::new();
        for site in bucket.sites {
            files.insert(site.file);
        }
        for file in files {
            if let Some(keys) = self.file_keys.get_mut(&file) {
                keys.retain(|key| key.ref_type.as_ref() != ref_type || key.name != bucket.key);
                if keys.is_empty() {
                    self.file_keys.remove(&file);
                }
            }
        }
        if by_name.is_empty() {
            self.map.remove(ref_type);
        }
    }

    /// Every recorded reference to instance `name` of `type_name`. Exact-match
    /// on the name (Paradox refs are written verbatim). Both the key and the
    /// name's own position are returned, so a caller needs no file text to
    /// point at the name.
    pub fn references(&self, type_name: &str, name: &str) -> Vec<UseSite> {
        self.references_where(type_name, name, |n| n == name)
    }

    /// Like [`Self::references`], ignoring ASCII case. A name's bucket holds
    /// exactly the spellings that match this way, so no per-site check is left.
    pub fn references_ci(&self, type_name: &str, name: &str) -> Vec<UseSite> {
        self.references_where(type_name, name, |_| true)
    }

    /// Fingerprint the references contributed by one file. This follows the
    /// file's own `(type, lowercase name)` keys, rather than scanning every
    /// workspace reference when deciding whether CodeLens needs a refresh.
    pub(crate) fn file_fingerprint(&self, file_uri: &str) -> u64 {
        use std::hash::{Hash, Hasher};

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let Some(keys) = self.file_keys.get(file_uri) else {
            return hasher.finish();
        };
        for BucketKey { ref_type, name } in keys {
            ref_type.hash(&mut hasher);
            name.hash(&mut hasher);
            if let Some(bucket) = self
                .map
                .get(ref_type.as_ref())
                .and_then(|names| names.get(name.as_ref()))
            {
                for site in bucket
                    .sites
                    .iter()
                    .filter(|site| site.file.as_ref() == file_uri)
                {
                    site.name.hash(&mut hasher);
                    hash_location(&mut hasher, site.location);
                    hash_location(&mut hasher, site.value);
                }
            }
        }
        hasher.finish()
    }

    pub(crate) fn file_references(&self, file_uri: &str) -> Vec<IndexedUseSite> {
        let Some(keys) = self.file_keys.get(file_uri) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for BucketKey { ref_type, name } in keys {
            let Some(bucket) = self
                .map
                .get(ref_type.as_ref())
                .and_then(|names| names.get(name.as_ref()))
            else {
                continue;
            };
            out.extend(
                bucket
                    .sites
                    .iter()
                    .filter(|site| site.file.as_ref() == file_uri)
                    .map(|site| IndexedUseSite {
                        type_name: ref_type.to_string(),
                        name: site.name.clone(),
                        case_insensitive: false,
                        site: UseSite {
                            file: Arc::clone(&site.file),
                            key: site.location,
                            value: site.value,
                        },
                    }),
            );
        }
        out
    }

    /// Return at most `limit` matching sites, together with the total number
    /// of matches. The total is counted without allocating the complete result
    /// vector, and `excluded_files` preserves the LSP's open-buffer precedence.
    pub fn references_bounded(
        &self,
        type_name: &str,
        name: &str,
        limit: usize,
        excluded_files: &HashSet<String>,
    ) -> (Vec<UseSite>, usize) {
        self.references_where_bounded(type_name, name, |n| n == name, limit, excluded_files)
    }

    /// Case-insensitive counterpart to [`Self::references_bounded`].
    pub fn references_ci_bounded(
        &self,
        type_name: &str,
        name: &str,
        limit: usize,
        excluded_files: &HashSet<String>,
    ) -> (Vec<UseSite>, usize) {
        self.references_where_bounded(type_name, name, |_| true, limit, excluded_files)
    }

    /// The sites filed under `name`, whatever its ASCII case, in index order.
    fn sites_for(&self, type_name: &str, name: &str) -> &[ReferenceSite] {
        self.map
            .get(type_name)
            .and_then(|by_name| by_name.get(&*ascii_lowercase(name)))
            .map_or(&[], |bucket| bucket.sites.as_slice())
    }

    fn references_where(
        &self,
        type_name: &str,
        name: &str,
        matches: impl Fn(&str) -> bool,
    ) -> Vec<UseSite> {
        self.sites_for(type_name, name)
            .iter()
            .filter(|s| matches(&s.name))
            .map(|s| UseSite {
                file: Arc::clone(&s.file),
                key: s.location,
                value: s.value,
            })
            .collect()
    }

    fn references_where_bounded(
        &self,
        type_name: &str,
        name: &str,
        matches: impl Fn(&str) -> bool,
        limit: usize,
        excluded_files: &HashSet<String>,
    ) -> (Vec<UseSite>, usize) {
        let mut sites_out = Vec::new();
        let mut total = 0;
        for site in self.sites_for(type_name, name) {
            if !matches(&site.name) || excluded_files.contains(site.file.as_ref()) {
                continue;
            }
            total += 1;
            if sites_out.len() < limit {
                sites_out.push(UseSite {
                    file: Arc::clone(&site.file),
                    key: site.location,
                    value: site.value,
                });
            }
        }
        (sites_out, total)
    }
}

/// The key a name is filed under. Borrows when the name has no uppercase byte,
/// the common case, so indexing and lookups skip an allocation.
fn ascii_lowercase(name: &str) -> Cow<'_, str> {
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

fn hash_location<H: std::hash::Hasher>(hasher: &mut H, location: SourceLocation) {
    use std::hash::Hash;

    location.line.hash(hasher);
    location.col.hash(hasher);
    location.end.hash(hasher);
}

/// Where a reference's name starts, `skip` characters into the parser's value
/// range: past the opening quote, which the range includes, and past a prefix
/// such as `sp:` or `GFX_idea_`, so a rename keeps both. The end is left equal
/// to the start: callers size the range from the name they are looking for, the
/// way `source_range_*` already does.
fn value_location(value_pos: &SourceRange, skip: usize) -> SourceLocation {
    let line = value_pos.start.line;
    let col = value_pos.start.col.saturating_add(skip as u16);
    SourceLocation {
        line,
        col,
        end: (line, col),
    }
}

/// A `leaf_key = <type>` mapping extracted from the ruleset's root rules, used
/// to classify type-instance references while indexing. Covers the depth-1
/// `SpecificField(key) = TypeField(Simple(type))` rules. `root_type` is the
/// owning `TypeRule`'s own name (for the path filter); `None` for alias roots,
/// which apply regardless of path and are resolved against their enclosing rule.
#[derive(Debug, Clone)]
pub(crate) struct TypeRefRule {
    ref_type: Arc<str>,
    root_type: Option<Arc<str>>,
}

/// Precompute the leaf-key → referenced-type map from a ruleset. Built once per
/// ruleset load and reused across every file's index pass. Keyed by lowercased
/// leaf key (rule keys match case-insensitively). A `<event.country_event>` is
/// filed under `event`, which the names of all its subtypes share.
pub(crate) fn build_type_ref_keys(ruleset: &RuleSet) -> HashMap<String, Vec<TypeRefRule>> {
    let mut map: HashMap<String, Vec<TypeRefRule>> = HashMap::new();
    if !ruleset.type_reference_rules().is_empty() {
        for (key, entries) in ruleset.type_reference_rules() {
            map.insert(
                key.clone(),
                entries
                    .iter()
                    .map(|entry| TypeRefRule {
                        ref_type: Arc::from(base_type_name(&entry.ref_type)),
                        root_type: entry.root_type.as_deref().map(Arc::from),
                    })
                    .collect(),
            );
        }
        return map;
    }

    // Tests and embedders can construct a RuleSet without calling reindex().
    // Preserve the old scan as a compatibility fallback for that shape.
    let roots = ruleset
        .root_rules
        .iter()
        .map(|root| match root {
            RootRule::TypeRule(name, rule) => (Some(name.as_str()), rule),
            RootRule::AliasRule(_, rule) | RootRule::SingleAliasRule(_, rule) => (None, rule),
        })
        .chain(
            ruleset
                .aliases
                .iter()
                .chain(&ruleset.single_aliases)
                .map(|(_, rule)| (None, rule)),
        );
    for (name, (rule_type, _)) in &ruleset.aliases {
        if let RuleType::LeafRule {
            right: NewField::TypeField(TypeType::Simple(t)),
            ..
        } = rule_type
            && let Some((_, key)) = name.split_once(':')
        {
            map.entry(key.to_ascii_lowercase())
                .or_default()
                .push(TypeRefRule {
                    ref_type: Arc::from(base_type_name(t)),
                    root_type: None,
                });
        }
    }
    let mut nested = Vec::new();
    for (root_type, (rule_type, _)) in roots {
        let rules = match rule_type {
            RuleType::NodeRule { rules, .. } => rules.as_ref(),
            _ => continue,
        };
        let root_type: Option<Arc<str>> = root_type.map(Arc::from);
        for (inner, _) in rules {
            if let RuleType::LeafRule {
                left: NewField::SpecificField(k),
                right: NewField::TypeField(TypeType::Simple(t)),
            } = inner
            {
                map.entry(k.to_ascii_lowercase())
                    .or_default()
                    .push(TypeRefRule {
                        ref_type: Arc::from(base_type_name(t)),
                        root_type: root_type.clone(),
                    });
            } else {
                nested_type_references(inner, &mut nested);
            }
        }
    }
    for (k, t) in nested {
        let entries = map.entry(k.to_ascii_lowercase()).or_default();
        let ref_type = base_type_name(t);
        if !entries.iter().any(|entry| *entry.ref_type == *ref_type) {
            entries.push(TypeRefRule {
                ref_type: Arc::from(ref_type),
                root_type: None,
            });
        }
    }
    map
}

/// Walk a file's AST recording every type-instance reference made by a value: a
/// leaf's or a list entry's where the rules take a `<type>`, and any that starts
/// with a link prefix, as `sp:my_project` does. Keys that are references go through
/// [`collect_alias_key_candidates`]. Records the KEY location and the position of the
/// referenced name itself, so callers never have to re-read the file to recover the
/// value column (#472).
pub(crate) fn collect_type_ref_uses(
    ast: &ParsedFile,
    table: &StringTable,
    map: &HashMap<String, Vec<TypeRefRule>>,
    ruleset: &RuleSet,
    logical_path: &str,
    out: &mut Vec<CollectedRef>,
) {
    let prepared = Prepared {
        ruleset,
        table,
        game: None,
        type_index: None,
        modifier_keys: None,
        loc_index: None,
        extra_loc_keys: None,
        inline_scripts: None,
        registry: None,
        scope_checks: false,
        var_checks: false,
    };
    let mut keys = HashMap::new();
    let matches_path = path_matcher(logical_path);
    for (key, entries) in map {
        let mut candidates = entries.iter().filter(|entry| match &entry.root_type {
            None => true,
            Some(root) => ruleset
                .type_by_name()
                .get(root.as_ref())
                .is_some_and(|&idx| matches_path(&ruleset.types[idx].path_options)),
        });
        let Some(first) = candidates.next() else {
            continue;
        };
        let kind = if first.root_type.is_none()
            || candidates.any(|candidate| {
                candidate.root_type.is_none() || candidate.ref_type != first.ref_type
            }) {
            TypeRefKind::Contextual
        } else {
            TypeRefKind::Direct(&first.ref_type)
        };
        keys.insert(key.as_str(), kind);
    }
    let mut contextual = vec![false; ast.arena.leaves.len()];
    let needs_context = mark_contextual_refs(
        &ast.root_children,
        ast,
        table,
        ruleset,
        &keys,
        &mut contextual,
    );
    let collector = TypeRefCollector {
        ast,
        prepared: &prepared,
        resolver: FilePositionResolver::new(logical_path, &prepared),
        keys,
        contextual,
    };
    collector.collect(&ast.root_children, None, needs_context, out);
}

/// Where `ast` references `instance_name` as `ref_type`, as the key and value
/// locations the reference index records. Use it to check an open buffer against
/// the same rules as the index, so a field name shared between rules, such as
/// `id`, counts only where its enclosing rule makes it a reference. Builds the key
/// map per call, so it suits a one-off lookup rather than indexing.
pub fn type_ref_locations(
    ast: &ParsedFile,
    table: &StringTable,
    ruleset: &RuleSet,
    logical_path: &str,
    ref_type: &str,
    instance_name: &str,
) -> Vec<(SourceLocation, SourceLocation)> {
    let map = build_type_ref_keys(ruleset);
    let mut refs = Vec::new();
    collect_type_ref_uses(ast, table, &map, ruleset, logical_path, &mut refs);
    refs.into_iter()
        .filter(|reference| &*reference.ref_type == ref_type && reference.name == instance_name)
        .map(|reference| (reference.key, reference.value))
        .collect()
}

#[derive(Clone, Copy)]
enum TypeRefKind<'a> {
    Direct(&'a Arc<str>),
    Contextual,
}

fn type_ref_kind<'a>(keys: &HashMap<&str, TypeRefKind<'a>>, key: &str) -> Option<TypeRefKind<'a>> {
    keys.get(key).copied().or_else(|| {
        key.bytes()
            .any(|b| b.is_ascii_uppercase())
            .then(|| keys.get(key.to_ascii_lowercase().as_str()).copied())
            .flatten()
    })
}

fn mark_contextual_refs(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
    ruleset: &RuleSet,
    keys: &HashMap<&str, TypeRefKind<'_>>,
    contextual: &mut [bool],
) -> bool {
    let mut needed = false;
    for child in children {
        let Child::Leaf(idx) = child else { continue };
        let leaf = &ast.arena.leaves[*idx as usize];
        let inner = match &leaf.value {
            Value::Clause(nested) => {
                let inside = mark_contextual_refs(nested, ast, table, ruleset, keys, contextual);
                inside
                    || !nested.is_empty()
                        && table
                            .with_string(leaf.key.normal, |key| ruleset.lists_type_names(key))
                            .unwrap_or(false)
            }
            Value::String(_) | Value::QString(_) => matches!(
                table
                    .with_string(leaf.key.normal, |key| type_ref_kind(keys, key))
                    .flatten(),
                Some(TypeRefKind::Contextual)
            ),
            _ => false,
        };
        contextual[*idx as usize] = inner;
        needed |= inner;
    }
    needed
}

struct TypeRefCollector<'a> {
    ast: &'a ParsedFile,
    prepared: &'a Prepared<'a>,
    resolver: FilePositionResolver<'a>,
    keys: HashMap<&'a str, TypeRefKind<'a>>,
    contextual: Vec<bool>,
}

impl TypeRefCollector<'_> {
    fn collect(
        &self,
        children: &[Child],
        rules: Option<&[&NewRule]>,
        needs_context: bool,
        out: &mut Vec<CollectedRef>,
    ) {
        let table = self.prepared.table;
        let ruleset = self.prepared.ruleset;
        let owned_rules = if needs_context && rules.is_none() {
            children
                .iter()
                .find_map(|child| {
                    let Child::Leaf(idx) = child else { return None };
                    let pos = self.ast.arena.leaves[*idx as usize].pos.start;
                    Some(self.resolver.rules_at_pos(
                        self.ast,
                        self.prepared,
                        pos.line,
                        pos.col,
                        false,
                    ))
                })
                .flatten()
                .map(|context| context.child_rules)
        } else {
            None
        };
        let borrowed_rules: Option<Vec<_>> =
            owned_rules.as_ref().map(|rules| rules.iter().collect());
        let rules = rules.or(borrowed_rules.as_deref());
        let matcher = rules.map(RuleBodyMatcher::from_references);
        let listed = field_types(
            rules
                .into_iter()
                .flatten()
                .filter_map(|(rule, _)| match rule {
                    RuleType::LeafValueRule { right } => Some(right),
                    _ => None,
                }),
        );
        let open_keys = rules
            .into_iter()
            .flatten()
            .any(|(rule, _)| rule.is_open_key_type_reference());
        for child in children {
            let (idx, leaf) = match child {
                Child::Leaf(idx) => (*idx as usize, &self.ast.arena.leaves[*idx as usize]),
                Child::LeafValue(idx) => {
                    let entry = &self.ast.arena.leaf_values[*idx as usize];
                    if let Value::String(text) | Value::QString(text) = &entry.value {
                        self.push_refs(text, &entry.pos, &entry.pos, &listed, out);
                    }
                    continue;
                }
                Child::Comment(_) | Child::ConditionalParam(_) => continue,
            };
            let matched = || {
                let matcher = matcher.as_ref()?;
                table.with_string(leaf.key.normal, |key| {
                    matcher.value_rules_for_key(ruleset, None, cwtools_parser::unquote(key))
                })
            };
            if let Value::Clause(nested) = &leaf.value {
                let needed = self.contextual[idx];
                let inner_rules = needed.then(matched).flatten().map(|matched| {
                    if matched.is_empty() {
                        return scope_rules(rules.unwrap_or_default(), ruleset);
                    }
                    let mut inner = Vec::new();
                    for (rule, _) in matched {
                        if let RuleType::NodeRule { rules, .. } = rule {
                            flatten_type_ref_rules(rules, &mut inner);
                        }
                    }
                    inner
                });
                self.collect(nested, inner_rules.as_deref(), needed, out);
                continue;
            }
            let (Value::String(text) | Value::QString(text)) = &leaf.value else {
                continue;
            };
            let kind = table
                .with_string(leaf.key.normal, |key| type_ref_kind(&self.keys, key))
                .flatten();
            let types = match kind {
                Some(TypeRefKind::Direct(kind)) => vec![&**kind],
                None if !open_keys => Vec::new(),
                Some(TypeRefKind::Contextual) | None => {
                    field_types(matched().into_iter().flatten().filter_map(
                        |(rule, _)| match rule {
                            RuleType::LeafRule { right, .. } => Some(right),
                            _ => None,
                        },
                    ))
                }
            };
            self.push_refs(text, &leaf.value_pos, &leaf.pos, &types, out);
        }
    }

    /// The references a text value makes: to the types of the link it starts
    /// with, else to `types`, the ones the rules take there.
    fn push_refs(
        &self,
        value: &StringTokens,
        value_pos: &SourceRange,
        key: &SourceRange,
        types: &[&str],
        out: &mut Vec<CollectedRef>,
    ) {
        let ruleset = self.prepared.ruleset;
        self.prepared.table.with_string(value.normal, |raw| {
            let text = cwtools_parser::unquote(raw);
            if text.is_empty() {
                return;
            }
            let quote = usize::from(text.len() != raw.len());
            let mut push = |ref_type: &str, name: &str| {
                out.push(CollectedRef {
                    ref_type: Arc::from(ref_type),
                    name: name.to_string(),
                    key: SourceLocation {
                        line: key.start.line,
                        col: key.start.col,
                        end: (key.end.line, key.end.col),
                    },
                    value: value_location(value_pos, quote + text.len() - name.len()),
                });
            };
            if let Some((name, types)) = ruleset.linked_instance(text) {
                for kind in types {
                    push(base_type_name(kind), name);
                }
                return;
            }
            for kind in types {
                push(kind, ruleset.unprefixed_name(kind, text));
            }
        });
    }
}

/// The types of the plain `<type>` fields in `fields`, without subtypes, each once.
fn field_types<'a>(fields: impl Iterator<Item = &'a NewField>) -> Vec<&'a str> {
    let mut types = Vec::new();
    for field in fields {
        if let NewField::TypeField(TypeType::Simple(name)) = field {
            let name = base_type_name(name);
            if !types.contains(&name) {
                types.push(name);
            }
        }
    }
    types
}

/// The rules a scope block takes among `rules`. A key that no rule names, such as
/// a character's, can only be a scope there. The type index that would confirm it
/// is still being built when references are collected.
fn scope_rules<'a>(rules: &[&NewRule], ruleset: &'a RuleSet) -> Vec<&'a NewRule> {
    let mut inner = Vec::new();
    for (rule, _) in rules {
        let (RuleType::NodeRule { left, .. } | RuleType::LeafRule { left, .. }) = rule else {
            continue;
        };
        if let NewField::AliasField(category) = left
            && let Some(scope) = ruleset
                .alias_categories()
                .get(category)
                .and_then(|category| category.scope_field_idx)
            && let (_, (RuleType::NodeRule { rules, .. }, _)) = &ruleset.aliases[scope]
        {
            flatten_type_ref_rules(rules, &mut inner);
        }
    }
    inner
}

fn flatten_type_ref_rules<'a>(rules: &'a [NewRule], out: &mut Vec<&'a NewRule>) {
    for rule in rules {
        if let RuleType::SubtypeRule { rules, .. } = &rule.0 {
            flatten_type_ref_rules(rules, out);
        } else {
            out.push(rule);
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct AliasKeySite {
    pub(crate) key: String,
    pub(crate) location: SourceLocation,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TypePatternAlias {
    pub prefix: String,
    pub suffix: String,
    pub type_name: Arc<str>,
}

impl TypePatternAlias {
    /// Where the instance's name starts in a key that starts at `key`.
    pub fn name_location(&self, key: SourceLocation) -> SourceLocation {
        SourceLocation {
            col: key.col.saturating_add(self.prefix.chars().count() as u16),
            ..key
        }
    }
}

/// A possible aliased definition: the pattern's type and the lowercased name.
/// Both are shared, so the same name under several patterns and files is one
/// allocation.
pub(crate) type AliasKey = (Arc<str>, Arc<str>);

#[derive(Debug, Default)]
pub(crate) struct AliasKeyCache {
    sites: HashMap<Arc<str>, Vec<AliasKeySite>>,
    /// Reverse index from a possible aliased definition, by type then
    /// lowercased name, to the exact candidate sites that could become
    /// references if that name is exported.
    by_instance: FxHashMap<Arc<str>, FxHashMap<Arc<str>, Vec<AliasKeyCandidate>>>,
    file_keys: HashMap<Arc<str>, Vec<AliasKey>>,
}

#[derive(Debug, Clone)]
pub(crate) struct AliasKeyCandidate {
    pub(crate) file: Arc<str>,
    pub(crate) site_index: usize,
    pub(crate) pattern_index: usize,
}

impl AliasKeyCandidate {
    /// Source order, then pattern order: the order a full scan emits matches.
    fn order(&self) -> (usize, usize) {
        (self.site_index, self.pattern_index)
    }
}

/// One file's alias-key sites with the candidate buckets they fall into. The
/// pattern matching is done here so it can run off the cache, which only has to
/// merge the result in.
pub(crate) struct FileAliasSites {
    file: Arc<str>,
    sites: Vec<AliasKeySite>,
    per_instance: HashMap<AliasKey, Vec<AliasKeyCandidate>>,
}

impl FileAliasSites {
    pub(crate) fn new(
        file_uri: &str,
        sites: Vec<AliasKeySite>,
        patterns: &[TypePatternAlias],
    ) -> Self {
        let file: Arc<str> = Arc::from(file_uri);
        let mut per_instance: HashMap<_, Vec<AliasKeyCandidate>> = HashMap::new();
        if !patterns.is_empty() {
            let mut grouped: HashMap<&str, Vec<usize>> = HashMap::new();
            for (site_index, site) in sites.iter().enumerate() {
                grouped.entry(&site.key).or_default().push(site_index);
            }
            for (key, site_indices) in grouped {
                // Most patterns are bare `<type>`, so one key yields the same
                // name for several types; lowercase it once.
                let mut names: Vec<(&str, Arc<str>)> = Vec::new();
                for (pattern_index, pattern) in patterns.iter().enumerate() {
                    let Some(middle) = strip_affix(key, &pattern.prefix, &pattern.suffix) else {
                        continue;
                    };
                    let name = match names.iter().find(|(m, _)| *m == middle) {
                        Some((_, name)) => Arc::clone(name),
                        None => {
                            let name: Arc<str> = Arc::from(middle.to_ascii_lowercase());
                            names.push((middle, Arc::clone(&name)));
                            name
                        }
                    };
                    let key = (Arc::clone(&pattern.type_name), name);
                    per_instance
                        .entry(key)
                        .or_default()
                        .extend(site_indices.iter().map(|&site_index| AliasKeyCandidate {
                            file: Arc::clone(&file),
                            site_index,
                            pattern_index,
                        }));
                }
            }
        }
        for candidates in per_instance.values_mut() {
            // Restore source/pattern order across case-folded and overlapping groups.
            candidates.sort_unstable_by_key(AliasKeyCandidate::order);
        }
        Self {
            file,
            sites,
            per_instance,
        }
    }

    /// The references [`classify_alias_key_sites`] finds for these sites, read
    /// from the matches `new` made, so no site meets a pattern a second time.
    /// `patterns` must be the list `new` was given.
    pub(crate) fn classify(
        &self,
        patterns: &[TypePatternAlias],
        type_index: &TypeIndex,
    ) -> Vec<CollectedRef> {
        let mut found = Vec::new();
        for ((type_name, name), candidates) in &self.per_instance {
            // Membership is the same for every candidate filed under one key.
            if type_index.contains(type_name, name) {
                found.extend(
                    candidates
                        .iter()
                        .map(|candidate| (candidate, (&**type_name, &**name))),
                );
            }
        }
        refs_in_scan_order(found, &self.sites, patterns, type_index)
    }
}

impl AliasKeyCache {
    pub(crate) fn remove_file(&mut self, file_uri: &str) {
        self.sites.remove(file_uri);
        let Some(keys) = self.file_keys.remove(file_uri) else {
            return;
        };
        for (type_name, name) in keys {
            let Some(by_name) = self.by_instance.get_mut(&type_name) else {
                continue;
            };
            if let Some(candidates) = by_name.get_mut(&name) {
                candidates.retain(|candidate| candidate.file.as_ref() != file_uri);
                if candidates.is_empty() {
                    by_name.remove(&name);
                    if by_name.is_empty() {
                        self.by_instance.remove(&type_name);
                    }
                }
            }
        }
    }

    pub(crate) fn merge_file(
        &mut self,
        file_uri: &str,
        sites: Vec<AliasKeySite>,
        patterns: &[TypePatternAlias],
    ) -> Vec<AliasKey> {
        self.merge_prepared(FileAliasSites::new(file_uri, sites, patterns))
    }

    pub(crate) fn merge_prepared(&mut self, prepared: FileAliasSites) -> Vec<AliasKey> {
        let FileAliasSites {
            file,
            sites,
            per_instance,
        } = prepared;
        self.remove_file(&file);
        if sites.is_empty() {
            return Vec::new();
        }
        let mut keys = Vec::with_capacity(per_instance.len());
        for ((type_name, name), mut candidates) in per_instance {
            let by_name = self.by_instance.entry(Arc::clone(&type_name)).or_default();
            // Keep the name allocation already filed, so every file shares it.
            let name = match by_name.get_key_value(&name) {
                Some((filed, _)) => Arc::clone(filed),
                None => name,
            };
            by_name
                .entry(Arc::clone(&name))
                .and_modify(|existing| existing.append(&mut candidates))
                .or_insert(candidates);
            keys.push((type_name, name));
        }
        self.file_keys.insert(Arc::clone(&file), keys.clone());
        self.sites.insert(file, sites);
        keys
    }

    /// Every file's references, as [`classify_alias_key_sites`] finds them,
    /// read from the candidates held here. One pass over `by_instance` checks
    /// each name once and visits only the sites it names, where scanning every
    /// file's sites against every pattern would compare them all. A file with
    /// no candidate under a present name is left out. `patterns` must be the
    /// list the cache was filled under, which `InfoService::update_ruleset_data`
    /// resets with it.
    pub(crate) fn classify_all<'a>(
        &'a self,
        patterns: &'a [TypePatternAlias],
        type_index: &'a TypeIndex,
    ) -> impl Iterator<Item = (&'a Arc<str>, Vec<CollectedRef>)> {
        let mut by_file: HashMap<&Arc<str>, Vec<_>> = HashMap::new();
        for (type_name, by_name) in &self.by_instance {
            for (name, candidates) in by_name {
                if type_index.contains(type_name, name) {
                    for candidate in candidates {
                        by_file
                            .entry(&candidate.file)
                            .or_default()
                            .push((candidate, (&**type_name, &**name)));
                    }
                }
            }
        }
        by_file.into_iter().map(move |(file, found)| {
            let refs = refs_in_scan_order(found, self.sites(file), patterns, type_index);
            (file, refs)
        })
    }

    pub(crate) fn sites(&self, file_uri: &str) -> &[AliasKeySite] {
        self.sites.get(file_uri).map(Vec::as_slice).unwrap_or(&[])
    }

    pub(crate) fn candidates_for(&self, type_name: &str, name: &str) -> &[AliasKeyCandidate] {
        self.by_instance
            .get(type_name)
            .and_then(|by_name| by_name.get(&*ascii_lowercase(name)))
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn site(&self, file_uri: &str, site_index: usize) -> Option<&AliasKeySite> {
        self.sites.get(file_uri)?.get(site_index)
    }
}

// Counts `strip_affix` calls on this thread, so a test can show how many
// site-to-pattern comparisons a classification makes.
#[cfg(test)]
thread_local! {
    static STRIP_AFFIX_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn strip_affix<'a>(key: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    #[cfg(test)]
    STRIP_AFFIX_CALLS.set(STRIP_AFFIX_CALLS.get() + 1);
    let rest = key.strip_prefix(prefix)?;
    let middle = rest.strip_suffix(suffix)?;
    if middle.is_empty() {
        None
    } else {
        Some(middle)
    }
}

/// The keys that name an instance of a type: an alias such as `<scripted_effect>`
/// or `<building>_max_level`, and a link prefix, as in `sp:my_project = { }`.
pub fn build_type_patterns(ruleset: &RuleSet) -> Vec<TypePatternAlias> {
    let aliases = ruleset
        .alias_categories()
        .values()
        .flat_map(|cat| &cat.parsed_patterns)
        .filter(|pat| pat.kind == PatternKind::Type)
        .map(|pat| (&*pat.prefix, &*pat.suffix, &*pat.placeholder_name));
    let links = ruleset
        .type_links()
        .iter()
        .flat_map(|(prefix, types)| types.iter().map(move |kind| (&**prefix, "", &**kind)));
    let mut seen = HashSet::new();
    aliases
        .chain(links)
        .filter_map(|(prefix, suffix, kind)| {
            let type_name = base_type_name(kind);
            let pattern = TypePatternAlias {
                prefix: prefix.to_string(),
                suffix: suffix.to_string(),
                type_name: Arc::from(type_name),
            };
            (ruleset.type_by_name().contains_key(type_name) && seen.insert(pattern.clone()))
                .then_some(pattern)
        })
        .collect()
}

/// Where in `key` the pattern of `type_name` that it matches puts `instance_name`.
pub fn name_in_type_pattern(
    patterns: &[TypePatternAlias],
    type_name: &str,
    instance_name: &str,
    key: &str,
    at: SourceLocation,
) -> Option<SourceLocation> {
    patterns
        .iter()
        .filter(|pat| *pat.type_name == *type_name)
        .find(|pat| {
            strip_affix(key, &pat.prefix, &pat.suffix)
                .is_some_and(|middle| middle.eq_ignore_ascii_case(instance_name))
        })
        .map(|pat| pat.name_location(at))
}

fn add_schema_field(field: &NewField, keys: &mut HashSet<String>) {
    if let NewField::SpecificField(key) = field {
        keys.insert(key.to_ascii_lowercase());
    }
}

fn collect_schema_fields(rule: &RuleType, keys: &mut HashSet<String>) {
    match rule {
        RuleType::LeafRule { left, right } => {
            add_schema_field(left, keys);
            add_schema_field(right, keys);
        }
        RuleType::NodeRule { left, rules } => {
            add_schema_field(left, keys);
            for (inner, _) in rules.iter() {
                collect_schema_fields(inner, keys);
            }
        }
        RuleType::LeafValueRule { right } => add_schema_field(right, keys),
        RuleType::ValueClauseRule { rules } | RuleType::SubtypeRule { rules, .. } => {
            for (inner, _) in rules.iter() {
                collect_schema_fields(inner, keys);
            }
        }
    }
}

pub(crate) fn build_schema_keys(ruleset: &RuleSet) -> HashSet<String> {
    let mut keys = HashSet::new();
    for cat in ruleset.alias_exact().values() {
        for key in cat.keys() {
            keys.insert(key.to_ascii_lowercase());
        }
    }
    for root in &ruleset.root_rules {
        let (_, (rule, _)) = match root {
            RootRule::TypeRule(name, rule) => (name.as_str(), rule),
            RootRule::AliasRule(name, rule) | RootRule::SingleAliasRule(name, rule) => {
                (name.as_str(), rule)
            }
        };
        collect_schema_fields(rule, &mut keys);
    }
    for (_, (rule, _)) in &ruleset.aliases {
        collect_schema_fields(rule, &mut keys);
    }
    for (_, (rule, _)) in &ruleset.single_aliases {
        collect_schema_fields(rule, &mut keys);
    }
    keys
}

fn is_schema_key(schema: &HashSet<String>, key: &str) -> bool {
    if key.bytes().any(|b| b.is_ascii_uppercase()) {
        schema.contains(&key.to_ascii_lowercase())
    } else {
        schema.contains(key)
    }
}

pub(crate) fn collect_alias_key_candidates(
    children: &[Child],
    arena: &Arena,
    table: &StringTable,
    schema: &HashSet<String>,
    out: &mut Vec<AliasKeySite>,
) {
    for child in children {
        let Child::Leaf(idx) = child else { continue };
        let leaf = &arena.leaves[*idx as usize];
        if let Some(key) = table.get_string(leaf.key.normal)
            && !key.is_empty()
            && !is_schema_key(schema, &key)
        {
            out.push(AliasKeySite {
                key,
                location: SourceLocation {
                    line: leaf.pos.start.line,
                    col: leaf.pos.start.col,
                    end: (leaf.pos.end.line, leaf.pos.end.col),
                },
            });
        }
        if let Value::Clause(ch) = &leaf.value {
            collect_alias_key_candidates(ch, arena, table, schema, out);
        }
    }
}

pub(crate) fn classify_alias_key_sites(
    sites: &[AliasKeySite],
    file_uri: &str,
    patterns: &[TypePatternAlias],
    type_index: &TypeIndex,
) -> Vec<CollectedRef> {
    let mut out = Vec::new();
    for site in sites {
        for pat in patterns {
            let Some(middle) = strip_affix(&site.key, &pat.prefix, &pat.suffix) else {
                continue;
            };
            if !type_index.contains(&pat.type_name, middle) {
                continue;
            }
            out.extend(alias_ref(type_index, file_uri, pat, middle, site));
        }
    }
    out
}

/// One file's references from the candidates under names the index holds, each
/// with its `(type, lowercased name)` key, in source order then pattern order.
fn refs_in_scan_order(
    mut found: Vec<(&AliasKeyCandidate, (&str, &str))>,
    sites: &[AliasKeySite],
    patterns: &[TypePatternAlias],
    type_index: &TypeIndex,
) -> Vec<CollectedRef> {
    found.sort_unstable_by_key(|(candidate, _)| candidate.order());
    found
        .into_iter()
        .filter_map(|(candidate, (type_name, lower_name))| {
            let site = sites.get(candidate.site_index)?;
            candidate_ref(type_index, patterns, type_name, lower_name, candidate, site)
        })
        .collect()
}

/// The reference `candidate` makes at `site` to `lower_name` of `type_name`,
/// or `None` when the site is that instance's own definition. A pattern list
/// other than the one the candidate was built from does not reproduce the
/// name, so it gives `None` rather than a wrong reference.
pub(crate) fn candidate_ref(
    type_index: &TypeIndex,
    patterns: &[TypePatternAlias],
    type_name: &str,
    lower_name: &str,
    candidate: &AliasKeyCandidate,
    site: &AliasKeySite,
) -> Option<CollectedRef> {
    let pattern = patterns.get(candidate.pattern_index)?;
    let middle = strip_affix(&site.key, &pattern.prefix, &pattern.suffix)?;
    if *pattern.type_name != *type_name || !middle.eq_ignore_ascii_case(lower_name) {
        return None;
    }
    alias_ref(type_index, &candidate.file, pattern, middle, site)
}

/// A reference to `name`, the part of `site` that `pattern` leaves open, unless
/// that site defines the instance.
fn alias_ref(
    type_index: &TypeIndex,
    file_uri: &str,
    pattern: &TypePatternAlias,
    name: &str,
    site: &AliasKeySite,
) -> Option<CollectedRef> {
    if type_index.is_instance_at(
        &pattern.type_name,
        file_uri,
        name,
        site.location.line,
        site.location.col,
    ) {
        return None;
    }
    Some(CollectedRef {
        ref_type: Arc::clone(&pattern.type_name),
        name: name.to_string(),
        key: site.location,
        value: pattern.name_location(site.location),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use cwtools_index::base_type_name;
    use cwtools_parser::ast::{Child, Value};
    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_converter::ast_to_ruleset;
    use cwtools_rules::rules_types::{NewField, RuleSet, RuleType, TypeType};
    use cwtools_string_table::string_table::StringTable;
    use cwtools_validation::Prepared;
    use cwtools_validation::position::FilePositionResolver;

    use super::{
        AliasKeyCache, AliasKeySite, CollectedRef, FileAliasSites, ReferenceIndex,
        STRIP_AFFIX_CALLS, TypePatternAlias, TypeRefKind, build_type_ref_keys,
        classify_alias_key_sites, collect_type_ref_uses, mark_contextual_refs, value_location,
    };
    use crate::{
        CollectedTypeInstances, InfoService, SourceLocation, TypeIndex, TypeInstance,
        collect_type_instances,
    };

    fn collected(ref_type: &str, name: &str, line: u32) -> CollectedRef {
        let at = SourceLocation {
            line,
            col: 0,
            end: (line, 0),
        };
        CollectedRef {
            ref_type: Arc::from(ref_type),
            name: name.to_string(),
            key: at,
            value: at,
        }
    }

    fn lines(sites: &[super::UseSite]) -> Vec<(&str, u32)> {
        sites
            .iter()
            .map(|site| (site.file.as_ref(), site.key.line))
            .collect()
    }

    #[test]
    fn exact_lookup_filters_spellings_and_ci_lookup_returns_them_all() {
        let mut index = ReferenceIndex::default();
        index.merge(
            "a.txt",
            vec![collected("t", "Alpha", 1), collected("t", "alpha", 2)],
        );
        index.merge(
            "b.txt",
            vec![collected("t", "ALPHA", 3), collected("t", "beta", 4)],
        );

        assert_eq!(lines(&index.references("t", "Alpha")), [("a.txt", 1)]);
        assert_eq!(lines(&index.references("t", "alpha")), [("a.txt", 2)]);
        assert_eq!(lines(&index.references("t", "beta")), [("b.txt", 4)]);
        assert!(index.references("t", "aLPHA").is_empty());
        let all = [("a.txt", 1), ("a.txt", 2), ("b.txt", 3)];
        assert_eq!(lines(&index.references_ci("t", "aLpHa")), all);
        assert_eq!(lines(&index.references_ci("t", "alpha")), all);
        assert!(index.references_ci("other", "alpha").is_empty());

        let excluded = HashSet::from(["a.txt".to_string()]);
        let (sites, total) = index.references_ci_bounded("t", "ALPHA", 5, &excluded);
        assert_eq!((lines(&sites), total), (vec![("b.txt", 3)], 1));
        let (sites, total) = index.references_bounded("t", "Alpha", 1, &HashSet::new());
        assert_eq!((lines(&sites), total), (vec![("a.txt", 1)], 1));
    }

    #[test]
    fn file_fingerprint_tracks_only_that_files_reference_sites() {
        let mut index = ReferenceIndex::default();
        index.merge("a.txt", vec![collected("t", "Alpha", 1)]);
        let baseline = index.file_fingerprint("a.txt");
        index.merge("b.txt", vec![collected("t", "other", 2)]);
        assert_eq!(index.file_fingerprint("a.txt"), baseline);

        index.remove_file("a.txt");
        index.merge("a.txt", vec![collected("t", "Alpha", 3)]);
        assert_ne!(index.file_fingerprint("a.txt"), baseline);
    }

    #[test]
    fn removing_a_file_keeps_other_sites_for_the_same_name_in_order() {
        let mut index = ReferenceIndex::default();
        for (file, line) in [("a.txt", 1), ("b.txt", 2), ("c.txt", 3)] {
            index.merge(file, vec![collected("t", "shared", line)]);
        }
        index.merge("b.txt", vec![collected("t", "shared", 4)]);

        index.remove_file("b.txt");
        assert_eq!(
            lines(&index.references("t", "shared")),
            [("a.txt", 1), ("c.txt", 3)]
        );
        index.remove_file("a.txt");
        assert_eq!(lines(&index.references("t", "shared")), [("c.txt", 3)]);
    }

    #[test]
    fn a_file_records_each_name_once_however_often_it_uses_it() {
        let mut index = ReferenceIndex::default();
        index.merge(
            "a.txt",
            vec![
                collected("t", "same", 1),
                collected("t", "SAME", 2),
                collected("t", "same", 3),
            ],
        );
        assert_eq!(index.file_keys["a.txt"].len(), 1);
        assert_eq!(index.references_ci("t", "same").len(), 3);
    }

    #[test]
    fn removing_the_last_site_drops_the_name_and_type_buckets() {
        let mut index = ReferenceIndex::default();
        index.merge("a.txt", vec![collected("t", "only_a", 1)]);
        index.merge(
            "b.txt",
            vec![collected("t", "Both", 1), collected("u", "both", 2)],
        );
        index.merge("a.txt", vec![collected("u", "both", 3)]);

        index.remove_file("a.txt");
        assert!(!index.map["t"].contains_key("only_a"));
        assert_eq!(index.map["u"].len(), 1);
        assert_eq!(lines(&index.references_ci("u", "BOTH")), [("b.txt", 2)]);

        index.remove_file("never.txt");
        index.remove_file("b.txt");
        assert!(index.map.is_empty(), "{:?}", index.map);
        assert!(index.file_keys.is_empty(), "{:?}", index.file_keys);
    }

    #[test]
    fn alias_candidate_grouping_preserves_sites_patterns_and_file_order() {
        let patterns: Vec<_> = [
            ("", "", "effect"),
            ("pre_", "_post", "effect"),
            ("pre_", "_post", "other"),
            ("", "", "effect"),
        ]
        .into_iter()
        .map(|(prefix, suffix, type_name)| super::TypePatternAlias {
            prefix: prefix.to_string(),
            suffix: suffix.to_string(),
            type_name: Arc::from(type_name),
        })
        .collect();
        let keys = [
            "pre_FOO_post",
            "plain",
            "pre_foo_post",
            "pre_FOO_post",
            "Pre_FOO_post",
            "pre__post",
            "ÄBC",
            "äbc",
            "",
        ];
        let sites: Vec<_> = keys
            .iter()
            .enumerate()
            .map(|(index, key)| super::AliasKeySite {
                key: (*key).to_string(),
                location: SourceLocation {
                    line: index as u32 + 1,
                    col: 0,
                    end: (index as u32 + 1, key.len() as u16),
                },
            })
            .collect();
        let mut cache = super::AliasKeyCache::default();
        let mut expected: HashMap<_, Vec<_>> = HashMap::new();
        for uri in ["other.txt", "caller.txt"] {
            let merged = cache.merge_file(uri, sites.clone(), &patterns);
            let mut file_keys = HashSet::new();
            for (site_index, key) in keys.iter().enumerate() {
                for (pattern_index, pattern) in patterns.iter().enumerate() {
                    if let Some(middle) = super::strip_affix(key, &pattern.prefix, &pattern.suffix)
                    {
                        let key: (Arc<str>, Arc<str>) = (
                            Arc::clone(&pattern.type_name),
                            Arc::from(middle.to_ascii_lowercase()),
                        );
                        expected.entry(key.clone()).or_default().push((
                            uri.to_string(),
                            site_index,
                            pattern_index,
                        ));
                        file_keys.insert(key);
                    }
                }
            }
            assert_eq!(merged.into_iter().collect::<HashSet<_>>(), file_keys);
        }
        let actual: HashMap<_, Vec<_>> = cache
            .by_instance
            .iter()
            .flat_map(|(type_name, by_name)| {
                by_name.iter().map(move |(name, candidates)| {
                    ((Arc::clone(type_name), Arc::clone(name)), candidates)
                })
            })
            .map(|(key, candidates)| {
                (
                    key,
                    candidates
                        .iter()
                        .map(|candidate| {
                            (
                                candidate.file.to_string(),
                                candidate.site_index,
                                candidate.pattern_index,
                            )
                        })
                        .collect(),
                )
            })
            .collect();
        assert_eq!(actual, expected);
        assert_eq!(cache.candidates_for("effect", "FOO").len(), 6);
        assert_eq!(cache.candidates_for("effect", "ÄBC").len(), 4);
        assert_eq!(cache.candidates_for("effect", "äbc").len(), 4);

        cache.merge_file("caller.txt", sites[..1].to_vec(), &patterns);
        let remaining = cache.candidates_for("effect", "foo");
        assert_eq!(remaining.len(), 4);
        assert_eq!(remaining.last().unwrap().file.as_ref(), "caller.txt");
        assert_eq!(remaining.last().unwrap().site_index, 0);
        assert!(
            cache
                .candidates_for("effect", "plain")
                .iter()
                .all(|candidate| { candidate.file.as_ref() == "other.txt" })
        );
        assert!(
            cache
                .merge_file("caller.txt", Vec::new(), &patterns)
                .is_empty()
        );
        assert_eq!(cache.candidates_for("effect", "foo").len(), 3);
        cache.remove_file("other.txt");
        assert!(cache.by_instance.is_empty());
        assert!(cache.file_keys.is_empty());
        assert!(cache.sites.is_empty());
        assert!(cache.merge_file("no-patterns.txt", sites, &[]).is_empty());
        assert_eq!(cache.sites("no-patterns.txt").len(), keys.len());
        cache.remove_file("no-patterns.txt");
        assert!(cache.file_keys.is_empty());
        assert!(cache.sites.is_empty());
    }

    #[test]
    fn shared_reference_keys_respect_strict_paths_and_filename_filters() {
        let table = StringTable::new();
        let rules = ast_to_ruleset(
            &parse_string(
                r#"types = {
                    type[event] = { path = "game/events" path_strict = yes path_file = main.txt }
                    type[other] = { path = "game/events" path_extension = .gui }
                }
                event = { owner = <country> }
                other = { owner = <state> }"#,
                &table,
            ),
            &table,
        );
        let ast = parse_string("entry = { OWNER = target }", &table);
        let map = build_type_ref_keys(&rules);
        for (path, expected) in [
            (r"DLC\pack/Events\MAIN.txt", Some("country")),
            ("events/main.GUI", Some("state")),
            ("events/nested/main.txt", None),
            ("events/other.txt", None),
        ] {
            let mut refs = Vec::new();
            collect_type_ref_uses(&ast, &table, &map, &rules, path, &mut refs);
            let actual: Vec<&str> = refs.iter().map(|r| r.ref_type.as_ref()).collect();
            assert_eq!(actual, expected.as_slice(), "{path}");
        }
    }

    #[test]
    fn shared_reference_keys_follow_the_enclosing_rule_in_either_alias_order() {
        let table = StringTable::new();
        let schema = r#"
            types = {
                type[event] = { path = "events" name_field = id }
                type[planet] = { path = "planets" }
            }
            event = {
                id = scalar
                metadata = { id = scalar }
                immediate = { alias_name[effect] = alias_match_left[effect] }
            }
        "#;
        let aliases = [
            "alias[effect:country_event] = { id = <event.country> id = <event.country> }",
            "alias[effect:planet_event] = { id = <planet.gas> }",
        ];
        let source = "country_event = {\n\
            id = shared\n\
            metadata = { id = shared }\n\
            immediate = {\n\
                country_event = { id = shared }\n\
                planet_event = { ID = shared }\n\
            }\n\
        }";
        let ast = parse_string(source, &table);
        let cases = [
            (aliases.to_vec(), vec![("event", 5), ("planet", 6)]),
            (
                aliases.into_iter().rev().collect(),
                vec![("event", 5), ("planet", 6)],
            ),
            (vec![aliases[0]], vec![("event", 5)]),
        ];
        for (order, expected) in cases {
            let rules = ast_to_ruleset(
                &parse_string(&format!("{schema} {}", order.join("\n")), &table),
                &table,
            );
            let mut service = InfoService::new();
            service.index_file_with_path("events.txt", &ast, &table, &rules, "events/a.txt");
            for &(kind, line) in &expected {
                let sites = service.reference_index.references(kind, "shared");
                assert_eq!(lines(&sites), [("events.txt", line)], "{kind}: {sites:?}");
            }
            let indexed = service.file_reference_sites("events.txt");
            let open = service.file_reference_sites_for_ast(
                "events.txt",
                &ast,
                &table,
                &rules,
                "events/a.txt",
            );
            for sites in [indexed, open] {
                let mut actual: Vec<_> = sites
                    .iter()
                    .map(|site| {
                        assert_eq!(site.name, "shared");
                        (site.type_name.as_str(), site.site.key.line)
                    })
                    .collect();
                actual.sort_unstable();
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn a_block_under_a_key_no_rule_names_is_read_as_a_scope() {
        let table = StringTable::new();
        let schema = |scope_field: &str| {
            format!(
                r#"
                types = {{ type[event] = {{ path = "events" }} type[trait] = {{ path = "traits" }} }}
                event = {{
                    immediate = {{ alias_name[effect] = alias_match_left[effect] }}
                    metadata = {{ add_trait = <trait> }}
                }}
                alias[effect:add_trait] = <trait>
                alias[effect:add_role] = {{ traits = {{ <trait> }} }}
                {scope_field}
            "#
            )
        };
        let source = "my_event = {\n\
            immediate = {\n\
                my_general = { add_trait = brave }\n\
                my_general = { other_general = { add_role = { traits = { brave } } } }\n\
                add_role = { my_general = { add_trait = not_a_reference } }\n\
            }\n\
            metadata = { my_general = { add_trait = not_a_reference } }\n\
        }";
        let ast = parse_string(source, &table);
        let scope = "alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }";
        for (scope_field, expected) in [(scope, vec![("brave", 3), ("brave", 4)]), ("", vec![])] {
            let rules = ast_to_ruleset(&parse_string(&schema(scope_field), &table), &table);
            let mut refs = Vec::new();
            collect_type_ref_uses(
                &ast,
                &table,
                &build_type_ref_keys(&rules),
                &rules,
                "events/a.txt",
                &mut refs,
            );
            let found: Vec<_> = refs
                .iter()
                .map(|r| (r.name.as_str(), r.value.line))
                .collect();
            assert_eq!(found, expected, "{scope_field:?}");
        }
    }

    #[test]
    fn an_alias_that_is_a_bare_type_is_a_reference_next_to_its_other_overloads() {
        let table = StringTable::new();
        let schema = r#"
            types = { type[idea] = { path = "common/ideas" } type[focus] = { path = "common/national_focus" skip_root_key = focus_tree } }
            focus = { completion_reward = { alias_name[effect] = alias_match_left[effect] } }
            idea = { }
            alias[effect:log] = scalar
            alias[effect:add_ideas] = <idea>
            alias[effect:add_ideas] = { <idea> }
            alias[effect:add_ideas] = value[variable]
            alias[effect:swap_ideas] = { remove_idea = <idea> add_idea = <idea> }
        "#;
        let source = "focus_tree = { focus = { completion_reward = {\n\
            log = x\n\
            add_ideas = my_idea\n\
            swap_ideas = { remove_idea = my_idea add_idea = other }\n\
        } } }";
        let rules = ast_to_ruleset(&parse_string(schema, &table), &table);
        let ast = parse_string(source, &table);
        let lines: Vec<u32> = super::type_ref_locations(
            &ast,
            &table,
            &rules,
            "common/national_focus/a.txt",
            "idea",
            "my_idea",
        )
        .iter()
        .map(|(key, _)| key.line)
        .collect();
        assert_eq!(lines, [3, 4]);
    }

    #[test]
    fn contextual_markers_exclude_direct_references_and_unrelated_branches() {
        let table = StringTable::new();
        let ast = parse_string(
            "root = { metadata = { base = direct id = 4 } immediate = { country_event = { ID = used } } }",
            &table,
        );
        let direct: Arc<str> = Arc::from("event");
        let keys = HashMap::from([
            ("id", TypeRefKind::Contextual),
            ("base", TypeRefKind::Direct(&direct)),
        ]);
        let mut marked = vec![false; ast.arena.leaves.len()];
        assert!(mark_contextual_refs(
            &ast.root_children,
            &ast,
            &table,
            &RuleSet::new(),
            &keys,
            &mut marked
        ));
        let names: HashSet<_> = ast
            .arena
            .leaves
            .iter()
            .zip(&marked)
            .filter(|(_, marked)| **marked)
            .map(|(leaf, _)| table.get_string(leaf.key.normal).expect("interned key"))
            .collect();
        assert_eq!(
            names,
            HashSet::from(["root", "immediate", "country_event", "ID"].map(String::from))
        );
        marked.fill(false);
        assert!(!mark_contextual_refs(
            &ast.root_children,
            &ast,
            &table,
            &RuleSet::new(),
            &HashMap::new(),
            &mut marked
        ));
        assert!(marked.iter().all(|marked| !marked));
    }

    #[test]
    fn contextual_batch_walk_matches_point_resolution_across_entity_layouts() {
        let cases = [
            (
                "siblings",
                "",
                "events/a.txt",
                r#"obj = {
                id = definition
                metadata = { id = not_a_reference }
                immediate = {
                    country_event = { id = first planet = second }
                    planet_event = { ID = third }
                    country_event = { id = "quoted name" }
                    unknown = { country_event = { id = not_a_reference } }
                }
            }"#,
                4,
            ),
            (
                "recursive alias",
                "",
                "events/a.txt",
                "obj = { immediate = { if = { country_event = { id = one } if = { planet_event = { id = two } } } } }",
                2,
            ),
            (
                "nested subtype rules",
                "",
                "events/a.txt",
                "obj = { immediate = { nested = { id = one } } }",
                1,
            ),
            (
                "wrapper",
                "skip_root_key = wrapper",
                "events/a.txt",
                "wrapper = { one = { immediate = { country_event = { id = first } } } two = { immediate = { planet_event = { id = second } } } }",
                2,
            ),
            (
                "nested wrapper",
                "skip_root_key = { groups any }",
                "events/a.txt",
                "groups = { tier = { one = { immediate = { country_event = { id = first } } } } }",
                1,
            ),
            (
                "per file",
                "type_per_file = yes",
                "events/a.txt",
                "id = definition\nimmediate = { country_event = { id = first planet = second } }",
                2,
            ),
            (
                "active subtypes",
                "subtype[country] = { kind = country } subtype[planet] = { kind = planet }",
                "events/a.txt",
                "one = { kind = country typed = { send = { id = first } } } two = { kind = planet typed = { send = { id = second } } }",
                2,
            ),
            (
                "empty first block",
                "",
                "events/a.txt",
                "obj = { metadata = {} immediate = { country_event = { id = first } } }",
                1,
            ),
            (
                "outside path",
                "",
                "unmatched/a.txt",
                "obj = { immediate = { country_event = { id = ignored } } }",
                0,
            ),
            ("empty", "", "events/a.txt", "", 0),
            (
                "lists",
                "",
                "events/a.txt",
                r#"obj = {
                metadata = { add_ideas = { not_a_reference } }
                immediate = {
                    add_ideas = first
                    add_ideas = { second "third" 4 }
                    if = { add_all = { fifth } unknown = { not_a_reference } }
                }
            }"#,
                4,
            ),
            (
                "keys the rules leave open",
                "",
                "events/a.txt",
                r#"obj = {
                metadata = { parts = { front = not_a_reference } }
                immediate = {
                    create = { parts = { front = first rear = second no_slot = not_a_reference } }
                    parts = { front = not_a_reference }
                    random_events = { 100 = third 50 = 0 id = not_a_reference }
                }
            }"#,
                3,
            ),
        ];
        for (case, options, path, source, count) in cases {
            let table = StringTable::new();
            let schema = format!(
                r#"
                types = {{
                    type[event] = {{ path = "events" name_field = id {options} }}
                    type[idea] = {{ path = "ideas" }}
                    type[planet] = {{ path = "planets" }}
                }}
                event = {{
                    id = scalar
                    kind = scalar
                    metadata = {{ id = scalar }}
                    immediate = {{ alias_name[effect] = alias_match_left[effect] }}
                    subtype[country] = {{ typed = {{ alias_name[country_effect] = alias_match_left[country_effect] }} }}
                    subtype[planet] = {{ typed = {{ alias_name[planet_effect] = alias_match_left[planet_effect] }} }}
                }}
                alias[effect:country_event] = {{ id = <event.country> id = <event.country> planet = <planet.gas> }}
                alias[effect:planet_event] = {{ id = <planet.gas> }}
                alias[effect:if] = {{ alias_name[effect] = alias_match_left[effect] }}
                alias[effect:nested] = {{ subtype[a] = {{ subtype[b] = {{ id = <planet.gas> }} }} }}
                alias[effect:add_ideas] = <idea>
                alias[effect:add_ideas] = {{ <idea> }}
                alias[effect:add_all] = {{ subtype[a] = {{ <idea> }} }}
                alias[effect:create] = {{ parts = {{ enum[slot] = <planet.gas> }} }}
                alias[effect:random_events] = {{ int = <event.country> }}
                enums = {{ enum[slot] = {{ front rear }} }}
                alias[country_effect:send] = {{ id = <event.country> }}
                alias[planet_effect:send] = {{ id = <planet.gas> }}
            "#
            );
            let rules = ast_to_ruleset(&parse_string(&schema, &table), &table);
            let ast = parse_string(source, &table);
            let prepared = Prepared {
                ruleset: &rules,
                table: &table,
                game: None,
                type_index: None,
                modifier_keys: None,
                loc_index: None,
                extra_loc_keys: None,
                inline_scripts: None,
                registry: None,
                scope_checks: false,
                var_checks: false,
            };
            let resolver = FilePositionResolver::new(path, &prepared);
            let location = |site: SourceLocation| (site.line, site.col, site.end);
            let mut expected = Vec::new();
            let mut children: Vec<_> = ast.root_children.iter().rev().collect();
            while let Some(child) = children.pop() {
                let (value, pos, value_pos) = match child {
                    Child::Leaf(idx) => {
                        let leaf = &ast.arena.leaves[*idx as usize];
                        (&leaf.value, &leaf.pos, &leaf.value_pos)
                    }
                    Child::LeafValue(idx) => {
                        let entry = &ast.arena.leaf_values[*idx as usize];
                        (&entry.value, &entry.pos, &entry.pos)
                    }
                    _ => continue,
                };
                if let Value::Clause(nested) = value {
                    children.extend(nested.iter().rev());
                }
                let (Value::String(token) | Value::QString(token)) = value else {
                    continue;
                };
                let raw = table.get_string(token.normal).expect("interned value");
                let name = cwtools_parser::unquote(&raw);
                if name.is_empty() {
                    continue;
                }
                let Some(context) = resolver.rules_at_pos(
                    &ast,
                    &prepared,
                    value_pos.start.line,
                    value_pos.start.col,
                    false,
                ) else {
                    continue;
                };
                let mut kinds = HashSet::new();
                for (rule, _) in context.value_rules {
                    if let RuleType::LeafRule { right, .. } | RuleType::LeafValueRule { right } =
                        rule
                        && let NewField::TypeField(TypeType::Simple(kind)) = right
                        && kinds.insert(kind.clone())
                    {
                        expected.push((
                            base_type_name(&kind).to_string(),
                            name.to_string(),
                            location(SourceLocation {
                                line: pos.start.line,
                                col: pos.start.col,
                                end: (pos.end.line, pos.end.col),
                            }),
                            location(value_location(
                                value_pos,
                                usize::from(name.len() != raw.len()),
                            )),
                        ));
                    }
                }
            }
            assert_eq!(expected.len(), count, "point resolver: {case}");
            let mut actual = Vec::new();
            collect_type_ref_uses(
                &ast,
                &table,
                &build_type_ref_keys(&rules),
                &rules,
                path,
                &mut actual,
            );
            let actual: Vec<_> = actual
                .into_iter()
                .map(|site| {
                    (
                        site.ref_type.to_string(),
                        site.name,
                        location(site.key),
                        location(site.value),
                    )
                })
                .collect();
            assert_eq!(actual, expected, "{case}");
        }
    }

    const RULES: &str = r#"
types = {
    type[scripted_effect] = { path = "game/common/scripted_effects" }
    type[decision] = { path = "game/common/decisions" }
}
decision = {
    complete_effect = { alias_name[effect] = alias_match_left[effect] }
}
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
alias[effect:<scripted_effect>] = yes
alias[effect:log] = scalar
"#;

    fn indexed(files: &[(&str, &str, &str)]) -> InfoService {
        let table = StringTable::new();
        let rules = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let mut svc = InfoService::new();
        for &(uri, logical_path, source) in files {
            svc.index_file_with_path(
                uri,
                &parse_string(source, &table),
                &table,
                &rules,
                logical_path,
            );
        }
        svc.rebuild_alias_key_index(&rules);
        svc
    }

    #[test]
    fn scripted_effect_call_is_a_use_and_definition_is_not() {
        let svc = indexed(&[
            (
                "e.txt",
                "common/scripted_effects/e.txt",
                "my_se = { log = hi }\n",
            ),
            (
                "d.txt",
                "common/decisions/d.txt",
                "my_dec = {\n    complete_effect = {\n        my_se = yes\n    }\n}\n",
            ),
        ]);
        let sites = svc.alias_key_index.references("scripted_effect", "my_se");
        assert_eq!(sites.len(), 1, "{sites:?}");
        assert_eq!(sites[0].file.as_ref(), "d.txt");
        assert_eq!((sites[0].key.line, sites[0].key.col), (3, 8));
        assert_eq!(
            (sites[0].value.line, sites[0].value.col),
            (sites[0].key.line, sites[0].key.col)
        );
    }

    #[test]
    fn alias_refresh_cost_tracks_changed_names_not_all_pattern_instances() {
        let table = StringTable::new();
        let rules = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let mut service = InfoService::new();

        // A large patterned type index reproduces the old per-edit fingerprint
        // scan. The measured count below is exact candidate-site work, not time.
        let instances: Vec<_> = (0..100_000)
            .map(|idx| TypeInstance {
                name: format!("effect_{idx}"),
                location: SourceLocation {
                    line: idx,
                    col: 0,
                    end: (idx, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            })
            .collect();
        Arc::make_mut(&mut service.type_index).merge(
            "definitions.txt",
            HashMap::from([("scripted_effect".to_string(), instances.clone())]),
        );
        service.type_index.take_instance_name_changes();

        let caller = "my_se = yes\n";
        service.index_file_with_path(
            "caller.txt",
            &parse_string(caller, &table),
            &table,
            &rules,
            "common/decisions/caller.txt",
        );
        service.rebuild_alias_key_index(&rules);

        // The no-change path must not use Arc::make_mut on the large index.
        let held_snapshot = Arc::clone(&service.type_index);
        assert_eq!(service.refresh_alias_key_names(&rules), None);
        assert!(Arc::ptr_eq(&held_snapshot, &service.type_index));

        // Replacing the 100k-name file with the same exports coalesces its
        // removal/addition within one atomic file operation. No alias sites
        // need reclassification.
        let type_index = Arc::make_mut(&mut service.type_index);
        type_index.begin_file_replacement("definitions.txt");
        type_index.remove_file("definitions.txt");
        type_index.merge(
            "definitions.txt",
            HashMap::from([("scripted_effect".to_string(), instances)]),
        );
        type_index.finish_file_replacement("definitions.txt");
        assert!(type_index.take_instance_name_changes().is_empty());
        assert_eq!(service.refresh_alias_key_names(&rules), None);
        assert!(
            service
                .alias_key_index
                .references("scripted_effect", "my_se")
                .is_empty()
        );

        // Adding and removing one matching export visits only the one site
        // whose candidate key carries that name.
        Arc::make_mut(&mut service.type_index).merge(
            "new_definition.txt",
            HashMap::from([(
                "scripted_effect".to_string(),
                vec![TypeInstance {
                    name: "my_se".to_string(),
                    location: SourceLocation {
                        line: 0,
                        col: 0,
                        end: (0, 0),
                    },
                    primary_loc_key: None,
                    required_loc_keys: Vec::new(),
                }],
            )]),
        );
        assert_eq!(service.refresh_alias_key_names(&rules), Some(1));
        assert_eq!(
            lines(
                &service
                    .alias_key_index
                    .references("scripted_effect", "my_se")
            ),
            [("caller.txt", 1)]
        );

        Arc::make_mut(&mut service.type_index).remove_file("new_definition.txt");
        assert_eq!(service.refresh_alias_key_names(&rules), Some(1));
        assert!(
            service
                .alias_key_index
                .references("scripted_effect", "my_se")
                .is_empty()
        );
    }

    #[test]
    fn alias_refresh_keeps_reclassification_dirty_across_absent_reindex() {
        let table = StringTable::new();
        let rules = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let mut service = indexed(&[(
            "effects.txt",
            "common/scripted_effects/effects.txt",
            "my_se = { log = hi }\n",
        )]);

        // The export disappears, then a caller is indexed while it is absent.
        // It cannot yet be classified as a reference.
        service.clear_file("effects.txt");
        service.index_file_with_path(
            "caller.txt",
            &parse_string("my_se = yes\n", &table),
            &table,
            &rules,
            "common/decisions/caller.txt",
        );
        assert!(
            service
                .alias_key_index
                .references("scripted_effect", "my_se")
                .is_empty()
        );

        // Restoring the export cancels the net remove/add transition, but the
        // candidate classified during the absent interval remains dirty.
        service.index_file_with_path(
            "effects.txt",
            &parse_string("my_se = { log = hi }\n", &table),
            &table,
            &rules,
            "common/scripted_effects/effects.txt",
        );
        assert_eq!(service.refresh_alias_key_names(&rules), Some(2));
        assert_eq!(
            lines(
                &service
                    .alias_key_index
                    .references("scripted_effect", "my_se")
            ),
            [("caller.txt", 1)]
        );

        let incrementally_indexed_sites = service
            .alias_key_index
            .references("scripted_effect", "my_se");
        let incrementally_classified = lines(&incrementally_indexed_sites);
        service.rebuild_alias_key_index(&rules);
        let rebuilt_sites = service
            .alias_key_index
            .references("scripted_effect", "my_se");
        assert_eq!(incrementally_classified, lines(&rebuilt_sites));
    }

    #[test]
    fn bounded_references_cap_storage_and_exclude_open_files() {
        let mut files = vec![(
            "e.txt",
            "common/scripted_effects/e.txt",
            "my_se = { log = hi }\n",
        )];
        const CALLER_URIS: [&str; 12] = [
            "d0.txt", "d1.txt", "d2.txt", "d3.txt", "d4.txt", "d5.txt", "d6.txt", "d7.txt",
            "d8.txt", "d9.txt", "d10.txt", "d11.txt",
        ];
        let callers: Vec<String> = (0..CALLER_URIS.len())
            .map(|idx| format!("my_dec_{idx} = {{ complete_effect = {{ my_se = yes }} }}\n"))
            .collect();
        for (uri, source) in CALLER_URIS.iter().zip(&callers) {
            files.push((uri, "common/decisions/d.txt", source));
        }
        let svc = indexed(&files);
        let excluded = HashSet::from(["d0.txt".to_string()]);
        let (sites, total) =
            svc.alias_key_index
                .references_ci_bounded("scripted_effect", "MY_SE", 3, &excluded);

        assert_eq!(sites.len(), 3);
        assert_eq!(total, 11);
        assert!(sites.iter().all(|site| site.file.as_ref() != "d0.txt"));
        assert_eq!(
            svc.alias_key_index
                .references_ci("scripted_effect", "MY_SE")
                .len(),
            12
        );
    }

    #[test]
    fn nested_scripted_effect_call_counts() {
        let svc = indexed(&[(
            "e.txt",
            "common/scripted_effects/e.txt",
            "my_se = { log = hi }\nmy_caller = { my_se = yes }\n",
        )]);
        let sites = svc.alias_key_index.references("scripted_effect", "my_se");
        assert_eq!(sites.len(), 1, "{sites:?}");
        assert_eq!(sites[0].file.as_ref(), "e.txt");
        assert_eq!((sites[0].key.line, sites[0].key.col), (2, 14));
    }

    #[test]
    fn rebuild_picks_up_a_caller_indexed_before_the_definition() {
        let table = StringTable::new();
        let rules = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let mut svc = InfoService::new();
        svc.index_file_with_path(
            "d.txt",
            &parse_string(
                "my_dec = {\n    complete_effect = {\n        my_se = yes\n    }\n}\n",
                &table,
            ),
            &table,
            &rules,
            "common/decisions/d.txt",
        );
        assert!(
            svc.alias_key_index
                .references("scripted_effect", "my_se")
                .is_empty(),
            "caller indexed first cannot classify until the definition exists"
        );
        svc.index_file_with_path(
            "e.txt",
            &parse_string("my_se = { log = hi }\n", &table),
            &table,
            &rules,
            "common/scripted_effects/e.txt",
        );
        svc.rebuild_alias_key_index(&rules);
        assert_eq!(
            svc.alias_key_index
                .references("scripted_effect", "my_se")
                .len(),
            1
        );
    }

    #[test]
    fn schema_effect_keys_are_not_alias_key_uses() {
        let svc = indexed(&[(
            "e.txt",
            "common/scripted_effects/e.txt",
            "my_se = { log = hi }\n",
        )]);
        assert!(
            svc.alias_key_index
                .references("scripted_effect", "log")
                .is_empty()
        );
        assert!(
            svc.alias_key_index
                .references("scripted_effect", "my_se")
                .is_empty()
        );
    }

    type RefShape = (String, String, u32);

    fn shape(refs: &[CollectedRef]) -> Vec<RefShape> {
        refs.iter()
            .map(|found| {
                (
                    found.ref_type.to_string(),
                    found.name.clone(),
                    found.key.line,
                )
            })
            .collect()
    }

    fn expected(refs: &[(&str, &str, u32)]) -> Vec<RefShape> {
        refs.iter()
            .map(|&(ref_type, name, line)| (ref_type.to_string(), name.to_string(), line))
            .collect()
    }

    /// Overlapping and duplicated patterns: two share an affix, one of them
    /// under another type, and the empty-affix pattern appears twice.
    fn alias_patterns() -> Vec<TypePatternAlias> {
        [
            ("", "", "effect"),
            ("pre_", "_post", "effect"),
            ("pre_", "_post", "other"),
            ("", "", "effect"),
        ]
        .into_iter()
        .map(|(prefix, suffix, type_name)| TypePatternAlias {
            prefix: prefix.to_string(),
            suffix: suffix.to_string(),
            type_name: Arc::from(type_name),
        })
        .collect()
    }

    /// Nine sites on lines 1 to 9: one spelling in three cases, a duplicate
    /// key, an empty middle, a non-ASCII pair and an empty key.
    fn alias_sites() -> Vec<AliasKeySite> {
        [
            "pre_FOO_post",
            "plain",
            "pre_foo_post",
            "pre_FOO_post",
            "Pre_FOO_post",
            "pre__post",
            "ÄBC",
            "äbc",
            "",
        ]
        .into_iter()
        .zip(1..)
        .map(|(key, line)| AliasKeySite {
            key: key.to_string(),
            location: SourceLocation {
                line,
                col: 0,
                end: (line, 0),
            },
        })
        .collect()
    }

    fn instance(name: &str, line: u32) -> TypeInstance {
        TypeInstance {
            name: name.to_string(),
            location: SourceLocation {
                line,
                col: 0,
                end: (line, 0),
            },
            primary_loc_key: None,
            required_loc_keys: Vec::new(),
        }
    }

    /// `defs.txt` defines names the sites reference. `caller.txt`, the file the
    /// sites belong to, defines two names on the lines of its own sites 4 and
    /// 5, which are definitions and not references.
    fn alias_type_index() -> TypeIndex {
        let mut type_index = TypeIndex::new();
        type_index.merge(
            "defs.txt",
            HashMap::from([
                (
                    "effect".to_string(),
                    vec![instance("plain", 1), instance("ÄBC", 2)],
                ),
                ("other".to_string(), vec![instance("foo", 1)]),
            ]),
        );
        type_index.merge(
            "caller.txt",
            HashMap::from([(
                "effect".to_string(),
                vec![instance("FOO", 4), instance("pre_foo_post", 5)],
            )]),
        );
        type_index
    }

    fn assert_prepared_equals_full_scan(
        prepared: &FileAliasSites,
        sites: &[AliasKeySite],
        patterns: &[TypePatternAlias],
        type_index: &TypeIndex,
    ) -> Vec<RefShape> {
        let full_scan = classify_alias_key_sites(sites, "caller.txt", patterns, type_index);
        let from_prepared = prepared.classify(patterns, type_index);
        assert_eq!(shape(&from_prepared), shape(&full_scan));
        shape(&from_prepared)
    }

    #[test]
    fn prepared_classification_equals_the_full_scan_as_names_come_and_go() {
        let patterns = alias_patterns();
        let sites = alias_sites();
        let prepared = FileAliasSites::new("caller.txt", sites.clone(), &patterns);
        let mut type_index = alias_type_index();

        // Site order, then pattern order; each spelling kept; the definitions
        // on lines 4 and 5 left out; `äbc` is not `ÄBC`.
        assert_eq!(
            assert_prepared_equals_full_scan(&prepared, &sites, &patterns, &type_index),
            expected(&[
                ("effect", "pre_FOO_post", 1),
                ("effect", "FOO", 1),
                ("other", "FOO", 1),
                ("effect", "pre_FOO_post", 1),
                ("effect", "plain", 2),
                ("effect", "plain", 2),
                ("effect", "pre_foo_post", 3),
                ("effect", "foo", 3),
                ("other", "foo", 3),
                ("effect", "pre_foo_post", 3),
                ("effect", "pre_FOO_post", 4),
                ("other", "FOO", 4),
                ("effect", "pre_FOO_post", 4),
                ("effect", "ÄBC", 7),
                ("effect", "ÄBC", 7),
            ])
        );

        // The prepared matches hold no membership, so names leaving the index
        // are seen without preparing again.
        type_index.remove_file("defs.txt");
        let after_removal =
            assert_prepared_equals_full_scan(&prepared, &sites, &patterns, &type_index);
        assert_eq!(after_removal.len(), 8);
        assert!(after_removal.iter().all(|(_, name, _)| name != "plain"));

        // And a name entering it.
        type_index.merge(
            "late.txt",
            HashMap::from([("effect".to_string(), vec![instance("äbc", 8)])]),
        );
        let after_addition =
            assert_prepared_equals_full_scan(&prepared, &sites, &patterns, &type_index);
        assert_eq!(after_addition.len(), 10);
        assert_eq!(
            after_addition.last(),
            Some(&("effect".to_string(), "äbc".to_string(), 8))
        );
    }

    #[test]
    fn empty_pattern_list_prepares_and_classifies_nothing() {
        let sites = alias_sites();
        let prepared = FileAliasSites::new("caller.txt", sites, &[]);
        assert!(prepared.classify(&[], &alias_type_index()).is_empty());
    }

    #[test]
    fn prepared_classification_compares_only_candidates_under_present_names() {
        let patterns = alias_patterns();
        let sites = alias_sites();
        let prepared = FileAliasSites::new("caller.txt", sites.clone(), &patterns);
        let type_index = alias_type_index();

        STRIP_AFFIX_CALLS.set(0);
        classify_alias_key_sites(&sites, "caller.txt", &patterns, &type_index);
        assert_eq!(STRIP_AFFIX_CALLS.get(), sites.len() * patterns.len());

        // 22 of the 36 pairs match a pattern and 18 of those name an instance
        // the index holds. The other 4 matches and the 14 non-matches cost nothing.
        STRIP_AFFIX_CALLS.set(0);
        prepared.classify(&patterns, &type_index);
        assert_eq!(STRIP_AFFIX_CALLS.get(), 18);
    }

    #[test]
    fn cache_wide_classification_equals_each_files_full_scan() {
        let patterns = alias_patterns();
        let sites = alias_sites();
        let type_index = alias_type_index();
        let quiet = vec![AliasKeySite {
            key: "nothing".to_string(),
            location: SourceLocation {
                line: 1,
                col: 0,
                end: (1, 0),
            },
        }];
        let mut cache = AliasKeyCache::default();
        cache.merge_file("caller.txt", sites.clone(), &patterns);
        cache.merge_file("other.txt", sites.clone(), &patterns);
        cache.merge_file("quiet.txt", quiet, &patterns);

        STRIP_AFFIX_CALLS.set(0);
        let swept: HashMap<String, Vec<RefShape>> = cache
            .classify_all(&patterns, &type_index)
            .map(|(file, refs)| (file.to_string(), shape(&refs)))
            .collect();
        let sweep_calls = STRIP_AFFIX_CALLS.get();

        STRIP_AFFIX_CALLS.set(0);
        for uri in ["caller.txt", "other.txt", "quiet.txt"] {
            let full_scan = classify_alias_key_sites(cache.sites(uri), uri, &patterns, &type_index);
            assert_eq!(
                swept.get(uri).cloned().unwrap_or_default(),
                shape(&full_scan),
                "{uri}"
            );
        }
        // `other.txt` defines nothing, so none of its 18 candidates is excluded.
        assert_eq!(swept["caller.txt"].len(), 15);
        assert_eq!(swept["other.txt"].len(), 18);
        assert!(!swept.contains_key("quiet.txt"));
        assert_eq!(sweep_calls, 18 + 18);
        assert_eq!(STRIP_AFFIX_CALLS.get(), (9 + 9 + 1) * patterns.len());
    }

    #[test]
    fn merge_and_rebuild_classify_from_matches_not_a_second_scan() {
        let table = StringTable::new();
        let rules = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let mut svc = InfoService::new();
        svc.index_file_with_path(
            "e.txt",
            &parse_string("my_se = { log = hi }\n", &table),
            &table,
            &rules,
            "common/scripted_effects/e.txt",
        );
        assert_eq!(svc.file_collector(&rules).type_patterns.len(), 1);

        // 51 distinct keys over 52 sites, and the one pattern takes any key.
        let source: String = (0..50)
            .map(|n| format!("other_{n} = yes\n"))
            .chain(["my_se = yes\n".repeat(2)])
            .collect();
        STRIP_AFFIX_CALLS.set(0);
        svc.index_file_with_path(
            "caller.txt",
            &parse_string(&source, &table),
            &table,
            &rules,
            "common/decisions/caller.txt",
        );
        // Grouping the sites compares each distinct key once. Classifying then
        // compares only the two sites naming `my_se`; scanning again compared
        // all 52.
        assert_eq!(STRIP_AFFIX_CALLS.get(), 51 + 2);
        let merged = svc.alias_key_index.references("scripted_effect", "my_se");
        assert_eq!(lines(&merged), [("caller.txt", 51), ("caller.txt", 52)]);

        // The rebuild meets the same two plus the definition it then excludes.
        STRIP_AFFIX_CALLS.set(0);
        svc.rebuild_alias_key_index(&rules);
        assert_eq!(STRIP_AFFIX_CALLS.get(), 3);
        let rebuilt = svc.alias_key_index.references("scripted_effect", "my_se");
        assert_eq!(lines(&rebuilt), lines(&merged));
    }

    #[test]
    fn a_ruleset_reload_cannot_pair_matches_with_another_pattern_list() {
        let table = StringTable::new();
        let old_rules = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let reloaded = RULES.replace("alias[effect:<scripted", "alias[effect:do_<scripted");
        let new_rules = ast_to_ruleset(&parse_string(&reloaded, &table), &table);
        let definition = parse_string("my_se = { log = hi }\n", &table);
        let bare_call = parse_string("my_se = yes\n", &table);
        let prefixed_call = parse_string("do_my_se = yes\n", &table);

        // Collected under the old patterns, which take any key, and merged
        // after the reload.
        let mut svc = InfoService::new();
        let stale = svc.file_collector(&old_rules).collect(
            "stale.txt",
            &bare_call,
            &table,
            &old_rules,
            "common/decisions/stale.txt",
            CollectedTypeInstances {
                instances: collect_type_instances(
                    &old_rules,
                    &bare_call,
                    "common/decisions/stale.txt",
                    &table,
                ),
                ..CollectedTypeInstances::default()
            },
        );
        svc.update_ruleset_data(HashSet::new());
        for (uri, ast, logical_path) in [
            ("e.txt", &definition, "common/scripted_effects/e.txt"),
            ("bare.txt", &bare_call, "common/decisions/bare.txt"),
            ("caller.txt", &prefixed_call, "common/decisions/caller.txt"),
        ] {
            svc.index_file_with_path(uri, ast, &table, &new_rules, logical_path);
        }
        assert!(!svc.merge_collected_file(stale, false));

        let merged = svc.alias_key_index.references("scripted_effect", "my_se");
        assert_eq!(lines(&merged), [("caller.txt", 1)]);
        svc.rebuild_alias_key_index(&new_rules);
        let rebuilt = svc.alias_key_index.references("scripted_effect", "my_se");
        assert_eq!(lines(&rebuilt), [("caller.txt", 1)]);
    }
}
