//! HOI4 provinces and the strategic regions and states that take them.

mod blocks;

use std::collections::BTreeSet;

use cwtools_index::{
    ProvinceEntry, ProvinceGroup, ProvinceKind, ProvinceList, ProvinceTable, TypeIndex,
};
use cwtools_parser::ast::{Child, ParsedFile, SourcePos, SourceRange, Value};
use cwtools_string_table::string_table::StringTable;

use crate::ctx::ValidationCtx;
use crate::per_game::common::{Block, as_block, assigned_leaf, child_key_eq, has_expansion};
use crate::{FilePath, ValidationError, error_codes};

pub(crate) use blocks::Keys;

/// How many IDs a diagnostic about missing provinces names.
const SHOWN_IDS: usize = 5;

/// The provinces the file at `logical_path` lists, `None` outside the region and state
/// folders. The list is uncertain when the game may read more than is written here.
pub fn collect_province_list(
    ast: &ParsedFile,
    table: &StringTable,
    logical_path: &str,
) -> Option<ProvinceList> {
    let group = ProvinceGroup::of(logical_path)?;
    let parsed = ast.errors.is_empty();
    let mut certain = parsed && !has_expansion(&ast.root_children, ast, table);
    let mut entries = Vec::new();
    let mut anchor = None;
    // A file that does not parse may hold blocks the game would not read.
    let definitions: Vec<Block<'_>> = ast
        .root_children
        .iter()
        .filter(|child| parsed && child_key_eq(child, ast, table, group.block_key()))
        .filter_map(|child| as_block(child, ast))
        .collect();
    for definition in &definitions {
        certain &= !has_expansion(definition.children, ast, table);
        let mut lists = 0;
        for child in definition.children {
            if !child_key_eq(child, ast, table, "provinces") {
                continue;
            }
            lists += 1;
            let Some(provinces) = as_block(child, ast) else {
                certain = false;
                continue;
            };
            anchor.get_or_insert((provinces.range.start.line, provinces.range.start.col));
            for child in provinces.children {
                match child {
                    Child::Comment(_) => {}
                    Child::LeafValue(idx) => {
                        let written = &ast.arena.leaf_values[*idx as usize];
                        let Value::Int(id) = written.value else {
                            certain = false;
                            continue;
                        };
                        if let Ok(id) = u32::try_from(id) {
                            entries.push(ProvinceEntry {
                                id,
                                line: written.pos.start.line,
                                col: written.pos.start.col,
                                end: (written.pos.end.line, written.pos.end.col),
                            });
                        }
                    }
                    _ => certain = false,
                }
            }
        }
        certain &= lists <= 1;
    }
    let id = match definitions.as_slice() {
        [definition] => definition
            .children
            .iter()
            .filter(|child| child_key_eq(child, ast, table, "id"))
            .find_map(|child| whole_number(&assigned_leaf(child, ast)?.value)),
        _ => None,
    };
    Some(ProvinceList {
        path: logical_path.to_ascii_lowercase(),
        name: logical_path.to_string(),
        group,
        id,
        entries,
        anchor: anchor.unwrap_or((1, 0)),
        certain,
    })
}

fn whole_number(value: &Value) -> Option<u32> {
    match value {
        Value::Int(number) => u32::try_from(*number).ok(),
        _ => None,
    }
}

/// Provinces of the workspace's own `definition.csv`, called `map_file` in the report, that
/// no strategic region or state takes: one diagnostic per group, on the row of the first.
pub fn check_province_coverage(index: &TypeIndex, map_file: &FilePath) -> Vec<ValidationError> {
    let Some(map) = index.provinces.as_deref() else {
        return Vec::new();
    };
    let coverage = index.province_lists.coverage();
    ProvinceGroup::ALL
        .into_iter()
        .filter(|&group| coverage.known(group))
        .filter_map(|group| {
            let ids: Vec<u32> = map
                .iter()
                .filter(|&(id, kind)| must_be_in(group, id, kind) && !coverage.listed(group, id))
                .map(|(id, _)| id)
                .collect();
            let line = map.line(*ids.first()?)?;
            Some(missing(group, &ids, map_file, (line, 0)))
        })
        .collect()
}

