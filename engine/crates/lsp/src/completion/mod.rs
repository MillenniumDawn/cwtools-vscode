mod builders;
mod cwt;
mod filter;
mod loc_keys;
mod request;
mod resolve;
mod scope_names;
mod snippets;

pub(crate) use builders::{
    BuildFilter, apply_label_details, completions_from_rules_with, constant_items,
    root_type_snippets, value_rules_need_loc_keys, variable_names,
};
pub use builders::{
    ValueCompletionSets, completions_from_rules, expanded_modifier_scopes, value_completions,
};
pub use loc_keys::{LocKeyIndex, select_loc_keys};
pub(crate) use scope_names::loc_completions;

pub use filter::{CONTEXT_CAP, CONTEXT_COMPLETE_THRESHOLD, prepare_context_items};
pub(crate) use filter::{
    anchor_items, anchor_names, best_matches, filter_by_token, sort_for_kind, subsequence_match,
};
pub(crate) use snippets::generate_node_snippet;

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use tower_lsp::lsp_types::{CompletionItem, CompletionItemKind, InsertTextFormat};

    use cwtools_rules::rules_types::{
        EnumDefinition, NewField, NewRule, Options, PathOptions, RootRule, RuleSet, RuleType,
        TypeDefinition, ValueType,
    };

    use super::filter::filter_and_cap;
    use super::*;
    use crate::navigation::test_rules::{bool_enum_ruleset, make_leaf_rule};

    #[test]
    fn test_completions_from_rules_enum() {
        let rs = bool_enum_ruleset();
        let info = cwtools_info::InfoService::new();

        let rules = if let Some(RootRule::TypeRule(_, (RuleType::NodeRule { rules, .. }, _))) =
            rs.root_rules.first()
        {
            rules.as_ref()
        } else {
            panic!("expected TypeRule");
        };

        let items = completions_from_rules(
            rules,
            &rs,
            &info,
            "stellaris",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;

        let kind_item = items.iter().find(|i| i.label == "kind");
        assert!(
            kind_item.is_some(),
            "expected 'kind' completion, got: {:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
        let kind = kind_item.unwrap();
        assert_eq!(kind.insert_text_format, Some(InsertTextFormat::SNIPPET));
        let snippet = kind.insert_text.as_deref().unwrap_or("");
        assert!(snippet.contains("alpha"), "snippet: {}", snippet);

        let active_item = items.iter().find(|i| i.label == "active");
        assert!(active_item.is_some(), "expected 'active' completion");
        let active = active_item.unwrap();
        let asnip = active.insert_text.as_deref().unwrap_or("");
        assert!(asnip.contains("yes"), "active snippet: {}", asnip);
    }

    #[test]
    fn test_completion_scalar_key_inserts_equals() {
        // A plain field (scalar/int/type value) must autocomplete to `name = `,
        // not a bare `name` (cwtools-vscode#16).
        let rs = bool_enum_ruleset();
        let info = cwtools_info::InfoService::new();
        let first_root = rs.root_rules.first().expect("expected root rule");
        let rules: &[(RuleType, cwtools_rules::rules_types::Options)] = match first_root {
            RootRule::TypeRule(_, (RuleType::NodeRule { rules, .. }, _)) => rules.as_ref(),
            _ => panic!("expected TypeRule"),
        };
        let items = completions_from_rules(
            rules,
            &rs,
            &info,
            "stellaris",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;
        let name = items
            .iter()
            .find(|i| i.label == "name")
            .expect("name completion");
        let snip = name.insert_text.as_deref().unwrap_or("");
        assert!(
            snip.starts_with("name = "),
            "scalar key should insert 'name = ', got: {:?}",
            name.insert_text
        );
    }

    #[test]
    fn test_completion_items_have_kind_aware_sort_text() {
        let rs = bool_enum_ruleset();
        let info = cwtools_info::InfoService::new();
        let first_root = rs.root_rules.first().expect("expected root rule");
        let rules: &[(RuleType, cwtools_rules::rules_types::Options)] =
            if let RootRule::TypeRule(_, (RuleType::NodeRule { rules, .. }, _)) = first_root {
                rules.as_ref()
            } else {
                panic!("expected TypeRule");
            };
        let items = completions_from_rules(
            rules,
            &rs,
            &info,
            "stellaris",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;
        assert!(!items.is_empty(), "expected some completions");
        for item in &items {
            assert!(
                item.sort_text.is_some(),
                "completion {:?} has no sortText, will sort alphabetically",
                item.label
            );
        }
        let mut sorted = items.clone();
        sorted.sort_by(|a, b| {
            a.sort_text
                .as_deref()
                .unwrap()
                .cmp(b.sort_text.as_deref().unwrap())
        });
        let first = sorted.first().unwrap();
        assert_eq!(
            first.kind,
            Some(CompletionItemKind::FIELD),
            "first item by sort should be a concrete field, got {:?}",
            first.label
        );
    }

    #[test]
    fn test_completion_sort_key_buckets() {
        assert_eq!(
            sort_for_kind(Some(CompletionItemKind::FIELD), "x"),
            Some("1_x".to_string())
        );
        assert_eq!(
            sort_for_kind(Some(CompletionItemKind::STRUCT), "x"),
            Some("2_x".to_string())
        );
        assert_eq!(
            sort_for_kind(Some(CompletionItemKind::KEYWORD), "x"),
            Some("3_x".to_string())
        );
        assert_eq!(
            sort_for_kind(Some(CompletionItemKind::ENUM_MEMBER), "x"),
            Some("4_x".to_string())
        );
        assert_eq!(
            sort_for_kind(Some(CompletionItemKind::VALUE), "x"),
            Some("5_x".to_string())
        );
        assert_eq!(
            sort_for_kind(Some(CompletionItemKind::REFERENCE), "x"),
            Some("6_x".to_string())
        );
        assert_eq!(
            sort_for_kind(Some(CompletionItemKind::CONSTANT), "x"),
            Some("7_x".to_string())
        );
        assert_eq!(
            sort_for_kind(Some(CompletionItemKind::FUNCTION), "x"),
            Some("8_x".to_string())
        );
        assert_eq!(
            sort_for_kind(Some(CompletionItemKind::TEXT), "x"),
            Some("9_x".to_string())
        );
        assert_eq!(sort_for_kind(None, "x"), None);
    }

    #[test]
    fn test_generate_node_snippet_no_required_fields() {
        let rs = bool_enum_ruleset();
        let snippet = generate_node_snippet("my_block", &[], &rs);
        assert!(snippet.contains("my_block = {"), "got: {}", snippet);
        assert!(
            snippet.contains("$0"),
            "expected cursor $0, got: {}",
            snippet
        );
    }

    #[test]
    fn test_generate_node_snippet_with_required_bool() {
        let rs = bool_enum_ruleset();
        let required_rules = vec![(
            RuleType::LeafRule {
                left: NewField::SpecificField("active".to_string()),
                right: NewField::ValueField(ValueType::Bool),
            },
            Options {
                min: 1,
                ..Options::default()
            },
        )];
        let snippet = generate_node_snippet("my_type", &required_rules, &rs);
        assert!(snippet.contains("my_type = {"), "got: {}", snippet);
        assert!(
            snippet.contains("active"),
            "expected 'active' in snippet: {}",
            snippet
        );
        assert!(
            snippet.contains("yes") || snippet.contains("${1"),
            "expected bool placeholder: {}",
            snippet
        );
    }

    #[test]
    fn test_generate_node_snippet_with_required_enum() {
        let rs = bool_enum_ruleset();
        let required_rules = vec![(
            RuleType::LeafRule {
                left: NewField::SpecificField("kind".to_string()),
                right: NewField::ValueField(ValueType::Enum("my_enum".to_string())),
            },
            Options {
                min: 1,
                ..Options::default()
            },
        )];
        let snippet = generate_node_snippet("my_type", &required_rules, &rs);
        assert!(
            snippet.contains("alpha"),
            "expected enum choices in snippet: {}",
            snippet
        );
    }

    #[test]
    fn test_generate_node_snippet_ignores_optional_fields() {
        let rs = bool_enum_ruleset();
        let rules = vec![
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("required_field".to_string()),
                    right: NewField::ValueField(ValueType::Bool),
                },
                Options {
                    min: 1,
                    ..Options::default()
                },
            ),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("optional_field".to_string()),
                    right: NewField::ValueField(ValueType::Bool),
                },
                Options {
                    min: 0,
                    ..Options::default()
                },
            ),
        ];
        let snippet = generate_node_snippet("my_type", &rules, &rs);
        assert!(
            snippet.contains("required_field"),
            "should have required: {}",
            snippet
        );
        assert!(
            !snippet.contains("optional_field"),
            "should not have optional: {}",
            snippet
        );
    }

    fn alias_effect_ruleset() -> RuleSet {
        let mut rs = RuleSet::new();
        rs.aliases.push((
            "effect:if".to_string(),
            (
                RuleType::NodeRule {
                    left: NewField::SpecificField("alias[effect:if]".to_string()),
                    rules: [
                        (
                            RuleType::NodeRule {
                                left: NewField::SpecificField("limit".to_string()),
                                rules: [].into(),
                            },
                            Options {
                                min: 1,
                                ..Options::default()
                            },
                        ),
                        (
                            RuleType::LeafRule {
                                left: NewField::AliasField("effect".to_string()),
                                right: NewField::AliasField("effect".to_string()),
                            },
                            Options::default(),
                        ),
                    ]
                    .into(),
                },
                Options::default(),
            ),
        ));
        rs.aliases.push((
            "effect:add_political_power".to_string(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("alias[effect:add_political_power]".to_string()),
                    right: NewField::ScalarField,
                },
                Options::default(),
            ),
        ));
        rs.reindex();
        rs
    }

    fn effect_alias_usage() -> Vec<NewRule> {
        vec![(
            RuleType::LeafRule {
                left: NewField::AliasField("effect".to_string()),
                right: NewField::AliasField("effect".to_string()),
            },
            Options::default(),
        )]
    }

    #[test]
    fn alias_block_effect_completes_to_block_with_required_child() {
        let rs = alias_effect_ruleset();
        let info = cwtools_info::InfoService::new();
        let rules = effect_alias_usage();
        let items = completions_from_rules(
            &rules,
            &rs,
            &info,
            "hoi4",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;

        let if_item = items
            .iter()
            .find(|i| i.label == "if")
            .expect("'if' completion");
        assert_eq!(if_item.insert_text_format, Some(InsertTextFormat::SNIPPET));
        let snip = if_item.insert_text.as_deref().unwrap_or("");
        assert!(snip.starts_with("if = {"), "if snippet: {}", snip);
        assert!(
            snip.contains("limit ="),
            "if snippet missing limit: {}",
            snip
        );
    }

    #[test]
    fn alias_value_effect_completes_with_equals() {
        let rs = alias_effect_ruleset();
        let info = cwtools_info::InfoService::new();
        let rules = effect_alias_usage();
        let items = completions_from_rules(
            &rules,
            &rs,
            &info,
            "hoi4",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;

        let appp = items
            .iter()
            .find(|i| i.label == "add_political_power")
            .expect("'add_political_power' completion");
        assert_eq!(appp.insert_text_format, Some(InsertTextFormat::SNIPPET));
        let snip = appp.insert_text.as_deref().unwrap_or("");
        assert!(
            snip.starts_with("add_political_power = "),
            "value-effect snippet: {}",
            snip
        );
        assert!(!snip.contains('\n'), "should not be a block: {}", snip);
        assert!(!snip.contains("= {"), "should not open a clause: {}", snip);
    }

    // ── #94: control-flow keys must not sink below scope-matched effects ─────

    fn scoped_effect_ruleset() -> RuleSet {
        let mut rs = RuleSet::new();
        let recursive_body = || {
            vec![(
                RuleType::LeafRule {
                    left: NewField::AliasField("effect".to_string()),
                    right: NewField::AliasField("effect".to_string()),
                },
                Options::default(),
            )]
        };
        rs.aliases.push((
            "effect:if".to_string(),
            (
                RuleType::NodeRule {
                    left: NewField::SpecificField("alias[effect:if]".to_string()),
                    rules: recursive_body().into(),
                },
                Options {
                    required_scopes: vec!["any".to_string()],
                    ..Options::default()
                },
            ),
        ));
        rs.aliases.push((
            "effect:else".to_string(),
            (
                RuleType::NodeRule {
                    left: NewField::SpecificField("alias[effect:else]".to_string()),
                    rules: recursive_body().into(),
                },
                Options::default(),
            ),
        ));
        rs.aliases.push((
            "effect:add_political_power".to_string(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("alias[effect:add_political_power]".to_string()),
                    right: NewField::ScalarField,
                },
                Options {
                    required_scopes: vec!["country".to_string()],
                    ..Options::default()
                },
            ),
        ));
        rs.reindex();
        rs
    }

    pub(crate) fn country_registry() -> cwtools_game::scope_registry::ScopeRegistry {
        cwtools_game::scope_registry::ScopeRegistry::from_config(
            &[cwtools_game::scope_registry::ScopeInput {
                name: "Country".to_string(),
                aliases: vec!["country".to_string()],
                is_subscope_of: Vec::new(),
            }],
            &[],
            cwtools_game::constants::Game::Stellaris,
        )
    }

    #[test]
    fn control_flow_effects_rank_with_scope_matched_effects() {
        // In a country-scope effect block every `## scope = country` effect ranks in the
        // top bucket, and `if`/`else` (valid in ANY scope) must not sink below them (#94).
        let rs = scoped_effect_ruleset();
        let info = cwtools_info::InfoService::new();
        let reg = country_registry();
        let country = reg.id_of("country").expect("country scope");
        let items = completions_from_rules(
            &effect_alias_usage(),
            &rs,
            &info,
            "stellaris",
            &HashSet::new(),
            &Default::default(),
            Some(&reg),
            Some(country),
            "",
        )
        .0;
        let sort = |label: &str| {
            items
                .iter()
                .find(|i| i.label == label)
                .unwrap_or_else(|| panic!("no '{}' item", label))
                .sort_text
                .clone()
                .expect("sort_text")
        };
        let plain = sort("add_political_power");
        assert!(plain.starts_with("0_"), "scope match bucket: {}", plain);
        for label in ["if", "else"] {
            let s = sort(label);
            assert!(
                s.starts_with("0_"),
                "'{}' must rank with scope-matched effects, got sort_text {:?}",
                label,
                s
            );
        }
    }

    #[test]
    fn typed_token_ranks_exact_match_first_and_survives_cap() {
        // A capped list must keep and lead with the exact match for the typed token, even
        // when >cap better-bucketed items match it, or typing `if` in a big effect block
        // buries or drops `if` (#94).
        let mut items: Vec<CompletionItem> = (0..1500)
            .map(|i| {
                let label = format!("ai_f_{:04}", i);
                CompletionItem {
                    sort_text: Some(format!("0_{}", label)),
                    label,
                    ..Default::default()
                }
            })
            .collect();
        items.push(CompletionItem {
            label: "if".to_string(),
            sort_text: Some("3_if".to_string()),
            ..Default::default()
        });
        items.push(CompletionItem {
            label: "iff_prefixed".to_string(),
            sort_text: Some("3_iff_prefixed".to_string()),
            ..Default::default()
        });
        let (filtered, dropped) = filter_and_cap(items, "if", 1000);
        assert!(dropped);
        assert_eq!(filtered.len(), 1000);
        assert_eq!(filtered[0].label, "if", "exact match must lead");
        assert_eq!(
            filtered[1].label, "iff_prefixed",
            "prefix match ranks ahead of subsequence matches"
        );
    }

    #[test]
    fn test_root_type_snippets_path_match() {
        let rs = bool_enum_ruleset();
        let items = root_type_snippets(&rs, "events/test.txt");
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert!(
            labels.contains(&"my_type") || !labels.is_empty(),
            "expected type items: {:?}",
            labels
        );
    }

    #[test]
    fn root_snippets_keep_matching_types_in_declaration_order() {
        let mut rs = bool_enum_ruleset();
        rs.types[0].path_options.path_strict = true;
        let mut other = rs.types[0].clone();
        other.name = "other".into();
        other.path_options.path_file = Some("other.txt".into());
        rs.types.push(other);
        rs.reindex();
        let labels = |path| {
            root_type_snippets(&rs, path)
                .into_iter()
                .map(|item| item.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(r"DLC\pack/Events\OTHER.txt"), ["my_type", "other"]);
        assert_eq!(labels("events/a.txt"), ["my_type"]);
        assert!(labels("events/sub/other.txt").is_empty());
    }

    #[test]
    fn test_root_type_snippets_path_mismatch() {
        let rs = bool_enum_ruleset();
        let items = root_type_snippets(&rs, "common/foo.txt");
        assert!(
            items.is_empty(),
            "should not offer types for wrong path, got: {:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
    }

    // ── #67: bool trigger alias must insert `key = ${yes/no}` ────────────────

    fn bool_trigger_ruleset() -> RuleSet {
        let mut rs = RuleSet::new();
        rs.aliases.push((
            "trigger:always".to_string(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("alias[trigger:always]".to_string()),
                    right: NewField::ValueField(ValueType::Bool),
                },
                Options::default(),
            ),
        ));
        rs.reindex();
        rs
    }

    #[test]
    fn alias_bool_trigger_completes_with_equals_and_yesno() {
        // #67: `alias[trigger:always] = bool` must complete to `always = ${1|yes,no|}$0`,
        // not a bare `${1|yes,no|}` with no `=`.
        let rs = bool_trigger_ruleset();
        let info = cwtools_info::InfoService::new();
        let rules = vec![(
            RuleType::LeafRule {
                left: NewField::AliasField("trigger".to_string()),
                right: NewField::AliasField("trigger".to_string()),
            },
            Options::default(),
        )];
        let items = completions_from_rules(
            &rules,
            &rs,
            &info,
            "hoi4",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;

        let always = items
            .iter()
            .find(|i| i.label == "always")
            .expect("'always' completion missing");
        let snip = always.insert_text.as_deref().unwrap_or("");
        assert!(
            snip.starts_with("always = "),
            "bool trigger must insert 'always = ', got: {:?}",
            always.insert_text
        );
        // #77: pin the corrected shape `always = ${1|yes,no|}$0`. A choice on the final
        // `$0` tab stop (`${0|…|}`) is inserted literally by VS Code, so the choice must
        // sit on tab stop 1 with a trailing `$0`.
        assert!(
            snip.contains("${1|") && snip.ends_with("$0") && !snip.contains("${0|"),
            "bool trigger must use a non-zero choice tab stop ending in $0, got: {:?}",
            always.insert_text
        );
        assert!(
            snip.contains("yes") && snip.contains("no"),
            "bool trigger must offer yes/no choices, got: {:?}",
            always.insert_text
        );
    }

    // ── #77: has_dlc enum snippet — tab stops, escaping, quoting ──────────────

    fn dlc_enum_ruleset() -> RuleSet {
        let mut rs = RuleSet::new();
        rs.enums.push(EnumDefinition {
            key: "dlc".to_string(),
            description: String::new(),
            values: vec![
                "Together for Victory".to_string(),
                "No Compromise, No Surrender".to_string(),
                "expansion:foo".to_string(),
                "base_game".to_string(),
            ],
        });
        rs.aliases.push((
            "trigger:has_dlc".to_string(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("alias[trigger:has_dlc]".to_string()),
                    right: NewField::ValueField(ValueType::Enum("dlc".to_string())),
                },
                Options::default(),
            ),
        ));
        rs.reindex();
        rs
    }

    #[test]
    fn alias_dlc_enum_snippet_escapes_and_quotes_choices() {
        // #77: an enum alias must complete to `has_dlc = ${1|...|}$0`: a choice on tab
        // stop 1 (not the unsupported `$0`), with each choice value quoted when it has
        // whitespace and its delimiters escaped.
        let rs = dlc_enum_ruleset();
        let info = cwtools_info::InfoService::new();
        let rules = vec![(
            RuleType::LeafRule {
                left: NewField::AliasField("trigger".to_string()),
                right: NewField::AliasField("trigger".to_string()),
            },
            Options::default(),
        )];
        let items = completions_from_rules(
            &rules,
            &rs,
            &info,
            "hoi4",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;

        let has_dlc = items
            .iter()
            .find(|i| i.label == "has_dlc")
            .expect("'has_dlc' completion missing");
        assert_eq!(has_dlc.insert_text_format, Some(InsertTextFormat::SNIPPET));
        let snip = has_dlc.insert_text.as_deref().unwrap_or("");
        assert!(
            snip.starts_with("has_dlc = ${1|"),
            "must be a choice on tab stop 1, got: {:?}",
            has_dlc.insert_text
        );
        assert!(
            snip.ends_with("|}$0"),
            "must end with a trailing $0, got: {:?}",
            has_dlc.insert_text
        );
        assert!(
            snip.contains("\"Together for Victory\""),
            "multi-word value must be quoted, got: {:?}",
            has_dlc.insert_text
        );
        assert!(
            snip.contains("\"No Compromise\\, No Surrender\""),
            "embedded comma must be escaped and value quoted, got: {:?}",
            has_dlc.insert_text
        );
        assert!(
            snip.contains("base_game") && !snip.contains("\"base_game\""),
            "bare identifier must stay unquoted, got: {:?}",
            has_dlc.insert_text
        );
    }

    #[test]
    fn value_completions_enum_quotes_spaced_values() {
        // #77: at a value position, an enum member with whitespace inserts quoted (so it
        // parses as one token); a bare identifier inserts as its label.
        let rs = dlc_enum_ruleset();
        let info = cwtools_info::InfoService::new();
        let value_rules = vec![(
            RuleType::LeafValueRule {
                right: NewField::ValueField(ValueType::Enum("dlc".to_string())),
            },
            Options::default(),
        )];
        let items = value_completions(
            &value_rules,
            &rs,
            &info,
            None,
            "hoi4",
            ValueCompletionSets {
                modifier_keys: &HashSet::new(),
                modifier_scopes: &Default::default(),
                loc_keys: &HashSet::new(),
                constants: &[],
            },
            None,
            "",
        )
        .0;

        let spaced = items
            .iter()
            .find(|i| i.label == "Together for Victory")
            .expect("spaced enum value missing");
        assert_eq!(
            spaced.insert_text.as_deref(),
            Some("\"Together for Victory\""),
            "spaced value must insert quoted, got: {:?}",
            spaced.insert_text
        );
        let bare = items
            .iter()
            .find(|i| i.label == "base_game")
            .expect("bare enum value missing");
        assert_eq!(
            bare.insert_text, None,
            "bare identifier must not carry a quoted insert_text, got: {:?}",
            bare.insert_text
        );
    }

    // ── #64: type-pattern alias expands to type instances ────────────────────

    fn scripted_effect_alias_ruleset() -> RuleSet {
        let mut rs = RuleSet::new();
        rs.types.push(TypeDefinition {
            name: "scripted_effect".to_string(),
            name_field: None,
            path_options: PathOptions {
                paths: vec!["common/scripted_effects".to_string()],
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
        });
        rs.aliases.push((
            "effect:<scripted_effect>".to_string(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("alias[effect:<scripted_effect>]".to_string()),
                    right: NewField::SpecificField("yes".to_string()),
                },
                Options::default(),
            ),
        ));
        rs.reindex();
        rs
    }

    #[test]
    fn alias_type_pattern_expands_to_instances() {
        // #64: type-pattern aliases like `alias[effect:<scripted_effect>] = yes`
        let rs = scripted_effect_alias_ruleset();
        let mut info = cwtools_info::InfoService::new();
        let mut per_type: std::collections::HashMap<String, Vec<cwtools_info::TypeInstance>> =
            std::collections::HashMap::new();
        per_type.insert(
            "scripted_effect".to_string(),
            vec![cwtools_info::TypeInstance {
                name: "my_special_effect".to_string(),
                location: cwtools_info::SourceLocation {
                    line: 1,
                    col: 0,
                    end: (1, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            }],
        );
        Arc::make_mut(&mut info.type_index).merge("file:///scripted_effects/se.txt", per_type);

        let rules = vec![(
            RuleType::LeafRule {
                left: NewField::AliasField("effect".to_string()),
                right: NewField::AliasField("effect".to_string()),
            },
            Options::default(),
        )];
        let items = completions_from_rules(
            &rules,
            &rs,
            &info,
            "hoi4",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;

        assert!(
            items.iter().any(|i| i.label == "my_special_effect"),
            "type-pattern alias must expand to type instances, got: {:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
        assert!(
            !items.iter().any(|i| i.label == "<scripted_effect>"),
            "raw pattern placeholder must not appear in labels, got: {:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
        let item = items
            .iter()
            .find(|i| i.label == "my_special_effect")
            .unwrap();
        let snip = item.insert_text.as_deref().unwrap_or("");
        assert!(
            snip.contains("= yes"),
            "scripted_effect snippet should contain '= yes', got: {:?}",
            item.insert_text
        );
    }

    // ── #65: alias_keys_field[modifier] must emit modifier keys ──────────────

    #[test]
    fn alias_keys_field_emits_modifier_keys() {
        // #65: a rule with `alias_keys_field[modifier]` on its left side (as in
        // `dynamic_modifier` blocks) must offer modifier keys as completions.
        let mut rs = bool_enum_ruleset(); // arbitrary ruleset with reindex() called
        for name in ["my_modifier", "other_mod"] {
            rs.modifiers.push((name.to_string(), "country".to_string()));
        }
        let info = cwtools_info::InfoService::new();
        let modifier_keys = cwtools_validation::build_modifier_keys(&rs, &info.type_index);
        let modifier_scopes = expanded_modifier_scopes(&rs, &info.type_index);
        let rules = vec![(
            RuleType::LeafRule {
                left: NewField::AliasValueKeysField("modifier".to_string()),
                right: NewField::ValueField(ValueType::Float {
                    min: -1e8,
                    max: 1e8,
                }),
            },
            Options::default(),
        )];
        let items = completions_from_rules(
            &rules,
            &rs,
            &info,
            "hoi4",
            &modifier_keys,
            &modifier_scopes,
            None,
            None,
            "",
        )
        .0;

        assert!(
            items.iter().any(|i| i.label == "my_modifier"),
            "alias_keys_field[modifier] must offer modifier keys, got: {:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
        assert!(
            items.iter().any(|i| i.label == "other_mod"),
            "alias_keys_field[modifier] must offer all modifier keys, got: {:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
    }

    #[test]
    fn type_generated_modifier_keys_are_completed() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let (mut ruleset, _errors) = cwtools_rules::ruleset_loader::load_ruleset_from_dir(
            cwtools_test_support::stellaris_config(),
            &table,
            cwtools_file_manager::file_manager::ScanBudget::default(),
        );
        ruleset
            .types
            .iter_mut()
            .find(|td| td.name == "job")
            .expect("pinned Stellaris config should declare type[job]")
            .modifiers
            .extend([
                cwtools_rules::rules_types::TypeModifier {
                    prefix: String::new(),
                    suffix: String::new(),
                    is_template: true,
                    category: "Planets".to_string(),
                    documentation: None,
                    explicit: false,
                },
                cwtools_rules::rules_types::TypeModifier {
                    prefix: String::new(),
                    suffix: String::new(),
                    is_template: false,
                    category: "Planets".to_string(),
                    documentation: None,
                    explicit: false,
                },
            ]);
        let mut type_index = cwtools_info::TypeIndex::new();
        type_index.merge(
            "file:///game/common/pop_jobs/00_jobs.txt",
            std::collections::HashMap::from([(
                "job".to_string(),
                vec![cwtools_info::TypeInstance {
                    name: "farmer".to_string(),
                    location: cwtools_info::SourceLocation {
                        line: 0,
                        col: 0,
                        end: (0, 0),
                    },
                    primary_loc_key: None,
                    required_loc_keys: Vec::new(),
                }],
            )]),
        );
        let modifier_keys = cwtools_validation::build_modifier_keys(&ruleset, &type_index);
        let modifier_scopes = expanded_modifier_scopes(&ruleset, &type_index);
        // Validation accepts the first set and completion offers the second.
        assert_eq!(
            modifier_scopes.keys().cloned().collect::<HashSet<_>>(),
            modifier_keys
        );
        let registry = cwtools_validation::build_scope_registry_arc(
            &ruleset,
            Some(cwtools_game::constants::Game::Stellaris),
        )
        .expect("the pinned Stellaris scope configuration should load");
        let info = cwtools_info::InfoService::new();
        let rules = vec![(
            RuleType::LeafRule {
                left: NewField::AliasValueKeysField("modifier".to_string()),
                right: NewField::ValueField(ValueType::Float {
                    min: -1e8,
                    max: 1e8,
                }),
            },
            Options::default(),
        )];

        let sort_text_in = |scope: &str| {
            let scope_id = registry
                .id_of(scope)
                .unwrap_or_else(|| panic!("pinned Stellaris scope `{scope}` should resolve"));
            let items = completions_from_rules(
                &rules,
                &ruleset,
                &info,
                "stellaris",
                &modifier_keys,
                &modifier_scopes,
                Some(registry.as_ref()),
                Some(scope_id),
                "job_farmer",
            )
            .0;
            items
                .iter()
                .find(|item| item.label == "job_farmer_add")
                .unwrap_or_else(|| panic!("generated modifier missing in `{scope}` completions"))
                .sort_text
                .clone()
        };

        // The pinned `Planets` category supports both planet and country
        // contexts. Ship is outside that category and must rank below them.
        assert_eq!(sort_text_in("Planet"), Some("0_job_farmer_add".to_string()));
        assert_eq!(
            sort_text_in("Country"),
            Some("0_job_farmer_add".to_string())
        );
        assert_eq!(sort_text_in("Ship"), Some("z_job_farmer_add".to_string()));

        let bare_items = completions_from_rules(
            &rules,
            &ruleset,
            &info,
            "stellaris",
            &modifier_keys,
            &modifier_scopes,
            Some(registry.as_ref()),
            registry.id_of("Planet"),
            "farmer",
        )
        .0;
        assert!(
            bare_items.iter().any(|item| item.label == "farmer"),
            "a bare `$` template should complete its type instance"
        );
        assert!(
            !bare_items.iter().any(|item| item.label == "planets"),
            "a plain non-template modifier declaration should remain excluded"
        );
    }

    #[test]
    fn type_generated_scopes_preserve_global_collision_metadata() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let ruleset = cwtools_rules::rules_converter::ast_to_ruleset(
            &cwtools_parser::parser::parse_string(
                r#"
types = { type[job] = {
    modifiers = {
        "job_$_add" = Planets
        "job_$_cost" = Planets
    }
} }
modifier_categories = {
    Planets = { supported_scopes = { planet } }
    Countries = { supported_scopes = { country } }
}
modifiers = {
    job_farmer_add = UnknownCategory
    job_farmer_cost = Countries
}
"#,
                &table,
            ),
            &table,
        );
        let mut type_index = cwtools_info::TypeIndex::new();
        type_index.merge(
            "file:///game/common/pop_jobs/00_jobs.txt",
            std::collections::HashMap::from([(
                "job".to_string(),
                vec![cwtools_info::TypeInstance {
                    name: "farmer".to_string(),
                    location: cwtools_info::SourceLocation {
                        line: 0,
                        col: 0,
                        end: (0, 0),
                    },
                    primary_loc_key: None,
                    required_loc_keys: Vec::new(),
                }],
            )]),
        );

        let scopes = expanded_modifier_scopes(&ruleset, &type_index);
        assert!(scopes["job_farmer_add"].scopes.is_empty());
        assert_eq!(scopes["job_farmer_cost"].scopes.as_ref(), ["country"]);
    }

    #[test]
    fn expanded_modifier_scopes_share_one_list_across_templates_per_category() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let mut ruleset = cwtools_rules::rules_converter::ast_to_ruleset(
            &cwtools_parser::parser::parse_string(
                r#"
types = { type[job] = {
    path = "game/common/jobs"
    modifiers = { "job_$_add" = Planets }
} }
enums = { enum[resource] = { food minerals } }
modifier_categories = {
    Planets = { supported_scopes = { planet country } }
}
modifiers = {
    population = Planets
    enum[resource]_output = Planets
}
"#,
                &table,
            ),
            &table,
        );
        ruleset
            .modifiers
            .push(("<job>_cost".to_string(), "Planets".to_string()));
        let jobs = cwtools_parser::parser::parse_string("farmer = { } miner = { }", &table);
        let mut index = cwtools_info::TypeIndex::new();
        index.merge(
            "file:///game/common/jobs/jobs.txt",
            cwtools_info::collect_type_instances(&ruleset, &jobs, "common/jobs/jobs.txt", &table),
        );
        let scopes = expanded_modifier_scopes(&ruleset, &index);
        let planets = &scopes["population"].scopes;
        assert_eq!(planets.as_ref(), ["planet", "country"]);
        for key in [
            "food_output",
            "minerals_output",
            "farmer_cost",
            "miner_cost",
            "job_farmer_add",
            "job_miner_add",
        ] {
            assert!(
                Arc::ptr_eq(planets, &scopes[key].scopes),
                "separate list for {key}"
            );
        }
    }

    #[test]
    fn enum_modifiers_rank_by_their_category_scopes() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let ruleset = cwtools_rules::rules_converter::ast_to_ruleset(
            &cwtools_parser::parser::parse_string(
                r#"
enums = { enum[branch] = { army navy } }
modifier_categories = {
    Countries = { supported_scopes = { country } }
}
modifiers = {
    enum[branch]_cost_factor = Countries
    enum[project_tag]_speed_factor = Countries
    unscoped = UnknownCategory
}
"#,
                &table,
            ),
            &table,
        );
        let mut type_index = cwtools_info::TypeIndex::new();
        type_index.complex_enum_values.merge_file(
            "file:///game/common/special_projects/project_tags/tags.txt",
            std::collections::HashMap::from([(
                "project_tag".to_string(),
                vec!["sp_tag_Radar".to_string()],
            )]),
        );
        let modifier_keys = cwtools_validation::build_modifier_keys(&ruleset, &type_index);
        let modifier_scopes = expanded_modifier_scopes(&ruleset, &type_index);

        let mut offered: Vec<_> = modifier_scopes.keys().map(String::as_str).collect();
        offered.sort_unstable();
        assert_eq!(
            offered,
            [
                "army_cost_factor",
                "navy_cost_factor",
                "sp_tag_radar_speed_factor",
                "unscoped"
            ],
            "the templates themselves get no scope entry"
        );

        let registry = cwtools_game::scope_registry::ScopeRegistry::from_config(
            &["Country", "State"].map(|name| cwtools_game::scope_registry::ScopeInput {
                name: name.to_string(),
                aliases: vec![name.to_lowercase()],
                is_subscope_of: Vec::new(),
            }),
            &[],
            cwtools_game::constants::Game::Hoi4,
        );
        let info = cwtools_info::InfoService::new();
        let rules = vec![(
            RuleType::LeafRule {
                left: NewField::AliasValueKeysField("modifier".to_string()),
                right: NewField::ValueField(ValueType::Float {
                    min: -1e8,
                    max: 1e8,
                }),
            },
            Options::default(),
        )];
        let sort_text_in = |scope: &str, label: &str| {
            let scope_id = registry
                .id_of(scope)
                .unwrap_or_else(|| panic!("scope `{scope}` should resolve"));
            let items = completions_from_rules(
                &rules,
                &ruleset,
                &info,
                "hoi4",
                &modifier_keys,
                &modifier_scopes,
                Some(&registry),
                Some(scope_id),
                "",
            )
            .0;
            items
                .into_iter()
                .find(|item| item.label == label)
                .unwrap_or_else(|| panic!("`{label}` missing in `{scope}` completions"))
                .sort_text
        };

        for label in ["army_cost_factor", "sp_tag_Radar_speed_factor"] {
            assert!(Arc::ptr_eq(
                &modifier_scopes["navy_cost_factor"].scopes,
                &modifier_scopes[&label.to_lowercase()].scopes
            ));
            assert_eq!(sort_text_in("country", label), Some(format!("0_{label}")));
            assert_eq!(sort_text_in("state", label), Some(format!("z_{label}")));
        }
        assert_eq!(
            sort_text_in("state", "unscoped").as_deref(),
            Some("1_unscoped")
        );
    }

    #[test]
    fn modifier_keys_are_offered_as_defined() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let mut ruleset = cwtools_rules::rules_converter::ast_to_ruleset(
            &cwtools_parser::parser::parse_string(
                r#"
types = { type[unit] = {
    path = "game/common/units"
    modifiers = { "train_$_add" = Units }
} }
enums = { enum[tag] = { Radar } }
modifiers = {
    enum[tag]_speed = Units
    Fixed = Units
    train_militia_add = Units
}
"#,
                &table,
            ),
            &table,
        );
        ruleset
            .modifiers
            .push(("<unit>_cost".to_string(), "Units".to_string()));
        let units = cwtools_parser::parser::parse_string("L_Inf_Bat = { } Militia = { }", &table);
        let mut index = cwtools_info::TypeIndex::new();
        index.merge(
            "file:///game/common/units/units.txt",
            cwtools_info::collect_type_instances(
                &ruleset,
                &units,
                "common/units/units.txt",
                &table,
            ),
        );
        let modifier_keys = cwtools_validation::build_modifier_keys(&ruleset, &index);
        let modifier_scopes = expanded_modifier_scopes(&ruleset, &index);
        let offered = |token: &str| {
            let right = NewField::AliasField("modifier".to_string());
            let (items, _) = completions_from_rules(
                &[(RuleType::LeafValueRule { right }, Options::default())],
                &ruleset,
                &cwtools_info::InfoService::new(),
                "hoi4",
                &modifier_keys,
                &modifier_scopes,
                None,
                None,
                token,
            );
            let mut inserted: Vec<_> = items.into_iter().filter_map(|i| i.insert_text).collect();
            inserted.sort_unstable();
            inserted
        };

        assert_eq!(
            offered(""),
            [
                "Fixed = $0",
                "L_Inf_Bat_cost = $0",
                "Militia_cost = $0",
                "Radar_speed = $0",
                "train_L_Inf_Bat_add = $0",
                // The modifier list defines this one as well, and its spelling wins.
                "train_militia_add = $0",
            ]
        );
        assert_eq!(
            offered("l_inf"),
            ["L_Inf_Bat_cost = $0", "train_L_Inf_Bat_add = $0"]
        );
    }

    // ── #66: duplicate labels are removed from the completion list ───────────

    #[test]
    fn completions_from_rules_deduplicates() {
        // #66: when the same concrete field appears in multiple rule entries (e.g. from
        // subtype-flattening), the label must appear only once.
        let rs = bool_enum_ruleset();
        let info = cwtools_info::InfoService::new();
        let rules = vec![
            make_leaf_rule("active", NewField::ValueField(ValueType::Bool)),
            make_leaf_rule("active", NewField::ValueField(ValueType::Bool)),
        ];
        let items = completions_from_rules(
            &rules,
            &rs,
            &info,
            "hoi4",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;
        let count = items.iter().filter(|i| i.label == "active").count();
        assert_eq!(
            count, 1,
            "duplicate label 'active' must appear exactly once, got {} copies",
            count
        );
    }

    // ── snippet grammar validity (cwtools-vscode#89 snippet hardening) ───────

    fn snippet_defect(s: &str) -> std::result::Result<(), String> {
        let c: Vec<char> = s.chars().collect();
        let mut i = 0;
        while i < c.len() {
            match c[i] {
                '\\' => i += 2,
                '$' => i = scan_dollar(&c, i)?,
                _ => i += 1,
            }
        }
        Ok(())
    }

    fn scan_dollar(c: &[char], i: usize) -> std::result::Result<usize, String> {
        match c.get(i + 1) {
            Some(d) if d.is_ascii_digit() => {
                let mut j = i + 1;
                while j < c.len() && c[j].is_ascii_digit() {
                    j += 1;
                }
                Ok(j)
            }
            Some('{') => scan_brace(c, i),
            _ => Ok(i + 1),
        }
    }

    fn scan_brace(c: &[char], i: usize) -> std::result::Result<usize, String> {
        let digits_start = i + 2;
        let mut j = digits_start;
        while j < c.len() && c[j].is_ascii_digit() {
            j += 1;
        }
        if j == digits_start {
            return Err("`${` without a tab-stop number".into());
        }
        let is_zero = c[digits_start..j].iter().all(|d| *d == '0');
        match c.get(j) {
            Some('}') => Ok(j + 1),
            Some('|') => scan_choice(c, j, is_zero),
            Some(':') => scan_default(c, j + 1),
            _ => Err("malformed `${…}`".into()),
        }
    }

    fn scan_choice(c: &[char], j: usize, is_zero: bool) -> std::result::Result<usize, String> {
        if is_zero {
            return Err("choice on tab stop $0 is inserted literally".into());
        }
        let mut k = j + 1;
        while k < c.len() {
            match c[k] {
                '\\' => k += 2,
                '|' if c.get(k + 1) == Some(&'}') => return Ok(k + 2),
                '|' => return Err("unescaped `|` in a choice value".into()),
                _ => k += 1,
            }
        }
        Err("unterminated choice".into())
    }

    fn scan_default(c: &[char], mut k: usize) -> std::result::Result<usize, String> {
        while k < c.len() {
            match c[k] {
                '\\' => k += 2,
                '}' => return Ok(k + 1),
                '$' => k = scan_dollar(c, k)?,
                '{' => return Err("bare `{` in a placeholder default".into()),
                _ => k += 1,
            }
        }
        Err("unterminated placeholder default".into())
    }

    #[test]
    fn snippet_checker_accepts_valid_and_rejects_defects() {
        for good in [
            "k = { $1 }",
            "k = {\n\t$0\n}",
            "add = ${1}$0",
            "always = ${1|yes,no|}$0",
            "has_dlc = ${1|\"a b\",c|}",
            "lit = a\\$b\\}c$0",
            "plain = yes$0",
        ] {
            assert!(
                snippet_defect(good).is_ok(),
                "should accept {:?}: {:?}",
                good,
                snippet_defect(good)
            );
        }
        for bad in [
            "k = ${1:{ }}",  // bare `{` default — the old node-required bug
            "c = ${0|a,b|}", // choice on $0
            "u = ${1:foo",   // unterminated default
            "u = ${1|a,b|",  // unterminated choice
            "u = ${}",       // no tab-stop number
        ] {
            assert!(snippet_defect(bad).is_err(), "should reject {:?}", bad);
        }
    }

    fn snippet_texts(items: &[CompletionItem]) -> Vec<String> {
        items
            .iter()
            .filter(|it| it.insert_text_format == Some(InsertTextFormat::SNIPPET))
            .filter_map(|it| it.insert_text.clone())
            .collect()
    }

    #[test]
    fn all_generated_snippets_are_grammar_valid() {
        let info = cwtools_info::InfoService::new();
        let empty = HashSet::new();
        let mut snips: Vec<String> = Vec::new();

        let rs = bool_enum_ruleset();
        let rules = match rs.root_rules.first() {
            Some(RootRule::TypeRule(_, (RuleType::NodeRule { rules, .. }, _))) => rules.as_ref(),
            _ => panic!("expected TypeRule"),
        };
        snips.extend(snippet_texts(
            &completions_from_rules(
                rules,
                &rs,
                &info,
                "hoi4",
                &empty,
                &Default::default(),
                None,
                None,
                "",
            )
            .0,
        ));
        snips.extend(snippet_texts(&root_type_snippets(&rs, "events/x.txt")));

        let rs = alias_effect_ruleset();
        snips.extend(snippet_texts(
            &completions_from_rules(
                &effect_alias_usage(),
                &rs,
                &info,
                "hoi4",
                &empty,
                &Default::default(),
                None,
                None,
                "",
            )
            .0,
        ));

        let rs = dlc_enum_ruleset();
        let trigger_usage = vec![(
            RuleType::LeafRule {
                left: NewField::AliasField("trigger".to_string()),
                right: NewField::AliasField("trigger".to_string()),
            },
            Options::default(),
        )];
        snips.extend(snippet_texts(
            &completions_from_rules(
                &trigger_usage,
                &rs,
                &info,
                "hoi4",
                &empty,
                &Default::default(),
                None,
                None,
                "",
            )
            .0,
        ));

        let node_required = vec![(
            RuleType::NodeRule {
                left: NewField::SpecificField("child".to_string()),
                rules: [].into(),
            },
            Options {
                min: 1,
                ..Options::default()
            },
        )];
        let node_snip = generate_node_snippet("outer", &node_required, &rs);
        assert!(
            node_snip.contains("child = { $1 }"),
            "required node child must use an interior tab stop, got: {}",
            node_snip
        );
        assert!(
            !node_snip.contains("${1:{"),
            "required node child must not use a brace default, got: {}",
            node_snip
        );
        snips.push(node_snip);

        assert!(!snips.is_empty(), "sweep produced no snippets");
        for s in &snips {
            assert!(
                snippet_defect(s).is_ok(),
                "generated snippet {:?} is invalid: {}",
                s,
                snippet_defect(s).unwrap_err()
            );
        }
    }

    #[test]
    fn specific_field_literal_is_snippet_escaped() {
        let mut rs = RuleSet::new();
        rs.aliases.push((
            "effect:danger".to_string(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField("alias[effect:danger]".to_string()),
                    right: NewField::SpecificField("a$b}c".to_string()),
                },
                Options::default(),
            ),
        ));
        rs.reindex();
        let info = cwtools_info::InfoService::new();
        let usage = vec![(
            RuleType::LeafRule {
                left: NewField::AliasField("effect".to_string()),
                right: NewField::AliasField("effect".to_string()),
            },
            Options::default(),
        )];
        let items = completions_from_rules(
            &usage,
            &rs,
            &info,
            "hoi4",
            &HashSet::new(),
            &Default::default(),
            None,
            None,
            "",
        )
        .0;
        let danger = items
            .iter()
            .find(|i| i.label == "danger")
            .expect("danger completion");
        let snip = danger.insert_text.as_deref().unwrap_or("");
        assert!(
            snip.contains("a\\$b\\}c"),
            "literal must be snippet-escaped, got: {:?}",
            snip
        );
        assert!(
            snippet_defect(snip).is_ok(),
            "escaped snippet must be valid, got: {:?}",
            snip
        );
    }

    mod reference {
        pub(super) fn subsequence_match(haystack: &str, needle: &str) -> bool {
            if needle.is_empty() {
                return true;
            }
            let mut needle_it = needle.chars().flat_map(char::to_lowercase).peekable();
            for c in haystack.chars().flat_map(char::to_lowercase) {
                if needle_it.peek() == Some(&c) {
                    needle_it.next();
                }
            }
            needle_it.peek().is_none()
        }
    }

    #[test]
    fn subsequence_match_agrees_with_reference() {
        let haystacks = [
            "has_completed_focus",
            "MDS_focus_title",
            "",
            "a",
            "ünïcode_kéy",
            "\u{212A}elvin",
            "\u{130}stanbul",
            "focus",
        ];
        let needles = [
            "", "f", "hcf", "focus", "FOCUS", "xyz", "kelvin", "ü", "Ü", "istanbul", "a", "focuss",
        ];
        for hay in haystacks {
            for needle in needles {
                assert_eq!(
                    subsequence_match(hay, needle),
                    reference::subsequence_match(hay, needle),
                    "diverged on haystack {:?} needle {:?}",
                    hay,
                    needle
                );
            }
        }
    }
}
