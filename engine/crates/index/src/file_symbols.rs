//! What one script file adds to a [`TypeIndex`]: collected in parallel, one file at a time,
//! then merged. The CLI, the base game index and the language server share it, so they cannot
//! disagree about what a file defines.

use std::collections::{HashMap, HashSet};

use cwtools_parser::ast::ParsedFile;
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::StringTable;

use crate::equipment_variants::collect_equipment_variants;
use crate::{
    CollectedTypeInstances, CollectedVariablesAndValueSets, DefinedVariable, ProvinceList,
    TypeIndex, collect_scripted_gui_callback_names, collect_scripted_loc_names,
    collect_type_value_sets, collect_variables_and_value_sets, dynamic_values,
};

#[derive(Default)]
pub struct FileSymbols {
    pub types: CollectedTypeInstances,
    pub variables: Vec<DefinedVariable>,
    pub value_sets: HashMap<String, Vec<String>>,
    pub complex_enum_values: HashMap<String, Vec<String>>,
    pub scripted_locs: Vec<String>,
    pub scripted_guis: Vec<String>,
    /// Filled by the caller: only the HOI4 checks know how to read the lists.
    pub provinces: Option<ProvinceList>,
}

impl FileSymbols {
    /// `types` come from the caller, which picks how subtypes are decided.
    pub fn collect(
        ruleset: &RuleSet,
        ast: &ParsedFile,
        logical_path: &str,
        table: &StringTable,
        var_effects: Option<&HashSet<String>>,
        types: CollectedTypeInstances,
    ) -> Self {
        let mut names = collect_variables_and_value_sets(ast, ruleset, table, var_effects);
        collect_type_value_sets(ruleset, ast, logical_path, table, &mut names);
        collect_equipment_variants(ast, table, &mut names.value_sets);
        let CollectedVariablesAndValueSets {
            variables,
            value_sets,
        } = names;
        Self {
            types,
            variables,
            value_sets,
            complex_enum_values: dynamic_values::collect_complex_enum_values(
                ruleset,
                ast,
                logical_path,
                table,
            ),
            scripted_locs: collect_scripted_loc_names(ast, logical_path, table),
            scripted_guis: collect_scripted_gui_callback_names(ast, logical_path, table),
            provinces: None,
        }
    }
}

impl TypeIndex {
    /// Add a file's symbols. With `base_game` (the game itself or a parent mod) its
    /// definitions resolve but do not count as the workspace's own. Province lists of such a
    /// file are skipped, because the province snapshot reads them.
    pub fn merge_file_symbols(&mut self, uri: &str, symbols: FileSymbols, base_game: bool) {
        let CollectedTypeInstances {
            instances,
            subtype_instances,
            derived,
        } = symbols.types;
        self.merge_from(uri, instances, base_game);
        if !subtype_instances.is_empty() {
            self.merge_from(uri, subtype_instances, base_game);
        }
        self.merge_derived(uri, derived);
        for variable in &symbols.variables {
            self.var_index.add_name(&variable.name);
        }
        self.value_set_values.merge_file(uri, symbols.value_sets);
        self.complex_enum_values
            .merge_file(uri, symbols.complex_enum_values);
        self.scripted_loc_index
            .merge_file(uri, symbols.scripted_locs);
        self.scripted_gui_index
            .merge_file(uri, symbols.scripted_guis);
        if !base_game && let Some(provinces) = symbols.provinces {
            self.province_lists.merge_file(uri, provinces);
        }
    }
}
