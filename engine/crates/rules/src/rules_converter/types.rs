use super::*;

pub(crate) fn extract_types_from_children(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
    ruleset: &mut RuleSet,
) {
    let precomputed = precompute_comments(children, ast, table);
    for (idx, tchild) in children.iter().enumerate() {
        let comments = &precomputed[idx];
        let Child::Leaf(lidx) = tchild else {
            continue;
        };
        let leaf = &ast.arena.leaves[*lidx as usize];
        let key = table.get_string(leaf.key.normal).unwrap_or_default();
        if key.starts_with("type[")
            && let Some(typename) = extract_bracket_content(&key, "type")
        {
            let typedef = process_type_node(typename, leaf, ast, table, ruleset, comments);
            ruleset.types.push(typedef);
        }
    }
}

pub(crate) fn process_type_node(
    name: String,
    leaf: &cwtools_parser::ast::Leaf,
    ast: &ParsedFile,
    table: &StringTable,
    ruleset: &mut RuleSet,
    comments: &[String],
) -> TypeDefinition {
    let mut def = TypeDefinition {
        name,
        name_field: None,
        path_options: PathOptions {
            paths: Vec::new(),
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
    };

    def.type_key_filter = parse_type_key_filter_from_comments(comments);
    def.graph_related_types = parse_graph_related_types_from_comments(comments);
    apply_option_directives(&mut def, comments);

    if let Value::Clause(children) = &leaf.value {
        // Subtypes referenced by these blocks may be declared later.
        let mut localisation_children: Option<&[Child]> = None;
        let mut modifiers_children: Option<&[Child]> = None;

        let precomputed = precompute_comments(children, ast, table);
        for (cidx, child) in children.iter().enumerate() {
            let child_comments = &precomputed[cidx];
            if let Child::Leaf(lidx) = child {
                let l = &ast.arena.leaves[*lidx as usize];
                let k = table.get_string(l.key.normal).unwrap_or_default();
                if k.starts_with("subtype[") {
                    if let Some(st_name) = extract_bracket_content(&k, "subtype") {
                        let st = process_subtype_node_from_leaf(
                            st_name,
                            l,
                            ast,
                            table,
                            ruleset,
                            child_comments,
                        );
                        def.subtypes.push(st);
                    }
                } else if k == "localisation" || k == "modifiers" {
                    if let Value::Clause(clause_ch) = &l.value {
                        if k == "localisation" {
                            localisation_children = Some(clause_ch);
                        } else {
                            modifiers_children = Some(clause_ch);
                        }
                    }
                } else {
                    match k.as_str() {
                        "path" => {
                            let v = clean_path(&leaf_value_string(l, table));
                            def.path_options.paths.push(v);
                        }
                        "path_strict" => {
                            def.path_options.path_strict = leaf_value_string(l, table) == "yes";
                        }
                        "path_file" => {
                            def.path_options.path_file = Some(leaf_value_string(l, table));
                        }
                        "path_extension" => {
                            def.path_options.path_extension = Some(leaf_value_string(l, table));
                        }
                        "name_field" => {
                            def.name_field = Some(leaf_value_string(l, table));
                        }
                        "type_per_file" => {
                            def.type_per_file = leaf_value_string(l, table) == "yes";
                        }
                        "starts_with" => {
                            def.starts_with = Some(leaf_value_string(l, table));
                        }
                        "type_key_prefix" => {
                            def.key_prefix = Some(leaf_value_string(l, table));
                        }
                        "name_prefix" => {
                            def.name_prefix = Some(leaf_value_string(l, table));
                        }
                        "severity" => {
                            def.warning_only = leaf_value_string(l, table) == "warning";
                        }
                        "unique" => {
                            def.unique = leaf_value_string(l, table) == "yes";
                        }
                        "should_be_used" => {
                            def.should_be_referenced = leaf_value_string(l, table) == "yes";
                        }
                        "skip_root_key" => {
                            if let Value::Clause(block_children) = &l.value {
                                parse_skip_root_key_block(
                                    block_children,
                                    ast,
                                    table,
                                    &mut def.skip_root_key,
                                );
                            } else {
                                parse_skip_root_key_leaf(l, table, &mut def.skip_root_key);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        if let Some(loc_children) = localisation_children {
            def.localisation = parse_localisation_block(loc_children, ast, table);
            let subtype_locs = parse_subtype_localisation(loc_children, ast, table);
            for (st_name, locs) in subtype_locs {
                if let Some(st) = def.subtypes.iter_mut().find(|s| s.name == st_name) {
                    st.localisation.extend(locs);
                }
            }
        }

        if let Some(mod_children) = modifiers_children {
            def.modifiers = parse_modifiers_block(mod_children, ast, table);
            let subtype_mods = parse_subtype_modifiers(mod_children, ast, table);
            for (st_name, mods) in subtype_mods {
                if let Some(st) = def.subtypes.iter_mut().find(|s| s.name == st_name) {
                    st.modifiers.extend(mods);
                }
            }
        }
    }

    def
}

fn apply_option_directives(def: &mut TypeDefinition, comments: &[String]) {
    let yes = |key: &str| find_directive(comments, key) == Some("yes");
    def.unique = yes("unique");
    def.type_per_file = yes("type_per_file");
    def.path_options.path_strict = yes("path_strict");
    def.should_be_referenced = yes("should_be_used");
    def.warning_only = find_directive(comments, "severity") == Some("warning");
    def.starts_with = find_directive(comments, "starts_with").map(str::to_string);
}

fn parse_skip_root_key_block(
    block_children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
    out: &mut Vec<SkipRootKey>,
) {
    for block_child in block_children {
        if let Child::LeafValue(lvidx) = block_child {
            let lv = &ast.arena.leaf_values[*lvidx as usize];
            let v = value_to_string(&lv.value, table);
            if v.is_empty() {
                continue;
            }
            if v == "any" {
                out.push(SkipRootKey::AnyKey);
            } else {
                out.push(SkipRootKey::SpecificKey(v));
            }
        }
    }
}

fn parse_skip_root_key_leaf(
    l: &cwtools_parser::ast::Leaf,
    table: &StringTable,
    out: &mut Vec<SkipRootKey>,
) {
    let op = l.op;
    let v = leaf_value_string(l, table);
    if v == "any" {
        out.push(SkipRootKey::AnyKey);
    } else if out.is_empty() {
        out.push(SkipRootKey::SpecificKey(v));
    } else {
        let should_match = op == cwtools_parser::ast::Operator::Equals;
        let first_match_kind = match &out[0] {
            SkipRootKey::MultipleKeys(_, mk) => *mk,
            _ => MatchKind::from_equals(should_match),
        };
        let mut all_keys: Vec<String> = out
            .drain(..)
            .flat_map(|existing| match existing {
                SkipRootKey::SpecificKey(k) => vec![k],
                SkipRootKey::MultipleKeys(ks, _) => ks,
                SkipRootKey::AnyKey => Vec::new(),
            })
            .collect();
        all_keys.push(v);
        out.push(SkipRootKey::MultipleKeys(all_keys, first_match_kind));
    }
}

fn split_brace_list(rhs: &str) -> Vec<String> {
    let inner = rhs.trim_matches(|c| c == '{' || c == '}');
    inner
        .split_whitespace()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

pub(crate) fn parse_type_key_filter_from_comments(
    comments: &[String],
) -> Option<(Vec<String>, bool)> {
    for c in comments.iter().rev() {
        let Some(rest) = c.strip_prefix("##") else {
            continue;
        };
        if rest.starts_with('#') {
            continue;
        }
        let rest = rest.trim_start();
        if !rest.starts_with("type_key_filter") {
            continue;
        }
        let after = rest["type_key_filter".len()..].trim_start();
        let (rhs, negative) = if let Some(r) = after.strip_prefix("<>") {
            (r.trim(), true)
        } else if let Some(r) = after.strip_prefix('=') {
            (r.trim(), false)
        } else {
            continue;
        };
        let rhs = directive_value(rhs);
        let values = if rhs.starts_with('{') && rhs.ends_with('}') {
            split_brace_list(rhs)
        } else {
            vec![rhs.to_string()]
        };
        return Some((values, negative));
    }
    None
}

fn parse_graph_related_types_from_comments(comments: &[String]) -> Vec<String> {
    if let Some(rhs) = find_directive(comments, "graph_related_types") {
        if rhs.starts_with('{') && rhs.ends_with('}') {
            return split_brace_list(rhs);
        } else if !rhs.is_empty() {
            return vec![rhs.to_string()];
        }
    }
    Vec::new()
}

fn for_each_block_leaf(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
    mut f: impl FnMut(&[String], String, String),
) {
    let precomputed = precompute_comments(children, ast, table);
    for (cidx, child) in children.iter().enumerate() {
        let child_comments = &precomputed[cidx];
        if let Child::Leaf(lidx) = child {
            let l = &ast.arena.leaves[*lidx as usize];
            let key = table.get_string(l.key.normal).unwrap_or_default();
            if key.starts_with("subtype[") {
                continue;
            }
            let value = value_to_string(&l.value, table);
            f(child_comments, key, value);
        }
    }
}

pub(crate) fn parse_localisation_block(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
) -> Vec<TypeLocalisation> {
    let mut out = Vec::new();
    for_each_block_leaf(children, ast, table, |child_comments, key, value| {
        let required = has_directive(child_comments, "required");
        let optional = has_directive(child_comments, "optional");
        let primary = has_directive(child_comments, "primary");
        let replace_scopes = parse_replace_scopes_from_comments(child_comments);

        let loc = if let Some(dollar_idx) = value.find('$') {
            let prefix = value[..dollar_idx].to_string();
            let suffix = value[dollar_idx + 1..].to_string();
            TypeLocalisation {
                name: key,
                prefix,
                suffix,
                required,
                optional,
                explicit_field: None,
                replace_scopes,
                primary,
            }
        } else {
            TypeLocalisation {
                name: key,
                prefix: String::new(),
                suffix: String::new(),
                required,
                optional,
                explicit_field: Some(value),
                replace_scopes,
                primary,
            }
        };
        out.push(loc);
    });
    out
}

pub(crate) fn parse_modifiers_block(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
) -> Vec<TypeModifier> {
    let mut out = Vec::new();
    for_each_block_leaf(children, ast, table, |child_comments, key, value| {
        let explicit = has_directive(child_comments, "explicit");
        let documentation = child_comments
            .iter()
            .find(|s| s.starts_with("###"))
            .map(|s| s.trim_start_matches('#').trim().to_string());

        // Type modifier templates in CWT put the generated key in the left
        // hand side (for example, `"job_$_add" = Planets`). Keep accepting
        // the older value-template form as well, but prefer the key when it
        // carries `$`, since that is the canonical config shape.
        let unquoted_key = unquote(&key);
        let modifier = if let Some(dollar_idx) = unquoted_key.find('$') {
            let prefix = unquoted_key[..dollar_idx].to_string();
            let suffix = unquoted_key[dollar_idx + 1..].to_string();
            TypeModifier {
                prefix,
                suffix,
                is_template: true,
                category: value,
                documentation,
                explicit,
            }
        } else if let Some(dollar_idx) = value.find('$') {
            let prefix = value[..dollar_idx].to_string();
            let suffix = value[dollar_idx + 1..].to_string();
            TypeModifier {
                prefix,
                suffix,
                is_template: true,
                category: key,
                documentation,
                explicit,
            }
        } else {
            TypeModifier {
                prefix: String::new(),
                suffix: String::new(),
                is_template: false,
                category: key,
                documentation,
                explicit,
            }
        };
        out.push(modifier);
    });
    out
}

#[cfg(test)]
mod option_directive_tests {
    use cwtools_parser::parser::parse_string;
    use cwtools_string_table::string_table::StringTable;

    use crate::{
        rules_converter::ast_to_ruleset,
        rules_types::{TypeDefinition, TypeModifier},
    };

    fn parse_typedef(cwt: &str) -> TypeDefinition {
        let table = StringTable::new();
        let ast = parse_string(cwt, &table);
        ast_to_ruleset(&ast, &table)
            .types
            .into_iter()
            .next()
            .expect("no type parsed")
    }

    #[test]
    fn deferred_blocks_use_the_last_clause_regardless_of_subtype_order() {
        let subtype = "subtype[worker] = { active = yes }";
        let blocks = r#"
            localisation = { label = "$_name" subtype[worker] = { title = "$_title" } }
            modifiers = { "job_$_add" = Planet subtype[worker] = { "job_$_bonus" = Country } }
        "#;
        let parse = |body: &str| parse_typedef(&format!("types = {{ type[job] = {{ {body} }} }}"));
        let expected = parse(&format!("{subtype} {blocks}"));
        assert_eq!(expected.localisation[0].suffix, "_name");
        assert_eq!(expected.modifiers[0].suffix, "_add");
        assert_eq!(expected.subtypes[0].localisation[0].suffix, "_title");
        assert_eq!(expected.subtypes[0].modifiers[0].suffix, "_bonus");
        let repeated = format!(
            "localisation = {{ old = field }} modifiers = {{ Old = Planet }} {blocks} {subtype}"
        );
        assert_eq!(parse(&repeated), expected);
        let empty = parse(subtype);
        assert!(empty.localisation.is_empty() && empty.modifiers.is_empty());
        assert!(
            empty.subtypes[0].localisation.is_empty() && empty.subtypes[0].modifiers.is_empty()
        );
    }

    #[test]
    fn type_modifier_template_is_read_from_the_cwt_key() {
        let def = parse_typedef(
            r#"types = { type[job] = {
                path = "game/common/pop_jobs"
                modifiers = {
                    "job_$_add" = Planets
                    "$" = Bare
                    Legacy = "$"
                    Static = Planets
                }
            } }"#,
        );

        assert_eq!(
            def.modifiers[0],
            TypeModifier {
                prefix: "job_".to_string(),
                suffix: "_add".to_string(),
                is_template: true,
                category: "Planets".to_string(),
                documentation: None,
                explicit: false,
            }
        );
        assert_eq!(def.modifiers[1].prefix, "");
        assert_eq!(def.modifiers[1].suffix, "");
        assert!(def.modifiers[1].is_template);
        assert_eq!(def.modifiers[1].category, "Bare");
        assert_eq!(def.modifiers[2].prefix, "");
        assert_eq!(def.modifiers[2].suffix, "");
        assert!(def.modifiers[2].is_template);
        assert_eq!(def.modifiers[2].category, "Legacy");
        assert!(!def.modifiers[3].is_template);
        assert_eq!(def.modifiers[3].category, "Static");
    }

    #[test]
    fn comment_directives_set_every_shared_option() {
        let def = parse_typedef(
            r#"types = {
                ## unique = yes
                ## type_per_file = yes
                ## path_strict = yes
                ## should_be_used = yes
                ## severity = warning
                ## starts_with = my_
                type[foo] = { path = "game/common/foo" }
            }"#,
        );
        assert!(def.unique);
        assert!(def.type_per_file);
        assert!(def.path_options.path_strict);
        assert!(def.should_be_referenced);
        assert!(def.warning_only);
        assert_eq!(def.starts_with, Some("my_".to_string()));
    }

    #[test]
    fn body_leaves_still_set_every_shared_option() {
        let def = parse_typedef(
            r#"types = { type[foo] = {
                path = "game/common/foo"
                unique = yes
                type_per_file = yes
                path_strict = yes
                should_be_used = yes
                severity = warning
                starts_with = "my_"
            } }"#,
        );
        assert!(def.unique);
        assert!(def.type_per_file);
        assert!(def.path_options.path_strict);
        assert!(def.should_be_referenced);
        assert!(def.warning_only);
        assert_eq!(def.starts_with, Some("my_".to_string()));
    }

    #[test]
    fn explicit_no_directive_leaves_the_option_off() {
        let def = parse_typedef(
            r#"types = {
                ## unique = no
                ## path_strict = no
                type[foo] = { path = "game/common/foo" }
            }"#,
        );
        assert!(!def.unique);
        assert!(!def.path_options.path_strict);
    }

    #[test]
    fn body_off_value_overrides_directive_on_value() {
        let def = parse_typedef(
            r#"types = {
                ## unique = yes
                ## type_per_file = yes
                ## path_strict = yes
                ## should_be_used = yes
                ## severity = warning
                type[foo] = { path = "game/common/foo" unique = no type_per_file = no path_strict = no should_be_used = no severity = error }
            }"#,
        );
        assert!(!def.unique);
        assert!(!def.type_per_file);
        assert!(!def.path_options.path_strict);
        assert!(!def.should_be_referenced);
        assert!(!def.warning_only);
    }

    #[test]
    fn quoted_yes_and_warning_directives_set_the_option() {
        let def = parse_typedef(
            r#"types = {
                ## unique = "yes"
                ## severity = "warning"
                type[foo] = { path = "game/common/foo" }
            }"#,
        );
        assert!(def.unique);
        assert!(def.warning_only);
    }

    #[test]
    fn body_leaf_wins_over_the_directive() {
        let def = parse_typedef(
            r#"types = {
                ## starts_with = from_comment_
                type[foo] = { path = "game/common/foo" starts_with = "from_body_" }
            }"#,
        );
        assert_eq!(def.starts_with, Some("from_body_".to_string()));
    }

    #[test]
    fn quoted_directive_value_is_unquoted() {
        let def = parse_typedef(
            r#"types = {
                ## starts_with = "my_"
                type[foo] = { path = "game/common/foo" }
            }"#,
        );
        assert_eq!(def.starts_with, Some("my_".to_string()));
    }

    #[test]
    fn type_key_filter_ignores_trailing_comment() {
        let def = parse_typedef(
            r#"types = {
                ## type_key_filter = foo # note
                type[foo] = { path = "game/common/foo" }
            }"#,
        );
        assert_eq!(def.type_key_filter, Some((vec!["foo".to_string()], false)));
    }

    #[test]
    fn directives_do_not_leak_to_the_next_type() {
        let table = StringTable::new();
        let ast = parse_string(
            r#"types = {
                ## unique = yes
                type[first] = { path = "game/common/first" }
                type[second] = { path = "game/common/second" }
            }"#,
            &table,
        );
        let rs = ast_to_ruleset(&ast, &table);
        let first = rs.types.iter().find(|t| t.name == "first").unwrap();
        let second = rs.types.iter().find(|t| t.name == "second").unwrap();
        assert!(first.unique);
        assert!(!second.unique);
    }

    #[test]
    fn directive_survives_another_directive_below_it() {
        let def = parse_typedef(
            r#"types = {
                ## unique = yes
                ## type_key_filter = focus
                type[focus] = { path = "game/common/national_focus" name_field = "id" }
            }"#,
        );
        assert!(def.unique);
        assert_eq!(
            def.type_key_filter,
            Some((vec!["focus".to_string()], false))
        );
    }
}

