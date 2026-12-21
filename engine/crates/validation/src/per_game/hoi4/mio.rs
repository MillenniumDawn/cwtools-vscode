//! HOI4 military industrial organization traits that need more parents than
//! their own `parent.traits` block lists.

use crate::per_game::common::{
    as_block, assigned_leaf, child_key_eq, has_expansion, literal_script_id, parent_dir_is,
};
use crate::{FilePath, ValidationError, error_codes};
use cwtools_parser::ast::{Child, Leaf, ParsedFile, SourceRange, Value};
use cwtools_string_table::string_table::StringTable;

const TRAIT_KEYS: [&str; 3] = ["trait", "add_trait", "override_trait"];

/// The only `key = ...` field of a block. A repeat leaves the winner unproven.
fn sole_leaf<'a>(
    children: &[Child],
    ast: &'a ParsedFile,
    table: &StringTable,
    key: &str,
) -> Option<&'a Leaf> {
    let mut found = children
        .iter()
        .filter(|child| child_key_eq(child, ast, table, key));
    let first = found.next()?;
    if found.next().is_some() {
        return None;
    }
    assigned_leaf(first, ast)
}

struct Shortfall {
    needed: i64,
    listed: i64,
    span: SourceRange,
}

/// `None` unless the trait's literal count provably exceeds its own literal list.
/// A missing list is not an empty one: `override_trait` keeps inherited fields.
fn shortfall(children: &[Child], ast: &ParsedFile, table: &StringTable) -> Option<Shortfall> {
    if has_expansion(children, ast, table) {
        return None;
    }
    let Value::Clause(parent) = &sole_leaf(children, ast, table, "parent")?.value else {
        return None;
    };
    if has_expansion(parent, ast, table) {
        return None;
    }
    let count = sole_leaf(parent, ast, table, "num_parents_needed")?;
    let Value::Int(needed) = count.value else {
        return None;
    };
    let Value::Clause(traits) = &sole_leaf(parent, ast, table, "traits")?.value else {
        return None;
    };
    let mut listed = 0;
    for child in traits {
        match child {
            Child::Comment(_) => {}
            Child::LeafValue(idx) => {
                literal_script_id(&ast.arena.leaf_values[*idx as usize].value, table)?;
                listed += 1;
            }
            _ => return None,
        }
    }
    (needed > listed).then_some(Shortfall {
        needed,
        listed,
        span: count.value_pos,
    })
}

