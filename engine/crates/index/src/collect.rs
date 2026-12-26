use cwtools_parser::ast::{Arena, Child, ParsedFile, SourceRange, Value};
use cwtools_parser::unquote;
use cwtools_rules::rules_types::{RuleSet, SkipRootKey, TypeDefinition};
use cwtools_string_table::string_table::StringTable;
use std::collections::{HashMap, HashSet};

use crate::dynamic_values;
use crate::variables::named_variable;
use crate::{
    DefinedVariable, DerivedNames, DuplicateArchetype, FileSymbols, NormalizedPath, SourceLocation,
    TypeIndex, TypeInstance, VariableWrite, check_path_dir_norm, get_string_or_empty,
    leaf_value_string,
};

pub fn skip_root_key_matches(srk: &SkipRootKey, key: &str) -> bool {
    match srk {
        SkipRootKey::SpecificKey(k) => k.eq_ignore_ascii_case(key),
        SkipRootKey::AnyKey => true,
        SkipRootKey::MultipleKeys(keys, match_kind) => {
            keys.iter().any(|k| k.eq_ignore_ascii_case(key)) == match_kind.is_equals()
        }
    }
}

fn type_key_filter_matches(td: &TypeDefinition, key: &str) -> bool {
    match &td.type_key_filter {
        None => true,
        Some((keys, negate)) => {
            let hit = keys.iter().any(|k| k.eq_ignore_ascii_case(key));
            if *negate { !hit } else { hit }
        }
    }
}

fn starts_with_matches(td: &TypeDefinition, key: &str) -> bool {
    match &td.starts_with {
        None => true,
        Some(prefix) => {
            key.len() >= prefix.len()
                && key.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        }
    }
}

// F# `type_key_prefix` compares the type's prefix against a node's own KeyPrefix
fn key_prefix_matches(td: &TypeDefinition, key: &str) -> bool {
    match &td.key_prefix {
        None => true,
        Some(prefix) => {
            key.len() >= prefix.len()
                && key.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        }
    }
}

pub fn type_key_matches(td: &TypeDefinition, key: &str) -> bool {
    type_key_filter_matches(td, key) && starts_with_matches(td, key) && key_prefix_matches(td, key)
}

/// The field name an instance's `## primary` localisation is taken from, when it
/// is an explicit field (e.g. an event's `title = title` -> `Some("title")`).
/// `None` for name-derived (`$`-pattern) keys, which need nothing captured at index time.
fn primary_explicit_loc_field(td: &TypeDefinition) -> Option<&str> {
    td.localisation
        .iter()
        .find(|l| l.primary && l.explicit_field.is_some())
        .and_then(|l| l.explicit_field.as_deref())
}

/// The child fields a type's `## required` localisation entries read their key
/// from (`## required title = title`). Empty for the usual `$`-pattern types, so
/// the per-instance resolution below costs nothing for them.
fn required_explicit_loc_fields(td: &TypeDefinition) -> impl Iterator<Item = &str> {
    td.localisation
        .iter()
        .filter_map(|l| l.required_explicit_field())
}

