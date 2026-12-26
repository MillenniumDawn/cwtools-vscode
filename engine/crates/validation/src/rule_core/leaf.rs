use std::sync::LazyLock;

use cwtools_game::constants::Game;
use cwtools_game::scope_engine::ScopeContext;
use cwtools_index::TypeIndex;
use cwtools_index::dynamic_values::member_name;
use cwtools_parser::{
    ast::{SourcePos, SourceRange, Value},
    fix::SuggestedFix,
    unquote,
};
use cwtools_rules::rules_types::*;
use cwtools_string_table::string_table::{StringId, StringTable};

use crate::common::*;
use crate::ctx::ValidationCtx;
use crate::loc_field::{loc_key_exists, validate_localisation_field};
use crate::scope::{ScopeData, scope_target_error};
use cwtools_error_codes as error_codes;

use super::children::validate_math_clause;
use super::definitions::{is_defined, undefined_name_error};
use super::expected::{enum_names, expected};
use super::matching::{is_scope_key, is_uncollected_enum_value};
use super::suggest::best_suggestion;

/// The `complex_enum` holding every HOI4 country tag and tag alias.
pub(super) const COUNTRY_TAGS: &str = "country_tags";

pub(crate) fn is_builtin_variable(ruleset: &RuleSet, token: &str) -> bool {
    let base = token.split('@').next().unwrap_or(token);
    // `GER.num_days` reads the built-in `num_days` in another scope.
    let name = base.rsplit('.').next().unwrap_or(base);
    ruleset.is_builtin_variable_base(name) || ruleset.value_set_lookup("array", name) == Some(true)
}

pub(super) fn without_var_prefix(name: &str) -> &str {
    if starts_with_ci(name, "var:") {
        &name["var:".len()..]
    } else {
        name
    }
}

/// The variable that `text` reads in a number field, without its scope: `treasury` in
/// `GER.treasury`, `var:treasury` and `event_target:buyer.treasury`. `None` for what is no
/// variable, such as `constant:costs.high`. Other games are only read without a scope.
fn variable_read<'t>(ctx: &ValidationCtx, text: &'t str) -> Option<&'t str> {
    if ctx.game != Some(Game::Hoi4) {
        return (!text.contains(['.', ':'])).then_some(text);
    }
    let path = text.split('@').next().unwrap_or(text);
    let mut parts = path.split('.').map(without_var_prefix);
    let name = parts.next_back()?;
    let is_scope = |part: &str| !part.contains(':') || starts_with_ci(part, "event_target:");
    (!name.contains(':') && parts.all(is_scope)).then_some(name)
}

pub(super) fn check_variable_get(
    ctx: &ValidationCtx,
    namespace: &str,
    raw: &str,
    line: u32,
    col: u16,
    end: SourcePos,
    errors: &mut Vec<ValidationError>,
) {
    if !ctx.var_checks || namespace != "variable" {
        return;
    }
    let v = raw.trim_matches('"').trim();
    let core = v.split(['?', '^']).next().unwrap_or(v).trim();
    let base = core.split('@').next().unwrap_or(core);
    let base = without_var_prefix(base);
    // Only the game can resolve `[...]`, `$PARAM$` and prefixes such as `event_target:`.
    if base.is_empty() || base.contains(['[', ':']) || v.contains('$') {
        return;
    }
    if !is_builtin_variable(ctx.ruleset, base)
        && !ctx.is_loop_var(base)
        && let Some(idx) = ctx.type_index
        && !idx.var_index.is_empty()
        && !idx.var_index.contains(base)
    {
        errors.push(
            ValidationError::from_code(
                &error_codes::CW246_UNSET_VARIABLE,
                ctx.file_path,
                line,
                col,
                &[core],
            )
            .with_end(end),
        );
    }
}

/// Whether `path` is a file, or a texture that is there as `.dds` instead of `.tga` or the
/// other way round.
pub(crate) fn texture_exists(files: &cwtools_index::FileIndex, path: &str) -> bool {
    if files.contains(path) {
        return true;
    }
    let swap = if ends_with_ci(path, ".dds") {
        ".tga"
    } else if ends_with_ci(path, ".tga") {
        ".dds"
    } else {
        return false;
    };
    files.contains(&format!("{}{swap}", &path[..path.len() - swap.len()]))
}

/// The error for a file that is not there. `on_disk` is what it is called in another case.
pub(crate) fn missing_file_error(
    ctx: &ValidationCtx,
    path: &str,
    on_disk: Option<&str>,
    pos: SourceRange,
) -> ValidationError {
    let error = ValidationError::from_code(
        &error_codes::CW113_MISSING_FILE,
        ctx.file_path,
        pos.start.line,
        pos.start.col,
        &[path],
    )
    .with_end(pos.end);
    match on_disk {
        Some(on_disk) => error.with_related(format!("indexed as {on_disk}"), pos),
        None => error,
    }
}

pub(super) fn missing_value_quotes(opts: &Options, value: &Value) -> bool {
    opts.value_required_quotes && !matches!(value, Value::QString(_))
}

pub(super) fn value_quote_error(ctx: &ValidationCtx, pos: SourceRange) -> ValidationError {
    ValidationError::from_code(
        &error_codes::CW272_FROM_RULES_CUSTOM_ERROR,
        ctx.file_path,
        pos.start.line,
        pos.start.col,
        &["This value is expected to be quoted"],
    )
    .with_end(pos.end)
}

/// Whether `block` is a formula, such as `{ value = num_units multiply = 2 }`.
pub(super) fn is_formula(ctx: &ValidationCtx, block: &[cwtools_parser::ast::Child]) -> bool {
    has_key(ctx, block, "value")
}

fn has_key(ctx: &ValidationCtx, block: &[cwtools_parser::ast::Child], key: &str) -> bool {
    block
        .iter()
        .any(|child| child_key_matches(child, ctx.ast, ctx.table, key))
}

/// Checks a block that `field` takes in place of a number or a text, or reports one that it
/// does not. Returns false for a field that has its own say about blocks.
fn validate_block_value(
    ctx: &ValidationCtx,
    leaf: &cwtools_parser::ast::Leaf,
    block: &[cwtools_parser::ast::Child],
    field: &NewField,
    opts: &Options,
    scope_context: &mut Option<ScopeContext>,
    errors: &mut Vec<ValidationError>,
) -> bool {
    let is_formula = match field {
        NewField::ValueField(ValueType::MathExpr) => true,
        _ if ctx.game != Some(Game::Hoi4) => return false,
        NewField::VariableField { .. } => is_formula(ctx, block),
        // `{ localization_key = my_text NAME = other_text }`
        NewField::LocalisationField { .. } if has_key(ctx, block, "localization_key") => {
            return true;
        }
        NewField::ScalarField
        | NewField::SpecificField(_)
        | NewField::TypeField(_)
        | NewField::LocalisationField { .. }
        | NewField::FilepathField { .. }
        | NewField::VariableGetField(_)
        | NewField::VariableSetField(_) => false,
        _ => return false,
    };
    if is_formula {
        let pos = (leaf.pos.start.line, leaf.pos.start.col);
        let saved = scope_context.as_ref().map(|sc| sc.save());
        validate_math_clause(ctx, block, scope_context, pos, errors);
        if let (Some(sc), Some(saved)) = (scope_context.as_mut(), saved) {
            sc.restore(saved);
        }
    } else {
        report_unexpected_value(ctx, leaf, field, opts, errors);
    }
    true
}

