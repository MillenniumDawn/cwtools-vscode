use std::collections::HashSet;

use cwtools_game::scope_engine::ScopeContext;
use cwtools_game::scope_registry::ScopeRegistry;
use cwtools_index::TypeIndex;
use cwtools_parser::ast::Value;
use cwtools_rules::rules_types::*;

use crate::common::{ValidationError, with_leaf_value_str};
use crate::ctx::ValidationCtx;
use crate::rule_core::is_builtin_variable;
use cwtools_error_codes as error_codes;

pub fn build_modifier_keys(ruleset: &RuleSet, type_index: &TypeIndex) -> HashSet<String> {
    let mut keys = HashSet::new();
    for_each_modifier(ruleset, type_index, |name, _, _| {
        keys.insert(name.to_lowercase());
    });
    keys
}

pub enum ModifierOrigin {
    Global,
    TypeTemplate,
}

fn expand_name<'a>(buffer: &'a mut String, prefix: &str, name: &str, suffix: &str) -> &'a str {
    buffer.clear();
    buffer.push_str(prefix);
    buffer.push_str(name);
    buffer.push_str(suffix);
    buffer
}

/// Visit modifier spellings and their categories, with global definitions first.
pub fn for_each_modifier(
    ruleset: &RuleSet,
    type_index: &TypeIndex,
    mut visit: impl FnMut(&str, &str, ModifierOrigin),
) {
    let mut expanded = String::new();
    for (m, category) in &ruleset.modifiers {
        if let Some((pre, rest)) = m.split_once("enum[")
            && let Some((name, suf)) = rest.split_once(']')
        {
            let listed = ruleset
                .enum_by_name()
                .get(name)
                .map_or(&[][..], |&idx| ruleset.enums[idx].values.as_slice());
            let collected = type_index.complex_enum_members(name);
            for value in listed.iter().map(String::as_str).chain(collected) {
                visit(
                    expand_name(&mut expanded, pre, value, suf),
                    category,
                    ModifierOrigin::Global,
                );
            }
            continue;
        }
        match (m.find('<'), m.find('>')) {
            (Some(open), Some(close)) if open < close => {
                let tn = &m[open + 1..close];
                let pre = &m[..open];
                let suf = &m[close + 1..];
                for (_, inst) in type_index.instances(tn) {
                    visit(
                        expand_name(&mut expanded, pre, &inst.name, suf),
                        category,
                        ModifierOrigin::Global,
                    );
                }
            }
            _ => visit(m, category, ModifierOrigin::Global),
        }
    }
    for td in &ruleset.types {
        for modifier in &td.modifiers {
            // A bare `$` has empty sides too, so template identity must come
            // from the rule parser rather than the extracted key parts.
            if !modifier.is_template {
                continue;
            }
            for (_, inst) in type_index.instances(&td.name) {
                visit(
                    expand_name(
                        &mut expanded,
                        &modifier.prefix,
                        &inst.name,
                        &modifier.suffix,
                    ),
                    &modifier.category,
                    ModifierOrigin::TypeTemplate,
                );
            }
        }
    }
}

pub(crate) fn validate_localisation_field(
    ctx: &ValidationCtx,
    leaf: &cwtools_parser::ast::Leaf,
    synced: bool,
    is_inline: bool,
    scope_context: Option<&ScopeContext>,
    errors: &mut Vec<ValidationError>,
) {
    if let Value::Clause(_) = &leaf.value {
        return;
    }
    let was_quoted = matches!(leaf.value, Value::QString(_));
    with_leaf_value_str(&leaf.value, ctx.table, |raw| {
        check_loc_key(
            ctx,
            leaf,
            raw.trim_matches('"'),
            LocKeyOpts {
                was_quoted,
                synced,
                is_inline,
            },
            scope_context,
            errors,
        )
    });
}

/// Whether a localisation file has `key`, or `None` when no localisation is loaded.
pub(crate) fn loc_key_exists(ctx: &ValidationCtx, key: &str) -> Option<bool> {
    let index = ctx.loc_index?;
    let key = key.to_lowercase();
    Some(index.exists_any(&key) || ctx.extra_loc_keys.is_some_and(|extra| extra.contains(&key)))
}

struct LocKeyOpts {
    was_quoted: bool,
    synced: bool,
    is_inline: bool,
}

