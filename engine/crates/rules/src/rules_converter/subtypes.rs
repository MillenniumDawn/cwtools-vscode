use super::*;

pub(crate) fn parse_subtype_localisation(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
) -> Vec<(String, Vec<TypeLocalisation>)> {
    let mut out = Vec::new();
    for child in children {
        if let Some(kc) = ast.arena.keyed_clause(child) {
            let nk = table.get_string(kc.key.normal).unwrap_or_default();
            if nk.starts_with("subtype[")
                && let Some(st_name) = extract_bracket_content(&nk, "subtype")
            {
                let locs = parse_localisation_block(kc.children, ast, table);
                out.push((st_name, locs));
            }
        }
    }
    out
}

pub(crate) fn parse_subtype_modifiers(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
) -> Vec<(String, Vec<TypeModifier>)> {
    let mut out = Vec::new();
    for child in children {
        if let Some(kc) = ast.arena.keyed_clause(child) {
            let nk = table.get_string(kc.key.normal).unwrap_or_default();
            if nk.starts_with("subtype[")
                && let Some(st_name) = extract_bracket_content(&nk, "subtype")
            {
                let mods = parse_modifiers_block(kc.children, ast, table);
                out.push((st_name, mods));
            }
        }
    }
    out
}

pub(crate) fn process_subtype_node_from_leaf(
    name: String,
    leaf: &cwtools_parser::ast::Leaf,
    ast: &ParsedFile,
    table: &StringTable,
    ruleset: &mut RuleSet,
    comments: &[String],
) -> SubTypeDefinition {
    let children = if let Value::Clause(ch) = &leaf.value {
        ch.clone()
    } else {
        Vec::new()
    };
    build_subtype(name, &children, ast, table, ruleset, comments)
}

fn build_subtype(
    name: String,
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
    _ruleset: &mut RuleSet,
    comments: &[String],
) -> SubTypeDefinition {
    let display_name = extract_comment_value(comments, "display_name");
    let abbreviation = extract_comment_value(comments, "abbreviation");
    let push_scope = extract_comment_value(comments, "push_scope");
    let starts_with = extract_comment_value(comments, "starts_with");
    let type_key_filter = parse_type_key_filter_from_comments(comments)
        .map(|(vals, _)| vals)
        .unwrap_or_default();
    let options = options_from_comments(comments, false);
    let mut type_key_field: Option<String> = None;
    let only_if_not = parse_only_if_not_from_comments(comments);

    let filtered_children: Vec<Child> = children
        .iter()
        .filter(|child| {
            if let Child::Leaf(lidx) = child {
                let leaf = &ast.arena.leaves[*lidx as usize];
                let k = table.get_string(leaf.key.normal).unwrap_or_default();
                if k == "type_key_field" {
                    if type_key_field.is_none() {
                        type_key_field = Some(value_to_string(&leaf.value, table));
                    }
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();

    let rules = children_to_rules(&filtered_children, ast, table);

    SubTypeDefinition {
        name,
        display_name,
        abbreviation,
        rules,
        type_key_field,
        starts_with,
        push_scope,
        localisation: Vec::new(),
        only_if_not,
        modifiers: Vec::new(),
        type_key_filter,
        required_instances: options.required_instances,
        severity: options.severity,
    }
}

fn extract_comment_value(comments: &[String], key: &str) -> Option<String> {
    find_directive(comments, key)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn parse_only_if_not_from_comments(comments: &[String]) -> Vec<String> {
    if let Some(rhs) = find_directive(comments, "only_if_not") {
        if rhs.starts_with('{') && rhs.ends_with('}') {
            let inner = rhs.trim_matches(|c| c == '{' || c == '}');
            return inner
                .split_whitespace()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect();
        } else if !rhs.is_empty() {
            return vec![rhs.to_string()];
        }
    }
    Vec::new()
}

#[cfg(test)]
mod subtype_directive_tests {
    use cwtools_parser::parser::parse_string;
    use cwtools_string_table::string_table::StringTable;

    use crate::{rules_converter::ast_to_ruleset, rules_types::SubTypeDefinition};

    fn parse_subtype(cwt: &str) -> SubTypeDefinition {
        let table = StringTable::new();
        let ast = parse_string(cwt, &table);
        ast_to_ruleset(&ast, &table)
            .types
            .into_iter()
            .next()
            .expect("no type parsed")
            .subtypes
            .into_iter()
            .next()
            .expect("no subtype parsed")
    }

    #[test]
    fn quoted_subtype_directive_value_is_unquoted() {
        let sub = parse_subtype(
            r#"types = {
                type[foo] = {
                    path = "game/common/foo"
                    ## display_name = "Display Name"
                    ## starts_with = "pre_"
                    subtype[bar] = { }
                }
            }"#,
        );
        assert_eq!(sub.display_name, Some("Display Name".to_string()));
        assert_eq!(sub.starts_with, Some("pre_".to_string()));
    }
}