#[tracing::instrument(level = "trace", skip_all)]
pub(super) fn validate_leaf(
    ctx: &ValidationCtx,
    leaf: &cwtools_parser::ast::Leaf,
    rule_type: &RuleType,
    opts: &Options,
    scope_context: &mut Option<ScopeContext>,
    errors: &mut Vec<ValidationError>,
) {
    let table = ctx.table;
    let file_path = ctx.file_path;
    let type_index = ctx.type_index;
    if let RuleType::LeafRule { right, .. } = rule_type {
        if missing_value_quotes(opts, &leaf.value) {
            errors.push(value_quote_error(ctx, leaf.value_pos));
            return;
        }
        if let Value::Clause(children) = &leaf.value
            && validate_block_value(ctx, leaf, children, right, opts, scope_context, errors)
        {
            return;
        }
        if let NewField::LocalisationField { synced, is_inline } = right {
            validate_localisation_field(
                ctx,
                leaf,
                *synced,
                *is_inline,
                scope_context.as_ref(),
                errors,
            );
            return;
        }
        if let NewField::TypeField(type_type) = right {
            with_leaf_value_str(&leaf.value, table, |raw_value| {
                let value_str: &str = raw_value
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(raw_value);
                crate::references::mark_type_field_use(ctx, type_type, value_str);
                if let Some(lookup_value) = missing_instance(ctx, type_type, value_str) {
                    let key = table
                        .with_string(leaf.key.normal, |s| s.to_string())
                        .unwrap_or_default();
                    errors.push(missing_instance_error(
                        ctx,
                        &format!("Field '{key}'"),
                        type_type,
                        lookup_value,
                        opts,
                        leaf.pos,
                    ));
                }
            });
            return;
        }
        if let NewField::FilepathField { prefix, extension } = right {
            if let Some(idx) = type_index
                && idx.file_index.is_exhaustive()
            {
                with_leaf_value_str(&leaf.value, table, |raw| {
                    let value = raw.trim_matches('"').trim();
                    let dynamic = value.is_empty()
                        || value.contains('$')
                        || value.contains('[')
                        || value.contains('<');
                    if !dynamic {
                        let mut rel_value = String::with_capacity(value.len() + 8);
                        rel_value.push_str(value);
                        if let Some(ext) = extension
                            && !ext.is_empty()
                            && !ends_with_ci(&rel_value, ext)
                        {
                            rel_value.push_str(ext);
                        }
                        let prefixed;
                        let candidate: &str = match prefix {
                            Some(p) if !starts_with_ci(value, p) => {
                                prefixed = format!("{}{}", p, rel_value);
                                &prefixed
                            }
                            _ => &rel_value,
                        };
                        let asset_relative = ends_with_ci(ctx.logical_path, ".asset")
                            && idx
                                .file_index
                                .resolve_relative(ctx.logical_path, &rel_value);
                        if !texture_exists(&idx.file_index, candidate) && !asset_relative {
                            let on_disk = idx.file_index.on_disk_case(candidate);
                            errors.push(missing_file_error(ctx, candidate, on_disk, leaf.pos));
                        }
                    }
                });
            }
            return;
        }

        let number = match right {
            NewField::VariableField {
                is_int, is_32bit, ..
            } => Some((*is_int, *is_32bit)),
            // The base value of a formula.
            NewField::ValueField(ValueType::MathExpr) => Some((false, false)),
            _ => None,
        };
        if let Some((is_int, is_32bit)) = number {
            // Integer AST values can be neither a variable name nor
            // over-precise; only the bounds check below applies to them.
            if !matches!(leaf.value, Value::Int(_) | Value::Clause(_)) {
                with_leaf_value_str(&leaf.value, table, |raw| {
                    let v = raw.trim_matches('"').trim();
                    let is_bool = matches!(leaf.value, Value::Bool(_))
                        || v.eq_ignore_ascii_case("yes")
                        || v.eq_ignore_ascii_case("no");
                    let bypass =
                        v.is_empty() || v.starts_with('@') || v.contains(['[', '$']) || is_bool;
                    if !bypass {
                        let core = v.split(['?', '^']).next().unwrap_or(v).trim();
                        if let Ok(f) = core.parse::<f64>() {
                            if is_int && f.fract() != 0.0 {
                                let code = &error_codes::CW271_VARIABLE_INT_ONLY;
                                errors.push(
                                    ValidationError::from_code(
                                        code,
                                        file_path,
                                        leaf.pos.start.line,
                                        leaf.pos.start.col,
                                        &[],
                                    )
                                    .with_end(leaf.pos.end),
                                );
                            } else if is_32bit && decimal_places(core) > 3 {
                                let code = &error_codes::CW270_VARIABLE_TOO_SMALL;
                                errors.push(
                                    ValidationError::from_code(
                                        code,
                                        file_path,
                                        leaf.pos.start.line,
                                        leaf.pos.start.col,
                                        &[],
                                    )
                                    .with_end(leaf.pos.end),
                                );
                            }
                        } else if ctx.var_checks {
                            // A scope is a number as well: `GER` is the ID of the country.
                            let is_scopeish = |name: &str| {
                                (ctx.game == Some(Game::Hoi4)
                                    && is_scope_key(name, ctx.ruleset, None))
                                    || scope_context
                                        .as_ref()
                                        .is_some_and(|sc| resolves_as_scope_key(sc, name))
                            };
                            if let Some(name) = variable_read(ctx, core)
                                && !is_scopeish(name)
                                && !is_builtin_variable(ctx.ruleset, name)
                                && !ctx.is_loop_var(name)
                                && let Some(idx) = type_index
                                && !idx.var_index.is_empty()
                                && !idx.var_index.contains(name)
                            {
                                let code = &error_codes::CW246_UNSET_VARIABLE;
                                errors.push(
                                    ValidationError::from_code(
                                        code,
                                        file_path,
                                        leaf.pos.start.line,
                                        leaf.pos.start.col,
                                        &[core],
                                    )
                                    .with_end(leaf.pos.end),
                                );
                            }
                        }
                    }
                });
            }
            // Bounds live in field_matches_value, the same comparison bare
            // values match against, so keyed leaves cannot drift from it. A
            // `{...}` value is structure, not a number, and stays out of it.
            if !matches!(leaf.value, Value::Clause(_))
                && !field_matches_value(right, &leaf.value, table, ctx.ruleset)
            {
                report_unexpected_value(ctx, leaf, right, opts, errors);
            }
            return;
        }

        if let NewField::VariableGetField(ns) = right {
            if let Value::String(name) | Value::QString(name) = &leaf.value {
                let error = undefined_name_error(ctx, ns, name.normal, leaf.pos, leaf.value_pos);
                errors.extend(error);
            }
            with_leaf_value_str(&leaf.value, table, |raw| {
                if !matches!(leaf.value, Value::Clause(_)) {
                    check_never_set(ctx, ns, raw, leaf.pos, leaf.value_pos, errors);
                }
                check_variable_get(
                    ctx,
                    ns,
                    raw,
                    leaf.pos.start.line,
                    leaf.pos.start.col,
                    leaf.pos.end,
                    errors,
                );
            });
            return;
        }

        if names_a_country(right)
            && let Some(tag) = with_leaf_value_str(&leaf.value, table, |raw| {
                let name = unquote(raw);
                unknown_country_tag(ctx, name).or_else(|| unknown_country_name(ctx, right, name))
            })
        {
            errors.push(unknown_country_tag_error(ctx, &tag, leaf.pos));
            return;
        }

        let scope_error = field_scope_error(ctx, right, &leaf.value, leaf.pos, scope_context);
        errors.extend(scope_error.or_else(|| unknown_state_value(ctx, right, leaf)));

        if !field_matches_value(right, &leaf.value, table, ctx.ruleset)
            || is_off_map(right, &leaf.value, table, type_index)
            || is_uncollected_enum_value(ctx, right, &leaf.value)
        {
            report_unexpected_value(ctx, leaf, right, opts, errors);
        }
    }
}