/// Reports provinces in the block of a state they are not in and, on a region or state file,
/// provinces listed twice, sea provinces in a state and, when the map is not the workspace's,
/// those this file's override dropped.
pub(crate) fn check(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    let Some(index) = ctx.type_index else {
        return;
    };
    // Without a snapshot the lists are not all in, or are not ones this can judge.
    let (Some(map), Some(snapshot)) = (index.provinces.as_deref(), index.province_lists.snapshot())
    else {
        return;
    };
    let list = index.province_lists.get(ctx.file_path);
    blocks::check(ctx, map, index.province_lists.coverage(), list, errors);
    let Some(list) = list else {
        return;
    };
    check_entries(index, map, list, ctx.file_path, errors);
    // A missing province has no script location. With no workspace `definition.csv` to
    // report it on, the file that overrides a lower one which listed it is what dropped it.
    if snapshot.workspace_map.is_none()
        && let Some(overridden) = snapshot.lower_list(&list.path)
    {
        check_dropped(index, map, list, overridden, ctx.file_path, errors);
    }
}

fn check_entries(
    index: &TypeIndex,
    map: &ProvinceTable,
    list: &ProvinceList,
    file: &FilePath,
    errors: &mut Vec<ValidationError>,
) {
    let coverage = index.province_lists.coverage();
    for entry in &list.entries {
        let Some(kind) = map.kind(entry.id).filter(|_| entry.id != 0) else {
            continue;
        };
        if coverage.listings(list.group, entry.id).nth(1).is_some() {
            let twin = list.entries.iter().find(|other| {
                other.id == entry.id && (other.line, other.col) != (entry.line, entry.col)
            });
            let at = twin
                .map(|twin| format!("on line {}", twin.line))
                .or_else(|| {
                    coverage
                        .listings(list.group, entry.id)
                        .find(|&name| name != list.name)
                        .map(|name| format!("in {name}"))
                });
            if let Some(at) = at {
                let error = entry_error(
                    &error_codes::CW290_DUPLICATE_PROVINCE,
                    entry,
                    file,
                    &[&entry.id.to_string(), &at],
                );
                errors.push(match twin {
                    Some(twin) => error.with_related("also listed here", entry_range(twin)),
                    None => error,
                });
            }
        }
        if list.group == ProvinceGroup::State && kind == ProvinceKind::Sea {
            errors.push(entry_error(
                &error_codes::CW291_SEA_PROVINCE_IN_STATE,
                entry,
                file,
                &[&entry.id.to_string()],
            ));
        }
    }
}

/// Provinces `overridden` listed that the file replacing it left in none.
fn check_dropped(
    index: &TypeIndex,
    map: &ProvinceTable,
    list: &ProvinceList,
    overridden: &ProvinceList,
    file: &FilePath,
    errors: &mut Vec<ValidationError>,
) {
    let coverage = index.province_lists.coverage();
    if !coverage.known(list.group) {
        return;
    }
    let dropped: BTreeSet<u32> = overridden
        .entries
        .iter()
        .map(|entry| entry.id)
        .filter(|&id| {
            map.kind(id)
                .is_some_and(|kind| must_be_in(list.group, id, kind))
                && !coverage.listed(list.group, id)
        })
        .collect();
    if !dropped.is_empty() {
        let ids: Vec<u32> = dropped.into_iter().collect();
        errors.push(missing(list.group, &ids, file, list.anchor));
    }
}

/// Province 0 is in no region or state.
fn must_be_in(group: ProvinceGroup, id: u32, kind: ProvinceKind) -> bool {
    id != 0 && group.requires(kind)
}

fn missing(
    group: ProvinceGroup,
    ids: &[u32],
    file: &FilePath,
    (line, col): (u32, u16),
) -> ValidationError {
    let code = match group {
        ProvinceGroup::Region => &error_codes::CW288_PROVINCE_WITHOUT_REGION,
        ProvinceGroup::State => &error_codes::CW289_PROVINCE_WITHOUT_STATE,
    };
    let mut shown = ids
        .iter()
        .take(SHOWN_IDS)
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if ids.len() > SHOWN_IDS {
        shown.push_str(", ...");
    }
    ValidationError::from_code(code, file, line, col, &[&ids.len().to_string(), &shown])
}

fn entry_error(
    code: &error_codes::ErrorCode,
    entry: &ProvinceEntry,
    file: &FilePath,
    args: &[&str],
) -> ValidationError {
    ValidationError::from_code(code, file, entry.line, entry.col, args)
        .with_end(entry_range(entry).end)
}

fn entry_range(entry: &ProvinceEntry) -> SourceRange {
    let (line, col) = entry.end;
    SourceRange {
        start: SourcePos {
            line: entry.line,
            col: entry.col,
        },
        end: SourcePos { line, col },
    }
}
