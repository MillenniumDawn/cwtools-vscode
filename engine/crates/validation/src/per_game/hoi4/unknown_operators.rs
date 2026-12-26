//! Operators that HOI4 script does not have, such as `>=` (CW278).

use crate::common::key_token_end;
use crate::{FilePath, ValidationError, error_codes};
use cwtools_parser::ast::{Child, Operator, ParsedFile, Value};
use cwtools_string_table::string_table::StringTable;

/// What to write instead of an operator the game does not read.
fn instead(op: Operator, in_check_variable: bool) -> Option<&'static str> {
    Some(match (op, in_check_variable) {
        (Operator::Equals | Operator::GreaterThan | Operator::LessThan, _) => return None,
        (Operator::GreaterThanOrEqual, true) => "compare = greater_than_or_equals",
        (Operator::GreaterThanOrEqual, false) => "NOT with '<'",
        (Operator::LessThanOrEqual, true) => "compare = less_than_or_equals",
        (Operator::LessThanOrEqual, false) => "NOT with '>'",
        (Operator::NotEqual, true) => "compare = not_equals",
        (Operator::NotEqual, false) => "NOT with '='",
        (Operator::EqualEqual | Operator::QuestionEqual, _) => "'='",
    })
}

pub(super) fn check(
    ast: &ParsedFile,
    table: &StringTable,
    file_path: &FilePath,
    errors: &mut Vec<ValidationError>,
) {
    // Hardly any file has one, and this is much cheaper than walking its blocks.
    let mut leaves = ast.arena.leaves.iter();
    if leaves.any(|leaf| instead(leaf.op, false).is_some()) {
        walk(&ast.root_children, false, ast, table, file_path, errors);
    }
}

fn walk(
    children: &[Child],
    in_check_variable: bool,
    ast: &ParsedFile,
    table: &StringTable,
    file_path: &FilePath,
    errors: &mut Vec<ValidationError>,
) {
    for child in children {
        let (value, is_check_variable) = match child {
            Child::Leaf(idx) => {
                let leaf = &ast.arena.leaves[*idx as usize];
                let key = table.get_string(leaf.key.lower).unwrap_or_default();
                if let Some(instead) = instead(leaf.op, in_check_variable) {
                    errors.push(
                        ValidationError::from_code(
                            &error_codes::CW278_UNKNOWN_OPERATOR,
                            file_path,
                            leaf.pos.start.line,
                            leaf.pos.start.col,
                            &[leaf.op.as_str(), instead],
                        )
                        .with_end(match &leaf.value {
                            Value::Clause(_) => key_token_end(leaf, &key, table),
                            _ => leaf.value_pos.end,
                        }),
                    );
                }
                (&leaf.value, key == "check_variable")
            }
            Child::LeafValue(idx) => (&ast.arena.leaf_values[*idx as usize].value, false),
            Child::Comment(_) | Child::ConditionalParam(_) => continue,
        };
        if let Value::Clause(inner) = value {
            walk(inner, is_check_variable, ast, table, file_path, errors);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::ValidationError;
    use crate::per_game::hoi4::validate_hoi4;
    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_types::RuleSet;
    use cwtools_string_table::string_table::StringTable;

    fn run(source: &str) -> Vec<ValidationError> {
        let table = StringTable::new();
        let ast = parse_string(source, &table);
        assert!(ast.errors.is_empty(), "{:?}", ast.errors);
        let mut errors = Vec::new();
        let path = "common/scripted_triggers/a.txt";
        validate_hoi4(
            &ast,
            &RuleSet::new(),
            &table,
            &path.into(),
            path,
            &mut errors,
        );
        errors.retain(|error| error.code == Some("CW278"));
        errors
    }

    fn messages(source: &str) -> Vec<String> {
        run(source).into_iter().map(|error| error.message).collect()
    }

    #[test]
    fn operators_the_game_reads_are_fine() {
        assert_eq!(
            messages("t = { a = 1 b > 2 c < 3 check_variable = { d > 4 } }"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn every_other_operator_is_reported_with_what_to_write() {
        let cases = [
            (">=", "NOT with '<'", "compare = greater_than_or_equals"),
            ("<=", "NOT with '>'", "compare = less_than_or_equals"),
            ("!=", "NOT with '='", "compare = not_equals"),
            ("==", "'='", "'='"),
            ("?=", "'='", "'='"),
        ];
        for (op, elsewhere, in_check_variable) in cases {
            let message =
                |instead| format!("Hearts of Iron IV has no '{op}' operator, use {instead}");
            assert_eq!(
                messages(&format!("t = {{ num_of_factories {op} 10 }}")),
                [message(elsewhere)]
            );
            assert_eq!(
                messages(&format!("t = {{ check_variable = {{ x {op} 10 }} }}")),
                [message(in_check_variable)]
            );
        }
    }

    #[test]
    fn found_at_every_depth_and_marked_without_the_block() {
        let source = "a >= 1\nb == { c != 2 { d <= 3 } }\n";
        let found: Vec<_> = run(source)
            .iter()
            .map(|error| (error.line, error.col, error.end.unwrap()))
            .collect();
        assert_eq!(
            found,
            [
                (1, 0, (1, 6)),
                (2, 0, (2, 1)),
                (2, 7, (2, 13)),
                (2, 16, (2, 22)),
            ]
        );
    }
}
