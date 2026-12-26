//! What the editor knows about the mod's symbols: definitions, uses, variables and event targets.
//! [`FileCollector`] reads one file without touching shared state, [`InfoService`] merges the result.

// stripped to WHY-only — see git history for full docs
use cwtools_parser::ast::{Arena, Child, ParsedFile, Value};
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::StringTable;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

pub use cwtools_index::vanilla_cache;
pub use cwtools_index::*;

mod position;
mod references;

pub use position::{PositionElement, ReferenceHint, element_at_position, position_is_on_key};
use references::{
    AliasKeyCache, CollectedRef, FileAliasSites, TypeRefRule, build_schema_keys,
    build_type_ref_keys, candidate_ref, classify_alias_key_sites, collect_alias_key_candidates,
    collect_type_ref_uses,
};
pub use references::{
    IndexedUseSite, ReferenceIndex, TypePatternAlias, UseSite, build_type_patterns,
    key_matches_type_pattern, type_ref_key_locations, value_location,
};

/// Entry points for this crate's `benches/`, which link it as an external crate
/// and so see only `pub` items. Not an API for anyone else, which is why it is
/// `doc(hidden)`. `merge` costs tens of nanoseconds per site, so the bench
/// drives the index directly rather than through `index_file_with_path`, where
/// parsing and the rest of indexing would hide it (#866).
#[doc(hidden)]
pub mod bench_support {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use cwtools_parser::ast::ParsedFile;
    use cwtools_rules::rules_types::RuleSet;
    use cwtools_string_table::string_table::StringTable;

    use crate::references::{
        AliasKeyCache, CollectedRef, TypeRefRule, build_schema_keys, build_type_ref_keys,
        classify_alias_key_sites, collect_alias_key_candidates, collect_type_ref_uses,
    };
    use crate::{ReferenceIndex, SourceLocation, TypeIndex, TypePatternAlias, build_type_patterns};

    /// One file's references to a single type, ready for [`merge`].
    #[derive(Clone)]
    pub struct Refs(Vec<CollectedRef>);

    impl Refs {
        pub fn new(ref_type: &str, names: impl IntoIterator<Item = String>) -> Self {
            let ref_type: Arc<str> = Arc::from(ref_type);
            let at = SourceLocation {
                line: 1,
                col: 0,
                end: (1, 0),
            };
            Self(
                names
                    .into_iter()
                    .map(|name| CollectedRef {
                        ref_type: Arc::clone(&ref_type),
                        name,
                        key: at,
                        value: at,
                    })
                    .collect(),
            )
        }
    }

    pub struct FileCollectors {
        type_refs: HashMap<String, Vec<TypeRefRule>>,
        schema_keys: HashSet<String>,
        patterns: Vec<TypePatternAlias>,
        alias_cache: AliasKeyCache,
    }

    impl FileCollectors {
        pub fn new(ruleset: &RuleSet) -> Self {
            Self {
                type_refs: build_type_ref_keys(ruleset),
                schema_keys: build_schema_keys(ruleset),
                patterns: build_type_patterns(ruleset),
                alias_cache: AliasKeyCache::default(),
            }
        }

        pub fn type_refs(
            &self,
            ast: &ParsedFile,
            table: &StringTable,
            ruleset: &RuleSet,
            logical_path: &str,
        ) -> Refs {
            let mut refs = Vec::new();
            collect_type_ref_uses(
                ast,
                table,
                &self.type_refs,
                ruleset,
                logical_path,
                &mut refs,
            );
            Refs(refs)
        }

        pub fn replace_alias_candidates(
            &mut self,
            uri: &str,
            ast: &ParsedFile,
            table: &StringTable,
        ) -> usize {
            let mut candidates = Vec::new();
            collect_alias_key_candidates(
                &ast.root_children,
                &ast.arena,
                table,
                &self.schema_keys,
                &mut candidates,
            );
            self.alias_cache
                .merge_file(uri, candidates, &self.patterns)
                .len()
        }

        pub fn alias_refs(&self, uri: &str, type_index: &TypeIndex) -> Refs {
            Refs(classify_alias_key_sites(
                self.alias_cache.sites(uri),
                uri,
                &self.patterns,
                type_index,
            ))
        }

        pub fn alias_summary(&self, uri: &str) -> String {
            let sites = self.alias_cache.sites(uri);
            let keys: HashSet<_> = sites.iter().map(|site| site.key.as_str()).collect();
            let mut pairs = 0;
            let mut distinct = HashSet::new();
            for site in sites {
                for pattern in &self.patterns {
                    if let Some(middle) =
                        crate::references::strip_affix(&site.key, &pattern.prefix, &pattern.suffix)
                    {
                        pairs += 1;
                        distinct.insert((&*pattern.type_name, middle.to_ascii_lowercase()));
                    }
                }
            }
            format!(
                "{} sites, {} distinct keys, {} patterns, {pairs} matched pairs, {} distinct pairs",
                sites.len(),
                keys.len(),
                self.patterns.len(),
                distinct.len(),
            )
        }
    }

    pub fn merge(index: &mut ReferenceIndex, file_uri: &str, refs: Refs) {
        index.merge(file_uri, refs.0);
    }

    pub fn remove_file(index: &mut ReferenceIndex, file_uri: &str) {
        index.remove_file(file_uri);
    }
}

#[derive(Debug, Clone, Default)]
pub struct FileInfo {
    pub type_definitions: HashMap<String, Vec<SourceLocation>>,
    pub type_references: HashMap<String, Vec<SourceLocation>>,
    pub defined_variables_ns: HashMap<String, Vec<DefinedVariable>>,
    pub defined_variables: HashMap<String, SourceLocation>,
    pub saved_event_targets_detailed: Vec<SavedEventTarget>,
    pub saved_event_targets: HashSet<String>,
    pub inline_scripts: HashMap<String, SourceLocation>,
    pub export_instances_hash: u64,
    pub export_loc_registry_hash: u64,
    pub export_instance_names: HashSet<String>,
}

/// Whether a namespace of `defined_variables_ns` holds variables or `@` constants. The others hold
/// the rest of the names a file defines for a `value[...]` rule, such as MIO trait tokens.
fn is_variable_namespace(namespace: &str) -> bool {
    matches!(namespace, "variable" | "@")
}

/// One definition of a variable, as `find_variable_definitions` answers it:
/// the file and where in it. The value stays in that file's
/// `defined_variables_ns`, so it is stored once; `variable_values` reads it
/// back through the file record.
#[derive(Debug, Clone)]
struct VariableDef {
    uri: Arc<str>,
    location: SourceLocation,
}

pub struct InfoService {
    pub files: HashMap<String, FileInfo>,
    pub all_type_defs: HashMap<String, Vec<(String, SourceLocation)>>,
    pub type_index: Arc<TypeIndex>,
    pub event_target_counts: HashMap<String, usize>,
    pub variable_counts: HashMap<String, usize>,
    /// Lower-cased variable name → every definition in the workspace, so a
    /// hover or goto on a variable is one lookup rather than a scan of every
    /// file's `defined_variables_ns` (#872). Maintained next to
    /// `variable_counts` in `index_file_with_precomputed_instances` and
    /// `clear_file`.
    variable_defs: HashMap<String, Vec<VariableDef>>,
    pub inline_script_counts: HashMap<String, usize>,
    var_effects: Arc<HashSet<String>>,
    pub reference_index: ReferenceIndex,
    pub alias_key_index: ReferenceIndex,
    alias_key_cache: AliasKeyCache,
    collector: OnceLock<Arc<FileCollector>>,
}

/// The per-ruleset data that turns a parsed file into a [`CollectedFile`].
/// Build it with [`InfoService::file_collector`]; it reads nothing from the
/// service, so a parallel scan can share one across threads and leave only
/// [`InfoService::merge_collected_file`] to run under the service's lock.
pub struct FileCollector {
    var_effects: Arc<HashSet<String>>,
    type_ref_keys: HashMap<String, Vec<TypeRefRule>>,
    schema_keys: HashSet<String>,
    type_patterns: Vec<TypePatternAlias>,
}

/// One file's contribution to the index, ready to merge. Opaque on purpose:
/// the merge is the only reader.
pub struct CollectedFile {
    collector: Arc<FileCollector>,
    uri: String,
    info: FileInfo,
    symbols: FileSymbols,
    type_refs: Vec<CollectedRef>,
    alias_sites: FileAliasSites,
}

impl FileCollector {
    fn new(ruleset: &RuleSet, var_effects: Arc<HashSet<String>>) -> Self {
        Self {
            var_effects,
            type_ref_keys: build_type_ref_keys(ruleset),
            schema_keys: build_schema_keys(ruleset),
            type_patterns: build_type_patterns(ruleset),
        }
    }