#[cfg(test)]
mod skip_root_key_tests {
    use cwtools_parser::parser::parse_string;
    use cwtools_string_table::string_table::StringTable;

    use crate::{
        rules_converter::ast_to_ruleset,
        rules_types::{MatchKind, SkipRootKey},
    };

    fn parse_type(cwt: &str) -> Vec<SkipRootKey> {
        let table = StringTable::new();
        let ast = parse_string(cwt, &table);
        let rs = ast_to_ruleset(&ast, &table);
        rs.types
            .into_iter()
            .next()
            .map(|t| t.skip_root_key)
            .unwrap_or_default()
    }

    #[test]
    fn single_leaf_produces_specific_key() {
        let srk = parse_type(
            r#"types = { type[idea] = { path = "game/common/ideas" skip_root_key = ideas } }"#,
        );
        assert_eq!(srk, vec![SkipRootKey::SpecificKey("ideas".into())]);
    }

    #[test]
    fn single_any_leaf_produces_any_key() {
        let srk = parse_type(
            r#"types = { type[idea] = { path = "game/common/ideas" skip_root_key = any } }"#,
        );
        assert_eq!(srk, vec![SkipRootKey::AnyKey]);
    }

    #[test]
    fn block_form_produces_nested_levels() {
        let srk = parse_type(
            r#"types = { type[idea] = { path = "game/common/ideas" skip_root_key = { ideas any } } }"#,
        );
        assert_eq!(
            srk,
            vec![
                SkipRootKey::SpecificKey("ideas".into()),
                SkipRootKey::AnyKey,
            ],
            "block form must produce one entry per element (nested levels)"
        );
    }

    #[test]
    fn block_form_two_named_keys_are_two_levels() {
        let srk = parse_type(
            r#"types = { type[foo] = { path = "game/x" skip_root_key = { wrapper inner } } }"#,
        );
        assert_eq!(
            srk,
            vec![
                SkipRootKey::SpecificKey("wrapper".into()),
                SkipRootKey::SpecificKey("inner".into()),
            ]
        );
    }

    #[test]
    fn multiple_leaves_produce_multiple_keys() {
        let srk = parse_type(
            r#"types = { type[foo] = { path = "game/x" skip_root_key = a skip_root_key = b } }"#,
        );
        assert_eq!(srk.len(), 1, "multiple leaves must collapse to ONE entry");
        match &srk[0] {
            SkipRootKey::MultipleKeys(keys, MatchKind::Equals) => {
                assert!(keys.contains(&"a".to_string()));
                assert!(keys.contains(&"b".to_string()));
            }
            other => panic!("expected MultipleKeys, got {other:?}"),
        }
    }
}