fn check_loc_key(
    ctx: &ValidationCtx,
    leaf: &cwtools_parser::ast::Leaf,
    key_raw: &str,
    opts: LocKeyOpts,
    scope_context: Option<&ScopeContext>,
    errors: &mut Vec<ValidationError>,
) {
    let file_path = ctx.file_path;
    let game = ctx.game;
    let loc_index = ctx.loc_index;

    if key_raw.is_empty()
        || key_raw.contains(' ')
        || (key_raw.contains('[') && key_raw.contains(']'))
        || key_raw.contains('$')
        // A formatter call, `tech_effect|radio_detection`, not a key.
        || key_raw.contains('|')
        || key_raw.starts_with('@')
    {
        return;
    }

    let Some(idx) = loc_index else {
        return;
    };
    let mut lower_buf: smallvec::SmallVec<[u8; 64]> = smallvec::SmallVec::new();
    let lower_owned;
    let key_lower: &str = if key_raw.is_ascii() {
        lower_buf.extend_from_slice(key_raw.as_bytes());
        lower_buf.make_ascii_lowercase();
        std::str::from_utf8(&lower_buf).unwrap_or_default()
    } else {
        lower_owned = key_raw.to_lowercase();
        &lower_owned
    };
    let in_overlay = ctx.extra_loc_keys.is_some_and(|e| e.contains(key_lower));
    let exists = idx.exists_any(key_lower) || in_overlay;

    let push_missing = |errors: &mut Vec<ValidationError>, lang: &str| {
        let code = &error_codes::CW100_MISSING_LOCALISATION;
        errors.push(
            ValidationError::from_code(
                code,
                file_path,
                leaf.pos.start.line,
                leaf.pos.start.col,
                &[key_raw, lang],
            )
            .with_end(leaf.pos.end),
        );
    };

    if opts.is_inline {
        match (opts.was_quoted, exists) {
            (true, true) => {
                let code = &error_codes::CW122_LOC_KEY_IN_INLINE;
                let mut err = ValidationError::from_code(
                    code,
                    file_path,
                    leaf.pos.start.line,
                    leaf.pos.start.col,
                    &[key_raw],
                )
                .with_end(leaf.pos.end);
                if cwtools_parser::parser::is_bare_string_value(key_raw) {
                    err = err.with_fix(cwtools_parser::fix::SuggestedFix::replace(
                        cwtools_i18n::t(cwtools_i18n::Key::ActionRemoveUnnecessaryQuotes),
                        leaf.value_pos,
                        key_raw,
                    ));
                }
                errors.push(err);
            }
            (true, false) => {} // quoted + missing → skip (lenient, matches F#)
            (false, true) => {} // unquoted + exists → ok
            (false, false) => push_missing(errors, "any language"),
        }
    } else if opts.synced && !in_overlay {
        for lang in idx.missing_synced_languages(key_lower) {
            push_missing(errors, &lang.to_string());
        }
    } else if !exists {
        push_missing(errors, "any language");
    }

    if exists && let Some(value) = idx.commands(key_lower) {
        let initial = scope_context
            .map(|c| c.current())
            .unwrap_or(cwtools_game::scope_engine::SCOPE_ANY);
        let ruleset = ctx.ruleset;
        let type_index = ctx.type_index;
        let var_index = type_index.map(|i| &i.var_index).filter(|v| !v.is_empty());
        let names_variable = |name: &str| {
            is_builtin_variable(ruleset, name) || var_index.is_some_and(|v| v.contains(name))
        };
        let lookup: cwtools_localization::ScriptedVariables<'_> = &names_variable;
        let names_scripted_loc = move |name: &str| {
            type_index.is_some_and(|ti| {
                ti.contains("scripted_loc", name) || ti.scripted_loc_index.contains(name)
            })
        };
        let loc_lookup: cwtools_localization::ScriptedVariables<'_> = &names_scripted_loc;
        let has_scripted_loc = type_index.is_some_and(|ti| {
            !ti.instances("scripted_loc").is_empty() || !ti.scripted_loc_index.is_empty()
        });
        let names_scripted_gui =
            |name: &str| type_index.is_some_and(|ti| ti.scripted_gui_index.contains(name));
        let gui_lookup: cwtools_localization::ScriptedVariables<'_> = &names_scripted_gui;
        let has_scripted_gui = type_index.is_some_and(|ti| !ti.scripted_gui_index.is_empty());
        let data = cwtools_localization::LocScopeData {
            game,
            terminal_commands: std::borrow::Cow::Borrowed(&ctx.ruleset.localisation_commands),
            registry: scope_context.map(|c| c.registry.clone()),
            scripted_variables: var_index.is_some().then_some(lookup),
            scripted_locs: has_scripted_loc.then_some(loc_lookup),
            scripted_guis: has_scripted_gui.then_some(gui_lookup),
            ..Default::default()
        };
        for diag in cwtools_localization::validate_loc_commands(value, initial, &data) {
            push_loc_command_diagnostic(
                &diag,
                key_raw,
                leaf,
                file_path,
                scope_context.map(|c| c.registry.as_ref()),
                errors,
            );
        }
    }
}

fn push_loc_command_diagnostic(
    diag: &cwtools_localization::LocCommandDiagnostic,
    loc_key: &str,
    leaf: &cwtools_parser::ast::Leaf,
    file_path: &crate::FilePath,
    registry: Option<&ScopeRegistry>,
    errors: &mut Vec<ValidationError>,
) {
    let (code, message) = cwtools_localization::loc_command_parts(diag, loc_key, registry);
    errors.push(
        ValidationError::from_code_with(
            code,
            code.severity,
            file_path,
            leaf.pos.start.line,
            leaf.pos.start.col,
            message,
        )
        .with_end(leaf.pos.end),
    );
}