/// Checks the key of `{ my_variable > 1 }` or `{ my_array = 1 }`, which names what the rule reads.
pub(super) fn check_key_is_set(
    ctx: &ValidationCtx,
    namespace: &str,
    leaf: &cwtools_parser::ast::Leaf,
    key: &str,
    errors: &mut Vec<ValidationError>,
) {
    let (start, end) = (leaf.pos.start, key_token_end(leaf, key, ctx.table));
    let range = SourceRange { start, end };
    check_never_set(ctx, namespace, key, range, range, errors);
    errors.extend(undefined_name_error(
        ctx,
        namespace,
        leaf.key.normal,
        range,
        range,
    ));
    // A `random_list` weight may be a number. Without the base game, its variables would all be
    // reported.
    if key.parse::<f64>().is_err() && ctx.type_index.is_some_and(|index| index.complete) {
        check_variable_get(ctx, namespace, key, start.line, start.col, end, errors);
    }
}

/// Reports a HOI4 flag that no loaded file sets, or an array that none fills. `text_pos` covers
/// `raw`.
fn check_never_set(
    ctx: &ValidationCtx,
    namespace: &str,
    raw: &str,
    pos: SourceRange,
    text_pos: SourceRange,
    errors: &mut Vec<ValidationError>,
) {
    let code = if namespace == "array" {
        &error_codes::CW298_ARRAY_NEVER_FILLED
    } else if namespace.ends_with("_flag") {
        &error_codes::CW296_FLAG_NEVER_SET
    } else {
        return;
    };
    if may_be_set(ctx, namespace, raw) {
        return;
    }
    let start = pos.start;
    let mut error =
        ValidationError::from_code(code, ctx.file_path, start.line, start.col, &[unquote(raw)])
            .with_end(pos.end);
    // `my_flag@ROOT` sets `my_flagGER`, but the game reads `my_flag@GER` as written.
    let kept = member_name(namespace, raw).split_once('@');
    let fixed = raw.replacen('@', "", 1);
    if kept.is_some_and(|(_, target)| !target.is_empty()) && may_be_set(ctx, namespace, &fixed) {
        let name = unquote(&fixed);
        error.message += &format!(". The game does not replace a tag after the @: write {name}");
        let title = cwtools_i18n::format(cwtools_i18n::Key::ActionDidYouMean, &[name]);
        error = error.with_fix(SuggestedFix::replace(title, text_pos, fixed.as_str()));
    }
    errors.push(error);
}

/// Whether something sets a flag or fills an array that could have the name `raw`. Also true
/// when that cannot be known: no base game, or a name built at run time.
pub(crate) fn may_be_set(ctx: &ValidationCtx, namespace: &str, raw: &str) -> bool {
    let Some(index) = ctx.type_index.filter(|index| index.complete) else {
        return true;
    };
    let name = without_global(member_name(namespace, raw));
    // `[...]` and `$PARAM$` complete the name only at run time.
    if ctx.game != Some(Game::Hoi4) || name.is_empty() || raw.contains(['[', '$']) {
        return true;
    }
    let set = &index.value_set_values;
    let mut names = set.values(namespace).peekable();
    names.peek().is_none()
        || set.contains(namespace, name)
        || ctx.ruleset.value_set_lookup(namespace, name) == Some(true)
        // `set_variable = { my_array^0 = 1 }` fills an array as well.
        || (namespace == "array" && is_known_variable(ctx, name))
        || names.any(|known| can_be_one_name(index, namespace, without_global(known), name))
}

/// Whether `known` and `name` can be the same name of the set `namespace` in the game.
fn can_be_one_name(index: &TypeIndex, namespace: &str, known: &str, name: &str) -> bool {
    if let Some((start, _)) = known.split_once('[') {
        return starts_with_ci(name, start);
    }
    if name.eq_ignore_ascii_case(known) {
        return true;
    }
    // What `text` has behind `stem`.
    let rest = |stem: &str, text: &str| {
        starts_with_ci(text, stem).then(|| text[stem.len()..].to_ascii_uppercase())
    };
    let is_tag = |text: String| index.complex_enum_values.contains(COUNTRY_TAGS, &text);
    if !namespace.ends_with("_flag") {
        // These have lost their `@`, so `members_@ROOT` is `members_`, but `members2` is no
        // `members`.
        let goes_on = |stem: &str, text: &str| stem.ends_with('_') && starts_with_ci(text, stem);
        return goes_on(known, name)
            || goes_on(name, known)
            || rest(known, name).is_some_and(is_tag);
    }
    // `my_flag@ROOT`, indexed as `my_flag@`, can be `my_flagGER` or `my_flag12`.
    let covers = |scoped: &str, text: &str| {
        let rest = scoped.strip_suffix('@').and_then(|stem| rest(stem, text));
        rest.is_some_and(|rest| {
            (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())) || is_tag(rest)
        })
    };
    covers(known, name) || covers(name, known)
}

fn without_global(array: &str) -> &str {
    if starts_with_ci(array, "global.") {
        &array["global.".len()..]
    } else {
        array
    }
}

fn names_a_country(field: &NewField) -> bool {
    match field {
        NewField::ValueField(ValueType::Enum(name)) => name == COUNTRY_TAGS,
        NewField::ScopeField(scopes) => scopes.iter().any(|s| s.eq_ignore_ascii_case("country")),
        _ => false,
    }
}

