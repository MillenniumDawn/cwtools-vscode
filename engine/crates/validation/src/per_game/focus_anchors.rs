//! Proven relative-position cycles in one HOI4 focus tree, and among the shared
//! focuses of one file. Do not merge similarly named focuses of different trees.
use super::common::{as_block, assigned_leaf, child_key_eq, literal_script_id, under_common_txt};
use crate::ctx::ValidationCtx;
use crate::{ValidationError, error_codes};
use cwtools_parser::ast::{Child, ParsedFile, SourceRange};
use cwtools_string_table::string_table::StringTable;
use std::collections::HashMap;

struct Focus {
    id: String,
    anchor: Option<(String, SourceRange)>,
}

fn read_focus(children: &[Child], ast: &ParsedFile, table: &StringTable) -> Option<Focus> {
    let mut id = None;
    let mut anchor = None;
    let mut saw_anchor = false;
    for child in children {
        if matches!(child, Child::ConditionalParam(_))
            || child_key_eq(child, ast, table, "inline_script")
        {
            return None;
        }
        if child_key_eq(child, ast, table, "id") {
            if id.is_some() {
                return None;
            }
            let leaf = assigned_leaf(child, ast)?;
            id = Some(literal_script_id(&leaf.value, table)?);
        } else if child_key_eq(child, ast, table, "relative_position_id") {
            // A computed or repeated anchor makes this edge uncertain, not
            // unrelated edges elsewhere in a tree with known IDs.
            anchor = if saw_anchor {
                None
            } else {
                assigned_leaf(child, ast).and_then(|leaf| {
                    literal_script_id(&leaf.value, table).map(|id| (id, leaf.value_pos))
                })
            };
            saw_anchor = true;
        }
    }
    Some(Focus { id: id?, anchor })
}

// The focuses that the tree defines itself. Unknown tree syntax keeps future
// import forms from being misclassified as layout-only metadata.
fn local_focuses(children: &[Child], ast: &ParsedFile, table: &StringTable) -> Option<Vec<Focus>> {
    let mut focuses = Vec::new();
    for child in children {
        match child {
            Child::Comment(_) => continue,
            Child::Leaf(idx) => {
                let leaf = &ast.arena.leaves[*idx as usize];
                let is_focus = table.with_string(leaf.key.lower, |key| match key {
                    "focus" => Some(true),
                    "id"
                    | "country"
                    | "default"
                    | "shared_focus"
                    | "reset_on_civilwar"
                    | "continuous_focus_position"
                    | "shortcut"
                    | "inlay_window"
                    | "initial_show_position"
                    | "alternate_icon_set" => Some(false),
                    _ => None,
                })??;
                if is_focus {
                    assigned_leaf(child, ast)?;
                    focuses.push(read_focus(as_block(child, ast)?.children, ast, table)?);
                }
            }
            _ => return None,
        }
    }
    Some(focuses)
}

// Three colors and an explicit path avoid recursion even for very long chains.
// Each node and edge is visited once. Rotation makes diagnostics independent
// of which incoming path first happens to enter the cycle.
fn cycles(edges: &[Option<usize>], mut report: impl FnMut(&[usize])) {
    let mut color = vec![0; edges.len()];
    let mut path = Vec::new();
    for start in 0..edges.len() {
        if color[start] != 0 {
            continue;
        }
        let mut next = Some(start);
        while let Some(i) = next {
            match color[i] {
                0 => {
                    color[i] = 1;
                    path.push(i);
                    next = edges[i];
                }
                1 => {
                    let begin = path.iter().position(|&node| node == i).unwrap();
                    let cycle = &mut path[begin..];
                    let first = cycle
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, node)| **node)
                        .unwrap()
                        .0;
                    cycle.rotate_left(first);
                    report(cycle);
                    break;
                }
                _ => break,
            }
        }
        for i in path.drain(..) {
            color[i] = 2;
        }
    }
}

