//! HOI4 `map/railways.txt` and `map/supply_nodes.txt`, which hold one record of numbers per
//! line. The script parser reads them as a run of bare values.

use std::iter::from_fn;

use cwtools_index::ProvinceTable;
use cwtools_parser::ast::{Child, ParsedFile, SourcePos, SourceRange, Value};

use crate::ctx::ValidationCtx;
use crate::{FilePath, ValidationError, error_codes};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowFile {
    /// `<level> <count> <province>...`
    Railways,
    /// `<level> <province>`
    SupplyNodes,
}

impl RowFile {
    fn of(logical_path: &str) -> Option<Self> {
        if logical_path.eq_ignore_ascii_case("map/railways.txt") {
            Some(Self::Railways)
        } else if logical_path.eq_ignore_ascii_case("map/supply_nodes.txt") {
            Some(Self::SupplyNodes)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Token {
    /// `None` unless it is a whole number that can be an ID or a count.
    number: Option<u32>,
    range: SourceRange,
}

/// Reports on the row file `ctx` validates. Provinces are only looked up when the map in
/// effect is known.
pub(crate) fn check(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    let Some(file) = RowFile::of(ctx.logical_path) else {
        return;
    };
    let map = ctx.type_index.and_then(|index| index.provinces.as_deref());
    let mut tokens = ctx
        .ast
        .root_children
        .iter()
        .filter_map(|child| token(child, ctx.ast))
        .peekable();
    while let Some(line) = tokens.peek().map(|token| token.range.start.line) {
        let mut row = from_fn(|| tokens.next_if(|token| token.range.start.line == line));
        check_row(file, &mut row, map, ctx.file_path, errors);
        // Surplus tokens are not an error, but they still belong to this row.
        row.for_each(drop);
    }
}

fn check_row(
    file: RowFile,
    row: &mut impl Iterator<Item = Token>,
    map: Option<&ProvinceTable>,
    path: &FilePath,
    errors: &mut Vec<ValidationError>,
) {
    let malformed = |token: Token, expected: &str| {
        row_error(&error_codes::CW293_MALFORMED_ROW, token, path, &[expected])
    };
    let Some(level) = row.next() else {
        return;
    };
    if level.number.is_none() {
        errors.push(malformed(level, "a level"));
    }
    let count = match file {
        RowFile::SupplyNodes => None,
        RowFile::Railways => {
            let written = row.next();
            let Some(count) = written.and_then(|token| Some((token, token.number?))) else {
                errors.push(malformed(written.unwrap_or(level), "a province count"));
                return;
            };
            Some(count)
        }
    };
    let wanted = count.map_or(1, |(_, declared)| declared);
    let mut listed = 0;
    for province in row.take(usize::try_from(wanted).unwrap_or(usize::MAX)) {
        listed += 1;
        match province.number {
            None => errors.push(malformed(province, "a province ID")),
            // Province 0 is always valid.
            Some(id) if id != 0 && map.is_some_and(|map| map.kind(id).is_none()) => {
                errors.push(row_error(
                    &error_codes::CW295_UNKNOWN_ROW_PROVINCE,
                    province,
                    path,
                    &[&id.to_string()],
                ));
            }
            Some(_) => {}
        }
    }
    if listed < wanted {
        errors.push(match count {
            Some((token, _)) => row_error(
                &error_codes::CW294_SHORT_RAILWAY,
                token,
                path,
                &[&wanted.to_string(), &listed.to_string()],
            ),
            None => malformed(level, "a province ID"),
        });
    }
}

/// The token `child` starts, `None` for a comment.
fn token(child: &Child, ast: &ParsedFile) -> Option<Token> {
    let (number, SourceRange { start, end }) = match child {
        Child::Comment(_) => return None,
        Child::LeafValue(idx) => {
            let written = &ast.arena.leaf_values[*idx as usize];
            let number = match written.value {
                Value::Int(number) => u32::try_from(number).ok(),
                _ => None,
            };
            (number, written.pos)
        }
        Child::Leaf(idx) => {
            let leaf = &ast.arena.leaves[*idx as usize];
            // The leaf's own end takes in the blank space after it.
            let range = SourceRange {
                start: leaf.pos.start,
                end: leaf.value_pos.end,
            };
            (None, range)
        }
        Child::ConditionalParam(idx) => (None, ast.arena.conditional_params[*idx as usize].pos),
    };
    // A block or string may run over later rows, so only its first character is marked.
    let end = if end.line == start.line {
        end
    } else {
        SourcePos {
            line: start.line,
            col: start.col.saturating_add(1),
        }
    };
    Some(Token {
        number,
        range: SourceRange { start, end },
    })
}

fn row_error(
    code: &error_codes::ErrorCode,
    token: Token,
    file: &FilePath,
    args: &[&str],
) -> ValidationError {
    let SourceRange { start, end } = token.range;
    ValidationError::from_code(code, file, start.line, start.col, args).with_end(end)
}
