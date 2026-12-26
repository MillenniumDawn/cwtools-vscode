//! The equipment variants that HOI4's `create_equipment_variant` makes. The game looks one up by
//! its type and name together, so each type of equipment has a value set of its variants' names.
//! That way they follow the edits of a file, and the cache of a base game holds them.

use std::collections::HashMap;

use cwtools_parser::ast::{ParsedFile, Value};
use cwtools_string_table::string_table::StringTable;

use crate::TypeIndex;
use crate::collect::field_value_from_children;

/// What the name of each of these value sets starts with. The type follows, as it is written.
const SET: &str = "create_equipment_variant ";

/// Add the name of each variant that `file` creates to the value set of its type.
pub(crate) fn collect_equipment_variants(
    file: &ParsedFile,
    table: &StringTable,
    value_sets: &mut HashMap<String, Vec<String>>,
) {
    let arena = &file.arena;
    let effect = table.intern(SET.trim_end()).lower;
    for leaf in arena.leaves.iter().filter(|leaf| leaf.key.lower == effect) {
        let Value::Clause(fields) = &leaf.value else {
            continue;
        };
        let field = |name| field_value_from_children(name, fields, arena, table);
        if let (Some(name), Some(equipment)) = (field("name"), field("type")) {
            let set = format!("{SET}{equipment}");
            value_sets.entry(set).or_default().push(name);
        }
    }
}

impl TypeIndex {
    /// The types that have a variant called exactly `name`, sorted, unless `equipment` is one of
    /// them. A type that a script puts together at run time is as written, such as `[KIND]_2`.
    pub fn other_types_of_variant(&self, equipment: &str, name: &str) -> Vec<&str> {
        let variants = &self.value_set_values;
        if variants.contains(&format!("{SET}{equipment}"), name) {
            return Vec::new();
        }
        let sets = variants.names_with(name);
        let mut types: Vec<&str> = sets.filter_map(|set| set.strip_prefix(SET)).collect();
        if types.iter().any(|t| t.eq_ignore_ascii_case(equipment)) {
            return Vec::new();
        }
        types.sort_unstable();
        types
    }
}
