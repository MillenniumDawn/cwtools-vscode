use crate::ctx::ValidationCtx;
use crate::{ValidationError, error_codes};
use cwtools_parser::ast::{Child, Leaf, Operator, ParsedFile, SourcePos, SourceRange, Value};
use cwtools_rules::rules_types::{RuleSet, TypeDefinition};
use cwtools_string_table::string_table::{StringId, StringTable};

pub(crate) fn under_dir_segment(file_path: &str, segment: &str) -> bool {
    let norm = file_path.replace('\\', "/");
    norm.rsplit_once('/')
        .is_some_and(|(dir, _)| dir.split('/').any(|s| s.eq_ignore_ascii_case(segment)))
}

fn dir_of(file_path: &str) -> Option<String> {
    let norm = file_path.replace('\\', "/");
    norm.rsplit_once('/')
        .map(|(dir, _)| dir.to_ascii_lowercase())
}

/// Whether the file sits directly in the lowercase, `/`-separated `suffix`.
/// A leading prefix such as a DLC folder is allowed.
pub(crate) fn parent_dir_is(file_path: &str, suffix: &str) -> bool {
    dir_of(file_path).is_some_and(|dir| dir == suffix || dir.ends_with(&format!("/{suffix}")))
}

/// Match an engine's `common/<directory>` text paths without allocating or relying
/// on the host platform's path separators. A DLC prefix and subfolders are valid.
pub(crate) fn under_common_txt(path: &str, directory: &str) -> bool {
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
    let mut below_directory = false;
    for part in parts {
        if below_directory && part.eq_ignore_ascii_case("common") {
            return true;
        }
        below_directory = part.eq_ignore_ascii_case(directory);
    }
    false
}

/// A literal script identifier. Do not turn an unresolved expression into a
/// missing name or an edge. Preserve case for the calling game's comparison.
pub(crate) fn literal_script_id(value: &Value, table: &StringTable) -> Option<String> {
    let (Value::String(tokens) | Value::QString(tokens)) = value else {
        return None;
    };
    table.with_string(tokens.normal, |raw| {
        let id = cwtools_parser::unquote(raw);
        (!id.is_empty()
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')))
        .then(|| id.to_owned())
    })?
}

/// Only `=` defines a static value; comparison/conditional operators cannot
/// establish an identifier or an edge in an engine-owned data definition.
pub(crate) fn assigned_leaf<'a>(child: &Child, ast: &'a ParsedFile) -> Option<&'a Leaf> {
    let Child::Leaf(idx) = child else { return None };
    let leaf = &ast.arena.leaves[*idx as usize];
    (leaf.op == Operator::Equals).then_some(leaf)
}

pub(crate) fn child_key_eq(
    child: &Child,
    ast: &ParsedFile,
    table: &StringTable,
    expected: &str,
) -> bool {
    match child {
        Child::Leaf(idx) => {
            let leaf = &ast.arena.leaves[*idx as usize];
            table
                .with_string(leaf.key.normal, |k| k.eq_ignore_ascii_case(expected))
                .unwrap_or(false)
        }
        _ => false,
    }
}

/// Whether a block can gain or lose fields that are not visible here.
pub(crate) fn has_expansion(children: &[Child], ast: &ParsedFile, table: &StringTable) -> bool {
    children.iter().any(|child| {
        matches!(child, Child::ConditionalParam(_))
            || child_key_eq(child, ast, table, "inline_script")
    })
}

pub(crate) fn child_is_always_no(child: &Child, ast: &ParsedFile, table: &StringTable) -> bool {
    as_block(child, ast).is_some_and(|block| {
        block.children.iter().any(|c| {
            if !child_key_eq(c, ast, table, "always") {
                return false;
            }
            let Child::Leaf(idx) = c else { return false };
            match &ast.arena.leaves[*idx as usize].value {
                Value::Bool(b) => !*b,
                Value::String(t) | Value::QString(t) => table
                    .with_string(t.normal, |s| s.eq_ignore_ascii_case("no"))
                    .unwrap_or(false),
                _ => false,
            }
        })
    })
}

pub(crate) struct Block<'a> {
    pub key_lower: StringId,
    pub children: &'a [Child],
    pub range: SourceRange,
}

impl Block<'_> {
    pub fn key_string_lower(&self, table: &StringTable) -> String {
        table.get_string(self.key_lower).unwrap_or_default()
    }
}

pub(crate) fn key_len(table: &StringTable, key: StringId) -> usize {
    table.with_string(key, |k| k.chars().count()).unwrap_or(0)
}

pub(crate) fn as_block<'a>(child: &Child, ast: &'a ParsedFile) -> Option<Block<'a>> {
    match child {
        Child::Leaf(idx) => {
            let l = &ast.arena.leaves[*idx as usize];
            if let Value::Clause(children) = &l.value {
                Some(Block {
                    key_lower: l.key.lower,
                    children,
                    range: l.pos,
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(crate) fn walk_blocks(children: &[Child], ast: &ParsedFile, f: &mut impl FnMut(&Block<'_>)) {
    for child in children {
        let Some(block) = as_block(child, ast) else {
            continue;
        };
        f(&block);
        walk_blocks(block.children, ast, f);
    }
}

pub(crate) fn validate_common(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    check_duplicate_type_defs(ctx, errors);
}

fn check_duplicate_type_defs(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    let Some(type_index) = ctx.type_index else {
        return;
    };
    if !ctx.ruleset.types.iter().any(|td| td.unique) {
        return;
    }
    for (type_name, inst) in type_index.instances_in_file(ctx.file_path) {
        if !find_matching_type(type_name, ctx.ruleset).is_some_and(|td| td.unique) {
            continue;
        }
        if type_index.workspace_definition_count(type_name, &inst.name) < 2 {
            continue;
        }
        let end = SourcePos {
            line: inst.location.end.0,
            col: inst.location.end.1,
        };
        errors.push(
            ValidationError::from_code(
                &error_codes::CW261_DUPLICATE_TYPE_DEF,
                ctx.file_path,
                inst.location.line,
                inst.location.col,
                &[&inst.name, type_name],
            )
            .with_end(end),
        );
    }
}

fn find_matching_type<'a>(key: &str, ruleset: &'a RuleSet) -> Option<&'a TypeDefinition> {
    ruleset.type_by_name().get(key).map(|&i| &ruleset.types[i])
}