/// `text` when it has the shape of a HOI4 country tag that nothing defines, give or take a
/// letter: rules take any two to four capitals for a scope.
/// Without the base game its tags are unknown, so nothing is.
pub(crate) fn unknown_country_tag(ctx: &ValidationCtx, text: &str) -> Option<String> {
    let [first, rest @ ..] = text.as_bytes() else {
        return None;
    };
    let is_tag = (1..=3).contains(&rest.len())
        && first.is_ascii_uppercase()
        && rest
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    if !is_tag || ctx.game != Some(Game::Hoi4) {
        return None;
    }
    let index = ctx.type_index.filter(|index| index.complete)?;
    let tags = &index.complex_enum_values;
    let known = tags.values(COUNTRY_TAGS).next().is_none()
        || tags.contains(COUNTRY_TAGS, text)
        // `NOR` is a tag as well as a keyword.
        || (text.len() != 3 && super::matching::is_named_scope(text, ctx.ruleset))
        || ctx.is_loop_var(text)
        || index.var_index.contains(text);
    (!known).then(|| text.to_string())
}

/// `text` when a country tag rule takes it but no tag, scope or variable has that name.
fn unknown_country_name(ctx: &ValidationCtx, field: &NewField, text: &str) -> Option<String> {
    // A `scope[country]` rule reports its own unknown names.
    if ctx.game != Some(Game::Hoi4) || matches!(field, NewField::ScopeField(_)) {
        return None;
    }
    let is_word = text.starts_with(|c: char| c.is_ascii_alphabetic())
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let index = ctx.type_index.filter(|index| index.complete)?;
    let tags = &index.complex_enum_values;
    let known = !is_word
        || tags.values(COUNTRY_TAGS).next().is_none()
        || tags.contains(COUNTRY_TAGS, &text.to_ascii_uppercase())
        || is_scope_key(text, ctx.ruleset, Some(index))
        || is_builtin_variable(ctx.ruleset, text)
        || ctx.is_loop_var(text)
        || index.var_index.contains(text);
    (!known).then(|| text.to_string())
}

pub(crate) fn unknown_country_tag_error(
    ctx: &ValidationCtx,
    tag: &str,
    pos: SourceRange,
) -> ValidationError {
    ValidationError::from_code(
        &error_codes::CW292_UNKNOWN_COUNTRY_TAG,
        ctx.file_path,
        pos.start.line,
        pos.start.col,
        &[tag],
    )
    .with_end(pos.end)
}

fn type_field_name(type_type: &TypeType) -> &str {
    match type_type {
        TypeType::Simple(name) | TypeType::Complex { name, .. } => name,
    }
}

/// The name `value` looks up, when no loaded file defines an instance of the type and its
/// subtype by it. `None` also when that cannot be known: no base game, or a name built at run
/// time.
pub(crate) fn missing_instance<'v>(
    ctx: &ValidationCtx,
    type_type: &TypeType,
    value: &'v str,
) -> Option<&'v str> {
    // `var:name`, `GFX_[GetIcon]_big` and `$PARAM$` name the instance only at run time.
    if value.is_empty() || value.contains(['[', '$']) || starts_with_ci(value, "var:") {
        return None;
    }
    let full_type = type_field_name(type_type);
    let base_type = cwtools_index::base_type_name(full_type);
    let idx = ctx
        .type_index
        .filter(|idx| idx.complete && !idx.instances(base_type).is_empty())?;
    // Either effect fires a country or a news event. A subtype without a single instance may
    // be one the index cannot decide.
    let by_subtype = ctx.game == Some(Game::Hoi4)
        && base_type != "event"
        && !idx.instances(full_type).is_empty();
    let wanted = if by_subtype { full_type } else { base_type };
    let mut lookup = value;
    // `GFX_idea_army` names the `idea_picture` `army` as well as `army` does.
    let unprefixed = ctx.ruleset.unprefixed_name(base_type, value);
    let mut resolved = idx.contains(wanted, value)
        || (unprefixed.len() != value.len() && idx.contains(wanted, unprefixed));
    if let TypeType::Complex { prefix, suffix, .. } = type_type {
        lookup = lookup.strip_prefix(prefix.as_str()).unwrap_or(lookup);
        lookup = lookup.strip_suffix(suffix.as_str()).unwrap_or(lookup);
        resolved = resolved
            || idx.contains(wanted, lookup)
            || idx.contains(wanted, &format!("{prefix}{value}{suffix}"));
    }
    (!resolved).then_some(lookup)
}

/// The error for a name `missing_instance` found. `subject` says where it is written.
pub(crate) fn missing_instance_error(
    ctx: &ValidationCtx,
    subject: &str,
    type_type: &TypeType,
    name: &str,
    opts: &Options,
    pos: SourceRange,
) -> ValidationError {
    let type_name = type_field_name(type_type);
    let base_type = cwtools_index::base_type_name(type_name);
    let (code, message) = if base_type == "event" {
        let code = &error_codes::CW222_UNDEFINED_EVENT;
        (code, code.format(&[name]))
    } else if ctx
        .type_index
        .is_some_and(|idx| idx.contains(base_type, name))
    {
        let code = &error_codes::CW503_WRONG_SUBTYPE;
        (code, code.format(&[subject, name, base_type, type_name]))
    } else {
        (
            &error_codes::CW500_TYPE_NOT_FOUND,
            format!(
                "{subject} references '{name}' which is not a known instance of type '{type_name}'"
            ),
        )
    };
    ValidationError::from_code_with(
        code,
        rule_severity(opts, code.severity),
        ctx.file_path,
        pos.start.line,
        pos.start.col,
        message,
    )
    .with_end(pos.end)
}

/// The error for a number that names a state where the scope `field` takes one, but that no HOI4
/// state has.
fn unknown_state_value(
    ctx: &ValidationCtx,
    field: &NewField,
    leaf: &cwtools_parser::ast::Leaf,
) -> Option<ValidationError> {
    let (NewField::ScopeField(_), Value::Int(id)) = (field, &leaf.value) else {
        return None;
    };
    let key = ctx.table.get_string(leaf.key.normal).unwrap_or_default();
    unknown_state_error(ctx, &format!("Field '{key}'"), &id.to_string(), leaf.pos)
}

/// The error for `text` when it is the number of a HOI4 state that nothing defines. `subject`
/// says where it is written.
pub(super) fn unknown_state_error(
    ctx: &ValidationCtx,
    subject: &str,
    text: &str,
    pos: SourceRange,
) -> Option<ValidationError> {
    static STATE: LazyLock<TypeType> = LazyLock::new(|| TypeType::Simple("state".to_string()));
    if ctx.game != Some(Game::Hoi4) || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (id, opts) = (missing_instance(ctx, &STATE, text)?, Options::default());
    Some(missing_instance_error(ctx, subject, &STATE, id, &opts, pos))
}

/// Whether every error in a failed overload says that a name is not defined, that it has
/// another subtype or that it is another scope.
pub(super) fn only_unknown_names(errors: &[ValidationError]) -> bool {
    errors.iter().all(|error| {
        [
            error_codes::CW222_UNDEFINED_EVENT.id,
            error_codes::CW243_TARGET_WRONG_SCOPE.id,
            error_codes::CW245_ERROR_IN_TARGET.id,
            error_codes::CW292_UNKNOWN_COUNTRY_TAG.id,
            error_codes::CW500_TYPE_NOT_FOUND.id,
            error_codes::CW503_WRONG_SUBTYPE.id,
            error_codes::CW504_NAME_NOT_DEFINED.id,
        ]
        .iter()
        .any(|id| error.code == Some(*id))
    })
}

