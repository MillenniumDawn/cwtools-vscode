//! Names in HOI4 scripted GUIs that no interface element has (CW279).

use crate::ctx::ValidationCtx;
use crate::per_game::common::under_common_txt;
use crate::rule_core::best_suggestion;
use crate::{ValidationError, error_codes};
use cwtools_index::TypeIndex;
use cwtools_parser::ast::{Arena, Child, KeyedClause, Value};
use cwtools_parser::fix::{SuggestedFix, key_token_range};
use cwtools_parser::unquote;

const WINDOW: &str = "containerWindowType";
/// The sets that the rules for `.gui` files fill with the names of elements.
const ELEMENT_SETS: [&str; 2] = ["gui_element_name", "containerWindowTypeChild"];
/// What can stand between the name of an element and `_click`, in any order.
const CLICK_MODIFIERS: [&str; 4] = ["_right", "_alt", "_control", "_shift"];

pub(crate) fn check(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    let Some(index) = ctx.type_index else {
        return;
    };
    if !under_common_txt(ctx.logical_path, "scripted_guis") {
        return;
    }
    let arena = &ctx.ast.arena;
    for gui in blocks(&ctx.ast.root_children, arena).flat_map(|root| blocks(root.children, arena)) {
        // Where the window or the one a list shows is not known, as one of the base game
        // without that loaded, its elements are not known either.
        let mut lists = blocks(gui.children, arena)
            .filter(|part| ctx.table.get_string(part.key.lower).as_deref() == Some("dynamic_lists"))
            .flat_map(|part| blocks(part.children, arena));
        if window_is_known(ctx, index, &gui, "window_name") != Some(true)
            || lists
                .any(|list| window_is_known(ctx, index, &list, "entry_container") == Some(false))
        {
            continue;
        }
        for part in blocks(gui.children, arena) {
            let kind = ctx.table.get_string(part.key.lower).unwrap_or_default();
            for entry in blocks(part.children, arena) {
                let key = ctx.table.get_string(entry.key.normal).unwrap_or_default();
                let names: Vec<&str> = elements(&kind, unquote(&key)).collect();
                if !names.is_empty() && !names.iter().any(|name| is_element(index, name)) {
                    errors.push(unknown_element_error(ctx, index, &entry, &key, &names));
                }
            }
        }
    }
}

/// The elements that an effect or trigger called `name` in a scripted GUI can belong to.
pub fn scripted_gui_elements(name: &str) -> impl Iterator<Item = &str> {
    elements("effects", name).chain(elements("triggers", name))
}

/// The elements that `name` in the block `kind` can belong to: `my_button_right` and `my_button`
/// for `my_button_right_click`, because a button can be called `arrow_right`.
fn elements<'a>(kind: &str, name: &'a str) -> impl Iterator<Item = &'a str> + use<'a> {
    let (element, is_click) = match kind {
        "properties" | "dynamic_lists" => (Some(name), false),
        "effects" | "ai_weights" => (name.strip_suffix("_click"), true),
        "triggers" => match name.strip_suffix("_visible") {
            Some(element) => (Some(element), false),
            None => (name.strip_suffix("_click_enabled"), true),
        },
        _ => (None, false),
    };
    std::iter::successors(element, move |element| {
        CLICK_MODIFIERS
            .iter()
            .filter(|_| is_click)
            .find_map(|modifier| element.strip_suffix(modifier))
    })
}

fn blocks<'a>(children: &'a [Child], arena: &'a Arena) -> impl Iterator<Item = KeyedClause<'a>> {
    children
        .iter()
        .filter_map(|child| arena.keyed_clause(child))
}

/// Whether the window that `block` names in `field` is loaded. `None` when it names none.
fn window_is_known(
    ctx: &ValidationCtx,
    index: &TypeIndex,
    block: &KeyedClause<'_>,
    field: &str,
) -> Option<bool> {
    block.children.iter().find_map(|child| {
        let Child::Leaf(idx) = child else {
            return None;
        };
        let leaf = &ctx.ast.arena.leaves[*idx as usize];
        let (Value::String(window) | Value::QString(window)) = &leaf.value else {
            return None;
        };
        if ctx.table.with_string(leaf.key.lower, |key| key == field) != Some(true) {
            return None;
        }
        ctx.table.with_string(window.normal, |window| {
            index.contains(WINDOW, unquote(window))
        })
    })
}

fn element_names(index: &TypeIndex) -> impl Iterator<Item = &str> {
    ELEMENT_SETS
        .iter()
        .flat_map(|set| index.value_set_values.values(set))
}

fn is_element(index: &TypeIndex, name: &str) -> bool {
    ELEMENT_SETS
        .iter()
        .any(|set| index.value_set_values.contains(set, name))
        || index.contains(WINDOW, name)
        || element_names(index).any(|known| known.eq_ignore_ascii_case(name))
}

/// The error for `key`, which can belong to any of `names`, the longest first. It is about the
/// one that comes close to a known element.
fn unknown_element_error(
    ctx: &ValidationCtx,
    index: &TypeIndex,
    entry: &KeyedClause<'_>,
    key: &str,
    names: &[&str],
) -> ValidationError {
    let suggestion = names
        .iter()
        .find_map(|name| Some((*name, best_suggestion(name, element_names(index))?)));
    let element = suggestion.map_or(names[names.len() - 1], |(name, _)| name);
    let range = key_token_range(entry.pos.start, key.chars().count());
    let error = ValidationError::from_code(
        &error_codes::CW279_UNKNOWN_GUI_ELEMENT,
        ctx.file_path,
        range.start.line,
        range.start.col,
        &[element],
    )
    .with_end(range.end);
    match suggestion {
        Some((_, candidate)) => error.with_fix(SuggestedFix::replace(
            cwtools_i18n::format(cwtools_i18n::Key::ActionDidYouMean, &[candidate]),
            range,
            key.replacen(element, candidate, 1),
        )),
        None => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_belongs_to_the_element_it_starts_with() {
        for (kind, name, expected) in [
            ("effects", "my_button_click", &["my_button"][..]),
            (
                "effects",
                "arrow_right_shift_click",
                &["arrow_right_shift", "arrow_right", "arrow"],
            ),
            ("ai_weights", "my_button_click", &["my_button"]),
            ("triggers", "my_button_click_enabled", &["my_button"]),
            (
                "triggers",
                "my_button_alt_click_enabled",
                &["my_button_alt", "my_button"],
            ),
            // Only a click has modifiers.
            ("triggers", "my_button_right_visible", &["my_button_right"]),
            ("properties", "my_button_right", &["my_button_right"]),
            ("dynamic_lists", "my_grid", &["my_grid"]),
            // Nothing the game gives a meaning to.
            ("effects", "my_button", &[]),
            ("triggers", "my_button", &[]),
            ("visible", "has_war", &[]),
        ] {
            let elements: Vec<_> = elements(kind, name).collect();
            assert_eq!(elements, expected, "{kind}: {name}");
        }
    }
}
