//! The name behind the `@` of a built-in variable, as in `building_level@dockyard`. The rules list
//! what can stand there, such as `building_level@<building>`.

use cwtools_parser::ast::SourceRange;
use cwtools_rules::rules_types::{Options, ParsedAliasPattern, PatternKind, RuleSet, TypeType};

use super::alias::alias_overloads;
use super::leaf::{
    is_builtin_variable, is_known_variable, missing_instance, missing_instance_error,
    unknown_country_tag, unknown_country_tag_error,
};
use super::matching::{PatternMatch, classify_pattern_match, is_named_scope};
use crate::ValidationError;
use crate::ctx::ValidationCtx;

/// The error for `building_level@dockyrd`: the variable is always 0 when no target the rules list
/// has that name. `place` says where `text` is written, for the message.
pub(crate) fn unknown_target(
    ctx: &ValidationCtx,
    text: &str,
    place: impl FnOnce() -> (String, SourceRange),
) -> Option<ValidationError> {
    let (variable, target) = text.split_once('@')?;
    let variable = variable.rsplit(['.', ':']).next()?;
    let target = target.split(['?', '^']).next()?;
    // Anything else ends the name or completes it at run time, as `[?num_equipment@convoy|0]` does.
    let is_name = |b: u8| b.is_ascii_alphanumeric() || b"_-".contains(&b) || !b.is_ascii();
    let names_itself = target.bytes().all(is_name)
        && !is_named_scope(target, ctx.ruleset)
        // `party_popularity@my_variable` reads the name from a variable.
        && !is_known_variable(ctx, target);
    if !names_itself || !is_builtin_variable(ctx.ruleset, variable) {
        return None;
    }
    let targets = || targets(ctx.ruleset, variable);
    if targets().any(|pattern| takes(ctx, pattern, target)) {
        return None;
    }
    let type_name = targets().find_map(|pattern| pattern.strip_prefix('<')?.strip_suffix('>'));
    if let Some(name) = type_name {
        let of_type = TypeType::Simple(name.to_string());
        let (subject, range) = place();
        let opts = Options::default();
        let error = missing_instance_error(ctx, &subject, &of_type, target, &opts, range);
        return Some(error);
    }
    let tag = unknown_country_tag(ctx, target)?;
    Some(unknown_country_tag_error(ctx, &tag, place().1))
}

/// What the rules list behind the `@` of `variable`.
fn targets<'r>(ruleset: &'r RuleSet, variable: &str) -> impl Iterator<Item = &'r str> {
    let names = ruleset.values.get("variable").into_iter().flatten();
    names.filter_map(move |name| {
        let (name, target) = name.split_at_checked(variable.len())?;
        let target = target.strip_prefix('@')?;
        name.eq_ignore_ascii_case(variable).then_some(target)
    })
}

fn takes(ctx: &ValidationCtx, pattern: &str, target: &str) -> bool {
    let Some(parsed) = ParsedAliasPattern::parse(pattern, 0) else {
        return pattern.eq_ignore_ascii_case(target);
    };
    if parsed.kind != PatternKind::Type {
        let found = classify_pattern_match(&parsed, target, ctx.ruleset, ctx.type_index);
        return found != PatternMatch::No;
    }
    let is_modifier = parsed.placeholder_name == "modifier_definition" && is_modifier(ctx, target);
    let of_type = TypeType::Complex {
        prefix: parsed.prefix,
        name: parsed.placeholder_name,
        suffix: parsed.suffix,
    };
    is_modifier || missing_instance(ctx, &of_type, target).is_none()
}

/// Whether the rules know `name` as a modifier that no file defines. Names such as
/// `production_speed_<building>_factor` are only in their list of modifiers, and names such as
/// `<idea slot>_cost_factor` only among the fields of a `modifier` block.
fn is_modifier(ctx: &ValidationCtx, name: &str) -> bool {
    (ctx.modifier_keys).is_none_or(|names| names.contains(&name.to_ascii_lowercase()))
        || !alias_overloads(ctx.ruleset, ctx.type_index, "modifier", name).is_empty()
}