/// Whether a failed overload says that the value is another scope. That tells more than that
/// no `<state>` is called `THIS`.
pub(super) fn is_wrong_scope(errors: &[ValidationError]) -> bool {
    errors.iter().all(|error| {
        error.code == Some(error_codes::CW243_TARGET_WRONG_SCOPE.id)
            || error.code == Some(error_codes::CW245_ERROR_IN_TARGET.id)
    })
}

/// Whether `rule` takes `value` without knowing it: a `value[...]` name that nothing
/// sets, a number that is no state where a scope can go, or anything but a tag where a tag
/// goes. Such a match must not hide a `<type>`, scope or country tag overload that looked the
/// name up in vain.
pub(super) fn accepts_unknown_name(ctx: &ValidationCtx, rule: &RuleType, value: &Value) -> bool {
    matches!(rule, RuleType::LeafRule { right, .. } if field_accepts_unknown_name(ctx, right, value))
}

/// Whether `name` is scoped, indexed or substituted, so only the game can resolve it.
fn is_runtime_name(name: &str) -> bool {
    name.contains(['@', '[', '$', ':', '?', '^', '.'])
}

pub(super) fn is_known_variable(ctx: &ValidationCtx, name: &str) -> bool {
    ctx.type_index
        .is_some_and(|index| index.var_index.contains(name))
        || is_builtin_variable(ctx.ruleset, name)
        || ctx.is_loop_var(name)
}

pub(super) fn field_accepts_unknown_name(
    ctx: &ValidationCtx,
    field: &NewField,
    value: &Value,
) -> bool {
    let Some(index) = ctx.type_index else {
        return false;
    };
    if ctx.game != Some(Game::Hoi4) {
        return false;
    }
    match (field, value) {
        (NewField::ScopeField(_), Value::Int(id)) => {
            !index.instances("state").is_empty() && !index.contains("state", &id.to_string())
        }
        (NewField::ValueField(ValueType::Enum(name)), _) if name == COUNTRY_TAGS => {
            with_leaf_value_str(value, ctx.table, |raw| {
                !index
                    .complex_enum_values
                    .contains(name, &unquote(raw).to_ascii_uppercase())
            })
        }
        (NewField::VariableGetField(namespace), Value::Int(_)) => namespace == "variable",
        (NewField::VariableGetField(namespace), Value::String(_) | Value::QString(_)) => {
            with_leaf_value_str(value, ctx.table, |raw| {
                let name = unquote(raw);
                if name.is_empty() || is_runtime_name(name) {
                    return false;
                }
                if namespace == "variable" {
                    return !index.var_index.is_empty() && !is_known_variable(ctx, name);
                }
                // The index does not collect every set. An empty one says nothing.
                index.value_set_values.values(namespace).next().is_some()
                    && !is_defined(ctx, index, namespace, name)
            })
        }
        _ => false,
    }
}

/// Whether `field` expects a province and `value` is a number the province map lacks.
pub(crate) fn is_off_map(
    field: &NewField,
    value: &Value,
    table: &StringTable,
    type_index: Option<&cwtools_index::TypeIndex>,
) -> bool {
    let NewField::ValueField(ValueType::Enum(enum_name)) = field else {
        return false;
    };
    let Some(map) = type_index.and_then(|index| index.province_map(enum_name)) else {
        return false;
    };
    match value {
        Value::Int(id) => !map.allows(&id.to_string()),
        Value::String(t) | Value::QString(t) => with_match_text(table, t, |text| !map.allows(text)),
        Value::Float(_) | Value::Bool(_) | Value::Clause(_) => false,
    }
}

pub(super) fn field_scope_error(
    ctx: &ValidationCtx,
    field: &NewField,
    value: &Value,
    pos: SourceRange,
    scope_context: &mut Option<ScopeContext>,
) -> Option<ValidationError> {
    if !ctx.scope_checks {
        return None;
    }
    let expected = ctx.ruleset.expected_scopes(field)?;
    let sc = scope_context.as_mut()?;
    with_leaf_value_str(value, ctx.table, |raw| {
        let target = if matches!(value, Value::QString(_)) {
            unquote(raw)
        } else {
            raw
        };
        let is_variable = |name: &str| {
            ctx.is_loop_var(name)
                || ctx
                    .type_index
                    .is_some_and(|idx| idx.var_index.contains(name))
        };
        let data = ScopeData {
            game: ctx.game,
            type_index: ctx.type_index,
        };
        scope_target_error(sc, target, expected, data, is_variable, pos, ctx.file_path).or_else(
            || {
                // `PERV` looks like a tag, but no country has it.
                unknown_country_tag(ctx, target)?;
                let (code, start) = (&error_codes::CW244_INVALID_TARGET, pos.start);
                let words = [target, &expected.join(" or ")];
                let error =
                    ValidationError::from_code(code, ctx.file_path, start.line, start.col, &words);
                Some(error.with_end(pos.end))
            },
        )
    })
}

/// Report the names the rule's `## required_instances` and `## required_any_instance`
/// ask for that nothing defines. This is on
/// top of the value check: a second overload that accepts the value does not waive it.
/// `key` is that of the field, or `None` for a value in a list.
pub(super) fn check_required_instances(
    ctx: &ValidationCtx,
    key: Option<StringId>,
    value: &Value,
    pos: SourceRange,
    rule_type: &RuleType,
    opts: &Options,
    errors: &mut Vec<ValidationError>,
) {
    if opts.required_instances.is_empty() || matches!(value, Value::Clause(_)) {
        return;
    }
    let (RuleType::LeafRule { right, .. } | RuleType::LeafValueRule { right }) = rule_type else {
        return;
    };
    if !field_matches_value(right, value, ctx.table, ctx.ruleset) {
        return;
    }
    with_leaf_value_str(value, ctx.table, |raw| {
        let value = raw.trim_matches('"').trim();
        for missing in missing_required_instances(ctx, value, &opts.required_instances) {
            let subject = match key.and_then(|key| ctx.table.get_string(key)) {
                Some(key) => format!("Field '{key}' with value '{value}'"),
                None => format!("'{value}'"),
            };
            let code = &error_codes::CW500_TYPE_NOT_FOUND;
            errors.push(
                ValidationError::from_code_with(
                    code,
                    rule_severity(opts, code.severity),
                    ctx.file_path,
                    pos.start.line,
                    pos.start.col,
                    format!("{subject} needs {missing}"),
                )
                .with_end(pos.end),
            );
        }
    });
}

