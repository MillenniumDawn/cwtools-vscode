//! Integration tests for the validation crate, linked as one binary so they
//! share `common`. `scope_probe_allocations` stays out because it installs a
//! global allocator.

mod common;

mod alias_recursion_budget;
mod alias_value_set_case;
mod at_constants;
mod basics;
mod cardinality_keys;
mod cardinality_position;
mod clause_single_alias;
mod default_bool;
mod definitions;
mod derived_equipment;
mod dispatch_resolution;
mod duplicate_type_defs;
mod enum_scope_keys;
mod error_if_only_match;
mod event_namespaces;
mod expected_values;
mod file_paths;
mod filepath_texture;
mod gfx_gui_sprites;
mod gui_music_enum_false_positives;
mod inline_script_expansion;
mod leafvalue_cardinality;
mod localisation_field;
mod log_modifiers;
mod mathexpr_codes;
mod misspelled_blocks;
mod modifier_names;
mod modifier_values;
mod nested_subtypes;
mod objecttypes_disambiguation;
mod outer_names;
mod position_resolver;
mod prefixed_names;
mod required_instances;
mod rules_engine_codes;
mod scoped_flags;
mod scripted_effect_params;
mod scripted_gui_names;
mod seg_codes;
mod stellaris_config;
mod structural_codes;
mod subtype_cardinality;
mod subtype_completion_union;
mod subtype_membership;
mod text_blocks;
mod type_routing_and_inline;
mod type_warning_only;
mod unit_texts;
mod unknown_names;
mod value_quote_requirements;
mod var_codes;
mod wrong_subtype;