    /// Walk `ast` once for everything the index keeps from a file. `types` are
    /// the file's type instances, supplied by the caller so indexing shares
    /// its subtype collection with validation.
    pub fn collect(
        self: &Arc<Self>,
        uri: &str,
        ast: &ParsedFile,
        table: &StringTable,
        ruleset: &RuleSet,
        logical_path: &str,
        types: CollectedTypeInstances,
    ) -> CollectedFile {
        let mut info = FileInfo::default();

        let type_names = ruleset.type_by_name();
        for child in &ast.root_children {
            InfoService::index_child_heuristic(child, &ast.arena, table, type_names, &mut info);
        }

        let mut symbols = FileSymbols::collect(
            ruleset,
            ast,
            logical_path,
            table,
            Some(self.var_effects.as_ref()),
            types,
        );
        for name in &symbols.scripted_locs {
            info.export_loc_registry_hash = info
                .export_loc_registry_hash
                .wrapping_add(mix_export_symbol(&["l", &name.to_ascii_lowercase()]));
        }
        for name in &symbols.scripted_guis {
            info.export_loc_registry_hash = info
                .export_loc_registry_hash
                .wrapping_add(mix_export_symbol(&["g", &name.to_ascii_lowercase()]));
        }

        // A name that only changes its subtypes gets other warnings in other files too.
        let types = &symbols.types;
        info.export_instances_hash = hash_instance_exports(&types.instances)
            .wrapping_add(hash_instance_exports(&types.subtype_instances));
        for member in &types.derived.inherited {
            let parts = ["i", &member.subtype, &member.name, &member.via_name];
            info.export_instances_hash = info
                .export_instances_hash
                .wrapping_add(mix_export_symbol(&parts));
        }
        info.export_instance_names = types
            .instances
            .values()
            .flat_map(|v| v.iter())
            .map(|inst| inst.name.to_ascii_lowercase())
            .collect();

        let at_vars: Vec<DefinedVariable> = info
            .defined_variables
            .iter()
            .map(|(name, loc)| DefinedVariable {
                name: name.clone(),
                namespace: None,
                location: *loc,
                value: None,
            })
            .collect();
        info.defined_variables_ns =
            collect_defined_variables_from_rules(ruleset, ast, logical_path, table, Some(at_vars));
        // Merged with their locations below, so the shared merge has none left to add.
        let set_vars = std::mem::take(&mut symbols.variables);
        if !set_vars.is_empty() {
            info.defined_variables_ns
                .entry("variable".to_string())
                .or_default()
                .extend(set_vars);
        }
        for vars in info.defined_variables_ns.values() {
            for v in vars {
                info.defined_variables.insert(v.name.clone(), v.location);
            }
        }

        info.saved_event_targets.extend(
            info.saved_event_targets_detailed
                .iter()
                .map(|e| e.name.clone()),
        );

        let mut type_refs = Vec::new();
        if !self.type_ref_keys.is_empty() {
            collect_type_ref_uses(
                ast,
                table,
                &self.type_ref_keys,
                ruleset,
                logical_path,
                &mut type_refs,
            );
        }

        let mut candidates = Vec::new();
        collect_alias_key_candidates(
            &ast.root_children,
            &ast.arena,
            table,
            &self.schema_keys,
            &mut candidates,
        );
        let alias_sites = FileAliasSites::new(uri, candidates, &self.type_patterns);

        symbols.provinces =
            cwtools_validation::per_game::hoi4::collect_province_list(ast, table, logical_path);

        CollectedFile {
            collector: Arc::clone(self),
            uri: uri.to_string(),
            info,
            symbols,
            type_refs,
            alias_sites,
        }
    }
}

/// What other files call a variable: `x` for `ROOT.x`, `x@GER` and `x^0`. A constant keeps its `@`.
fn variable_as_read(name: &str) -> Cow<'_, str> {
    if name.starts_with('@') || !name.contains(['.', ':', '@', '?', '^']) {
        Cow::Borrowed(name)
    } else {
        Cow::Owned(VarIndex::normalize(name))
    }
}

impl Default for InfoService {
    fn default() -> Self {
        Self::new()
    }
}

impl InfoService {
    pub fn new() -> Self {
        Self {
            files: HashMap::new(),
            all_type_defs: HashMap::new(),
            type_index: Arc::new(TypeIndex::new()),
            event_target_counts: HashMap::new(),
            variable_counts: HashMap::new(),
            variable_defs: HashMap::new(),
            inline_script_counts: HashMap::new(),
            var_effects: Arc::default(),
            reference_index: ReferenceIndex::default(),
            alias_key_index: ReferenceIndex::default(),
            alias_key_cache: AliasKeyCache::default(),
            collector: OnceLock::new(),
        }
    }

    pub fn update_ruleset_data(&mut self, effects: HashSet<String>) {
        self.var_effects = Arc::new(effects);
        self.collector = OnceLock::new();
        self.alias_key_cache = AliasKeyCache::default();
        self.alias_key_index = ReferenceIndex::default();
    }

    pub fn profile_summary(&self) -> String {
        let cross_file: usize = self.type_index.map().values().map(|v| v.len()).sum();
        format!(
            "info: {} files | type_index {} instances / {} types | {} vars | {} targets | {} type_defs",
            self.files.len(),
            cross_file,
            self.type_index.map().len(),
            self.variable_counts.len(),
            self.event_target_counts.len(),
            self.all_type_defs.len(),
        )
    }

    /// Coalesce membership transitions made while one file is removed and
    /// reindexed under the caller's exclusive InfoService lock.
    pub fn begin_file_replacement(&mut self, uri: &str) {
        Arc::make_mut(&mut self.type_index).begin_file_replacement(uri);
    }

    /// Publish net name-membership changes after an atomic file replacement.
    pub fn finish_file_replacement(&mut self, uri: &str) {
        Arc::make_mut(&mut self.type_index).finish_file_replacement(uri);
    }

    pub fn index_file_with_path(
        &mut self,
        uri: &str,
        ast: &ParsedFile,
        table: &StringTable,
        ruleset: &RuleSet,
        logical_path: &str,
    ) {
        let types = CollectedTypeInstances {
            instances: collect_type_instances(ruleset, ast, logical_path, table),
            ..CollectedTypeInstances::default()
        };
        self.index_file_with_precomputed_instances(
            uri,
            ast,
            table,
            ruleset,
            logical_path,
            types,
            false,
        );
    }

    /// `base_game` merges the file's definitions with base-game provenance, so
    /// they resolve but never count as workspace definitions (a parent mod,
    /// #786).
    #[allow(clippy::too_many_arguments)]
    pub fn index_file_with_precomputed_instances(
        &mut self,
        uri: &str,
        ast: &ParsedFile,
        table: &StringTable,
        ruleset: &RuleSet,
        logical_path: &str,
        types: CollectedTypeInstances,
        base_game: bool,
    ) {
        let collected =
            self.file_collector(ruleset)
                .collect(uri, ast, table, ruleset, logical_path, types);
        self.merge_current(collected, base_game);
    }

    /// The collector for `ruleset`, built on first use and kept until
    /// [`update_ruleset_data`](Self::update_ruleset_data). Takes `&self`, so a
    /// caller holding only a read lock can fetch it before a parallel pass.
    pub fn file_collector(&self, ruleset: &RuleSet) -> Arc<FileCollector> {
        let collector = self
            .collector
            .get_or_init(|| Arc::new(FileCollector::new(ruleset, Arc::clone(&self.var_effects))));
        Arc::clone(collector)
    }

    /// Merge what [`FileCollector::collect`] produced into the index. Files
    /// must be merged in the order they should appear in it. `base_game` merges
    /// the file's definitions with base-game provenance, so they resolve but
    /// never count as workspace definitions (a parent mod, #786).
    ///
    /// Returns `false`, and merges nothing, when
    /// [`update_ruleset_data`](Self::update_ruleset_data) ran since `collected` was built: its data
    /// belongs to the previous ruleset, so the caller collects the file again.
    pub fn merge_collected_file(&mut self, collected: CollectedFile, base_game: bool) -> bool {
        let current = self
            .collector
            .get()
            .is_some_and(|current| Arc::ptr_eq(current, &collected.collector));
        if current {
            self.merge_current(collected, base_game);
        }
        current
    }

    fn merge_current(&mut self, collected: CollectedFile, base_game: bool) {
        let CollectedFile {
            collector,
            uri,
            info,
            symbols,
            type_refs,
            alias_sites,
        } = collected;
        let uri = uri.as_str();

        Arc::make_mut(&mut self.type_index).merge_file_symbols(uri, symbols, base_game);

        for (type_name, locs) in &info.type_definitions {
            self.all_type_defs
                .entry(type_name.clone())
                .or_default()
                .extend(locs.iter().map(|l| (uri.to_string(), *l)));
        }
        for et in &info.saved_event_targets {
            *self.event_target_counts.entry(et.clone()).or_insert(0) += 1;
        }
        let uri_arc: Arc<str> = Arc::from(uri);
        for (ns, vars) in &info.defined_variables_ns {
            for v in vars {
                if is_variable_namespace(ns) {
                    *self.variable_counts.entry(v.name.clone()).or_insert(0) += 1;
                }
                self.variable_defs
                    .entry(v.name.to_ascii_lowercase())
                    .or_default()
                    .push(VariableDef {
                        uri: Arc::clone(&uri_arc),
                        location: v.location,
                    });
                if ns == "variable" {
                    Arc::make_mut(&mut self.type_index)
                        .var_index
                        .add_name(&v.name);
                }
            }
        }
        for script in info.inline_scripts.keys() {
            *self.inline_script_counts.entry(script.clone()).or_insert(0) += 1;
        }

        self.reference_index.merge(uri, type_refs);

        // Classify before the cache takes the matches. `collector` built them,
        // so its patterns are the list their indices belong to.
        let alias_refs = alias_sites.classify(&collector.type_patterns, &self.type_index);
        let candidate_names = self.alias_key_cache.merge_prepared(alias_sites);
        for (type_name, lower_name) in candidate_names {
            if !self.type_index.contains(&type_name, &lower_name)
                && self
                    .type_index
                    .has_pending_instance_name_change(&type_name, &lower_name)
            {
                self.type_index
                    .mark_instance_name_dirty(&type_name, lower_name);
            }
        }
        self.alias_key_index.remove_file(uri);
        self.alias_key_index.merge(uri, alias_refs);

        self.files.insert(uri.to_string(), info);
    }