/// What `value` needs that nothing defines, as the end of a "needs ..." message. Empty
/// without a complete index, and for a value only known at run time.
pub(super) fn missing_required_instances(
    ctx: &ValidationCtx,
    value: &str,
    required: &[RequiredInstance],
) -> Vec<String> {
    let dynamic = value.starts_with(['@', '[']) || value.contains('$');
    let Some(idx) = ctx.type_index.filter(|idx| idx.complete) else {
        return Vec::new();
    };
    if value.is_empty() || dynamic || starts_with_ci(value, "var:") {
        return Vec::new();
    }
    let is_missing = |required: &&RequiredInstance| {
        let name = required.name_for(value);
        if required.is_localisation() {
            return loc_key_exists(ctx, &name) == Some(false);
        }
        !idx.instances(&required.type_name).is_empty() && !idx.contains(&required.type_name, &name)
    };
    let (any, all): (Vec<_>, Vec<_>) = required.iter().partition(|required| required.any);
    let mut missing: Vec<String> = all
        .into_iter()
        .filter(is_missing)
        .map(|required| {
            let name = required.name_for(value);
            if required.is_localisation() {
                return format!("the localisation key '{name}', which no file has");
            }
            let type_name = &required.type_name;
            format!("'{name}', which is not a known instance of type '{type_name}'")
        })
        .collect();
    if !any.is_empty() && any.iter().all(is_missing) {
        let names: Vec<_> = any
            .iter()
            .map(|required| format!("{} '{}'", required.type_name, required.name_for(value)))
            .collect();
        missing.push(format!("{}, and none is defined", names.join(" or ")));
    }
    missing
}

/// The severity of a value its rule rejects: the rule's `## severity`, or
/// `default`. With `error_if_only_match`, the option belongs to that message.
fn rule_severity(opts: &Options, default: ErrorSeverity) -> ErrorSeverity {
    if opts.error_if_only_match.is_some() {
        return default;
    }
    opts.severity.as_ref().map_or(default, severity_to_error)
}

/// What a `float` rule takes.
static MODIFIER_VALUE: NewField = NewField::ValueField(ValueType::Float {
    min: -1e12,
    max: 1e12,
});

/// Some modifiers are switches, and `Yes` or `"no"` parse as words.
fn is_switch(ctx: &ValidationCtx, value: &Value) -> bool {
    with_leaf_value_str(value, ctx.table, |raw| {
        let word = unquote(raw);
        word.eq_ignore_ascii_case("yes") || word.eq_ignore_ascii_case("no")
    })
}

/// Whether a HOI4 modifier takes `value` in place of a number: a switch, or a
/// variable that is defined or that only the game can resolve.
pub(super) fn is_modifier_switch_or_variable(ctx: &ValidationCtx, value: &Value) -> bool {
    !matches!(value, Value::Clause(_))
        && (is_switch(ctx, value)
            || with_leaf_value_str(value, ctx.table, |raw| {
                let name = unquote(raw);
                is_runtime_name(name) || is_known_variable(ctx, name)
            }))
}

/// Reports a block on a HOI4 modifier that no rule matched, or a word unless it may name a
/// variable.
pub(super) fn check_modifier_value(
    ctx: &ValidationCtx,
    leaf: &cwtools_parser::ast::Leaf,
    errors: &mut Vec<ValidationError>,
) {
    let value = &leaf.value;
    let is_wrong = match value {
        Value::Clause(_) => ctx.game == Some(Game::Hoi4),
        // Without the base game its variables are unknown.
        Value::String(_) | Value::QString(_) => {
            !is_switch(ctx, value)
                && ctx.type_index.is_some_and(|index| index.complete)
                && !field_matches_value(&MODIFIER_VALUE, value, ctx.table, ctx.ruleset)
                && field_accepts_unknown_name(
                    ctx,
                    &NewField::VariableGetField("variable".into()),
                    value,
                )
        }
        _ => false,
    };
    if is_wrong {
        report_unexpected_value(ctx, leaf, &MODIFIER_VALUE, &Options::default(), errors);
    }
}

/// The single CW240 unexpected-value emitter, shared by every keyed rule arm
/// so the message and enum did-you-mean fix cannot drift between them.
fn report_unexpected_value(
    ctx: &ValidationCtx,
    leaf: &cwtools_parser::ast::Leaf,
    right: &NewField,
    opts: &Options,
    errors: &mut Vec<ValidationError>,
) {
    let table = ctx.table;
    let actual = leaf_value_to_string(&leaf.value, table);
    let expected = expected(ctx, right, &actual);
    let key = table
        .with_string(leaf.key.normal, |s| s.to_string())
        .unwrap_or_default();
    // A numeric literal that violates a numeric rule has a precise value span.
    // Preserve the key as the suppression anchor for split-line assignments;
    // moving across comments would invalidate an existing key-line ignore.
    let span = if matches!(
        right,
        NewField::ValueField(ValueType::Float { .. } | ValueType::Int { .. })
    ) && matches!(leaf.value, Value::Int(_) | Value::Float(_))
        && leaf.value_pos.start.line == leaf.pos.start.line
    {
        leaf.value_pos
    } else {
        leaf.pos
    };
    let mut err = ValidationError::from_code(
        &error_codes::CW240_UNEXPECTED_VALUE,
        ctx.file_path,
        span.start.line,
        span.start.col,
        &[&format!(
            "Field '{}' has value '{}', expected {}",
            key, actual, expected
        )],
    )
    .with_end(span.end);
    err.severity = rule_severity(opts, err.severity);
    if let NewField::ValueField(ValueType::Enum(enum_name)) = right
        && let Some(cand) = best_suggestion(unquote(&actual), enum_names(ctx, enum_name))
    {
        let replacement = format!("\"{}\"", cand.replace('\\', "\\\\").replace('"', "\\\""));
        err = err.with_fix(cwtools_parser::fix::SuggestedFix::replace(
            cwtools_i18n::format(cwtools_i18n::Key::ActionDidYouMean, &[cand]),
            leaf.value_pos,
            replacement,
        ));
    }
    errors.push(err);
}

