use cwtools_parser::ast::{Arena, Child, Leaf, ParsedFile, SourcePos, SourceRange, Value};
use cwtools_string_table::string_table::StringTable;

use crate::leaf_value_string;

/// A hint about what kind of reference a leaf's value or key represents.
/// Used by the LSP for hover text and goto-definition. Populated from the
/// matched rule's right-hand side (the LSP's `hint_from_rule_right`, fed by
/// `cwtools_validation::position::rules_at_pos`).
#[derive(Debug, Clone)]
pub enum ReferenceHint {
    /// The value is a reference to an instance of `type_name`.
    TypeRef { type_name: String, value: String },
    /// The value is a localisation key.
    LocRef { key: String },
    /// The value is a member of enum `enum_name`.
    EnumRef { enum_name: String, value: String },
    /// The key/value is a file path.
    FileRef { path: String },
    /// The value is a scope name.
    ScopeName { name: String },
    /// The value is a read of a defined script variable (`value[variable]`).
    Variable { name: String, namespace: String },
    /// Classification was not possible with current rule depth.
    Unknown,
}

/// Which kind of AST element is at the cursor.
#[derive(Debug, Clone)]
pub enum PositionElement {
    /// A `key = value` leaf (a `key = { … }` clause reports an empty value).
    Leaf { key: String, value: String },
    /// A bare value inside a clause (no key).
    LeafValue { value: String },
}

/// Find the AST element at `(line, col)` without rule classification.
/// Use this when no ruleset is available or only the key/value is needed.
pub fn element_at_position(
    file: &ParsedFile,
    line: u32,
    col: u16,
    table: &StringTable,
) -> Option<PositionElement> {
    let target = SourcePos { line, col };
    find_element_in_children(&file.root_children, &file.arena, &target, table)
}

/// Whether `(line, col)` falls on the key of the innermost `key = value` leaf
/// there, rather than on its operator or value. `None` off any leaf.
pub fn position_is_on_key(file: &ParsedFile, line: u32, col: u16) -> Option<bool> {
    let (leaf, _) = leaf_at_position(file, line, col)?;
    let start = &leaf.value_pos.start;
    Some((line, col) < (start.line, start.col))
}

/// The innermost `key = value` leaf at `(line, col)`, and the one whose block it is in.
pub fn leaf_at_position(file: &ParsedFile, line: u32, col: u16) -> Option<(&Leaf, Option<&Leaf>)> {
    let target = SourcePos { line, col };
    let mut found: Option<(&Leaf, Option<&Leaf>)> = None;
    let mut children = &file.root_children[..];
    while let Some(leaf) = children.iter().rev().find_map(|child| match child {
        Child::Leaf(idx) => {
            let leaf = &file.arena.leaves[*idx as usize];
            pos_in_range(&target, &leaf.pos).then_some(leaf)
        }
        _ => None,
    }) {
        found = Some((leaf, found.map(|(parent, _)| parent)));
        let Value::Clause(nested) = &leaf.value else {
            break;
        };
        children = nested;
    }
    found
}

fn find_element_in_children(
    children: &[Child],
    arena: &Arena,
    target: &SourcePos,
    table: &StringTable,
) -> Option<PositionElement> {
    for child in children.iter().rev() {
        match child {
            Child::Leaf(idx) => {
                let leaf = &arena.leaves[*idx as usize];
                if pos_in_range(target, &leaf.pos) {
                    let key = table.get_string(leaf.key.normal).unwrap_or_default();
                    let value = leaf_value_string(&leaf.value, table);
                    if let Value::Clause(ch) = &leaf.value
                        && let Some(inner) = find_element_in_children(ch, arena, target, table)
                    {
                        return Some(inner);
                    }
                    return Some(PositionElement::Leaf { key, value });
                }
            }
            Child::LeafValue(idx) => {
                let lv = &arena.leaf_values[*idx as usize];
                if pos_in_range(target, &lv.pos) {
                    let value = leaf_value_string(&lv.value, table);
                    return Some(PositionElement::LeafValue { value });
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether `range` holds the position, both ends included. A leaf ends where the
/// next token starts, so where two neighbors both hold it, the later one is meant.
fn pos_in_range(pos: &SourcePos, range: &SourceRange) -> bool {
    let start = &range.start;
    let end = &range.end;
    if pos.line < start.line || pos.line > end.line {
        return false;
    }
    if pos.line == start.line && pos.col < start.col {
        return false;
    }
    if pos.line == end.line && pos.col > end.col {
        return false;
    }
    true
}
