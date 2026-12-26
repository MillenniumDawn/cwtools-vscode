//! HOI4 events: undeclared namespaces (CW297) and wrong texts (CW123).

mod texts;

use std::collections::HashSet;

use cwtools_index::TypeIndex;
use cwtools_parser::ast::{Child, Leaf, Value};
use cwtools_parser::unquote;

use crate::ctx::ValidationCtx;
use crate::per_game::common::{as_block, assigned_leaf, child_key_eq, parent_dir_is};
use crate::{ValidationError, error_codes};

/// The complex enum the rules collect every `add_namespace` into.
const NAMESPACES: &str = "event_namespace";

/// Whether `id` belongs to a declared namespace. A namespace may have dots of its own,
/// so any of them can be where it ends.
fn is_declared(index: &TypeIndex, id: &str) -> bool {
    id.match_indices('.').any(|(dot, _)| {
        index
            .complex_enum_members(NAMESPACES)
            .any(|known| known.eq_ignore_ascii_case(&id[..dot]))
    })
}

/// The ID of an event, and the line with it.
fn event_id<'a>(ctx: &ValidationCtx<'a>, event: &[Child]) -> Option<(String, &'a Leaf)> {
    let line = event
        .iter()
        .filter(|child| child_key_eq(child, ctx.ast, ctx.table, "id"))
        .find_map(|child| assigned_leaf(child, ctx.ast))?;
    let (Value::String(id) | Value::QString(id)) = line.value else {
        return None;
    };
    let id = ctx.table.get_string(id.normal)?;
    Some((unquote(&id).to_string(), line))
}

pub(crate) fn check(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    if parent_dir_is(ctx.logical_path, "events") {
        check_namespaces(ctx, errors);
        texts::check(ctx, errors);
    }
}

/// Reports each undeclared namespace once per file, on the first event that uses it. The
/// base game may declare it, so nothing is reported without the base game.
fn check_namespaces(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    let Some(index) = ctx.type_index.filter(|index| index.complete) else {
        return;
    };
    if index.complex_enum_members(NAMESPACES).next().is_none() {
        return;
    }
    let ast = ctx.ast;
    let mut seen: HashSet<String> = HashSet::new();
    for root in &ast.root_children {
        let Some(event) = as_block(root, ast) else {
            continue;
        };
        let Some((name, id)) = event_id(ctx, event.children) else {
            continue;
        };
        // `@` and `$` complete the ID somewhere else.
        let Some((namespace, _)) = name.rsplit_once('.').filter(|_| !name.contains(['@', '$']))
        else {
            continue;
        };
        if !seen.insert(namespace.to_ascii_lowercase()) || is_declared(index, &name) {
            continue;
        }
        errors.push(
            ValidationError::from_code(
                &error_codes::CW297_UNDECLARED_NAMESPACE,
                ctx.file_path,
                id.pos.start.line,
                id.pos.start.col,
                &[namespace],
            )
            .with_end(id.pos.end),
        );
    }
}
