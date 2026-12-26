//! What a rule takes, in words that can follow "expected" in a message.

use cwtools_index::PROVINCES_ENUM;
use cwtools_parser::unquote;
use cwtools_rules::rules_converter::{FLOAT_MAX, FLOAT_MIN};
use cwtools_rules::rules_types::{NewField, TypeType, ValueType};

use crate::ctx::ValidationCtx;

/// A message lists all names of an enum up to this many, and three examples of a larger one.
const MAX_LISTED: usize = 10;

/// What `field` takes instead of `actual`, the text of the value at hand or `""`.
pub(super) fn expected(ctx: &ValidationCtx, field: &NewField, actual: &str) -> String {
    match field {
        NewField::ValueField(ValueType::Bool) => "yes or no".into(),
        NewField::ValueField(ValueType::Int { min, max }) => {
            number("a whole number", (*min).into(), (*max).into(), true, actual)
        }
        NewField::ValueField(ValueType::Float { min, max }) => {
            number("a number", *min, *max, false, actual)
        }
        NewField::VariableField {
            is_int, min, max, ..
        }
        | NewField::ValueScopeField { is_int, min, max }
        | NewField::ValueScopeMarkerField { is_int, min, max } => {
            let kind = if *is_int {
                "a whole number"
            } else {
                "a number"
            };
            let text = number(kind, *min, *max, *is_int, actual);
            if text == kind {
                text + " or a variable"
            } else {
                text
            }
        }
        NewField::ValueField(ValueType::Enum(name)) => one_of(ctx, name),
        NewField::ValueField(ValueType::Percent) => "a percentage".into(),
        NewField::ValueField(ValueType::Date) => "a date such as 2000.1.1".into(),
        NewField::ValueField(ValueType::DateTime) => "a date such as 2000.1.1.12".into(),
        NewField::SpecificField(name) => format!("'{name}'"),
        NewField::ScalarField => "a single value".into(),
        NewField::VariableGetField(_) | NewField::VariableSetField(_) => "a name".into(),
        NewField::TypeField(TypeType::Simple(name)) => format!("an instance of type '{name}'"),
        NewField::TypeField(TypeType::Complex {
            prefix,
            name,
            suffix,
        }) => format!("a name such as '{prefix}<{name}>{suffix}'"),
        NewField::ScopeField(scopes) if scopes.iter().any(|scope| scope == "any") => {
            "a scope".into()
        }
        NewField::ScopeField(scopes) => format!("a scope of type {}", scopes.join(" or ")),
        NewField::ScopeGroupField(name) => format!("a scope of the group '{name}'"),
        NewField::LocalisationField { .. } => "a localisation key".into(),
        NewField::FilepathField { .. } => "a file path".into(),
        NewField::IconField(folder) => format!("the name of an image in {folder}"),
        NewField::AliasValueKeysField(category) => format!("a name from '{category}'"),
        _ => "another value".into(),
    }
}

/// Names a limit that the rule sets, or that the number `actual` breaks.
fn number(kind: &str, min: f64, max: f64, is_int: bool, actual: &str) -> String {
    let (lowest, highest) = if is_int {
        (i32::MIN.into(), i32::MAX.into())
    } else {
        (FLOAT_MIN, FLOAT_MAX)
    };
    let actual = unquote(actual).parse::<f64>().ok();
    let has_min = min > lowest || actual.is_some_and(|value| value < min);
    let has_max = max < highest || actual.is_some_and(|value| value > max);
    match (has_min, has_max) {
        (true, true) => format!("{kind} between {min} and {max}"),
        (true, false) => format!("{kind} of at least {min}"),
        (false, true) => format!("{kind} of at most {max}"),
        (false, false) => kind.to_string(),
    }
}

fn one_of(ctx: &ValidationCtx, enum_name: &str) -> String {
    if enum_name == PROVINCES_ENUM {
        return "the ID of a province on the map".to_string();
    }
    let mut names = enum_names(ctx, enum_name);
    let shown = if names.len() > MAX_LISTED {
        3
    } else {
        names.len()
    };
    if listed_names(ctx, enum_name).is_empty() {
        // Sorting all of them is too slow: an overload drops most of these messages.
        if shown < names.len() {
            names.select_nth_unstable(shown);
        }
        names[..shown].sort_unstable();
    }
    let examples = names[..shown].join(", ");
    match shown {
        0 => format!("a name from '{enum_name}'"),
        1 => format!("'{examples}'"),
        _ if shown == names.len() => format!("one of {examples}"),
        _ => format!(
            "one of the {} names in '{enum_name}', such as {examples}",
            names.len()
        ),
    }
}

/// The names that the rules list for an enum, or else those from the game files, in no order.
/// None for provinces: a similar ID is another place, not a correction.
pub(super) fn enum_names<'a>(ctx: &'a ValidationCtx, enum_name: &str) -> Vec<&'a str> {
    if enum_name == PROVINCES_ENUM {
        return Vec::new();
    }
    let listed = listed_names(ctx, enum_name);
    match ctx.type_index {
        Some(index) if listed.is_empty() => index.complex_enum_values.values(enum_name).collect(),
        _ => listed.iter().map(String::as_str).collect(),
    }
}

fn listed_names<'a>(ctx: &'a ValidationCtx, enum_name: &str) -> &'a [String] {
    match ctx.ruleset.enum_by_name().get(enum_name) {
        Some(&at) => &ctx.ruleset.enums[at].values,
        None => &[],
    }
}