pub(super) fn check(
    ast: &ParsedFile,
    table: &StringTable,
    file_path: &FilePath,
    logical_path: &str,
    errors: &mut Vec<ValidationError>,
) {
    if !parent_dir_is(
        logical_path,
        "common/military_industrial_organization/organizations",
    ) || !ast.errors.is_empty()
    {
        return;
    }
    for top in &ast.root_children {
        if assigned_leaf(top, ast).is_none() {
            continue;
        }
        let Some(organization) = as_block(top, ast) else {
            continue;
        };
        for child in organization.children {
            if assigned_leaf(child, ast).is_some()
                && TRAIT_KEYS
                    .iter()
                    .any(|key| child_key_eq(child, ast, table, key))
                && let Some(block) = as_block(child, ast)
                && let Some(Shortfall {
                    needed,
                    listed,
                    span,
                }) = shortfall(block.children, ast, table)
            {
                errors.push(
                    ValidationError::from_code(
                        &error_codes::CW287_MIO_PARENT_COUNT,
                        file_path,
                        span.start.line,
                        span.start.col,
                        &[&needed.to_string(), &listed.to_string()],
                    )
                    .with_end(span.end),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::per_game::hoi4::validate_hoi4;
    use crate::{ErrorSeverity, ValidationError};
    use cwtools_parser::parser::parse_string;
    use cwtools_string_table::string_table::StringTable;

    const PATH: &str = "common/military_industrial_organization/organizations/usa.txt";
    const SHORT: &str = "parent = { traits = { a b } num_parents_needed = 3 }";

    fn run(source: &str, identity: &str, logical: &str) -> Vec<ValidationError> {
        let table = StringTable::new();
        let ast = parse_string(source, &table);
        let mut errors = Vec::new();
        validate_hoi4(
            &ast,
            &cwtools_rules::rules_types::RuleSet::new(),
            &table,
            &identity.into(),
            logical,
            &mut errors,
        );
        errors
            .into_iter()
            .filter(|error| error.code == Some("CW287"))
            .collect()
    }

    fn organization(body: &str) -> String {
        format!("org = {{ trait = {{ token = c {body} }} }}\n")
    }

    #[test]
    fn every_trait_block_kind_warns_on_its_count() {
        let source = concat!(
            "org = {\n",
            " trait = {\n",
            "  parent = { traits = { a b } num_parents_needed = 3 }\n",
            " }\n",
            " add_trait = {\n",
            "  parent = { num_parents_needed = 2 traits = { \"a\" } }\n",
            " }\n",
            " Override_Trait = {\n",
            "  Parent = { Traits = { } Num_Parents_Needed = 1 }\n",
            " }\n",
            "}\n",
        );
        let errors = run(source, PATH, PATH);
        let located: Vec<_> = errors
            .iter()
            .map(|e| (e.line, e.col, e.end, e.message.as_str()))
            .collect();
        assert_eq!(
            located,
            [
                (
                    3,
                    51,
                    Some((3, 52)),
                    "num_parents_needed is 3 but parent.traits lists only 2"
                ),
                (
                    6,
                    34,
                    Some((6, 35)),
                    "num_parents_needed is 2 but parent.traits lists only 1"
                ),
                (
                    9,
                    47,
                    Some((9, 48)),
                    "num_parents_needed is 1 but parent.traits lists only 0"
                ),
            ]
        );
        assert!(errors.iter().all(|e| e.severity == ErrorSeverity::Warning));
    }

    #[test]
    fn listed_ids_count_as_written() {
        for body in [
            "parent = { traits = { a a b } num_parents_needed = 3 }",
            "parent = { traits = { a # why\n b c } num_parents_needed = 3 }",
            "parent = { traits = { a b c } num_parents_needed = 2 }",
            "parent = { traits = { a b } }",
            "parent = { traits = { a b } num_parents_needed = 0 }",
            "parent = { traits = { a b } num_parents_needed = -1 }",
        ] {
            let errors = run(&organization(body), PATH, PATH);
            assert!(errors.is_empty(), "{body}: {errors:?}");
        }
    }

    #[test]
    fn uncertain_traits_stay_quiet() {
        for body in [
            "any_parent = { a }",
            "parent = { num_parents_needed = 3 }",
            "parent = { traits = { a b } num_parents_needed = @needed }",
            "parent = { traits = { a b } num_parents_needed = $N$ }",
            "parent = { traits = { a b } num_parents_needed = \"3\" }",
            "parent = { traits = { a b } num_parents_needed = 3.5 }",
            "parent = { traits = { a b } num_parents_needed > 3 }",
            "parent = { traits = { a b } num_parents_needed = 3 num_parents_needed = 1 }",
            "parent = { traits = { a b } traits = { c } num_parents_needed = 3 }",
            "parent = { traits = { a b } num_parents_needed = 3 } parent = { traits = { c } }",
            "parent = { traits = { a @other } num_parents_needed = 3 }",
            "parent = { traits = { a $OTHER$ } num_parents_needed = 3 }",
            "parent = { traits = { a { b } } num_parents_needed = 3 }",
            "parent = { traits = { a inline_script = more } num_parents_needed = 3 }",
            "parent = { traits = { a [[X] b ] } num_parents_needed = 3 }",
            "parent = { traits = { a b } num_parents_needed = 3 inline_script = more }",
            "parent = { traits = { a b } num_parents_needed = 3 [[X] y = z ] }",
            "parent = { traits = { a b } num_parents_needed = 3 } inline_script = more",
            "parent = { traits = { a b } num_parents_needed = 3 } [[X] y = z ]",
        ] {
            let source = organization(body);
            let ast = parse_string(&source, &StringTable::new());
            assert!(ast.errors.is_empty(), "{body}: {:?}", ast.errors);
            let errors = run(&source, PATH, PATH);
            assert!(errors.is_empty(), "{body}: {errors:?}");
        }
    }

    #[test]
    fn only_trait_blocks_of_an_organization_are_checked() {
        for source in [
            format!("trait = {{ {SHORT} }}"),
            format!("org = {{ initial_trait = {{ {SHORT} }} }}"),
            format!("org = {{ wrapper = {{ trait = {{ {SHORT} }} }} }}"),
        ] {
            let errors = run(&source, PATH, PATH);
            assert!(errors.is_empty(), "{source}: {errors:?}");
        }
    }

    #[test]
    fn a_file_with_parse_errors_stays_quiet() {
        let source = format!("{}other = {{\n", organization(SHORT));
        assert!(!parse_string(&source, &StringTable::new()).errors.is_empty());
        assert!(run(&source, PATH, PATH).is_empty());
    }

    #[test]
    fn only_files_directly_under_organizations_are_checked() {
        let source = organization(SHORT);
        for logical in [
            PATH,
            "integrated_dlc/x/common/military_industrial_organization/organizations/a.txt",
            "Common\\Military_Industrial_Organization\\Organizations\\a.txt",
        ] {
            assert_eq!(run(&source, logical, logical).len(), 1, "{logical}");
        }
        for logical in [
            "common/unit_leader/traits.txt",
            "common/military_industrial_organization/policies/a.txt",
            "common/military_industrial_organization/organizations/nested/a.txt",
            "common/military_industrial_organization/organizations_old/a.txt",
        ] {
            assert!(run(&source, logical, logical).is_empty(), "{logical}");
        }
    }

    #[test]
    fn the_logical_path_gates_and_the_identity_is_reported() {
        let source = organization(SHORT);
        let uri = "file:///home/me/mod/a.txt";
        let errors = run(&source, uri, PATH);
        assert_eq!(errors.len(), 1);
        assert_eq!(&*errors[0].file, uri);

        let elsewhere = run(&source, PATH, "events/usa.txt");
        assert!(elsewhere.is_empty(), "{elsewhere:?}");
    }
}