/// `shared` tells whether `focuses` are shared focuses, not those of one tree.
fn report_cycles(
    focuses: &[Focus],
    shared: bool,
    ctx: &ValidationCtx,
    errors: &mut Vec<ValidationError>,
) {
    // Resolve references by their exact spelling. A duplicate (including a spelling
    // that differs only by case) makes the target ambiguous, and so does a shared
    // focus with the same ID, which the game may use instead.
    let mut ids = HashMap::new();
    let mut count = HashMap::<_, usize>::new();
    for (i, focus) in focuses.iter().enumerate() {
        ids.insert(focus.id.as_str(), i);
        *count.entry(focus.id.to_ascii_lowercase()).or_default() += 1;
    }
    let is_ambiguous = |id: &str| {
        count[&id.to_ascii_lowercase()] > 1
            || ctx.type_index.is_some_and(|index| {
                index.instances_named("shared_focus", id).len() > usize::from(shared)
            })
    };
    let edges: Vec<_> = focuses
        .iter()
        .map(|f| {
            f.anchor
                .as_ref()
                .and_then(|(id, _)| ids.get(id.as_str()).copied())
        })
        .collect();
    cycles(&edges, |cycle| {
        const DISPLAY_LIMIT: usize = 12;
        if cycle.iter().any(|&i| is_ambiguous(&focuses[i].id)) {
            return;
        }
        let first = &focuses[cycle[0]];
        let span = first.anchor.as_ref().unwrap().1;
        let mut names: Vec<_> = cycle
            .iter()
            .take(DISPLAY_LIMIT)
            .map(|&i| focuses[i].id.as_str())
            .collect();
        if cycle.len() > DISPLAY_LIMIT {
            names.push("…");
        }
        names.push(&first.id);
        let mut row = ValidationError::from_code(
            &error_codes::CW286_FOCUS_ANCHOR_CYCLE,
            ctx.file_path,
            span.start.line,
            span.start.col,
            &[&names.join(" -> ")],
        )
        .with_end(span.end);
        for &i in cycle.iter().skip(1).take(DISPLAY_LIMIT - 1) {
            let f = &focuses[i];
            row = row.with_related(&f.id, f.anchor.as_ref().unwrap().1);
        }
        errors.push(row);
    });
}

pub(super) fn check(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    let (ast, table) = (ctx.ast, ctx.table);
    if !under_common_txt(ctx.file_path, "national_focus") || !ast.errors.is_empty() {
        return;
    }
    let mut shared = Vec::new();
    for child in &ast.root_children {
        let is_key = |key| child_key_eq(child, ast, table, key);
        let block = assigned_leaf(child, ast).and(as_block(child, ast));
        if is_key("focus_tree") {
            if let Some(focuses) = block.and_then(|tree| local_focuses(tree.children, ast, table)) {
                report_cycles(&focuses, false, ctx, errors);
            }
        } else if is_key("shared_focus") || is_key("joint_focus") {
            shared.push(block.and_then(|focus| read_focus(focus.children, ast, table)));
        }
    }
    if let Some(shared) = shared.into_iter().collect::<Option<Vec<_>>>() {
        report_cycles(&shared, true, ctx, errors);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_match_return_to_start_for_every_graph_of_up_to_five_nodes() {
        for size in 1usize..=5 {
            let radix = size + 1;
            for mut pattern in 0..radix.pow(size as u32) {
                let mut edges = Vec::with_capacity(size);
                for _ in 0..size {
                    let edge = pattern % radix;
                    edges.push((edge < size).then_some(edge));
                    pattern /= radix;
                }
                let mut seen = vec![false; size];
                cycles(&edges, |cycle| {
                    assert_eq!(cycle.iter().min(), cycle.first());
                    for (i, &node) in cycle.iter().enumerate() {
                        assert!(!seen[node], "{edges:?}");
                        seen[node] = true;
                        assert_eq!(edges[node], Some(cycle[(i + 1) % cycle.len()]));
                    }
                });
                for (start, seen) in seen.into_iter().enumerate() {
                    let cyclic = std::iter::successors(edges[start], |&next| edges[next])
                        .take(size)
                        .any(|next| next == start);
                    assert_eq!(seen, cyclic, "node {start} in {edges:?}");
                }
            }
        }
    }

    #[test]
    fn long_chain_feeding_a_two_node_cycle_is_iterative_and_reported_once() {
        let mut edges: Vec<_> = (1..=50_000).map(Some).collect();
        edges.push(Some(49_999));
        let mut output = Vec::new();
        cycles(&edges, |cycle| output.push(cycle.to_vec()));
        assert_eq!(output, [vec![49_999, 50_000]]);
    }
}