    pub fn rebuild_alias_key_index(&mut self, ruleset: &RuleSet) {
        self.alias_key_index = ReferenceIndex::default();
        let collector = self.file_collector(ruleset);
        let classified = self
            .alias_key_cache
            .classify_all(&collector.type_patterns, &self.type_index);
        for (file, refs) in classified {
            self.alias_key_index.merge(file, refs);
        }
        // A full rebuild covers every name that was still pending.
        self.type_index.take_instance_name_changes();
    }

    /// Reclassify only the alias references whose candidate keys carry an
    /// instance name that entered or left the index since the last refresh.
    /// The reverse site map keeps the work proportional to those candidates,
    /// not to the workspace. Returns the candidate sites visited, or `None`
    /// when no name was pending.
    pub fn refresh_alias_key_names(&mut self, ruleset: &RuleSet) -> Option<usize> {
        let changes = self.type_index.take_instance_name_changes();
        if changes.is_empty() {
            return None;
        }
        let collector = self.file_collector(ruleset);
        let patterns = collector.type_patterns.as_slice();
        let mut refs_by_file: HashMap<Arc<str>, Vec<CollectedRef>> = HashMap::new();
        let mut visited = 0;
        for (type_name, name) in &changes {
            self.alias_key_index.remove_name(type_name, name);
            let candidates = self.alias_key_cache.candidates_for(type_name, name);
            visited += candidates.len();
            if !self.type_index.contains(type_name, name) {
                continue;
            }
            for candidate in candidates {
                let Some(site) = self
                    .alias_key_cache
                    .site(&candidate.file, candidate.site_index)
                else {
                    continue;
                };
                if let Some(reference) =
                    candidate_ref(&self.type_index, patterns, type_name, name, candidate, site)
                {
                    refs_by_file
                        .entry(Arc::clone(&candidate.file))
                        .or_default()
                        .push(reference);
                }
            }
        }
        for (file, refs) in refs_by_file {
            self.alias_key_index.merge(&file, refs);
        }
        Some(visited)
    }

    pub fn export_fingerprint(&self, uri: &str) -> u64 {
        let Some(fi) = self.files.get(uri) else {
            return 0;
        };
        let mut acc: u64 = fi
            .export_instances_hash
            .wrapping_add(fi.export_loc_registry_hash);
        for (ns, vars) in &fi.defined_variables_ns {
            for v in vars {
                acc = acc.wrapping_add(mix_export_symbol(&["v", ns, &v.name]));
            }
        }
        for et in &fi.saved_event_targets {
            acc = acc.wrapping_add(mix_export_symbol(&["e", et]));
        }
        for (set, name) in self.collected_values(uri) {
            acc = acc.wrapping_add(mix_export_symbol(&["c", set, name]));
        }
        acc
    }

    /// Fingerprint references, alias-key sites and definition positions for
    /// CodeLens refreshes.
    pub fn reference_fingerprint(&self, uri: &str) -> u64 {
        use std::hash::{Hash, Hasher};

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.reference_index.file_fingerprint(uri).hash(&mut hasher);
        self.alias_key_index.file_fingerprint(uri).hash(&mut hasher);
        for (type_name, instance) in self.type_index.instances_in_file(uri) {
            (
                type_name,
                &instance.name,
                instance.location.line,
                instance.location.col,
            )
                .hash(&mut hasher);
        }
        hasher.finish()
    }

    /// References contributed by one parsed file, including references found
    /// through concrete type-reference rules and alias-key patterns.
    pub fn file_reference_sites(&self, uri: &str) -> Vec<IndexedUseSite> {
        let mut sites = self.reference_index.file_references(uri);
        sites.extend(
            self.alias_key_index
                .file_references(uri)
                .into_iter()
                .map(|mut site| {
                    site.case_insensitive = true;
                    site
                }),
        );
        sites
    }

    /// Classify references from an accepted open-buffer AST using the current
    /// ruleset and type index. This deliberately avoids a workspace file index:
    /// a scan may have reindexed the on-disk version of this URI instead.
    pub fn file_reference_sites_for_ast(
        &self,
        uri: &str,
        ast: &ParsedFile,
        table: &StringTable,
        ruleset: &RuleSet,
        logical_path: &str,
    ) -> Vec<IndexedUseSite> {
        let collector = self.file_collector(ruleset);
        let mut type_refs = Vec::new();
        collect_type_ref_uses(
            ast,
            table,
            &collector.type_ref_keys,
            ruleset,
            logical_path,
            &mut type_refs,
        );
        let mut sites: Vec<IndexedUseSite> = type_refs
            .into_iter()
            .map(|reference| IndexedUseSite {
                type_name: reference.ref_type.to_string(),
                name: reference.name,
                case_insensitive: false,
                site: UseSite {
                    file: Arc::from(uri),
                    key: reference.key,
                    value: reference.value,
                },
            })
            .collect();

        let mut candidates = Vec::new();
        collect_alias_key_candidates(
            &ast.root_children,
            &ast.arena,
            table,
            &collector.schema_keys,
            &mut candidates,
        );
        let alias_refs =
            classify_alias_key_sites(&candidates, uri, &collector.type_patterns, &self.type_index);
        sites.extend(alias_refs.into_iter().map(|reference| IndexedUseSite {
            type_name: reference.ref_type.to_string(),
            name: reference.name,
            case_insensitive: true,
            site: UseSite {
                file: Arc::from(uri),
                key: reference.key,
                value: reference.value,
            },
        }));
        sites
    }

