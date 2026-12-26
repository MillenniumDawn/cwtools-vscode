//! HOI4 variables that stand for a scope, such as `var:my_target = { ... }`, and that nothing
//! sets.

use cwtools_error_codes as error_codes;
use cwtools_index::TypeIndex;
use cwtools_parser::ast::SourceRange;

use super::leaf::{is_known_variable, without_var_prefix};
use super::matching::is_scope_key;
use crate::ValidationError;
use crate::common::starts_with_ci;
use crate::ctx::ValidationCtx;

/// The errors for the variables that a chain such as `var:ROOT.my_target.owner` reads and nothing
/// sets.
pub(crate) fn unset_variables(
    ctx: &ValidationCtx,
    chain: &str,
    range: impl Fn() -> SourceRange,
) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    let is_empty = |index: &TypeIndex| index.var_index.is_empty();
    if !ctx.var_checks || ctx.type_index.is_none_or(is_empty) {
        return errors;
    }
    let mut path_start = 0;
    for path in chain.split('@') {
        let mut behind_var = false;
        let mut link_start = path_start;
        for link in path.split('.') {
            let name = link.split(['?', '^']).next().unwrap_or(link);
            behind_var |= starts_with_ci(name, "var:");
            if behind_var && !may_be_scope_or_variable(ctx, without_var_prefix(name)) {
                let code = &error_codes::CW246_UNSET_VARIABLE;
                let mut read_end = link_start + name.len();
                // `@GER` belongs to the name, as in the error of a number field.
                if chain[read_end..].starts_with('@') {
                    read_end = chain[read_end..]
                        .find(['?', '^'])
                        .map_or(chain.len(), |at| read_end + at);
                }
                let read = &chain[path_start..read_end];
                let SourceRange { start, end } = range();
                errors.push(
                    ValidationError::from_code(code, ctx.file_path, start.line, start.col, &[read])
                        .with_end(end),
                );
            }
            link_start += link.len() + 1;
        }
        path_start += path.len() + 1;
    }
    errors
}

/// Whether `name` is a scope or a variable that something sets, or is only known at run time.
fn may_be_scope_or_variable(ctx: &ValidationCtx, name: &str) -> bool {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || !b.is_ascii();
    !name.bytes().all(is_word)
        || is_scope_key(name, ctx.ruleset, ctx.type_index)
        || is_known_variable(ctx, name)
}
