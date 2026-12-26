use cwtools_rules::rules_types::{NewField, RuleSet, RuleType, ValueType};
use tower_lsp::lsp_types::CompletionItem;

use super::builders::enum_values_for;

pub(crate) fn generate_node_snippet(
    key: &str,
    child_rules: &[(RuleType, cwtools_rules::rules_types::Options)],
    ruleset: &RuleSet,
) -> String {
    node_snippet(key, 1, child_rules, ruleset)
}

/// A block whose key is a name still to be made up, so `placeholder` is typed over first.
pub(super) fn generate_named_snippet(
    placeholder: &str,
    child_rules: &[(RuleType, cwtools_rules::rules_types::Options)],
    ruleset: &RuleSet,
) -> String {
    let key = format!("${{1:{placeholder}}}");
    node_snippet(&key, 2, child_rules, ruleset)
}

fn node_snippet(
    key: &str,
    mut tab_stop: u32,
    child_rules: &[(RuleType, cwtools_rules::rules_types::Options)],
    ruleset: &RuleSet,
) -> String {
    let mut required_parts: Vec<String> = Vec::new();

    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    for (rule_type, opts) in child_rules {
        if opts.min < 1 {
            continue;
        }
        match rule_type {
            RuleType::LeafRule {
                left: NewField::SpecificField(k),
                right,
            } => {
                if seen.contains(k) {
                    continue;
                }
                seen.insert(k.clone());
                let placeholder =
                    leaf_right_placeholder(right, tab_stop, ruleset, opts.value_required_quotes);
                required_parts.push(format!("\t{} = {}", k, placeholder));
                tab_stop += 1;
            }
            RuleType::NodeRule {
                left: NewField::SpecificField(k),
                ..
            } => {
                if seen.contains(k) {
                    continue;
                }
                seen.insert(k.clone());
                required_parts.push(format!("\t{} = {{ ${} }}", k, tab_stop));
                tab_stop += 1;
            }
            _ => {}
        }
    }

    if required_parts.is_empty() {
        format!("{} = {{\n\t$0\n}}", key)
    } else {
        let body = required_parts.join("\n");
        format!("{} = {{\n{}\n}}", key, body)
    }
}

pub(super) fn alias_completion_snippet(
    key: &str,
    rule: &RuleType,
    ruleset: &RuleSet,
    required_quotes: bool,
) -> Option<String> {
    match rule {
        RuleType::NodeRule { rules, .. } => Some(generate_node_snippet(key, rules, ruleset)),
        RuleType::LeafRule { right, .. } => Some(format!(
            "{} = {}$0",
            key,
            leaf_right_placeholder(right, 1, ruleset, required_quotes)
        )),
        _ => None,
    }
}

pub(super) fn leaf_right_placeholder(
    right: &NewField,
    tab_stop: u32,
    ruleset: &RuleSet,
    required_quotes: bool,
) -> String {
    let choice_stop = tab_stop.max(1);
    let placeholder = || {
        if tab_stop == 0 {
            "$0".to_string()
        } else {
            format!("${{{tab_stop}}}")
        }
    };
    let value = match right {
        NewField::ValueField(ValueType::Bool) => format!("${{{choice_stop}|yes,no|}}"),
        NewField::ValueField(ValueType::Enum(e)) => {
            let values = enum_values_for(ruleset, e);
            if (1..=20).contains(&values.len()) {
                let choices = values
                    .iter()
                    .map(|v| {
                        if required_quotes {
                            escape_choice(v)
                        } else {
                            escape_choice(&quote_if_needed(v))
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                format!("${{{choice_stop}|{choices}|}}")
            } else {
                placeholder()
            }
        }
        NewField::SpecificField(s) if tab_stop != 0 && !s.is_empty() => escape_snippet_text(s),
        _ => placeholder(),
    };
    if required_quotes {
        format!("\"{value}\"")
    } else {
        value
    }
}

pub(super) fn escape_snippet_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '$' | '}') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub(super) fn escape_choice(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | ',' | '|' | '}') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub(super) fn quote_if_needed(v: &str) -> String {
    let needs_quote = v.is_empty()
        || v.chars()
            .any(|c| !(c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '-')));
    if needs_quote {
        format!("\"{}\"", v)
    } else {
        v.to_string()
    }
}

/// Keep the operator in `after_cursor`, the rest of the line: a key in front of one is inserted
/// without the ` = ...` it would bring along.
pub(crate) fn keep_typed_operator(items: &mut [CompletionItem], after_cursor: &str) {
    if !after_cursor
        .trim_start()
        .starts_with(['=', '<', '>', '!', '?'])
    {
        return;
    }
    for text in items.iter_mut().filter_map(|it| it.insert_text.as_mut()) {
        if let Some(operator) = text.find(" = ") {
            text.truncate(operator);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_inserted_without_the_operator_that_follows_it() {
        let texts = ["amount = ${1}", "check = {\n\tvar = ${1}\n}", "\"a b\""];
        let bare = ["amount", "check", "\"a b\""];
        for (after_cursor, want) in [
            (" = 5", bare),
            ("= { var = x }", bare),
            (" > 5", bare),
            (" != 5", bare),
            ("", texts),
            (" }", texts),
            (" other = 5", texts),
        ] {
            let mut items = texts.map(|text| CompletionItem {
                insert_text: Some(text.into()),
                ..Default::default()
            });
            keep_typed_operator(&mut items, after_cursor);
            let left = items.map(|item| item.insert_text.expect("text"));
            assert_eq!(left, want, "{after_cursor:?}");
        }
    }
}