    /// Every name `uri` defines for other files, as stored and with repeats: instances,
    /// variables, saved event targets, flags, country tags and the like. Instance names are
    /// already lowercase; the others keep their spelling, so fold case before comparing.
    /// Borrows the index so a before/after snapshot allocates no names.
    pub fn export_names<'src>(
        &'src self,
        uri: &str,
    ) -> impl Iterator<Item = Cow<'src, str>> + use<'src> {
        let collected = self.collected_values(uri).map(|(_, name)| name);
        let file = self.files.get(uri).into_iter().flat_map(|fi| {
            let variables = fi.defined_variables_ns.values().flatten();
            let names = fi.export_instance_names.iter();
            names
                .chain(&fi.saved_event_targets)
                .map(|name| Cow::Borrowed(name.as_str()))
                .chain(variables.map(|variable| variable_as_read(&variable.name)))
        });
        file.chain(collected.map(Cow::Borrowed))
    }

    /// The flags, arrays, country tags and other names that `uri` adds to a value set or a
    /// complex enum, each after the name of its set.
    fn collected_values<'src>(
        &'src self,
        uri: &str,
    ) -> impl Iterator<Item = (&'src str, &'src str)> + use<'src> {
        let index = &*self.type_index;
        let enums = index.complex_enum_values.values_in_file(uri);
        index.value_set_values.values_in_file(uri).chain(enums)
    }

    pub fn clear_file(&mut self, uri: &str) {
        if let Some(info) = self.files.remove(uri) {
            for type_name in info.type_definitions.keys() {
                if let Some(locs) = self.all_type_defs.get_mut(type_name) {
                    locs.retain(|(u, _)| u != uri);
                    if locs.is_empty() {
                        self.all_type_defs.remove(type_name);
                    }
                }
            }
            Arc::make_mut(&mut self.type_index).remove_file(uri);
            self.reference_index.remove_file(uri);
            self.alias_key_index.remove_file(uri);
            self.alias_key_cache.remove_file(uri);
            for et in &info.saved_event_targets {
                if let Some(count) = self.event_target_counts.get_mut(et) {
                    *count -= 1;
                    if *count == 0 {
                        self.event_target_counts.remove(et);
                    }
                }
            }
            let mut cleared_defs: HashSet<String> = HashSet::new();
            for (ns, vars) in &info.defined_variables_ns {
                for v in vars {
                    if is_variable_namespace(ns)
                        && let Some(count) = self.variable_counts.get_mut(&v.name)
                    {
                        *count -= 1;
                        if *count == 0 {
                            self.variable_counts.remove(&v.name);
                        }
                    }
                    let lower = v.name.to_ascii_lowercase();
                    if cleared_defs.insert(lower.clone())
                        && let Some(defs) = self.variable_defs.get_mut(&lower)
                    {
                        defs.retain(|d| &*d.uri != uri);
                        if defs.is_empty() {
                            self.variable_defs.remove(&lower);
                        }
                    }
                    if ns == "variable" {
                        Arc::make_mut(&mut self.type_index)
                            .var_index
                            .remove_name(&v.name);
                    }
                }
            }
            for script in info.inline_scripts.keys() {
                if let Some(count) = self.inline_script_counts.get_mut(script) {
                    *count -= 1;
                    if *count == 0 {
                        self.inline_script_counts.remove(script);
                    }
                }
            }
        }
    }

    pub fn find_definitions(&self, name: &str) -> Option<&Vec<(String, SourceLocation)>> {
        self.all_type_defs.get(name)
    }

    fn variable_defs_for(&self, name: &str) -> &[VariableDef] {
        self.variable_defs
            .get(&name.to_ascii_lowercase())
            .map_or(&[], Vec::as_slice)
    }

    pub fn find_variable_definitions(&self, name: &str) -> Vec<(String, SourceLocation)> {
        self.variable_defs_for(name)
            .iter()
            .map(|d| (d.uri.to_string(), d.location))
            .collect()
    }

    pub fn variable_values(&self, name: &str, limit: usize) -> (Vec<String>, bool) {
        let mut values: Vec<String> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut truncated = false;
        // The index names the files that define `name`; each file's own
        // variable list is short, so the value lookup stays local to them.
        let mut files_seen: HashSet<&str> = HashSet::new();
        for d in self.variable_defs_for(name) {
            if !files_seen.insert(&d.uri) {
                continue;
            }
            let Some(fi) = self.files.get(&*d.uri) else {
                continue;
            };
            for v in fi.defined_variables_ns.values().flatten() {
                if !v.name.eq_ignore_ascii_case(name) {
                    continue;
                }
                if let Some(val) = &v.value
                    && seen.insert(val.as_str())
                {
                    if values.len() >= limit {
                        truncated = true;
                    } else {
                        values.push(val.clone());
                    }
                }
            }
        }
        (values, truncated)
    }

    pub fn find_references(&self, name: &str) -> Option<Vec<(String, SourceLocation)>> {
        let mut result = Vec::new();
        for (uri, info) in &self.files {
            if let Some(locs) = info.type_references.get(name) {
                for loc in locs {
                    result.push((uri.clone(), *loc));
                }
            }
        }
        if result.is_empty() {
            None
        } else {
            Some(result)
        }
    }

    fn index_child_heuristic<S: std::hash::BuildHasher>(
        child: &Child,
        arena: &Arena,
        table: &StringTable,
        type_names: &HashMap<String, usize, S>,
        info: &mut FileInfo,
    ) {
        if let Child::Leaf(idx) = child {
            let leaf = &arena.leaves[*idx as usize];
            let key = table.get_string(leaf.key.normal).unwrap_or_default();

            Self::record_top_level_key(leaf, &key, type_names, info);

            let value_str = leaf_value_string(&leaf.value, table);

            Self::record_type_reference(leaf, &value_str, info);

            if let Value::Clause(children) = &leaf.value {
                for c in children {
                    Self::index_child_heuristic(c, arena, table, type_names, info);
                }
            }

            Self::record_saved_event_target(leaf, &key, &value_str, info);
            Self::record_inline_script(leaf, arena, table, &key, info);

            Self::record_defined_variable(leaf, key, info);
        }
    }

    fn record_top_level_key<S: std::hash::BuildHasher>(
        leaf: &cwtools_parser::ast::Leaf,
        key: &str,
        type_names: &HashMap<String, usize, S>,
        info: &mut FileInfo,
    ) {
        if let Value::Clause(_) = &leaf.value
            && type_names.contains_key(key)
        {
            info.type_definitions
                .entry(key.to_string())
                .or_default()
                .push(SourceLocation {
                    line: leaf.pos.start.line,
                    col: leaf.pos.start.col,
                    end: (leaf.pos.end.line, leaf.pos.end.col),
                });
        }
    }

    fn record_type_reference(
        leaf: &cwtools_parser::ast::Leaf,
        value_str: &str,
        info: &mut FileInfo,
    ) {
        if value_str.starts_with('<') && value_str.ends_with('>') {
            let inner = &value_str[1..value_str.len() - 1];
            info.type_references
                .entry(inner.to_string())
                .or_default()
                .push(SourceLocation {
                    line: leaf.pos.start.line,
                    col: leaf.pos.start.col,
                    end: (leaf.pos.end.line, leaf.pos.end.col),
                });
        }
    }

    fn record_saved_event_target(
        leaf: &cwtools_parser::ast::Leaf,
        key: &str,
        value_str: &str,
        info: &mut FileInfo,
    ) {
        if key.starts_with("event_target:") {
            let target = key.strip_prefix("event_target:").unwrap_or("");
            if !target.is_empty() {
                info.saved_event_targets.insert(target.to_string());
            }
        }

        if (key == "save_event_target_as" || key == "save_global_event_target_as")
            && !value_str.is_empty()
        {
            info.saved_event_targets_detailed.push(SavedEventTarget {
                name: value_str.to_string(),
                location: SourceLocation {
                    line: leaf.pos.start.line,
                    col: leaf.pos.start.col,
                    end: (leaf.pos.end.line, leaf.pos.end.col),
                },
                is_global: key == "save_global_event_target_as",
            });
        }
    }

    fn record_inline_script(
        leaf: &cwtools_parser::ast::Leaf,
        arena: &Arena,
        table: &StringTable,
        key: &str,
        info: &mut FileInfo,
    ) {
        if key == "inline_script"
            && let Value::Clause(children) = &leaf.value
        {
            for c in children {
                if let Child::Leaf(script_idx) = c {
                    let script_leaf = &arena.leaves[*script_idx as usize];
                    let script_key = table.get_string(script_leaf.key.normal).unwrap_or_default();
                    if script_key == "script" {
                        let script_name = leaf_value_string(&script_leaf.value, table);
                        if !script_name.is_empty() {
                            info.inline_scripts.insert(
                                script_name,
                                SourceLocation {
                                    line: script_leaf.pos.start.line,
                                    col: script_leaf.pos.start.col,
                                    end: (script_leaf.pos.end.line, script_leaf.pos.end.col),
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    fn record_defined_variable(leaf: &cwtools_parser::ast::Leaf, key: String, info: &mut FileInfo) {
        if key.starts_with('@') {
            info.defined_variables.insert(
                key,
                SourceLocation {
                    line: leaf.pos.start.line,
                    col: leaf.pos.start.col,
                    end: (leaf.pos.end.line, leaf.pos.end.col),
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_types::{PathOptions, SkipRootKey, TypeDefinition};

    fn empty_type_def(name: &str, paths: Vec<&str>) -> TypeDefinition {
        TypeDefinition {
            name: name.to_string(),
            name_field: None,
            path_options: PathOptions {
                paths: paths.into_iter().map(|s| s.to_string()).collect(),
                path_strict: false,
                path_file: None,
                path_extension: None,
                paths_lower: Vec::new(),
                ..Default::default()
            },
            subtypes: Vec::new(),
            type_key_filter: None,
            skip_root_key: Vec::new(),
            starts_with: None,
            type_per_file: false,
            key_prefix: None,
            name_prefix: None,
            warning_only: false,
            unique: false,
            should_be_referenced: false,
            localisation: Vec::new(),
            graph_related_types: Vec::new(),
            modifiers: Vec::new(),
        }
    }

    fn make_ruleset_with_type(td: TypeDefinition) -> RuleSet {
        let mut rs = RuleSet::new();
        rs.types.push(td);
        rs
    }

    fn make_info_heuristic(source: &str) -> (FileInfo, StringTable) {
        let table = StringTable::new();
        let parsed = parse_string(source, &table);
        let mut info = FileInfo::default();
        let type_names = HashMap::new();
        for child in &parsed.root_children {
            InfoService::index_child_heuristic(
                child,
                &parsed.arena,
                &table,
                &type_names,
                &mut info,
            );
        }
        (info, table)
    }

    #[test]
    fn benchmark_collectors_match_file_reference_indexes() {
        use cwtools_rules::rules_converter::ast_to_ruleset;

        let table = StringTable::new();
        let ruleset = ast_to_ruleset(
            &parse_string(
                r#"
                types = {
                    type[scripted_effect] = { path = "common/scripted_effects" }
                    type[decision] = { path = "common/decisions" }
                }
                scripted_effect = { alias_name[effect] = alias_match_left[effect] }
                decision = { my_ref = <scripted_effect> }
                alias[effect:<scripted_effect>] = yes
                "#,
                &table,
            ),
            &table,
        );
        let mut info = InfoService::new();
        info.index_file_with_path(
            "effects.txt",
            &parse_string("my_effect = {}", &table),
            &table,
            &ruleset,
            "common/scripted_effects/effects.txt",
        );
        let uri = "decisions.txt";
        let path = "common/decisions/decisions.txt";
        let ast = parse_string("decision = { my_ref = my_effect my_effect = yes }", &table);
        info.index_file_with_path(uri, &ast, &table, &ruleset, path);

        let mut collectors = bench_support::FileCollectors::new(&ruleset);
        let mut refs = ReferenceIndex::default();
        bench_support::merge(
            &mut refs,
            uri,
            collectors.type_refs(&ast, &table, &ruleset, path),
        );
        assert_eq!(refs.references("scripted_effect", "my_effect").len(), 1);
        assert_eq!(
            refs.file_fingerprint(uri),
            info.reference_index.file_fingerprint(uri)
        );

        assert!(collectors.replace_alias_candidates(uri, &ast, &table) > 0);
        let mut aliases = ReferenceIndex::default();
        bench_support::merge(
            &mut aliases,
            uri,
            collectors.alias_refs(uri, &info.type_index),
        );
        assert_eq!(aliases.references("scripted_effect", "my_effect").len(), 1);
        assert_eq!(
            aliases.file_fingerprint(uri),
            info.alias_key_index.file_fingerprint(uri)
        );
        assert!(!collectors.alias_summary(uri).is_empty());
    }

    #[test]
    fn test_defined_variables() {
        let source = "@my_var = 5\nfoo = { bar = @my_var }";
        let (info, _) = make_info_heuristic(source);
        assert!(info.defined_variables.contains_key("@my_var"));
    }

    #[test]
    fn test_type_references() {
        let source = "create_country = { ethos = <ethos> }";
        let (info, _) = make_info_heuristic(source);
        assert!(info.type_references.contains_key("ethos"));
    }

    #[test]
    fn test_event_targets() {
        let source = "event_target:my_target = { foo = bar }";
        let (info, _) = make_info_heuristic(source);
        assert!(info.saved_event_targets.contains("my_target"));
    }

    #[test]
    fn test_inline_scripts() {
        let source = "inline_script = { script = my_inline_script }";
        let (info, _) = make_info_heuristic(source);
        assert!(info.inline_scripts.contains_key("my_inline_script"));
    }

    #[test]
    fn test_type_instance_simple() {
        let source = "my_ethos = { tradition = foo }";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let td = empty_type_def("ethoses", vec!["common/ethics"]);
        let rs = make_ruleset_with_type(td);

        let result = collect_type_instances(&rs, &parsed, "common/ethics/00_ethics.txt", &table);
        let instances = result.get("ethoses").expect("should find ethoses");
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].name, "my_ethos");
    }

    #[test]
    fn test_type_instance_path_mismatch() {
        let source = "my_ethos = { tradition = foo }";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let td = empty_type_def("ethoses", vec!["common/ethics"]);
        let rs = make_ruleset_with_type(td);

        let result = collect_type_instances(&rs, &parsed, "events/my_events.txt", &table);
        assert!(result.get("ethoses").is_none_or(|v| v.is_empty()));
    }

    #[test]
    fn test_type_instance_skip_root_key() {
        let source = "technologies = { my_tech = { } another_tech = { } }";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let mut td = empty_type_def("technology", vec!["common/technologies"]);
        td.skip_root_key = vec![SkipRootKey::AnyKey];
        let rs = make_ruleset_with_type(td);

        let result =
            collect_type_instances(&rs, &parsed, "common/technologies/00_techs.txt", &table);
        let instances = result.get("technology").expect("should find technology");
        let names: Vec<&str> = instances.iter().map(|i| i.name.as_str()).collect();
        assert!(
            names.contains(&"my_tech"),
            "expected my_tech in {:?}",
            names
        );
        assert!(
            names.contains(&"another_tech"),
            "expected another_tech in {:?}",
            names
        );
    }

    #[test]
    fn test_type_instance_name_field() {
        let source = "some_event = { id = my_event_001 }";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let mut td = empty_type_def("event", vec!["events"]);
        td.name_field = Some("id".to_string());
        let rs = make_ruleset_with_type(td);

        let result = collect_type_instances(&rs, &parsed, "events/my_events.txt", &table);
        let instances = result.get("event").expect("should find event");
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].name, "my_event_001");
    }

    #[test]
    fn test_type_instance_name_field_quoted() {
        let source = "spriteTypes = { spriteType = { name = \"GFX_test_icon\" } }";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let mut td = empty_type_def("spriteType", vec!["game/interface"]);
        td.name_field = Some("name".to_string());
        td.skip_root_key = vec![SkipRootKey::SpecificKey("spriteTypes".to_string())];
        let rs = make_ruleset_with_type(td);

        let result = collect_type_instances(&rs, &parsed, "game/interface/x.gfx", &table);
        let instances = result.get("spriteType").expect("should find spriteType");
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].name, "GFX_test_icon");
    }

    #[test]
    fn test_type_per_file_backslash_path() {
        let source = "MY_OOB = { y = yes }\n";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let mut td = empty_type_def("oob", vec!["history/units"]);
        td.type_per_file = true;
        let rs = make_ruleset_with_type(td);

        let result = collect_type_instances(&rs, &parsed, "history\\units\\MY_OOB.txt", &table);
        let instances = result.get("oob").expect("should find oob");
        assert_eq!(instances.len(), 1);
        assert_eq!(
            instances[0].name, "MY_OOB",
            "type_per_file name must be the file stem, got {:?}",
            instances[0].name
        );
    }

    #[test]
    fn test_type_instance_key_filter() {
        let source = "country_event = { id = foo }\nsome_other = { id = bar }";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let mut td = empty_type_def("event", vec!["events"]);
        td.type_key_filter = Some((vec!["country_event".to_string()], false));
        td.name_field = Some("id".to_string());
        let rs = make_ruleset_with_type(td);

        let result = collect_type_instances(&rs, &parsed, "events/test.txt", &table);
        let instances = result.get("event").expect("should find event");
        let names: Vec<&str> = instances.iter().map(|i| i.name.as_str()).collect();
        assert!(names.contains(&"foo"), "should have foo: {:?}", names);
        assert!(!names.contains(&"bar"), "should not have bar: {:?}", names);
    }

    #[test]
    fn test_type_index_contains() {
        let mut idx = TypeIndex::new();
        let mut map = HashMap::new();
        map.insert(
            "event".to_string(),
            vec![TypeInstance {
                name: "my_event".to_string(),
                location: SourceLocation {
                    line: 1,
                    col: 0,
                    end: (1, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            }],
        );
        idx.merge("file://test.txt", map);

        assert!(idx.contains("event", "my_event"));
        assert!(!idx.contains("event", "nonexistent"));
        assert!(!idx.contains("other_type", "my_event"));
    }

    #[test]
    fn test_type_index_remove_file() {
        let mut idx = TypeIndex::new();
        let mut map = HashMap::new();
        map.insert(
            "event".to_string(),
            vec![TypeInstance {
                name: "ev1".to_string(),
                location: SourceLocation {
                    line: 1,
                    col: 0,
                    end: (1, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            }],
        );
        idx.merge("file://a.txt", map.clone());
        idx.merge("file://b.txt", map);

        idx.remove_file("file://a.txt");
        assert!(idx.contains("event", "ev1"));

        idx.remove_file("file://b.txt");
        assert!(!idx.contains("event", "ev1"));
    }

    #[test]
    fn info_service_type_index_snapshot_is_copy_on_write() {
        let uri = "file://a.txt";
        let mut service = InfoService::new();
        service.files.insert(uri.to_string(), FileInfo::default());
        Arc::make_mut(&mut service.type_index).merge(
            uri,
            HashMap::from([(
                "event".to_string(),
                vec![TypeInstance {
                    name: "ev1".to_string(),
                    location: SourceLocation {
                        line: 1,
                        col: 0,
                        end: (1, 0),
                    },
                    primary_loc_key: None,
                    required_loc_keys: Vec::new(),
                }],
            )]),
        );
        let snapshot = Arc::clone(&service.type_index);

        service.clear_file(uri);

        assert!(snapshot.contains("event", "ev1"));
        assert!(!service.type_index.contains("event", "ev1"));
        assert!(!Arc::ptr_eq(&snapshot, &service.type_index));
    }

    #[test]
    fn test_is_any_instance_refcount() {
        let mut idx = TypeIndex::new();
        let mut map = HashMap::new();
        map.insert(
            "character".to_string(),
            vec![TypeInstance {
                name: "GER_some_char".to_string(),
                location: SourceLocation {
                    line: 1,
                    col: 0,
                    end: (1, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            }],
        );
        idx.merge("file://a.txt", map.clone());
        idx.merge("file://b.txt", map);
        assert!(idx.is_any_instance("GER_some_char"));
        assert!(!idx.is_any_instance("unknown_name"));

        idx.remove_file("file://a.txt");
        assert!(idx.is_any_instance("GER_some_char"));

        idx.remove_file("file://b.txt");
        assert!(!idx.is_any_instance("GER_some_char"));
    }

    #[test]
    fn test_contains_case_insensitive() {
        let mut idx = TypeIndex::new();
        let mut map = HashMap::new();
        map.insert(
            "ai_behavior".to_string(),
            vec![TypeInstance {
                name: "LBA_ai_behavior".to_string(),
                location: SourceLocation {
                    line: 1,
                    col: 0,
                    end: (1, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            }],
        );
        idx.merge("file://a.txt", map);
        assert!(idx.contains("ai_behavior", "LBA_AI_BEHAVIOR"));
        assert!(idx.contains("ai_behavior", "lba_ai_behavior"));
        assert!(idx.is_any_instance("LBA_AI_BEHAVIOR"));
        idx.remove_file("file://a.txt");
        assert!(!idx.contains("ai_behavior", "LBA_ai_behavior"));
        assert!(!idx.is_any_instance("lba_ai_behavior"));
    }

    #[test]
    fn test_at_vars_collected() {
        let source = "@min_manpower = 100\n@max_tech = 5";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let rs = RuleSet::new();
        let vars = collect_defined_variables_from_rules(&rs, &parsed, "", &table, None);
        let at_vars = vars.get("@").expect("should have @-namespace vars");
        let names: Vec<&str> = at_vars.iter().map(|v| v.name.as_str()).collect();
        assert!(names.contains(&"@min_manpower"));
        assert!(names.contains(&"@max_tech"));
    }

    #[test]
    fn test_saved_event_targets() {
        let source = "
effect = {
    save_event_target_as = my_target
    save_global_event_target_as = global_target
}";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);
        let mut service = InfoService::new();
        let rs = RuleSet::new();
        service.index_file_with_path("test.txt", &parsed, &table, &rs, "");
        let fi = service.files.get("test.txt").expect("file indexed");
        let targets = &fi.saved_event_targets_detailed;

        let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
        assert!(
            names.contains(&"my_target"),
            "missing my_target: {:?}",
            names
        );
        assert!(
            names.contains(&"global_target"),
            "missing global_target: {:?}",
            names
        );

        let global = targets.iter().find(|t| t.name == "global_target").unwrap();
        assert!(global.is_global);
        let local = targets.iter().find(|t| t.name == "my_target").unwrap();
        assert!(!local.is_global);
    }

    #[test]
    fn position_is_on_key_tells_the_key_from_the_value() {
        let table = StringTable::new();
        let parsed = parse_string("foo = bar\nouter = { inner = 1 }\n", &table);
        let at = |line, col| crate::position_is_on_key(&parsed, line, col);
        assert_eq!(at(1, 0), Some(true));
        assert_eq!(at(1, 2), Some(true));
        assert_eq!(at(1, 6), Some(false));
        assert_eq!(at(2, 1), Some(true));
        assert_eq!(at(2, 11), Some(true), "the nested key");
        assert_eq!(at(2, 19), Some(false), "the nested value");
    }

    #[test]
    fn test_element_at_position_leaf() {
        let source = "foo = bar\n";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let element = element_at_position(&parsed, 1, 6, &table);
        match element {
            Some(PositionElement::Leaf { key, value }) => {
                assert_eq!(key, "foo");
                assert_eq!(value, "bar");
            }
            other => panic!("expected Leaf, got {:?}", other),
        }
    }

    fn set_variable_names(
        ruleset: &RuleSet,
        parsed: &ParsedFile,
        table: &StringTable,
        effects: &HashSet<String>,
    ) -> Vec<String> {
        collect_variables_and_value_sets(parsed, ruleset, table, Some(effects))
            .variables
            .into_iter()
            .map(|d| d.name)
            .collect()
    }

    #[test]
    fn test_collect_set_variable_names() {
        const RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[effect] = alias_match_left[effect] }
alias[effect:set_variable] = {
    var = value_set[variable]
    value = int_variable_field
}
alias[effect:set_temp_variable] = {
    value_set[variable] = int_variable_field
}
"#;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        let table = StringTable::new();
        let parsed_cwt = parse_string(RULES, &table);
        let ruleset = ast_to_ruleset(&parsed_cwt, &table);

        let effects = variable_defining_effects(&ruleset);
        assert!(effects.contains("set_variable"), "got: {:?}", effects);
        assert!(effects.contains("set_temp_variable"), "got: {:?}", effects);

        let script = "foo = { set_variable = { var = my_explicit value = 3 } set_temp_variable = { my_shorthand = 5 } }";
        let parsed = parse_string(script, &table);
        let names = set_variable_names(&ruleset, &parsed, &table, &effects);
        assert!(
            names.contains(&"my_explicit".to_string()),
            "got: {:?}",
            names
        );
        assert!(
            names.contains(&"my_shorthand".to_string()),
            "got: {:?}",
            names
        );
        assert!(!names.contains(&"value".to_string()), "got: {:?}", names);
    }

    #[test]
    fn test_collect_array_variable_names() {
        const RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[effect] = alias_match_left[effect] }
alias[effect:add_to_array] = {
    array = value_set[array]
    value = int_variable_field
}
alias[effect:resize_array] = {
    array = value_set[array]
    size = int_variable_field
}
"#;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        let table = StringTable::new();
        let ruleset = ast_to_ruleset(&parse_string(RULES, &table), &table);

        let effects = variable_defining_effects(&ruleset);
        assert!(effects.contains("add_to_array"), "got: {:?}", effects);
        assert!(effects.contains("resize_array"), "got: {:?}", effects);

        let script = "foo = { add_to_array = { array = my_arr value = 3 } resize_array = { array = other_arr size = 2 } }";
        let parsed = parse_string(script, &table);
        let names = set_variable_names(&ruleset, &parsed, &table, &effects);
        assert!(names.contains(&"my_arr".to_string()), "got: {:?}", names);
        assert!(names.contains(&"other_arr".to_string()), "got: {:?}", names);
        assert!(!names.contains(&"array".to_string()), "got: {:?}", names);
    }

    /// EU4 `export_to_variable` names its variable with `which` or `variable_name`.
    #[test]
    fn a_variable_named_through_an_enum_key_is_collected() {
        const RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[effect] = alias_match_left[effect] }
enums = { enum[which_varname] = { which variable_name } }
alias[effect:export_to_variable] = {
    enum[which_varname] = value_set[variable]
    value = scalar
}
"#;
        use cwtools_rules::rules_converter::ast_to_ruleset;
        let table = StringTable::new();
        let ruleset = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let effects = variable_defining_effects(&ruleset);

        let script = "foo = { export_to_variable = { which = a value = adm } export_to_variable = { variable_name = b value = dip } }";
        let parsed = parse_string(script, &table);
        let names = set_variable_names(&ruleset, &parsed, &table, &effects);
        for name in ["a", "b"] {
            assert!(names.contains(&name.to_string()), "got: {names:?}");
        }
    }

    #[test]
    fn test_collect_set_variable_defs_values() {
        use cwtools_rules::rules_converter::ast_to_ruleset;
        const RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[effect] = alias_match_left[effect] }
alias[effect:set_variable] = {
    var = value_set[variable]
    value = int_variable_field
}
alias[effect:set_temp_variable] = {
    value_set[variable] = int_variable_field
}
"#;
        let table = StringTable::new();
        let ruleset = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let effects = variable_defining_effects(&ruleset);

        let script = "foo = { set_variable = { var = my_explicit value = 3 } set_temp_variable = { my_shorthand = 5 } }";
        let parsed = parse_string(script, &table);
        let defs =
            collect_variables_and_value_sets(&parsed, &ruleset, &table, Some(&effects)).variables;

        let explicit = defs
            .iter()
            .find(|d| d.name == "my_explicit")
            .expect("my_explicit");
        assert_eq!(explicit.value.as_deref(), Some("3"));
        let shorthand = defs
            .iter()
            .find(|d| d.name == "my_shorthand")
            .expect("my_shorthand");
        assert_eq!(shorthand.value.as_deref(), Some("5"));
    }

    #[test]
    fn index_file_collects_variables_value_sets_and_complex_enums() {
        use cwtools_rules::rules_converter::ast_to_ruleset;
        const RULES: &str = r#"
enums = {
    complex_enum[root_scalar] = {
        path = "game/common/foo"
        start_from_root = yes
        name = {
            enum_name = scalar
        }
    }
}
alias[effect:set_variable] = {
    var = value_set[variable]
    value = int_variable_field
}
alias[effect:set_temp_variable] = {
    value_set[variable] = int_variable_field
}
alias[effect:set_country_flag] = value_set[country_flag]
alias[effect:set_country_flag] = {
    flag = value_set[country_flag]
    value = int
}
"#;
        const SCRIPT: &str = r#"
@my_const = 10
root_scalar = yes
first = {
    set_country_flag = plain_flag
    set_variable = { var = outer_var value = 1 }
    set_temp_variable = { shorthand_var = 2 }
    set_country_flag = { flag = block_flag value = 3 }
    nested = {
        set_country_flag = nested_flag
        set_variable = { var = nested_var }
    }
}
second = {
    set_variable = {
        var = holder
        set_country_flag = hidden_flag
        wrapper = { set_variable = { var = deep_var } }
    }
    set_country_flag = { flag = flagged set_variable = { var = in_flag_block } }
}
"#;
        let table = StringTable::new();
        let ruleset = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let parsed = parse_string(SCRIPT, &table);

        let mut service = InfoService::new();
        service.update_ruleset_data(variable_defining_effects(&ruleset));
        service.index_file_with_path("test.txt", &parsed, &table, &ruleset, "common/foo/test.txt");

        let fi = &service.files["test.txt"];
        let defs = |ns: &str| -> Vec<(&str, Option<&str>)> {
            fi.defined_variables_ns[ns]
                .iter()
                .map(|v| (v.name.as_str(), v.value.as_deref()))
                .collect()
        };
        assert_eq!(defs("@"), [("@my_const", None)]);
        assert_eq!(
            defs("variable"),
            [
                ("outer_var", Some("1")),
                ("shorthand_var", Some("2")),
                ("nested_var", None),
                ("holder", None),
                ("deep_var", None),
                ("in_flag_block", None),
            ],
            "set_variable blocks are found at any depth, in encounter order"
        );

        fn sorted(mut values: Vec<&str>) -> Vec<&str> {
            values.sort_unstable();
            values
        }
        let type_index = &service.type_index;
        assert_eq!(
            sorted(type_index.value_set_values.values("country_flag").collect()),
            ["block_flag", "flagged", "nested_flag", "plain_flag"],
            "a value-set effect inside a set_variable block is not a member"
        );
        assert_eq!(
            sorted(
                type_index
                    .complex_enum_values
                    .values("root_scalar")
                    .collect()
            ),
            ["@my_const", "root_scalar"]
        );
        for name in [
            "outer_var",
            "shorthand_var",
            "nested_var",
            "holder",
            "deep_var",
            "in_flag_block",
        ] {
            assert!(
                type_index.var_index.contains(name),
                "{name} not in var_index"
            );
        }

        let exported = export_names_sorted(&service, "test.txt");
        for name in ["outer_var", "plain_flag", "root_scalar"] {
            assert!(exported.iter().any(|n| n == name), "{name}: {exported:?}");
        }
        for name in ["plain_flag", "root_scalar"] {
            let before = service.export_fingerprint("test.txt");
            let renamed = parse_string(&SCRIPT.replace(name, "renamed"), &table);
            service.clear_file("test.txt");
            service.index_file_with_path(
                "test.txt",
                &renamed,
                &table,
                &ruleset,
                "common/foo/test.txt",
            );
            assert_ne!(service.export_fingerprint("test.txt"), before, "{name}");
        }
    }

    #[test]
    fn ruleset_change_invalidates_type_reference_keys() {
        use cwtools_rules::rules_converter::ast_to_ruleset;

        let table = StringTable::new();
        let old_rules = ast_to_ruleset(
            &parse_string(
                "types = { type[decision] = { path = \"common/decisions\" } }\
                 decision = { old_ref = <focus> }",
                &table,
            ),
            &table,
        );
        let new_rules = ast_to_ruleset(
            &parse_string(
                "types = { type[decision] = { path = \"common/decisions\" } }\
                 decision = { new_ref = <focus> }",
                &table,
            ),
            &table,
        );
        assert_eq!(old_rules.root_rules.len(), new_rules.root_rules.len());
        assert_eq!(old_rules.types.len(), new_rules.types.len());

        let mut service = InfoService::new();
        service.index_file_with_path(
            "old.txt",
            &parse_string("test = { old_ref = OLD }", &table),
            &table,
            &old_rules,
            "common/decisions/old.txt",
        );

        service.update_ruleset_data(HashSet::new());
        service.index_file_with_path(
            "new.txt",
            &parse_string("test = { new_ref = NEW }", &table),
            &table,
            &new_rules,
            "common/decisions/new.txt",
        );
        assert_eq!(service.reference_index.references("focus", "NEW").len(), 1);
    }

    #[test]
    fn a_collected_file_from_before_a_ruleset_change_is_not_merged() {
        use cwtools_rules::rules_converter::ast_to_ruleset;

        let table = StringTable::new();
        let rules = ast_to_ruleset(
            &parse_string(
                "types = { type[decision] = { path = \"common/decisions\" } }",
                &table,
            ),
            &table,
        );
        let parsed = parse_string("my_decision = { }", &table);
        let logical = "common/decisions/d.txt";
        let collect = |svc: &InfoService| {
            let types = CollectedTypeInstances {
                instances: collect_type_instances(&rules, &parsed, logical, &table),
                ..CollectedTypeInstances::default()
            };
            svc.file_collector(&rules)
                .collect("d.txt", &parsed, &table, &rules, logical, types)
        };

        let mut svc = InfoService::new();
        let stale = collect(&svc);
        svc.update_ruleset_data(HashSet::new());
        assert!(!svc.merge_collected_file(stale, false));
        assert!(svc.files.is_empty());
        assert!(!svc.type_index.contains("decision", "my_decision"));

        let fresh = collect(&svc);
        assert!(svc.merge_collected_file(fresh, false));
        assert!(svc.type_index.contains("decision", "my_decision"));
    }

    #[test]
    fn a_base_game_file_resolves_but_is_not_a_workspace_definition() {
        use cwtools_rules::rules_converter::ast_to_ruleset;

        let table = StringTable::new();
        let rules = ast_to_ruleset(
            &parse_string(
                "types = { type[decision] = { path = \"common/decisions\" } }",
                &table,
            ),
            &table,
        );
        let parsed = parse_string("parent_decision = { }", &table);
        let logical = "common/decisions/parent.txt";
        let types = CollectedTypeInstances {
            instances: collect_type_instances(&rules, &parsed, logical, &table),
            ..CollectedTypeInstances::default()
        };
        let mut service = InfoService::new();
        service.index_file_with_precomputed_instances(
            "file:///parent/common/decisions/parent.txt",
            &parsed,
            &table,
            &rules,
            logical,
            types,
            true,
        );
        assert!(service.type_index.contains("decision", "parent_decision"));
        assert_eq!(
            service
                .type_index
                .workspace_definition_count("decision", "parent_decision"),
            0
        );
    }

    #[test]
    fn value_set_var_cleared_on_file_clear() {
        let mut svc = InfoService::new();
        let uri = "file://test.txt";

        let mut file_info = FileInfo::default();
        file_info.defined_variables.insert(
            "my_var".to_string(),
            cwtools_index::SourceLocation {
                line: 1,
                col: 0,
                end: (1, 0),
            },
        );
        file_info.defined_variables_ns.insert(
            "@".to_string(),
            vec![cwtools_index::DefinedVariable {
                name: "my_var".to_string(),
                namespace: None,
                location: cwtools_index::SourceLocation {
                    line: 1,
                    col: 0,
                    end: (1, 0),
                },
                value: None,
            }],
        );
        svc.files.insert(uri.to_string(), file_info);
        svc.variable_counts.insert("my_var".to_string(), 1);
        Arc::make_mut(&mut svc.type_index)
            .var_index
            .add_name("unrelated");

        assert!(svc.variable_counts.contains_key("my_var"));
        assert!(svc.type_index.var_index.contains("unrelated"));
        assert!(!svc.type_index.var_index.contains("my_var"));

        svc.clear_file(uri);
        assert!(
            !svc.variable_counts.contains_key("my_var"),
            "my_var should be gone after clear_file"
        );
        assert!(
            svc.type_index.var_index.contains("unrelated"),
            "@-namespace clear must not strip an unrelated var_index name"
        );
    }

    const SET_VARIABLE_RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[effect] = alias_match_left[effect] }
alias[effect:set_variable] = {
    var = value_set[variable]
    value = int_variable_field
}
"#;

    fn set_variable_ruleset(table: &StringTable) -> RuleSet {
        use cwtools_rules::rules_converter::ast_to_ruleset;
        ast_to_ruleset(&parse_string(SET_VARIABLE_RULES, table), table)
    }

    fn index_set_variable(
        svc: &mut InfoService,
        uri: &str,
        var: &str,
        table: &StringTable,
        ruleset: &RuleSet,
    ) {
        let script = format!("foo = {{ set_variable = {{ var = {var} value = 3 }} }}");
        svc.index_file_with_path(
            uri,
            &parse_string(&script, table),
            table,
            ruleset,
            "game/common/foo/f.txt",
        );
    }

    #[test]
    fn var_index_tracks_set_variable_across_index_and_clear() {
        let table = StringTable::new();
        let ruleset = set_variable_ruleset(&table);
        let mut svc = InfoService::new();
        svc.update_ruleset_data(variable_defining_effects(&ruleset));
        index_set_variable(&mut svc, "f.txt", "my_explicit", &table, &ruleset);
        assert!(
            svc.type_index.var_index.contains("my_explicit"),
            "LSP index path must populate var_index"
        );

        svc.clear_file("f.txt");
        assert!(
            !svc.type_index.var_index.contains("my_explicit"),
            "clear_file must drop the name from var_index"
        );
    }

    fn export_names_sorted(svc: &InfoService, uri: &str) -> Vec<String> {
        let mut names: Vec<String> = svc.export_names(uri).map(Cow::into_owned).collect();
        names.sort();
        names
    }

    #[test]
    fn export_names_follow_an_indexed_variable_through_reindex_and_clear() {
        let table = StringTable::new();
        let ruleset = set_variable_ruleset(&table);
        let mut svc = InfoService::new();
        svc.update_ruleset_data(variable_defining_effects(&ruleset));
        assert!(export_names_sorted(&svc, "f.txt").is_empty());

        // The script is also a `foo` type instance, so it exports that name too.
        index_set_variable(&mut svc, "f.txt", "My_Var", &table, &ruleset);
        let before = svc.export_fingerprint("f.txt");
        assert_eq!(export_names_sorted(&svc, "f.txt"), ["My_Var", "foo"]);

        svc.clear_file("f.txt");
        index_set_variable(&mut svc, "f.txt", "other_var", &table, &ruleset);
        assert_ne!(svc.export_fingerprint("f.txt"), before);
        assert_eq!(export_names_sorted(&svc, "f.txt"), ["foo", "other_var"]);

        svc.clear_file("f.txt");
        assert!(export_names_sorted(&svc, "f.txt").is_empty());
    }

    #[test]
    fn export_names_cover_instances_variables_and_event_targets_as_stored() {
        let at = cwtools_index::SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        };
        let var = |name: &str| cwtools_index::DefinedVariable {
            name: name.to_string(),
            namespace: None,
            location: at,
            value: None,
        };
        let mut file_info = FileInfo::default();
        file_info.export_instance_names.insert("idea_a".to_string());
        file_info.defined_variables_ns.insert(
            "variable".to_string(),
            vec![var("Foo_Var"), var("GER.x@ROOT")],
        );
        file_info
            .defined_variables_ns
            .insert("global".to_string(), vec![var("Foo_Var"), var("@scale")]);
        file_info
            .saved_event_targets
            .insert("My_Target".to_string());
        let mut svc = InfoService::new();
        svc.files.insert("f.txt".to_string(), file_info);

        assert_eq!(
            export_names_sorted(&svc, "f.txt"),
            ["@scale", "Foo_Var", "Foo_Var", "My_Target", "idea_a", "x"],
            "names keep their spelling, and a name in two namespaces repeats"
        );
        assert!(export_names_sorted(&svc, "other.txt").is_empty());
    }

    #[test]
    fn variable_definitions_are_keyed_case_insensitively_and_cleared_per_file() {
        let table = StringTable::new();
        let ruleset = set_variable_ruleset(&table);
        let mut svc = InfoService::new();
        svc.update_ruleset_data(variable_defining_effects(&ruleset));
        index_set_variable(&mut svc, "a.txt", "My_Var", &table, &ruleset);
        index_set_variable(&mut svc, "b.txt", "my_var", &table, &ruleset);
        index_set_variable(&mut svc, "c.txt", "other", &table, &ruleset);

        let mut defs = svc.find_variable_definitions("MY_VAR");
        defs.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            defs.iter().map(|(uri, _)| uri.as_str()).collect::<Vec<_>>(),
            ["a.txt", "b.txt"]
        );
        let (values, truncated) = svc.variable_values("my_var", 8);
        assert_eq!(values, ["3"]);
        assert!(!truncated);
        assert!(svc.find_variable_definitions("missing").is_empty());

        // A re-index goes through clear_file first, like the LSP does, and
        // leaves one entry per definition rather than stacking them.
        svc.clear_file("a.txt");
        index_set_variable(&mut svc, "a.txt", "My_Var", &table, &ruleset);
        assert_eq!(svc.find_variable_definitions("my_var").len(), 2);

        svc.clear_file("a.txt");
        assert_eq!(
            svc.find_variable_definitions("my_var")
                .iter()
                .map(|(uri, _)| uri.as_str())
                .collect::<Vec<_>>(),
            ["b.txt"]
        );
        svc.clear_file("b.txt");
        assert!(svc.find_variable_definitions("my_var").is_empty());
        assert!(
            !svc.variable_defs.contains_key("my_var"),
            "an emptied bucket is dropped"
        );
        assert_eq!(svc.find_variable_definitions("other").len(), 1);
    }

    #[test]
    fn var_index_contains_is_case_insensitive() {
        let table = StringTable::new();
        let ruleset = set_variable_ruleset(&table);
        let mut svc = InfoService::new();
        svc.update_ruleset_data(variable_defining_effects(&ruleset));
        index_set_variable(&mut svc, "f.txt", "My_Explicit", &table, &ruleset);
        assert!(svc.type_index.var_index.contains("my_explicit"));
        assert!(svc.type_index.var_index.contains("MY_EXPLICIT"));
    }

    #[test]
    fn var_index_ignores_at_vars() {
        let table = StringTable::new();
        let ruleset = set_variable_ruleset(&table);
        let mut svc = InfoService::new();
        svc.update_ruleset_data(variable_defining_effects(&ruleset));
        svc.index_file_with_path(
            "f.txt",
            &parse_string(
                "@my_at = 5\nfoo = { set_variable = { var = real_var value = 1 } }",
                &table,
            ),
            &table,
            &ruleset,
            "game/common/foo/f.txt",
        );
        assert!(svc.type_index.var_index.contains("real_var"));
        assert!(!svc.type_index.var_index.contains("@my_at"));
        assert!(!svc.type_index.var_index.contains("my_at"));
    }

    #[test]
    fn only_variables_and_constants_count_as_variables() {
        let table = StringTable::new();
        let rules = "types = { type[org] = { path = \"game/common/foo\" } }\n\
            org = {\n\ttoken = value_set[trait_token]\n\tsize = value_set[variable]\n}\n";
        let ruleset =
            cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(rules, &table), &table);
        let script = "@cap = 5\nan_org = { token = a_trait size = a_size }";
        let mut svc = InfoService::new();
        svc.index_file_with_path(
            "f.txt",
            &parse_string(script, &table),
            &table,
            &ruleset,
            "game/common/foo/f.txt",
        );
        let mut names: Vec<_> = svc.variable_counts.keys().collect();
        names.sort_unstable();
        assert_eq!(names, ["@cap", "a_size"]);
        assert!(svc.type_index.var_index.contains("a_size"));
        assert!(!svc.type_index.var_index.contains("a_trait"));
        assert_eq!(svc.find_variable_definitions("a_trait").len(), 1);

        svc.clear_file("f.txt");
        assert!(svc.variable_counts.is_empty());
        assert!(svc.type_index.var_index.is_empty());
    }

    #[test]
    fn var_index_refcount_keeps_a_name_defined_in_another_file() {
        let table = StringTable::new();
        let ruleset = set_variable_ruleset(&table);
        let mut svc = InfoService::new();
        svc.update_ruleset_data(variable_defining_effects(&ruleset));
        index_set_variable(&mut svc, "a.txt", "shared_var", &table, &ruleset);
        index_set_variable(&mut svc, "b.txt", "shared_var", &table, &ruleset);
        svc.clear_file("a.txt");
        assert!(
            svc.type_index.var_index.contains("shared_var"),
            "clearing one file must keep a name still defined in another"
        );
        svc.clear_file("b.txt");
        assert!(!svc.type_index.var_index.contains("shared_var"));
    }

    #[test]
    fn var_index_reindex_replaces_a_files_names() {
        let table = StringTable::new();
        let ruleset = set_variable_ruleset(&table);
        let mut svc = InfoService::new();
        svc.update_ruleset_data(variable_defining_effects(&ruleset));
        index_set_variable(&mut svc, "f.txt", "old_var", &table, &ruleset);
        svc.clear_file("f.txt");
        index_set_variable(&mut svc, "f.txt", "new_var", &table, &ruleset);
        assert!(!svc.type_index.var_index.contains("old_var"));
        assert!(svc.type_index.var_index.contains("new_var"));
    }

    #[test]
    fn var_index_stays_empty_until_var_effects_are_set() {
        let table = StringTable::new();
        let ruleset = set_variable_ruleset(&table);
        let mut svc = InfoService::new();
        index_set_variable(&mut svc, "f.txt", "my_explicit", &table, &ruleset);
        assert!(
            !svc.type_index.var_index.contains("my_explicit"),
            "set_variable names are not collected before update_ruleset_data"
        );
    }

    #[test]
    fn reference_index_clear_file_removes_only_that_files_sites() {
        use cwtools_rules::rules_converter::ast_to_ruleset;
        let table = StringTable::new();
        let rules = ast_to_ruleset(
            &parse_string(
                "types = { type[decision] = { path = \"common/decisions\" } }\
                 decision = { my_ref = <focus> }",
                &table,
            ),
            &table,
        );
        let script = |t: &StringTable| parse_string("test = { my_ref = SHARED }", t);

        let mut svc = InfoService::new();
        svc.index_file_with_path(
            "a.txt",
            &script(&table),
            &table,
            &rules,
            "common/decisions/a.txt",
        );
        svc.index_file_with_path(
            "b.txt",
            &script(&table),
            &table,
            &rules,
            "common/decisions/b.txt",
        );
        assert_eq!(svc.reference_index.references("focus", "SHARED").len(), 2);

        svc.clear_file("a.txt");
        let refs = svc.reference_index.references("focus", "SHARED");
        assert_eq!(refs.len(), 1, "only b's site should remain");
        assert_eq!(refs[0].file.as_ref(), "b.txt");
        // `test = { my_ref = SHARED }` — the leaf key starts at column 9 and
        // the referenced name at column 18, both straight from the parser, so
        // no caller has to re-read the file to point at the name (#472).
        assert_eq!((refs[0].key.line, refs[0].key.col), (1, 9));
        assert_eq!((refs[0].value.line, refs[0].value.col), (1, 18));

        svc.index_file_with_path(
            "a.txt",
            &script(&table),
            &table,
            &rules,
            "common/decisions/a.txt",
        );
        assert_eq!(svc.reference_index.references("focus", "SHARED").len(), 2);
        svc.clear_file("never.txt");
        svc.clear_file("b.txt");
        svc.clear_file("a.txt");
        assert!(svc.reference_index.references("focus", "SHARED").is_empty());
    }

    #[test]
    fn dynamic_values_consistent_through_clear_file() {
        use cwtools_rules::rules_converter::ast_to_ruleset;
        let table = StringTable::new();
        let mut rules = ast_to_ruleset(
            &parse_string(
                "alias[effect:set_country_flag] = value_set[country_flag]",
                &table,
            ),
            &table,
        );
        rules.reindex();

        let mut svc = InfoService::new();
        svc.index_file_with_path(
            "f.txt",
            &parse_string("my_effect = { set_country_flag = my_flag }", &table),
            &table,
            &rules,
            "common/f.txt",
        );
        assert!(
            svc.type_index
                .value_set_values
                .contains("country_flag", "my_flag"),
            "value_set member must be collected on index"
        );

        svc.clear_file("f.txt");
        assert!(
            !svc.type_index
                .value_set_values
                .contains("country_flag", "my_flag"),
            "value_set member must be gone after clear_file"
        );
    }

    #[test]
    fn scripted_locs_tracked_across_index_and_clear() {
        use cwtools_rules::rules_converter::ast_to_ruleset;
        let table = StringTable::new();
        let mut rules = ast_to_ruleset(&parse_string("", &table), &table);
        rules.reindex();

        let mut svc = InfoService::new();
        svc.index_file_with_path(
            "f.txt",
            &parse_string("defined_text = { name = Western_Autocracy_L }", &table),
            &table,
            &rules,
            "common/scripted_localisation/f.txt",
        );
        assert!(
            svc.type_index
                .scripted_loc_index
                .contains("western_autocracy_l"),
            "the LSP index path must collect scripted localisations"
        );

        svc.clear_file("f.txt");
        assert!(
            svc.type_index.scripted_loc_index.is_empty(),
            "clear_file must drop the file's names"
        );
    }

    #[test]
    fn scripted_gui_callbacks_tracked_across_reindex_and_clear() {
        use cwtools_rules::rules_converter::ast_to_ruleset;
        let table = StringTable::new();
        let mut rules = ast_to_ruleset(&parse_string("", &table), &table);
        rules.reindex();
        let mut svc = InfoService::new();

        svc.index_file_with_path(
            "f.txt",
            &parse_string(
                "scripted_gui = { gui = { effects = { Old_Click = { } } } }",
                &table,
            ),
            &table,
            &rules,
            "common/scripted_guis/f.txt",
        );
        assert!(svc.type_index.scripted_gui_index.contains("old_click"));
        let old_fingerprint = svc.export_fingerprint("f.txt");
        assert_ne!(old_fingerprint, 0);
        assert_eq!(svc.export_names("f.txt").count(), 0);

        svc.clear_file("f.txt");
        svc.index_file_with_path(
            "f.txt",
            &parse_string(
                "scripted_gui = { gui = { triggers = { New_Enabled = { } } } }",
                &table,
            ),
            &table,
            &rules,
            "common/scripted_guis/f.txt",
        );
        assert!(!svc.type_index.scripted_gui_index.contains("old_click"));
        assert!(svc.type_index.scripted_gui_index.contains("new_enabled"));
        assert_ne!(svc.export_fingerprint("f.txt"), old_fingerprint);
        assert_eq!(svc.export_names("f.txt").count(), 0);

        svc.clear_file("f.txt");
        assert!(svc.type_index.scripted_gui_index.is_empty());
        assert_eq!(svc.export_fingerprint("f.txt"), 0);
    }
}
