//! HOI4 names behind a prefix, such as `sp:my_project`, or behind the `@` of a built-in variable,
//! that nothing defines. Where a scope or a variable can go, the rules accept any text there, so
//! these names are looked up here.

use cwtools_index::TypeIndex;
use cwtools_parser::ast::{Leaf, SourceRange, Value};
use cwtools_parser::unquote;
use cwtools_rules::rules_types::{Options, TypeType};
use cwtools_string_table::string_table::{StringId, StringTable};
use rustc_hash::FxHashSet;

use crate::common::{key_token_end, starts_with_ci};
use crate::ctx::ValidationCtx;
use crate::rule_core::variable_target::unknown_target;
use crate::rule_core::{may_be_set, missing_instance_error};
use crate::{ValidationError, error_codes};

#[derive(Clone, Copy)]
enum Kind {
    InstanceOf(&'static str),
    EventTarget,
}

const PREFIXES: [(&str, Kind); 5] = [
    ("sp:", Kind::InstanceOf("special_project")),
    ("mio:", Kind::InstanceOf("military_industrial_organization")),
    ("collection:", Kind::InstanceOf("collection")),
    ("constant:", Kind::InstanceOf("script_constant")),
    ("event_target:", Kind::EventTarget),
];
const EVENT_TARGET_SETS: [&str; 2] = ["event_target", "global_event_target"];

/// The fields that take an event target without its prefix, by lowered id.
pub(in crate::per_game) fn event_target_fields(table: &StringTable) -> [StringId; 2] {
    ["has_event_target", "clear_global_event_target"].map(|field| table.intern(field).lower)
}

/// Where a name is written.
#[derive(Clone, Copy)]
enum Place<'a> {
    Key(&'a Leaf),
    Field(&'a Leaf),
    List(SourceRange),
}

/// Reports each name in the file that nothing defines, unless `reported` has it already. The
/// base game may define it, so nothing is reported without the base game.
pub(crate) fn check(
    ctx: &ValidationCtx,
    reported: &[ValidationError],
    errors: &mut Vec<ValidationError>,
) {
    let Some(index) = ctx.type_index.filter(|index| index.complete) else {
        return;
    };
    // Few texts have a `:` or an `@` and most occur often, so one without is read only once.
    let mut plain = FxHashSet::default();
    let mut has_sign = |text: StringId| {
        if plain.contains(&text) {
            return false;
        }
        let is_sign = |b| matches!(b, b':' | b'@');
        let found = ctx
            .table
            .with_string(text, |text| text.bytes().any(is_sign));
        found == Some(true) || !plain.insert(text)
    };
    let mut check = |text: StringId, bare: Option<Kind>, place: Place| {
        let text = ctx.table.get_string(text).unwrap_or_default();
        let chain = unquote(&text);
        let target = unknown_target(ctx, chain, || subject_and_range(ctx, chain, place));
        let names = unknown_names(ctx, index, chain, bare, place);
        let found = names.into_iter().chain(target);
        errors.extend(found.filter(|error| !reported.contains(error)));
    };
    let target_fields = event_target_fields(ctx.table);
    let arena = &ctx.ast.arena;
    for leaf in &arena.leaves {
        if has_sign(leaf.key.normal) {
            check(leaf.key.normal, None, Place::Key(leaf));
        }
        if let Value::String(text) | Value::QString(text) = &leaf.value {
            let is_target = target_fields.contains(&leaf.key.lower);
            if is_target || has_sign(text.normal) {
                let bare = is_target.then_some(Kind::EventTarget);
                check(text.normal, bare, Place::Field(leaf));
            }
        }
    }
    for entry in &arena.leaf_values {
        if let Value::String(text) | Value::QString(text) = &entry.value
            && has_sign(text.normal)
        {
            check(text.normal, None, Place::List(entry.pos));
        }
    }
}

/// The errors for a chain such as `event_target:my_target.owner`. `bare` is what a name without
/// a prefix is.
fn unknown_names(
    ctx: &ValidationCtx,
    index: &TypeIndex,
    chain: &str,
    bare: Option<Kind>,
    place: Place,
) -> Vec<ValidationError> {
    chain
        .split(['.', '@'])
        .filter_map(|link| split_prefix(link).or_else(|| Some((bare?, link))))
        .filter(|(kind, name)| !may_exist(ctx, index, *kind, name))
        .map(|(kind, name)| unknown_name_error(ctx, kind, name, chain, place))
        .chain(crate::rule_core::unset_variables(ctx, chain, || {
            subject_and_range(ctx, chain, place).1
        }))
        .collect()
}

fn split_prefix(link: &str) -> Option<(Kind, &str)> {
    PREFIXES
        .into_iter()
        .find(|(prefix, _)| starts_with_ci(link, prefix))
        .map(|(prefix, kind)| (kind, &link[prefix.len()..]))
}

/// Whether something defines `name`, or may: `[...]` and `$PARAM$` complete a name only at run
/// time, and the rules may not say where the names of a kind are defined.
fn may_exist(ctx: &ValidationCtx, index: &TypeIndex, kind: Kind, name: &str) -> bool {
    let is_literal = |b: u8| b.is_ascii_alphanumeric() || b"_-".contains(&b) || !b.is_ascii();
    if name.is_empty() || !name.bytes().all(is_literal) {
        return true;
    }
    match kind {
        Kind::InstanceOf(type_name) => {
            index.instances(type_name).is_empty() || index.contains(type_name, name)
        }
        Kind::EventTarget => EVENT_TARGET_SETS
            .iter()
            .any(|set| may_be_set(ctx, set, name)),
    }
}

/// What an error calls the place of `chain`, and the part of the file it marks.
fn subject_and_range(ctx: &ValidationCtx, chain: &str, place: Place) -> (String, SourceRange) {
    match place {
        Place::Key(leaf) => {
            let start = leaf.pos.start;
            let end = key_token_end(leaf, chain, ctx.table);
            (format!("Key '{chain}'"), SourceRange { start, end })
        }
        Place::Field(leaf) => {
            let key = ctx.table.get_string(leaf.key.normal).unwrap_or_default();
            (format!("Field '{key}'"), leaf.pos)
        }
        Place::List(range) => ("Bare value".to_string(), range),
    }
}

fn unknown_name_error(
    ctx: &ValidationCtx,
    kind: Kind,
    name: &str,
    chain: &str,
    place: Place,
) -> ValidationError {
    let (subject, range) = subject_and_range(ctx, chain, place);
    match kind {
        Kind::InstanceOf(type_name) => {
            let of_type = TypeType::Simple(type_name.to_string());
            missing_instance_error(ctx, &subject, &of_type, name, &Options::default(), range)
        }
        Kind::EventTarget => {
            let code = &error_codes::CW299_EVENT_TARGET_NEVER_SAVED;
            let start = range.start;
            ValidationError::from_code(code, ctx.file_path, start.line, start.col, &[name])
                .with_end(range.end)
        }
    }
}