pub(crate) fn field_matches_value(
    field: &NewField,
    value: &Value,
    table: &StringTable,
    ruleset: &RuleSet,
) -> bool {
    match value {
        Value::String(t) | Value::QString(t)
            if with_match_text(table, t, |text| {
                text.starts_with('@') || text.contains('$') || text.starts_with('[')
            }) =>
        {
            return true;
        }
        _ => {}
    }

    match (field, value) {
        (NewField::ValueField(ValueType::Bool), Value::Bool(_)) => true,
        (NewField::ValueField(ValueType::Bool), Value::String(t))
        | (NewField::ValueField(ValueType::Bool), Value::QString(t)) => {
            with_match_text(table, t, |text| {
                text.eq_ignore_ascii_case("yes") || text.eq_ignore_ascii_case("no")
            })
        }

        (NewField::ValueField(ValueType::Int { min, max }), Value::Int(v)) => {
            let v_i64 = *v;
            v_i64 >= i64::from(*min) && v_i64 <= i64::from(*max)
        }
        (NewField::ValueField(ValueType::Int { min, max }), Value::String(t))
        | (NewField::ValueField(ValueType::Int { min, max }), Value::QString(t)) => {
            with_match_text(table, t, |text| {
                if let Ok(v) = text.parse::<i64>() {
                    v >= i64::from(*min) && v <= i64::from(*max)
                } else {
                    false
                }
            })
        }

        (NewField::ValueField(ValueType::Float { min, max }), Value::Float(v)) => {
            *v >= *min && *v <= *max
        }
        (NewField::ValueField(ValueType::Float { min, max }), Value::Int(v)) => {
            (*v as f64) >= *min && (*v as f64) <= *max
        }
        (NewField::ValueField(ValueType::Float { min, max }), Value::String(t))
        | (NewField::ValueField(ValueType::Float { min, max }), Value::QString(t)) => {
            with_match_text(table, t, |text| {
                if let Ok(v) = text.parse::<f64>() {
                    v >= *min && v <= *max
                } else {
                    false
                }
            })
        }

        (NewField::ValueField(ValueType::Enum(enum_name)), Value::String(t))
        | (NewField::ValueField(ValueType::Enum(enum_name)), Value::QString(t)) => {
            with_match_text(table, t, |text| enum_contains(ruleset, enum_name, text))
        }
        (NewField::ValueField(ValueType::Enum(enum_name)), Value::Int(i)) => {
            enum_contains(ruleset, enum_name, &i.to_string())
        }
        (NewField::ValueField(ValueType::Enum(enum_name)), Value::Float(f)) => {
            enum_contains(ruleset, enum_name, &f.to_string())
        }
        (NewField::ValueField(ValueType::Enum(enum_name)), Value::Bool(b)) => {
            enum_contains(ruleset, enum_name, if *b { "yes" } else { "no" })
        }

        (NewField::ValueField(ValueType::Percent), Value::String(t))
        | (NewField::ValueField(ValueType::Percent), Value::QString(t)) => {
            with_match_text(table, t, |text| {
                text.ends_with('%') || text.parse::<f64>().is_ok()
            })
        }
        (NewField::ValueField(ValueType::Percent), Value::Float(_) | Value::Int(_)) => true,

        (NewField::ValueField(ValueType::Date), Value::String(t))
        | (NewField::ValueField(ValueType::Date), Value::QString(t)) => {
            with_match_text(table, t, is_date_shape)
        }
        (NewField::ValueField(ValueType::DateTime), Value::String(t))
        | (NewField::ValueField(ValueType::DateTime), Value::QString(t)) => {
            with_match_text(table, t, is_datetime_shape)
        }

        (NewField::ValueField(ValueType::Ck2Dna), Value::String(t))
        | (NewField::ValueField(ValueType::Ck2Dna), Value::QString(t)) => {
            with_match_text(table, t, |text| {
                text.len() == 32 && text.chars().all(|c| c.is_ascii_hexdigit())
            })
        }

        (NewField::ValueField(ValueType::Ck2DnaProperty), Value::String(t))
        | (NewField::ValueField(ValueType::Ck2DnaProperty), Value::QString(t)) => {
            with_match_text(table, t, |text| {
                (text.len() == 8 || text.len() == 32) && text.chars().all(|c| c.is_ascii_hexdigit())
            })
        }

        (NewField::ValueField(ValueType::IrFamilyName), Value::String(_) | Value::QString(_)) => {
            true
        }
        (
            NewField::ValueField(ValueType::StlNameFormat(_)),
            Value::String(_) | Value::QString(_),
        ) => true,

        (NewField::ScalarField, _) => true,

        (NewField::ValueField(ValueType::MathExpr), _) => true,

        (NewField::SpecificField(s), Value::String(t))
        | (NewField::SpecificField(s), Value::QString(t)) => table
            .with_string(t.normal, |text| unquote(text).eq_ignore_ascii_case(s))
            .unwrap_or(false),
        (NewField::SpecificField(s), Value::Bool(b)) => (s == "yes" && *b) || (s == "no" && !*b),
        (NewField::SpecificField(s), Value::Int(i)) => s == &i.to_string(),
        (NewField::SpecificField(s), Value::Float(f)) => s == &f.to_string(),
        (NewField::SpecificField(_), Value::Clause(_)) => true,

        (NewField::TypeField(_), Value::String(t))
        | (NewField::TypeField(_), Value::QString(t)) => table
            .with_string(t.normal, |s| !s.is_empty())
            .unwrap_or(false),
        (NewField::TypeField(_), Value::Int(_) | Value::Float(_)) => true,

        (
            NewField::ScopeField(_) | NewField::ScopeGroupField(_),
            Value::String(t) | Value::QString(t),
        ) => table
            .with_string(t.normal, |s| !s.is_empty())
            .unwrap_or(false),
        (
            NewField::ScopeField(_) | NewField::ScopeGroupField(_),
            Value::Int(_) | Value::Float(_),
        ) => true,

        (NewField::VariableField { min, max, .. }, Value::Float(v)) => *v >= *min && *v <= *max,
        (NewField::VariableField { min, max, .. }, Value::Int(v)) => {
            (*v as f64) >= *min && (*v as f64) <= *max
        }
        (NewField::VariableField { .. }, Value::Bool(_)) => true,
        (NewField::VariableField { min, max, .. }, Value::String(t))
        | (NewField::VariableField { min, max, .. }, Value::QString(t)) => {
            with_match_text(table, t, |text| {
                if let Ok(v) = text.parse::<f64>() {
                    v >= *min && v <= *max
                } else {
                    true
                }
            })
        }

        (NewField::LocalisationField { .. }, Value::String(_) | Value::QString(_)) => true,
        (NewField::LocalisationField { .. }, Value::Clause(_)) => true,
        (NewField::FilepathField { .. }, Value::String(_) | Value::QString(_)) => true,

        (NewField::IconField(_), Value::String(_) | Value::QString(_)) => true,

        (NewField::VariableGetField(_), _) => true,
        (NewField::VariableSetField(_), _) => true,

        (NewField::ValueScopeField { .. }, Value::Float(_) | Value::Int(_)) => true,
        (NewField::ValueScopeField { .. }, Value::String(_) | Value::QString(_)) => true,
        (NewField::ValueScopeMarkerField { .. }, Value::Float(_) | Value::Int(_)) => true,
        (NewField::ValueScopeMarkerField { .. }, Value::String(_) | Value::QString(_)) => true,

        (NewField::AliasValueKeysField(_), Value::String(_) | Value::QString(_)) => true,

        (NewField::AliasField(_), Value::Clause(_)) => true,
        (NewField::AliasField(_), Value::String(_) | Value::QString(_)) => true,
        (NewField::SingleAliasField(_), Value::Clause(_)) => true,
        (NewField::SingleAliasField(_), Value::String(_) | Value::QString(_)) => true,

        (NewField::MarkerField(_), _) => true,

        (NewField::IgnoreMarkerField, _) => true,
        (NewField::IgnoreField(_), _) => true,

        (
            NewField::ValueField(
                ValueType::Bool
                | ValueType::Int { .. }
                | ValueType::Float { .. }
                | ValueType::Enum(_)
                | ValueType::Percent
                | ValueType::Date
                | ValueType::DateTime
                | ValueType::Ck2Dna
                | ValueType::Ck2DnaProperty
                | ValueType::IrFamilyName
                | ValueType::StlNameFormat(_),
            ),
            _,
        ) => false,
        (
            NewField::TypeField(_)
            | NewField::ScopeField(_)
            | NewField::ScopeGroupField(_)
            | NewField::VariableField { .. }
            | NewField::LocalisationField { .. }
            | NewField::FilepathField { .. }
            | NewField::IconField(_)
            | NewField::ValueScopeField { .. }
            | NewField::ValueScopeMarkerField { .. }
            | NewField::AliasValueKeysField(_)
            | NewField::AliasField(_)
            | NewField::SingleAliasField(_),
            _,
        ) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clause() -> Value {
        Value::Clause(Vec::new())
    }

    #[test]
    fn unlisted_value_shapes_are_rejected() {
        let table = StringTable::new();
        let ruleset = RuleSet::default();
        let cases = [
            (NewField::ValueField(ValueType::Bool), Value::Int(1)),
            (NewField::ValueField(ValueType::Bool), clause()),
            (
                NewField::ValueField(ValueType::Int { min: 0, max: 10 }),
                Value::Bool(true),
            ),
            (
                NewField::ValueField(ValueType::Int { min: 0, max: 10 }),
                Value::Float(1.5),
            ),
            (
                NewField::ValueField(ValueType::Float { min: 0.0, max: 1.0 }),
                clause(),
            ),
            (NewField::ValueField(ValueType::Percent), clause()),
            (NewField::ValueField(ValueType::Date), Value::Int(2000)),
            (
                NewField::ValueField(ValueType::DateTime),
                Value::Float(2000.1),
            ),
            (NewField::ValueField(ValueType::Ck2Dna), Value::Int(0)),
            (NewField::ValueField(ValueType::Ck2DnaProperty), clause()),
            (
                NewField::ValueField(ValueType::IrFamilyName),
                Value::Bool(true),
            ),
            (
                NewField::ValueField(ValueType::StlNameFormat("f".to_string())),
                Value::Int(1),
            ),
            (
                NewField::TypeField(TypeType::Simple("t".to_string())),
                Value::Bool(true),
            ),
            (
                NewField::TypeField(TypeType::Simple("t".to_string())),
                clause(),
            ),
            (NewField::ScopeField(vec!["country".to_string()]), clause()),
            (
                NewField::VariableField {
                    is_int: false,
                    is_32bit: false,
                    min: 0.0,
                    max: 10.0,
                },
                clause(),
            ),
            (
                NewField::LocalisationField {
                    synced: false,
                    is_inline: false,
                },
                Value::Int(1),
            ),
            (
                NewField::FilepathField {
                    prefix: None,
                    extension: None,
                },
                Value::Bool(true),
            ),
            (NewField::IconField("gfx".to_string()), Value::Int(1)),
            (
                NewField::ValueScopeField {
                    is_int: false,
                    min: 0.0,
                    max: 10.0,
                },
                clause(),
            ),
            (
                NewField::ValueScopeMarkerField {
                    is_int: false,
                    min: 0.0,
                    max: 10.0,
                },
                clause(),
            ),
            (
                NewField::AliasValueKeysField("a".to_string()),
                Value::Int(1),
            ),
            (NewField::AliasField("effect".to_string()), Value::Int(1)),
            (
                NewField::SingleAliasField("s".to_string()),
                Value::Bool(true),
            ),
        ];
        for (field, value) in &cases {
            assert!(
                !field_matches_value(field, value, &table, &ruleset),
                "{field:?} must reject {value:?}"
            );
        }
    }

    #[test]
    fn listed_value_shapes_are_accepted() {
        let table = StringTable::new();
        let ruleset = RuleSet::default();
        let cases = [
            (NewField::ValueField(ValueType::Bool), Value::Bool(true)),
            (
                NewField::ValueField(ValueType::Int { min: 0, max: 10 }),
                Value::Int(10),
            ),
            (
                NewField::ValueField(ValueType::Enum("e".to_string())),
                Value::Bool(false),
            ),
            (NewField::ScalarField, clause()),
            (
                NewField::VariableField {
                    is_int: false,
                    is_32bit: false,
                    min: 0.0,
                    max: 10.0,
                },
                Value::Bool(true),
            ),
        ];
        for (field, value) in &cases {
            assert!(
                field_matches_value(field, value, &table, &ruleset),
                "{field:?} must accept {value:?}"
            );
        }
    }

    #[test]
    fn type_reference_shapes_do_not_depend_on_lookup_or_complex_affixes() {
        let table = StringTable::new();
        let ruleset = RuleSet::default();
        let fields = [
            NewField::TypeField(TypeType::Simple("missing_type".into())),
            NewField::TypeField(TypeType::Complex {
                prefix: "pre_".into(),
                name: "missing_type".into(),
                suffix: "_post".into(),
            }),
        ];
        for field in &fields {
            for text in ["unresolved_id", "pre_unresolved_id_post"] {
                assert!(field_matches_value(
                    field,
                    &Value::String(table.intern(text)),
                    &table,
                    &ruleset
                ));
                assert!(field_matches_value(
                    field,
                    &Value::QString(table.intern(text)),
                    &table,
                    &ruleset
                ));
            }
            assert!(!field_matches_value(
                field,
                &Value::String(table.intern("")),
                &table,
                &ruleset
            ));
            assert!(!field_matches_value(
                field,
                &Value::QString(table.intern("")),
                &table,
                &ruleset
            ));
            assert!(field_matches_value(
                field,
                &Value::Int(42),
                &table,
                &ruleset
            ));
            assert!(!field_matches_value(
                field,
                &Value::Bool(true),
                &table,
                &ruleset
            ));
            assert!(!field_matches_value(field, &clause(), &table, &ruleset));
        }
    }

    #[test]
    fn variable_field_bounds_match_numeric_values() {
        // The keyed variable-field path defers its min/max bounds to this
        // comparison, the same one bare values match against: numbers are
        // bounded, variable references and other dynamic shapes are not.
        let table = StringTable::new();
        let ruleset = RuleSet::default();
        let field = NewField::VariableField {
            is_int: false,
            is_32bit: false,
            min: 0.0,
            max: 10.0,
        };
        let cases = [
            (Value::Int(0), true),
            (Value::Int(10), true),
            (Value::Int(-5), false),
            (Value::Int(100), false),
            (Value::Float(0.0), true),
            (Value::Float(10.0), true),
            (Value::Float(-0.5), false),
            (Value::Float(10.5), false),
            (Value::String(table.intern("5")), true),
            (Value::String(table.intern("100")), false),
            (Value::String(table.intern("my_var")), true),
            (Value::String(table.intern("@my_const")), true),
        ];
        for (value, expected) in &cases {
            assert_eq!(
                field_matches_value(&field, value, &table, &ruleset),
                *expected,
                "{value:?}"
            );
        }
    }
}
