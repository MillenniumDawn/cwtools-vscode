use cwtools_parser::ast::Value;
use cwtools_string_table::string_table::{StringId, StringTable};
use std::collections::HashMap;

pub mod dynamic_values;
pub mod vanilla_cache;

mod base_game;
mod collect;
mod derived;
mod equipment_variants;
mod file_symbols;
mod files;
mod path_match;
mod province_lists;
mod provinces;
mod type_index;
mod variables;

pub use base_game::{BaseGameFile, BaseGameFiles};
pub use collect::{
    CollectedTypeInstances, CollectedVariablesAndValueSets, InstanceNode, SubtypeCollector,
    collect_scripted_gui_callback_names, collect_scripted_loc_names, collect_type_instances,
    collect_type_instances_with_subtypes, collect_type_value_sets,
    collect_variables_and_value_sets, for_each_instance_node, hash_instance_exports,
    mix_export_symbol, skip_root_key_matches, strip_prefix_ignore_case, type_key_matches,
};
pub use derived::{DerivedNames, DuplicateArchetype, InheritedSubtype, NameOrigin};
pub use file_symbols::FileSymbols;
pub use files::FileIndex;
pub use path_match::{
    NormalizedPath, check_path_dir, check_path_dir_norm, dir_matches_pattern,
    path_contains_segment, path_matcher,
};
pub use province_lists::{
    LowerList, ProvinceCoverage, ProvinceEntry, ProvinceGroup, ProvinceList, ProvinceLists,
    ProvinceSnapshot,
};
pub use provinces::{PROVINCES_ENUM, ProvinceKind, ProvinceTable};
pub use type_index::{ScriptedNameIndex, TypeIndex, TypeInstance, VarIndex};
pub use variables::{
    DefinedVariable, VariableWrite, collect_defined_variables_from_rules, variable_defining_effects,
};

/// Decrement a refcount entry in `map`, removing it when the count reaches 0.
/// Does nothing if the key is absent. Shared by every refcounted name/value
/// index so re-indexing a file drops only its last contribution.
pub(crate) fn dec_ref<K, Q, S>(map: &mut HashMap<K, usize, S>, key: &Q)
where
    K: std::hash::Hash + Eq + std::borrow::Borrow<Q>,
    Q: std::hash::Hash + Eq + ?Sized,
    S: std::hash::BuildHasher,
{
    if let Some(count) = map.get_mut(key) {
        *count -= 1;
        if *count == 0 {
            map.remove(key);
        }
    }
}

/// Resolve a `StringId` to its owned text, returning `""` when interning lost
/// it. For a `StringId` taken from a parsed AST this should never miss, so a
/// debug build trips an assertion to surface the bug; release behaves exactly
/// like the prior `get_string(id).unwrap_or_default()`.
#[inline]
pub(crate) fn get_string_or_empty(table: &StringTable, id: StringId) -> String {
    match table.get_string(id) {
        Some(s) => s,
        None => {
            debug_assert!(
                false,
                "get_string returned None for a StringId from a parsed AST"
            );
            String::new()
        }
    }
}

/// Extract a plain string from a leaf value.
pub fn leaf_value_string(value: &Value, table: &StringTable) -> String {
    match value {
        Value::String(t) | Value::QString(t) => get_string_or_empty(table, t.normal),
        Value::Float(f) => f.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Bool(b) => bool_text(*b).to_string(),
        Value::Clause(_) => String::new(),
    }
}

/// Booleans index as the script spells them, so a lookup with the script text hits.
fn bool_text(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// Call `f` with the leaf value as a `&str`. String-typed values borrow straight
/// from the string table (no allocation); numeric values are formatted into
/// a scratch buffer that is owned by this call. Clauses yield `""`. Internal
/// allocation-free counterpart to [`leaf_value_string`] for the index collectors.
/// For string values, `f` runs under the table's read lock and must not re-enter it.
pub(crate) fn with_leaf_value_str<R>(
    value: &Value,
    table: &StringTable,
    f: impl FnOnce(&str) -> R,
) -> R {
    match value {
        Value::String(t) | Value::QString(t) => {
            // `Some` already invoked `f`; a `None` (out-of-range id) maps to `""`,
            // matching `get_string(..).unwrap_or_default()`.
            let mut f = Some(f);
            match table.with_string(t.normal, |s| (f.take().unwrap())(s)) {
                Some(r) => r,
                None => (f.take().unwrap())(""),
            }
        }
        Value::Float(n) => f(&n.to_string()),
        Value::Int(i) => f(&i.to_string()),
        Value::Bool(b) => f(bool_text(*b)),
        Value::Clause(_) => f(""),
    }
}

#[derive(Debug, Clone, Copy, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct SourceLocation {
    pub line: u32,
    pub col: u16,
    /// End position `(line, col)` of the construct. For a keyed clause it is the
    /// spot just past the closing brace (the parser's `SourceRange.end`), so a
    /// definition's full extent is `(line, col)..end`. Cleanup features (rename a
    /// definition, delete an unreferenced instance) need the whole span, not just
    /// the start. Synthesized locations with no real range use `end == (line,
    /// col)`. Non-optional because the range is always in hand at collection.
    pub end: (u32, u16),
}

/// Whether an index key is a subtype-qualified membership key (`"type.subtype"`,
/// produced by [`SubtypeCollector`]) rather than a plain `type` key. The `.`
/// separator is the discriminator: CWT `type[...]` names are bare identifiers and
/// never contain a dot, so any key with one is a subtype membership entry. Such
/// keys feed `contains` (so `<type.subtype>` references resolve) but are kept out
/// of `name_counts` / document-symbol output. This invariant is relied on in
/// `merge`, `remove_file` and `instances_in_file`, so it lives here in one place.
pub fn is_subtype_key(type_name: &str) -> bool {
    type_name.contains('.')
}

/// The plain type of an index key: `event` for both `event` and `event.country_event`.
pub fn base_type_name(type_name: &str) -> &str {
    type_name.split('.').next().unwrap_or(type_name)
}

/// A saved event target and where it was defined.
#[derive(Debug, Clone)]
pub struct SavedEventTarget {
    pub name: String,
    pub location: SourceLocation,
    /// True = global (`save_global_event_target_as`).
    pub is_global: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bool_values_render_as_script_spelling() {
        let table = StringTable::new();
        for (value, text) in [(true, "yes"), (false, "no")] {
            let value = Value::Bool(value);
            assert_eq!(leaf_value_string(&value, &table), text);
            assert_eq!(with_leaf_value_str(&value, &table, str::to_string), text);
        }
    }
}
