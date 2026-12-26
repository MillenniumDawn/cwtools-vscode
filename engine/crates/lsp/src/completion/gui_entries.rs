//! Completion for the entries of a scripted GUI: `my_button_click` for the button `my_button`.

use std::collections::HashSet;

use cwtools_rules::rules_types::{NewField, NewRule, RuleSet, RuleType};
use cwtools_validation::per_game::hoi4::gui_entry_endings;
use tower_lsp::lsp_types::{CompletionItem, CompletionItemKind, InsertTextFormat};

use super::generate_node_snippet;
use super::snippets::quote_if_needed;
use crate::gui_elements::GuiBlock;

/// The entries that `block` can have for the elements of its windows. They stand in for the rule
/// that takes any name, which this removes from `rules`.
pub(super) fn gui_entries(
    block: &GuiBlock,
    rules: &mut Vec<NewRule>,
    ruleset: &RuleSet,
) -> Vec<CompletionItem> {
    let any_name = rules.extract_if(.., |(rule, _)| {
        let RuleType::NodeRule { left, .. } = rule else {
            return false;
        };
        match left {
            NewField::ScalarField => true,
            // This one lists the elements of all windows, for want of anything better.
            NewField::VariableGetField(_) => block.is_complete,
            _ => false,
        }
    });
    let Some((RuleType::NodeRule { rules: inner, .. }, _)) = any_name.last() else {
        return Vec::new();
    };
    let elements = block.elements.iter();
    let mut entries: Vec<_> = elements
        .flat_map(|element| {
            let endings = gui_entry_endings(block.kind, &element.kind);
            endings.map(move |(modifier, ending)| (element, modifier, ending))
        })
        .collect();
    // A plain click is what most buttons are for, also that of a button called `arrow_right`.
    entries.sort_by_key(|(_, modifier, _)| !modifier.is_empty());
    let mut seen = HashSet::new();
    let entries = entries
        .into_iter()
        .filter_map(|(element, modifier, ending)| {
            let label = format!("{}{modifier}{ending}", element.name);
            if !seen.insert(label.to_ascii_lowercase()) {
                return None;
            }
            let rank = if modifier.is_empty() { 1 } else { 2 };
            Some(CompletionItem {
                kind: Some(CompletionItemKind::STRUCT),
                detail: Some(element.kind.clone()),
                insert_text: Some(generate_node_snippet(
                    &quote_if_needed(&label),
                    &inner,
                    ruleset,
                )),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                sort_text: Some(format!("{rank}_{label}")),
                label,
                ..Default::default()
            })
        });
    entries.collect()
}
