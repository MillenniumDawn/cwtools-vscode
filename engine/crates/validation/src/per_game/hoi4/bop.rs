use crate::per_game::common::{as_block, child_key_eq};
use crate::{FilePath, ValidationError, error_codes};
use cwtools_parser::ast::{Child, ParsedFile, Value};
use cwtools_string_table::string_table::StringTable;

fn is_bop_path(path: &str) -> bool {
    let mut parts = path.rsplit(['/', '\\']);
    let Some(file) = parts.next() else {
        return false;
    };
    if !file
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("txt"))
    {
        return false;
    }
    let mut below_bop = false;
    for part in parts {
        if below_bop && part.eq_ignore_ascii_case("common") {
            return true;
        }
        below_bop = part.eq_ignore_ascii_case("bop");
    }
    false
}

fn literal_id(value: &Value, table: &StringTable) -> Option<String> {
    let (Value::String(tokens) | Value::QString(tokens)) = value else {
        return None;
    };
    table.with_string(tokens.normal, |raw| {
        let id = cwtools_parser::unquote(raw);
        (!id.is_empty()
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')))
        .then(|| id.to_string())
    })?
}

fn has_expansion(children: &[Child], ast: &ParsedFile, table: &StringTable) -> bool {
    children.iter().any(|child| {
        matches!(child, Child::ConditionalParam(_))
            || child_key_eq(child, ast, table, "inline_script")
    })
}

/// Only reject a selector if the local set is statically known. An inline script
/// or a side with a dynamic ID can supply the name a literal selects.
fn local_sides(children: &[Child], ast: &ParsedFile, table: &StringTable) -> Option<Vec<String>> {
    if has_expansion(children, ast, table) {
        return None;
    }
    let mut sides = Vec::new();
    for child in children
        .iter()
        .filter(|c| child_key_eq(c, ast, table, "side"))
    {
        let side = as_block(child, ast)?;
        if has_expansion(side.children, ast, table) {
            return None;
        }
        let mut ids = side
            .children
            .iter()
            .filter(|c| child_key_eq(c, ast, table, "id"));
        let Child::Leaf(idx) = ids.next()? else {
            return None;
        };
        if ids.next().is_some() {
            return None;
        }
        sides.push(literal_id(&ast.arena.leaves[*idx as usize].value, table)?);
    }
    (!sides.is_empty()).then_some(sides)
}

pub(super) fn check(
    ast: &ParsedFile,
    table: &StringTable,
    path: &FilePath,
    errors: &mut Vec<ValidationError>,
) {
    if !is_bop_path(path) || !ast.errors.is_empty() {
        return;
    }
    for top in &ast.root_children {
        let Some(bop) = as_block(top, ast) else {
            continue;
        };
        let Some(sides) = local_sides(bop.children, ast, table) else {
            continue;
        };
        for child in bop.children {
            if !child_key_eq(child, ast, table, "left_side")
                && !child_key_eq(child, ast, table, "right_side")
            {
                continue;
            }
            let Child::Leaf(idx) = child else { continue };
            let leaf = &ast.arena.leaves[*idx as usize];
            let Some(id) = literal_id(&leaf.value, table) else {
                continue;
            };
            if !sides.iter().any(|side| side.eq_ignore_ascii_case(&id)) {
                let span = leaf.value_pos;
                errors.push(
                    ValidationError::from_code(
                        &error_codes::CW285_UNKNOWN_BOP_SIDE,
                        path,
                        span.start.line,
                        span.start.col,
                        &[&id],
                    )
                    .with_end(span.end),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_bop_text_under_common_is_eligible() {
        for path in [
            "common/bop/test.txt",
            "common/bop/nested/test.txt",
            "C:\\mods\\Example\\COMMON\\BOP\\sides.TXT",
        ] {
            assert!(is_bop_path(path), "{path}");
        }
        for path in ["events/bop/a.txt", "common/bop_old/a.txt", "common/bop/a.gfx"] {
            assert!(!is_bop_path(path), "{path}");
        }
    }
}