pub(crate) fn field_value_from_children(
    field_name: &str,
    children: &[Child],
    arena: &Arena,
    table: &StringTable,
) -> Option<String> {
    for child in children {
        if let Child::Leaf(li) = child {
            let leaf = &arena.leaves[*li as usize];
            let matches = table
                .with_string(leaf.key.normal, |k| k.eq_ignore_ascii_case(field_name))
                .unwrap_or(false);
            if matches {
                let v = leaf_value_string(&leaf.value, table);
                let v = unquote(&v);
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn instance_name_from_children(
    td: &TypeDefinition,
    node_key: &str,
    children: &[Child],
    arena: &Arena,
    table: &StringTable,
) -> Option<String> {
    let name = match &td.name_field {
        None => unquote(node_key).to_string(),
        Some(field_name) => field_value_from_children(field_name, children, arena, table)?,
    };
    match &td.name_prefix {
        None => Some(name),
        Some(prefix) => strip_prefix_ignore_case(&name, prefix)
            .filter(|rest| !rest.is_empty())
            .map(str::to_string),
    }
}

/// `name` without `prefix`, compared ignoring ASCII case; `None` when `name`
/// does not begin with it.
pub fn strip_prefix_ignore_case<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
    let head = name.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &name[prefix.len()..])
}

fn walk_skip_root_child<V>(
    td: &TypeDefinition,
    skip_stack: &[SkipRootKey],
    child: &Child,
    arena: &Arena,
    table: &StringTable,
    visit: &mut V,
) where
    V: FnMut(&TypeDefinition, String, &str, &[Child], SourceLocation),
{
    let Some(kc) = arena.keyed_clause(child) else {
        return; // not a keyed clause — skip
    };
    let clause_children = kc.children;
    let location = SourceLocation {
        line: kc.pos.start.line,
        col: kc.pos.start.col,
        end: (kc.pos.end.line, kc.pos.end.col),
    };

    let key = get_string_or_empty(table, kc.key.normal);
    match skip_stack {
        [] => {
            if type_key_matches(td, &key)
                && let Some(name) =
                    instance_name_from_children(td, &key, clause_children, arena, table)
            {
                visit(td, name, &key, clause_children, location);
            }
        }
        [head, tail @ ..] => {
            if skip_root_key_matches(head, &key) {
                for inner_child in clause_children {
                    walk_skip_root_child(td, tail, inner_child, arena, table, visit);
                }
            }
        }
    }
}

pub struct InstanceNode<'a> {
    pub td: &'a TypeDefinition,
    pub name: &'a str,
    pub node_key: &'a str,
    pub children: &'a [Child],
    pub location: SourceLocation,
}

/// Adds the node's subtype memberships to `subtype_instances`, and to
/// `derived.inherited` the ones only the finished index can decide.
pub type SubtypeCollector =
    fn(&RuleSet, &ParsedFile, &InstanceNode, &StringTable, &mut CollectedTypeInstances);

#[derive(Default)]
pub struct CollectedTypeInstances {
    pub instances: HashMap<String, Vec<TypeInstance>>,
    pub subtype_instances: HashMap<String, Vec<TypeInstance>>,
    pub derived: DerivedNames,
}

pub fn for_each_instance_node<F>(
    ruleset: &RuleSet,
    file: &ParsedFile,
    logical_path: &str,
    table: &StringTable,
    f: &mut F,
) where
    F: FnMut(&TypeDefinition, &str, &str, &[Child], SourceLocation),
{
    let np = NormalizedPath::new(logical_path);
    for td in &ruleset.types {
        if td.type_per_file || td.subtypes.is_empty() || !check_path_dir_norm(&td.path_options, &np)
        {
            continue;
        }
        let mut visit =
            |td: &TypeDefinition, name: String, key: &str, children: &[Child], location| {
                f(td, &name, key, children, location);
            };
        for child in &file.root_children {
            walk_skip_root_child(td, &td.skip_root_key, child, &file.arena, table, &mut visit);
        }
    }
}

pub fn mix_export_symbol(parts: &[&str]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in parts {
        p.hash(&mut h);
        0xffu8.hash(&mut h);
    }
    h.finish()
}

/// The type-instance half of a file's export fingerprint. The sum does not depend on the
/// map's order.
pub fn hash_instance_exports(per_type: &HashMap<String, Vec<TypeInstance>>) -> u64 {
    let mut acc: u64 = 0;
    for (ty, instances) in per_type {
        for inst in instances {
            acc = acc.wrapping_add(mix_export_symbol(&["t", ty, &inst.name]));
        }
    }
    acc
}

pub fn collect_type_instances(
    ruleset: &RuleSet,
    file: &ParsedFile,
    logical_path: &str,
    table: &StringTable,
) -> HashMap<String, Vec<TypeInstance>> {
    collect_type_instances_inner(ruleset, file, logical_path, table, None, None)
}

pub fn collect_type_instances_with_subtypes(
    ruleset: &RuleSet,
    file: &ParsedFile,
    logical_path: &str,
    table: &StringTable,
    subtype_hook: SubtypeCollector,
) -> CollectedTypeInstances {
    let mut collected = CollectedTypeInstances::default();
    let instances = collect_type_instances_inner(
        ruleset,
        file,
        logical_path,
        table,
        Some(subtype_hook),
        Some(&mut collected),
    );
    collected.instances = instances;
    collected.derived.duplicates = collect_duplicate_archetypes(ruleset, file, logical_path, table);
    collected
}

const DUPLICATE_ARCHETYPES: &str = "duplicate_archetypes";

/// HOI4's `duplicate_archetypes` entries in `file`, for the types whose
/// instances it holds. The game reads the block itself, so the rules can only
/// index the copies, not the renamed variants they imply.
fn collect_duplicate_archetypes(
    ruleset: &RuleSet,
    file: &ParsedFile,
    logical_path: &str,
    table: &StringTable,
) -> Vec<DuplicateArchetype> {
    let arena = &file.arena;
    let np = NormalizedPath::new(logical_path);
    let mut out = Vec::new();
    for td in &ruleset.types {
        let [head] = td.skip_root_key.as_slice() else {
            continue;
        };
        if !skip_root_key_matches(head, DUPLICATE_ARCHETYPES)
            || !check_path_dir_norm(&td.path_options, &np)
        {
            continue;
        }
        for root in file
            .root_children
            .iter()
            .filter_map(|c| arena.keyed_clause(c))
        {
            if !get_string_or_empty(table, root.key.normal)
                .eq_ignore_ascii_case(DUPLICATE_ARCHETYPES)
            {
                continue;
            }
            for copy in root.children.iter().filter_map(|c| arena.keyed_clause(c)) {
                if let Some(source) =
                    field_value_from_children("archetype", copy.children, arena, table)
                {
                    out.push(DuplicateArchetype {
                        type_name: td.name.clone(),
                        name: unquote(&get_string_or_empty(table, copy.key.normal)).to_string(),
                        source,
                        location: SourceLocation {
                            line: copy.pos.start.line,
                            col: copy.pos.start.col,
                            end: (copy.pos.end.line, copy.pos.end.col),
                        },
                    });
                }
            }
        }
    }
    out
}

const SCRIPTED_LOC_DIRS: [&str; 3] = [
    "scripted_localisation",
    "scripted_localization",
    "scripted_loc",
];

/// The scripted-loc names (`defined_text = { name = X }`) defined in `file`, or empty when
/// its path is not a scripted-loc folder. Read off the file, not a ruleset type: the HOI4
/// config points `type[scripted_loc]` at Stellaris's folder, so every use read as unknown (#348).
pub fn collect_scripted_loc_names(
    file: &ParsedFile,
    logical_path: &str,
    table: &StringTable,
) -> Vec<String> {
    let dir = logical_path.replace('\\', "/").to_ascii_lowercase();
    if !SCRIPTED_LOC_DIRS
        .iter()
        .any(|d| crate::path_contains_segment(&dir, d))
    {
        return Vec::new();
    }
    let arena = &file.arena;
    let mut names = Vec::new();
    for child in &file.root_children {
        let Some(kc) = arena.keyed_clause(child) else {
            continue;
        };
        if let Some(name) = field_value_from_children("name", kc.children, arena, table) {
            names.push(name);
        }
    }
    names
}

pub fn collect_scripted_gui_callback_names(
    file: &ParsedFile,
    logical_path: &str,
    table: &StringTable,
) -> Vec<String> {
    let path = logical_path.replace('\\', "/").to_ascii_lowercase();
    if !crate::path_contains_segment(&path, "common/scripted_guis") {
        return Vec::new();
    }

    let arena = &file.arena;
    let mut names = Vec::new();
    for root_child in &file.root_children {
        let Some(root) = arena.keyed_clause(root_child) else {
            continue;
        };
        let is_scripted_gui_root = table
            .with_string(root.key.normal, |key| {
                key.eq_ignore_ascii_case("scripted_gui")
            })
            .unwrap_or(false);
        if !is_scripted_gui_root {
            continue;
        }
        for gui_child in root.children {
            let Some(gui) = arena.keyed_clause(gui_child) else {
                continue;
            };
            for container_child in gui.children {
                let Some(container) = arena.keyed_clause(container_child) else {
                    continue;
                };
                let is_callback_container = table
                    .with_string(container.key.normal, |key| {
                        key.eq_ignore_ascii_case("effects") || key.eq_ignore_ascii_case("triggers")
                    })
                    .unwrap_or(false);
                if !is_callback_container {
                    continue;
                }
                for callback_child in container.children {
                    let Some(callback) = arena.keyed_clause(callback_child) else {
                        continue;
                    };
                    table.with_string(callback.key.normal, |key| {
                        let name = unquote(key);
                        if !name.is_empty() {
                            names.push(name.to_string());
                        }
                    });
                }
            }
        }
    }
    names
}

#[tracing::instrument(skip_all, name = "collect_type_instances")]
fn collect_type_instances_inner(
    ruleset: &RuleSet,
    file: &ParsedFile,
    logical_path: &str,
    table: &StringTable,
    subtype_hook: Option<SubtypeCollector>,
    mut subtype_out: Option<&mut CollectedTypeInstances>,
) -> HashMap<String, Vec<TypeInstance>> {
    let mut result: HashMap<String, Vec<TypeInstance>> = HashMap::new();

    let np = NormalizedPath::new(logical_path);
    for td in &ruleset.types {
        if !check_path_dir_norm(&td.path_options, &np) {
            continue;
        }

        let mut instances: Vec<TypeInstance> = Vec::new();

        if td.type_per_file {
            // Normalize separators first: the LSP on Windows derives logical paths with
            // backslashes, else the stem becomes the whole path and references like
            // `load_oob = "MY_OOB"` flag as false positives.
            let norm = logical_path.replace('\\', "/");
            let name = norm
                .rsplit('/')
                .next()
                .unwrap_or(norm.as_str())
                .trim_end_matches(".txt")
                .trim_end_matches(".gfx")
                .trim_end_matches(".gui")
                .to_string();
            instances.push(TypeInstance {
                name,
                location: SourceLocation {
                    line: 1,
                    col: 0,
                    end: (1, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            });
        } else {
            let arena = &file.arena;
            let node_hook = if td.subtypes.is_empty() {
                None
            } else {
                subtype_hook
            };
            let mut visit = |td: &TypeDefinition,
                             name: String,
                             node_key: &str,
                             clause_children: &[Child],
                             location| {
                // Capture the explicit-field primary loc key (e.g. an event's `title`)
                // so hover can resolve the localized title cross-file.
                let primary_loc_key = primary_explicit_loc_field(td).and_then(|field| {
                    field_value_from_children(field, clause_children, arena, table)
                });
                // Same read for the `## required` explicit-field entries, whose
                // keys CW100 checks for existence.
                let required_loc_keys: Vec<String> = required_explicit_loc_fields(td)
                    .filter_map(|field| {
                        field_value_from_children(field, clause_children, arena, table)
                    })
                    .collect();
                if let (Some(hook), Some(out)) = (node_hook, subtype_out.as_deref_mut()) {
                    let node = InstanceNode {
                        td,
                        name: &name,
                        node_key,
                        children: clause_children,
                        location,
                    };
                    hook(ruleset, file, &node, table, out);
                }
                instances.push(TypeInstance {
                    name,
                    location,
                    primary_loc_key,
                    required_loc_keys,
                });
            };
            for child in &file.root_children {
                walk_skip_root_child(td, &td.skip_root_key, child, arena, table, &mut visit);
            }
        }

        if !instances.is_empty() {
            result.entry(td.name.clone()).or_default().extend(instances);
        }
    }

    result
}

/// Add the names that a type's own fields give value sets, such as `slot = value_set[idea_slot]`
/// in HOI4 idea categories, `idea_token` in the `advisor` blocks of a character or the variables
/// of a scripted GUI's `dynamic_lists`. Only the file's instances of that type count, so the
/// same key elsewhere adds nothing.
pub fn collect_type_value_sets(
    ruleset: &RuleSet,
    file: &ParsedFile,
    logical_path: &str,
    table: &StringTable,
    out: &mut CollectedVariablesAndValueSets,
) {
    let np = NormalizedPath::new(logical_path);
    let arena = &file.arena;
    let mut add = |ns: &str, name: &str, pos: SourceRange| {
        if ns == "variable" {
            out.variables.extend(named_variable(name.to_string(), pos));
        } else {
            dynamic_values::push_member(&mut out.value_sets, ns.to_string(), name);
        }
    };
    for (&type_idx, fields) in ruleset.type_value_set_fields() {
        let td = &ruleset.types[type_idx];
        if !check_path_dir_norm(&td.path_options, &np) {
            continue;
        }
        let mut read_body = |children: &[Child]| {
            dynamic_values::collect_value_set_block(fields, children, arena, table, &mut add);
        };
        if td.type_per_file {
            read_body(&file.root_children);
            continue;
        }
        let mut visit =
            |_: &TypeDefinition, _: String, _: &str, children: &[Child], _| read_body(children);
        for child in &file.root_children {
            walk_skip_root_child(td, &td.skip_root_key, child, arena, table, &mut visit);
        }
    }
}

#[derive(Default)]
pub struct CollectedVariablesAndValueSets {
    pub variables: Vec<DefinedVariable>,
    pub value_sets: HashMap<String, Vec<String>>,
}

/// Collect a file's `set_variable`-style definitions and its value-set members
/// in one walk. `var_effects` names the variable-defining effects, and an empty
/// set means there are none. The definitions come in source order.
pub fn collect_variables_and_value_sets(
    file: &ParsedFile,
    ruleset: &RuleSet,
    table: &StringTable,
    var_effects: Option<&HashSet<String>>,
) -> CollectedVariablesAndValueSets {
    let var_effects = var_effects.filter(|effects| !effects.is_empty());
    let vs_active = !ruleset.value_set_effects().is_empty();
    let mut out = CollectedVariablesAndValueSets::default();
    if var_effects.is_some() || vs_active {
        walk_variables_and_value_sets(
            &file.root_children,
            file,
            ruleset,
            table,
            var_effects,
            vs_active,
            &mut out,
        );
    }
    out
}

fn walk_variables_and_value_sets(
    children: &[Child],
    file: &ParsedFile,
    ruleset: &RuleSet,
    table: &StringTable,
    var_effects: Option<&HashSet<String>>,
    vs_active: bool,
    out: &mut CollectedVariablesAndValueSets,
) {
    let arena = &file.arena;
    for child in children {
        let leaf = match child {
            Child::Leaf(li) => &arena.leaves[*li as usize],
            // An unkeyed block, such as one entry of a doctrine's `milestones`.
            Child::LeafValue(li) => {
                if let Value::Clause(ch) = &arena.leaf_values[*li as usize].value {
                    walk_variables_and_value_sets(
                        ch,
                        file,
                        ruleset,
                        table,
                        var_effects,
                        vs_active,
                        out,
                    );
                }
                continue;
            }
            _ => continue,
        };

        if let Some(effects) = var_effects
            && let Value::Clause(ch) = &leaf.value
        {
            let effect = table
                .with_string(leaf.key.lower, |key| {
                    effects.contains(key).then(|| {
                        let outputs = ruleset
                            .value_set_effect_fields()
                            .get(key)
                            .map_or(&[][..], Vec::as_slice);
                        let write = VariableWrite::of_effect(key, outputs);
                        (outputs, write, ruleset.effect_holds_effects(key))
                    })
                })
                .flatten();
            if let Some((outputs, write, holds_effects)) = effect {
                let mut found = Vec::new();
                crate::variables::extract_set_variable_defs_block(
                    ch,
                    arena,
                    table,
                    outputs,
                    holds_effects,
                    &mut found,
                );
                // `create_entity = { id = 5 }` names an entity, not a variable.
                found.retain(|variable| {
                    !outputs.iter().any(|(field, ns)| {
                        !matches!(ns.as_str(), "variable" | "array")
                            && variable.name.eq_ignore_ascii_case(field)
                    })
                });
                out.variables.extend(
                    found
                        .into_iter()
                        .map(|variable| DefinedVariable { write, ..variable }),
                );
            }
        }

        // Value-set collector: per-leaf member capture. A `variable`-namespace
        // block returns `ns == "variable"`, marking a subtree the value-set walk
        // must not descend into.
        let ns = if vs_active {
            dynamic_values::value_set_leaf(leaf, file, ruleset, table, &mut out.value_sets)
        } else {
            None
        };

        // `set_variable_to_random = my_var`
        if var_effects.is_some()
            && ns.as_deref() == Some("variable")
            && matches!(leaf.value, Value::String(_) | Value::QString(_))
        {
            let write = table.with_string(leaf.key.lower, |effect| {
                let set = ruleset.value_set_effects().get(effect)?.text_set.as_deref();
                (set == Some("variable")).then(|| VariableWrite::of_effect(effect, &[]))
            });
            let variable = named_variable(leaf_value_string(&leaf.value, table), leaf.pos);
            if let (Some(write), Some(variable)) = (write.flatten(), variable) {
                out.variables.push(DefinedVariable { write, ..variable });
            }
        }

        if let Value::Clause(ch) = &leaf.value {
            let is_var_ns = ns.as_deref() == Some("variable");
            // The set-variable walk descends into every clause; the value-set walk
            // descends into every clause but a `variable`-namespace block.
            let descend = var_effects.is_some() || (vs_active && !is_var_ns);
            let vs_child = vs_active && !is_var_ns;
            let outer = (vs_child && dynamic_values::is_meta_effect(leaf, table))
                .then(|| std::mem::take(&mut out.value_sets));
            if descend {
                walk_variables_and_value_sets(ch, file, ruleset, table, var_effects, vs_child, out);
            }
            if let Some(outer) = outer {
                let mut inner = std::mem::replace(&mut out.value_sets, outer);
                dynamic_values::fill_parameters(ch, arena, table, &mut inner);
                for (set, names) in inner {
                    out.value_sets.entry(set).or_default().extend(names);
                }
            }
        }
    }
}

pub fn index_discovered_files(
    files: impl IntoIterator<Item = cwtools_file_manager::file_manager::ParsedFile>,
    ruleset: &RuleSet,
    table: &StringTable,
    var_effects: Option<&HashSet<String>>,
    subtype_collector: Option<SubtypeCollector>,
) -> TypeIndex {
    use rayon::prelude::*;

    let files: Vec<cwtools_file_manager::file_manager::ParsedFile> = files.into_iter().collect();

    let per_file: Vec<(String, FileSymbols)> = files
        .into_par_iter()
        .map(|file| {
            let path = cwtools_file_manager::path_identity(&file.path).into_owned();
            // Workspace-scan files, always parsed on the base table.
            let pf = ParsedFile::new(file.arena, file.root_children, vec![]);
            let types = match subtype_collector {
                Some(hook) => collect_type_instances_with_subtypes(
                    ruleset,
                    &pf,
                    &file.logical_path,
                    table,
                    hook,
                ),
                None => CollectedTypeInstances {
                    instances: collect_type_instances(ruleset, &pf, &file.logical_path, table),
                    ..CollectedTypeInstances::default()
                },
            };
            let symbols =
                FileSymbols::collect(ruleset, &pf, &file.logical_path, table, var_effects, types);
            (path, symbols)
        })
        .collect();

    let mut index = TypeIndex::new();
    for (path, symbols) in per_file {
        index.merge_file_symbols(&path, symbols, false);
    }
    index.materialize_derived();
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_types::PathOptions;

    fn type_def(name: &str, path: &str) -> TypeDefinition {
        TypeDefinition {
            name: name.to_string(),
            name_field: None,
            path_options: PathOptions {
                paths: vec![path.to_string()],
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

    fn ruleset_with(td: TypeDefinition) -> RuleSet {
        let mut rs = RuleSet::new();
        rs.types.push(td);
        rs
    }

    fn names(result: &HashMap<String, Vec<TypeInstance>>, ty: &str) -> Vec<String> {
        let mut v: Vec<String> = result
            .get(ty)
            .map(|is| is.iter().map(|i| i.name.clone()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn key_prefix_filters_and_keeps_name_intact() {
        let source = "MY_thing = { } my_other = { } NOPE_thing = { }";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let mut td = type_def("thing", "common/things");
        td.key_prefix = Some("MY_".to_string());
        let rs = ruleset_with(td);

        let result = collect_type_instances(&rs, &parsed, "common/things/00_things.txt", &table);
        assert_eq!(names(&result, "thing"), vec!["MY_thing", "my_other"]);
    }

    #[test]
    fn name_prefix_keeps_only_prefixed_names_and_drops_the_prefix() {
        let source = r#"spriteTypes = {
            spriteType = { name = "GFX_idea_first" }
            spriteType = { name = gfx_IDEA_second }
            spriteType = { name = "GFX_focus_other" }
            spriteType = { name = "GFX_idea_" }
        }"#;
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let mut td = type_def("idea_picture", "interface");
        td.name_field = Some("name".to_string());
        td.name_prefix = Some("GFX_idea_".to_string());
        td.skip_root_key = vec![SkipRootKey::SpecificKey("spriteTypes".to_string())];
        let rs = ruleset_with(td);

        let result = collect_type_instances(&rs, &parsed, "interface/ideas.gfx", &table);
        assert_eq!(names(&result, "idea_picture"), vec!["first", "second"]);
    }

    #[test]
    fn boolean_name_field_is_indexed_by_its_script_spelling() {
        let table = StringTable::new();
        let parsed = parse_string("a = { id = yes } b = { id = no }", &table);

        let mut td = type_def("thing", "common/things");
        td.name_field = Some("id".to_string());
        let rs = ruleset_with(td);

        let result = collect_type_instances(&rs, &parsed, "common/things/00_things.txt", &table);
        assert_eq!(names(&result, "thing"), vec!["no", "yes"]);

        let mut index = TypeIndex::new();
        index.merge("file:///things.txt", result);
        assert!(index.contains("thing", "yes"));
        assert!(index.contains("thing", "no"));
        assert!(!index.contains("thing", "true"));
    }

    #[test]
    fn no_key_prefix_collects_all() {
        let source = "MY_thing = { } NOPE_thing = { }";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let rs = ruleset_with(type_def("thing", "common/things"));

        let result = collect_type_instances(&rs, &parsed, "common/things/00_things.txt", &table);
        assert_eq!(names(&result, "thing"), vec!["MY_thing", "NOPE_thing"]);
    }

    #[cfg(unix)]
    #[cfg_attr(
        target_os = "macos",
        ignore = "macOS rejects non-UTF-8 filenames with EILSEQ"
    )]
    #[test]
    fn non_utf8_paths_keep_distinct_file_index_entries() {
        use std::os::unix::ffi::OsStringExt;

        let root = tempfile::tempdir().unwrap();
        let first_path = root
            .path()
            .join(std::ffi::OsString::from_vec(b"same\x80.txt".to_vec()));
        let second_path = root
            .path()
            .join(std::ffi::OsString::from_vec(b"same\x81.txt".to_vec()));
        assert_ne!(first_path, second_path);
        assert_eq!(
            first_path.file_name().unwrap().to_string_lossy(),
            second_path.file_name().unwrap().to_string_lossy(),
            "the fixture paths must collide under lossy display",
        );
        std::fs::write(&first_path, "first = { }").unwrap();
        std::fs::write(&second_path, "second = { }").unwrap();

        let table = StringTable::new();
        let first = parse_string("first = { }", &table);
        let second = parse_string("second = { }", &table);
        let files = [
            cwtools_file_manager::file_manager::ParsedFile {
                path: first_path.clone(),
                logical_path: "common/things/first.txt".into(),
                arena: first.arena,
                root_children: first.root_children,
                errors: first.errors,
            },
            cwtools_file_manager::file_manager::ParsedFile {
                path: second_path.clone(),
                logical_path: "common/things/second.txt".into(),
                arena: second.arena,
                root_children: second.root_children,
                errors: second.errors,
            },
        ];
        let mut ruleset = ruleset_with(type_def("thing", "common/things"));
        ruleset.reindex();
        let index = index_discovered_files(files, &ruleset, &table, None, None);

        let first_key = cwtools_file_manager::path_identity(&first_path);
        let second_key = cwtools_file_manager::path_identity(&second_path);
        assert_ne!(first_key, second_key);
        let first_names: Vec<_> = index
            .instances_in_file(&first_key)
            .into_iter()
            .map(|(_, instance)| instance.name.as_str())
            .collect();
        let second_names: Vec<_> = index
            .instances_in_file(&second_key)
            .into_iter()
            .map(|(_, instance)| instance.name.as_str())
            .collect();
        assert_eq!(first_names, ["first"]);
        assert_eq!(second_names, ["second"]);
    }

    // An instance's location spans its whole definition: the start is the key, the end
    // is just past the closing brace. Cleanup features (rename/delete a definition) need
    // the full extent, so a multi-line clause must record an end on the brace's line.
    #[test]
    fn instance_location_end_is_closing_brace() {
        let source = "thing_a = {\n    x = 1\n}";
        let table = StringTable::new();
        let parsed = parse_string(source, &table);

        let rs = ruleset_with(type_def("thing", "common/things"));
        let result = collect_type_instances(&rs, &parsed, "common/things/00_things.txt", &table);

        let inst = &result.get("thing").expect("thing instances")[0];
        assert_eq!(inst.name, "thing_a");
        assert_eq!((inst.location.line, inst.location.col), (1, 0));
        assert_eq!(
            inst.location.end,
            (3, 1),
            "end must point just past the closing brace on line 3"
        );
        assert_ne!(
            (inst.location.line, inst.location.col),
            inst.location.end,
            "a multi-line definition has a non-degenerate span"
        );
    }

    // ── Scripted localisations, collected by path (#348) ──────────────────────

    const DEFINED_TEXT: &str = r#"
defined_text = {
	name = TUR_PKK_bases_name
	text = { localization_key = a_key }
}
defined_text = {
	name = "Western_Autocracy_L"
	text = { localization_key = b_key }
}
"#;

    fn scripted_locs_at(path: &str) -> Vec<String> {
        let table = StringTable::new();
        let parsed = parse_string(DEFINED_TEXT, &table);
        collect_scripted_loc_names(&parsed, path, &table)
    }

    #[test]
    fn scripted_loc_names_come_from_the_folder() {
        assert_eq!(
            scripted_locs_at("common/scripted_localisation/99_TUR.txt"),
            vec!["TUR_PKK_bases_name", "Western_Autocracy_L"],
            "the name field is the instance name, and quotes are stripped"
        );
    }

    #[test]
    fn scripted_loc_folder_spellings_all_match() {
        for dir in [
            "common/scripted_localisation",
            "common/scripted_localization",
            "common/scripted_loc",
        ] {
            assert_eq!(
                scripted_locs_at(&format!("{dir}/defs.txt")).len(),
                2,
                "{dir} must be recognised"
            );
        }
    }

    #[test]
    fn scripted_loc_matches_whole_segments_only() {
        for path in [
            "common/ideas/99_TUR_scripted_localization.txt",
            "common/scripted_localisations/defs.txt",
            "common/scripted_effects/00_effects.txt",
        ] {
            assert!(
                scripted_locs_at(path).is_empty(),
                "{path} must not be read as a scripted-loc folder"
            );
        }
    }

    #[test]
    fn scripted_loc_folder_nested_under_dlc_matches() {
        assert_eq!(
            scripted_locs_at("dlc/dlc042/common/scripted_localisation/defs.txt").len(),
            2
        );
    }

    #[test]
    fn scripted_loc_skips_a_definition_with_no_name() {
        let table = StringTable::new();
        let parsed = parse_string("defined_text = { text = { localization_key = a } }", &table);
        assert!(
            collect_scripted_loc_names(&parsed, "common/scripted_localisation/x.txt", &table)
                .is_empty()
        );
    }

    #[test]
    fn scripted_gui_collects_only_direct_callback_keys() {
        let source = r#"
scripted_gui = {
    outer_gui = {
        effects = {
            First_Click = { nested_effect = { unrelated = yes } }
        }
        triggers = {
            SECOND_ENABLED = { nested_trigger = yes }
        }
        visible = { unrelated_visible_key = yes }
        properties = { effects = { unrelated_nested_key = { } } }
    }
}
unrelated_root = {
    fake_gui = { effects = { unrelated_root_callback = { } } }
}
"#;
        let table = StringTable::new();
        let parsed = parse_string(source, &table);
        let names = collect_scripted_gui_callback_names(
            &parsed,
            "common/scripted_guis/example.txt",
            &table,
        );

        assert_eq!(names, vec!["First_Click", "SECOND_ENABLED"]);
    }

    #[test]
    fn scripted_gui_matches_nested_dlc_path_but_not_unrelated_folders() {
        let table = StringTable::new();
        let parsed = parse_string(
            "scripted_gui = { gui = { effects = { callback = { } } } }",
            &table,
        );
        assert_eq!(
            collect_scripted_gui_callback_names(
                &parsed,
                "dlc/dlc042/common/scripted_guis/example.txt",
                &table,
            ),
            vec!["callback"]
        );
        for path in [
            "common/scripted_gui/example.txt",
            "common/scripted_guis_extra/example.txt",
            "interface/scripted_guis/example.txt",
        ] {
            assert!(
                collect_scripted_gui_callback_names(&parsed, path, &table).is_empty(),
                "{path} must not be read as the scripted-GUI folder"
            );
        }
    }

    // ── Variables and value sets, one walk ────────────────────────────────────

    // The two separate walks the fused one replaced, kept as its reference.
    fn reference_variables(
        children: &[Child],
        arena: &Arena,
        ruleset: &RuleSet,
        table: &StringTable,
        effects: &HashSet<String>,
        out: &mut Vec<DefinedVariable>,
    ) {
        for child in children {
            let (key, value) = match child {
                Child::Leaf(li) => {
                    let leaf = &arena.leaves[*li as usize];
                    let key = table.get_string(leaf.key.normal).unwrap_or_default();
                    let key = key.to_ascii_lowercase();
                    let effect = ruleset.value_set_effects().get(&key);
                    if !effects.is_empty()
                        && effect.and_then(|e| e.text_set.as_deref()) == Some("variable")
                    {
                        let name = leaf_value_string(&leaf.value, table);
                        out.extend(named_variable(name, leaf.pos));
                    }
                    (key, &leaf.value)
                }
                Child::LeafValue(li) => (String::new(), &arena.leaf_values[*li as usize].value),
                _ => continue,
            };
            let Value::Clause(ch) = value else {
                continue;
            };
            if effects.contains(&key) {
                let outputs = ruleset.value_set_effect_fields().get(&key);
                crate::variables::extract_set_variable_defs_block(
                    ch,
                    arena,
                    table,
                    outputs.map_or(&[], Vec::as_slice),
                    ruleset.effect_holds_effects(&key),
                    out,
                );
            }
            reference_variables(ch, arena, ruleset, table, effects, out);
        }
    }

    fn reference_value_sets(
        children: &[Child],
        file: &ParsedFile,
        ruleset: &RuleSet,
        table: &StringTable,
        out: &mut HashMap<String, Vec<String>>,
    ) {
        for child in children {
            let leaf = match child {
                Child::Leaf(li) => &file.arena.leaves[*li as usize],
                Child::LeafValue(li) => {
                    if let Value::Clause(sub) = &file.arena.leaf_values[*li as usize].value {
                        reference_value_sets(sub, file, ruleset, table, out);
                    }
                    continue;
                }
                _ => continue,
            };
            let ns = dynamic_values::value_set_leaf(leaf, file, ruleset, table, out);
            if let Value::Clause(sub) = &leaf.value
                && ns.as_deref() != Some("variable")
            {
                reference_value_sets(sub, file, ruleset, table, out);
            }
        }
    }

    type VariableRow = (String, Option<String>, u32, u16, (u32, u16));

    fn variable_rows(defs: &[DefinedVariable]) -> Vec<VariableRow> {
        defs.iter()
            .map(|d| {
                let SourceLocation { line, col, end } = d.location;
                (d.name.clone(), d.value.clone(), line, col, end)
            })
            .collect()
    }

    #[test]
    fn fused_walk_matches_the_separate_walks() {
        use crate::variable_defining_effects;
        use cwtools_rules::rules_converter::ast_to_ruleset;

        const RULES: &str = r#"
alias[effect:set_variable] = {
    var = value_set[variable]
    value = int_variable_field
}
alias[effect:set_temp_variable] = {
    value_set[variable] = int_variable_field
}
alias[effect:set_variable_to_random] = value_set[variable]
alias[effect:set_country_flag] = value_set[country_flag]
alias[effect:set_country_flag] = {
    flag = value_set[country_flag]
    value = int
}
alias[effect:for_each_loop] = {
    array = scalar
    value = value_set[variable]
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:for_loop_effect] = {
    start = int
    value = value_set[variable]
    alias_name[effect] = alias_match_left[effect]
}
alias[trigger:find_highest_in_array] = {
    array = scalar
    value = value_set[variable]
    index = value_set[variable]
}
alias[effect:add_to_array] = {
    array = value_set[array]
    value = scalar
}
alias[effect:add_to_array] = {
    value_set[array] = scalar
}
"#;
        const SCRIPT: &str = r#"
first = {
    set_country_flag = plain_flag
    set_variable = { var = outer_var value = 1 }
    set_temp_variable = { shorthand_var = 2 }
    set_variable_to_random = random_var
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
third = {
    for_each_loop = { array = members value = member set_country_flag = loop_flag }
    for_loop_effect = { start = 1 value = counter var:member = { set_country_flag = in_block } }
    for_loop_effect = { start = 1 set_variable = { var = in_loop } }
    find_highest_in_array = { array = scores value = top_score index = i }
    add_to_array = { array = ROOT.long_form value = 1 }
    add_to_array = { global.short_form = 1 }
    milestones = {
        { set_variable = { var = in_unkeyed_block } set_country_flag = unkeyed_flag }
    }
}
"#;
        let table = StringTable::new();
        let with_value_sets = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let without_value_sets = RuleSet::new();
        let file = parse_string(SCRIPT, &table);
        let effects = variable_defining_effects(&with_value_sets);
        let no_effects = HashSet::new();

        for ruleset in [&with_value_sets, &without_value_sets] {
            for var_effects in [Some(&effects), Some(&no_effects), None] {
                let fused = collect_variables_and_value_sets(&file, ruleset, &table, var_effects);

                let mut variables = Vec::new();
                if let Some(effects) = var_effects {
                    reference_variables(
                        &file.root_children,
                        &file.arena,
                        ruleset,
                        &table,
                        effects,
                        &mut variables,
                    );
                }
                let mut value_sets = HashMap::new();
                if !ruleset.value_set_effects().is_empty() {
                    reference_value_sets(
                        &file.root_children,
                        &file,
                        ruleset,
                        &table,
                        &mut value_sets,
                    );
                }

                assert_eq!(
                    variable_rows(&fused.variables),
                    variable_rows(&variables),
                    "variables, in order"
                );
                assert_eq!(fused.value_sets, value_sets, "value sets, in order");
            }
        }

        let both =
            collect_variables_and_value_sets(&file, &with_value_sets, &table, Some(&effects));
        let names: Vec<_> = both.variables.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "outer_var",
                "shorthand_var",
                "random_var",
                "nested_var",
                "holder",
                "deep_var",
                "in_flag_block",
                "member",
                "counter",
                "in_loop",
                "top_score",
                "ROOT.long_form",
                "global.short_form",
                "in_unkeyed_block"
            ],
            "the loops and the search only name their outputs"
        );
        assert_eq!(both.value_sets["array"], ["long_form", "global.short_form"]);
        assert_eq!(
            both.value_sets["country_flag"],
            [
                "plain_flag",
                "block_flag",
                "nested_flag",
                "flagged",
                "loop_flag",
                "in_block",
                "unkeyed_flag"
            ],
            "hidden_flag sits inside a variable-namespace block"
        );
    }

    #[test]
    fn a_definition_records_how_its_effect_writes_the_variable() {
        const RULES: &str = r#"
alias[effect:set_variable] = { value_set[variable] = scalar }
alias[effect:add_to_variable] = { value_set[variable] = scalar }
alias[effect:set_temp_variable] = { value_set[variable] = scalar }
alias[effect:add_to_temp_variable] = { value_set[variable] = scalar }
alias[effect:add_to_array] = { value_set[variable] = scalar }
alias[effect:remove_from_array] = { value_set[variable] = scalar }
alias[effect:for_each_loop] = {
    array = scalar
    value = value_set[variable]
    index = value_set[variable]
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:create_entity] = {
    id = value_set[entity_id]
    var = value_set[variable]
}
"#;
        const SCRIPT: &str = r#"
my_effect = {
    create_entity = { id = 1 }
    set_variable = { kept = 1 }
    ADD_TO_VARIABLE = { grown = 1 }
    set_temp_variable = { passing = 1 }
    add_to_temp_variable = { passing_grown = 1 }
    add_to_array = { filled = 1 }
    remove_from_array = { emptied = 1 }
    for_each_loop = { array = xs value = in_loop set_variable = { kept_in_loop = 1 } }
}
"#;
        let table = StringTable::new();
        let ruleset =
            cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(RULES, &table), &table);
        let effects = crate::variable_defining_effects(&ruleset);
        let file = parse_string(SCRIPT, &table);
        let found =
            collect_variables_and_value_sets(&file, &ruleset, &table, Some(&effects)).variables;
        for (name, changes, local) in [
            ("kept", false, false),
            ("grown", true, false),
            ("passing", false, true),
            ("passing_grown", true, true),
            ("filled", false, false),
            ("emptied", true, false),
            ("in_loop", false, true),
            ("kept_in_loop", false, false),
        ] {
            let definition = found.iter().find(|d| d.name == name).expect(name);
            assert_eq!(definition.write, VariableWrite { changes, local }, "{name}");
        }
        assert!(found.iter().all(|d| d.name != "id"), "an entity's id");
    }

    #[test]
    fn type_value_sets_are_read_from_nested_blocks() {
        // #1821: advisors sit in blocks of a character, or of one of its instances.
        let table = StringTable::new();
        let rs = cwtools_rules::rules_converter::ast_to_ruleset(
            &parse_string(
                r#"
types = {
	type[character] = {
		path = "game/common/characters"
		skip_root_key = characters
	}
}
character = {
	name = scalar
	advisor = {
		idea_token = value_set[advisor_token]
	}
	instance = {
		advisor = {
			idea_token = value_set[advisor_token]
		}
	}
}
"#,
                &table,
            ),
            &table,
        );
        let file = parse_string(
            "characters = {\n\tTAG_x = {\n\t\tidea_token = outside\n\t\tadvisor = { idea_token = one }\n\t\tadvisor = { idea_token = two }\n\t\tinstance = { advisor = { idea_token = three } }\n\t}\n}\n",
            &table,
        );
        let mut got = CollectedVariablesAndValueSets::default();
        collect_type_value_sets(&rs, &file, "common/characters/TAG.txt", &table, &mut got);
        assert_eq!(
            got.value_sets,
            HashMap::from([(
                "advisor_token".to_string(),
                ["one", "two", "three"].map(String::from).to_vec()
            )])
        );
    }

    #[test]
    fn type_value_sets_are_read_from_lists() {
        let table = StringTable::new();
        let rs = cwtools_rules::rules_converter::ast_to_ruleset(
            &parse_string(
                r#"
types = { type[ai_equipment] = { path = "game/common/ai_equipment" } }
ai_equipment = {
	roles = { value_set[ai_equipment_roles] }
	blocked_for = { scalar }
}
"#,
                &table,
            ),
            &table,
        );
        let file = parse_string(
            "GER_tanks = {\n\troles = { medium_armor \"heavy_armor\" }\n\tblocked_for = { ITA }\n}\n",
            &table,
        );
        let mut got = CollectedVariablesAndValueSets::default();
        collect_type_value_sets(&rs, &file, "common/ai_equipment/a.txt", &table, &mut got);
        assert_eq!(
            got.value_sets,
            HashMap::from([(
                "ai_equipment_roles".to_string(),
                ["medium_armor", "heavy_armor"].map(String::from).to_vec()
            )])
        );
    }

    #[test]
    fn type_value_sets_come_from_the_types_own_files() {
        // #1798: `slot = value_set[idea_slot]` sits in a subtype of a type body, which the
        // effect-keyed value-set walk never reads.
        let table = StringTable::new();
        let rs = cwtools_rules::rules_converter::ast_to_ruleset(
            &parse_string(
                r#"
types = {
	type[idea_category] = {
		path = "game/common/idea_tags"
		skip_root_key = idea_categories
		subtype[slot] = {
			slot = scalar
		}
	}
}
idea_category = {
	cost = int
	subtype[slot] = {
		slot = value_set[idea_slot]
	}
	tracker = value_set[variable]
}
"#,
                &table,
            ),
            &table,
        );
        let tags = parse_string(
            "idea_categories = {\n\tpolitical = {\n\t\tslot = corruption\n\t\tslot = \"education_budget\"\n\t\tcost = 150\n\t\ttracker = x\n\t}\n}\n",
            &table,
        );
        let mut got = CollectedVariablesAndValueSets::default();
        collect_type_value_sets(&rs, &tags, "common/idea_tags/00_idea.txt", &table, &mut got);
        assert_eq!(
            got.value_sets,
            HashMap::from([(
                "idea_slot".to_string(),
                vec!["corruption".to_string(), "education_budget".to_string()]
            )])
        );
        let variables: Vec<_> = got.variables.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(variables, ["x"]);

        // The same text outside the type's folder adds nothing.
        let mut elsewhere = CollectedVariablesAndValueSets::default();
        collect_type_value_sets(
            &rs,
            &tags,
            "common/ideas/00_idea.txt",
            &table,
            &mut elsewhere,
        );
        assert!(elsewhere.value_sets.is_empty() && elsewhere.variables.is_empty());
    }

    #[test]
    fn a_type_block_under_a_free_key_names_variables() {
        let table = StringTable::new();
        let rs = cwtools_rules::rules_converter::ast_to_ruleset(
            &parse_string(
                r#"
types = {
	type[scripted_gui] = {
		path = "game/common/scripted_guis"
		skip_root_key = scripted_gui
	}
}
scripted_gui = {
	dynamic_lists = {
		header = scalar
		value[grid_box] = {
			index = value_set[variable]
			value = value_set[variable]
		}
	}
}
"#,
                &table,
            ),
            &table,
        );
        let file = parse_string(
            "scripted_gui = {
	my_gui = {
		dynamic_lists = {
			header = { index = outside }
			my_grid = { index = my_i value = v }
			other_grid = { value = my_v }
		}
	}
}
",
            &table,
        );
        let mut got = CollectedVariablesAndValueSets::default();
        collect_type_value_sets(&rs, &file, "common/scripted_guis/a.txt", &table, &mut got);
        let named: Vec<_> = got
            .variables
            .iter()
            .map(|v| (v.name.as_str(), v.location.line))
            .collect();
        assert_eq!(named, [("my_i", 5), ("my_v", 6)]);
    }
}
