//! `@name` constants. The game reads one only in the file that defines it.

use std::collections::HashMap;

use crate::rule_core::best_suggestion;
use crate::{FilePath, ValidationError, error_codes};
use cwtools_parser::ast::{ParsedFile, Value};
use cwtools_parser::fix::SuggestedFix;
use cwtools_string_table::string_table::{StringId, StringTable};

pub(super) fn check(
    ast: &ParsedFile,
    table: &StringTable,
    path: &FilePath,
    errors: &mut Vec<ValidationError>,
) {
    // A definition may be in the part that did not parse.
    if !ast.errors.is_empty() {
        return;
    }
    let leaves = &ast.arena.leaves;
    let assigned = leaves.iter().map(|leaf| (&leaf.value, leaf.value_pos));
    let listed = ast.arena.leaf_values.iter().map(|v| (&v.value, v.pos));
    table.with_read(|strings| {
        let constant = |id: StringId| strings.get(id).filter(|text| is_constant(text));
        let mut used = assigned
            .chain(listed)
            .filter_map(|(value, pos)| match value {
                Value::String(name) => Some((name.lower, constant(name.normal)?, pos)),
                _ => None,
            })
            .peekable();
        if used.peek().is_none() {
            return;
        }
        let defined: HashMap<StringId, &str> = leaves
            .iter()
            .filter_map(|leaf| Some((leaf.key.lower, constant(leaf.key.normal)?)))
            .collect();
        for (_, name, pos) in used.filter(|(id, ..)| !defined.contains_key(id)) {
            let mut error = ValidationError::from_code(
                &error_codes::CW101_UNDEFINED_CONSTANT,
                path,
                pos.start.line,
                pos.start.col,
                &[name],
            )
            .with_end(pos.end);
            if let Some(known) = best_suggestion(name, defined.values().copied()) {
                error = error.with_fix(SuggestedFix::replace(
                    cwtools_i18n::format(cwtools_i18n::Key::ActionDidYouMean, &[known]),
                    pos,
                    known,
                ));
            }
            errors.push(error);
        }
    });
}

/// `@[...]` is a formula, and `@$NAME$` gets its name only when it is used.
fn is_constant(text: &str) -> bool {
    text.strip_prefix('@').is_some_and(|name| {
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}
