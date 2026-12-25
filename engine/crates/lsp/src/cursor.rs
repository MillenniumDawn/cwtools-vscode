use std::sync::Arc;

use cwtools_info::{PositionElement, ReferenceHint};
use cwtools_rules::rules_types::{NewField, NewRule, RuleSet, RuleType, TypeType, ValueType};

pub(crate) struct CursorResolution {
    pub(crate) rctx: cwtools_validation::position::RuleContext,
    pub(crate) ruleset: Arc<RuleSet>,
}

pub(crate) struct RuleCursorInfo {
    pub(crate) element: PositionElement,
    pub(crate) hint: ReferenceHint,
    /// The value sets that a name under the cursor can belong to: see [`value_sets_at`].
    pub(crate) value_sets: Vec<String>,
    pub(crate) category: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) required_scopes: Vec<String>,
    pub(crate) current_scope: Option<String>,
    pub(crate) root_scope: Option<String>,
    pub(crate) prev_scope: Option<String>,
    pub(crate) from_scopes: Vec<String>,
    /// The scope the hovered key resolves to (run through `change_scope`). Shown as a
    /// `Resolves to` line only when `hover.scopeDisplay = "resolved"` is on and it differs
    /// from the current scope (#37).
    pub(crate) resolved_scope: Option<String>,
}

pub(crate) fn hint_from_rule_right(
    rule_type: &RuleType,
    value: &str,
    ruleset: &RuleSet,
) -> ReferenceHint {
    let right = match rule_type {
        RuleType::LeafRule { right, .. } => right,
        RuleType::LeafValueRule { right } => right,
        _ => return ReferenceHint::Unknown,
    };
    field_to_hint(right, value, ruleset)
}

pub(crate) fn hint_from_rule_left(rule_type: &RuleType, key: &str) -> ReferenceHint {
    let left = match rule_type {
        RuleType::LeafRule { left, .. } => left,
        RuleType::NodeRule { left, .. } => left,
        _ => return ReferenceHint::Unknown,
    };
    match left {
        NewField::TypeField(_) | NewField::ValueField(ValueType::Enum(_)) => {
            field_to_hint_simple(left, key)
        }
        _ => ReferenceHint::Unknown,
    }
}

/// The value sets that `rules` take a name from on the cursor's side of the leaf: `country_flag`
/// in `has_country_flag = x`, and `variable` wherever they take a number, a scope or any text.
/// None for a key that they spell out.
pub(crate) fn value_sets_at(rules: &[NewRule], on_value: bool) -> Vec<String> {
    let mut sets: Vec<String> = Vec::new();
    for (rule, _) in rules {
        let field = match rule {
            RuleType::LeafRule { right, .. } | RuleType::LeafValueRule { right } if on_value => {
                right
            }
            RuleType::LeafRule { left, .. } | RuleType::NodeRule { left, .. } if !on_value => left,
            _ => continue,
        };
        let set = match field {
            NewField::SpecificField(_) if !on_value => return Vec::new(),
            NewField::VariableGetField(set) | NewField::VariableSetField(set) => set,
            NewField::ScalarField
            | NewField::ScopeField(_)
            | NewField::VariableField { .. }
            | NewField::ValueScopeField { .. }
            | NewField::ValueScopeMarkerField { .. } => "variable",
            _ => continue,
        };
        if !sets.iter().any(|known| known == set) {
            sets.push(set.to_string());
        }
    }
    sets
}

fn field_to_hint_simple(field: &NewField, value: &str) -> ReferenceHint {
    match field {
        NewField::TypeField(TypeType::Simple(t)) => ReferenceHint::TypeRef {
            type_name: t.clone(),
            value: value.to_string(),
        },
        NewField::TypeField(TypeType::Complex {
            prefix,
            name,
            suffix,
        }) => {
            let inner = value
                .strip_prefix(prefix.as_str())
                .unwrap_or(value)
                .strip_suffix(suffix.as_str())
                .unwrap_or(value);
            ReferenceHint::TypeRef {
                type_name: name.clone(),
                value: inner.to_string(),
            }
        }
        NewField::ValueField(ValueType::Enum(e)) => ReferenceHint::EnumRef {
            enum_name: e.clone(),
            value: value.to_string(),
        },
        _ => ReferenceHint::Unknown,
    }
}

fn field_to_hint(field: &NewField, value: &str, ruleset: &RuleSet) -> ReferenceHint {
    match field {
        NewField::LocalisationField { .. } => ReferenceHint::LocRef {
            key: value.to_string(),
        },
        NewField::FilepathField { .. } => ReferenceHint::FileRef {
            path: value.to_string(),
        },
        NewField::VariableGetField(ns) => ReferenceHint::Variable {
            name: value.to_string(),
            namespace: ns.clone(),
        },
        NewField::ScopeField(_) | NewField::ScopeGroupField(_) => {
            scope_prefixed_type_ref(value, ruleset).unwrap_or_else(|| ReferenceHint::ScopeName {
                name: value.to_string(),
            })
        }
        NewField::TypeField(TypeType::Simple(t)) => ReferenceHint::TypeRef {
            type_name: t.clone(),
            value: ruleset.unprefixed_name(t, value).to_string(),
        },
        other => field_to_hint_simple(other, value),
    }
}

fn scope_prefixed_type_ref(value: &str, ruleset: &RuleSet) -> Option<ReferenceHint> {
    for li in &ruleset.link_inputs {
        let prefix = li.prefix.as_deref()?;
        if prefix.is_empty() {
            continue;
        }
        let Some(rest) = value.strip_prefix(prefix) else {
            continue;
        };
        for ds in &li.data_source {
            if let Some(t) = ds.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
                return Some(ReferenceHint::TypeRef {
                    type_name: t.to_string(),
                    value: rest.to_string(),
                });
            }
        }
    }
    None
}

/// The instance a value names where a rule takes it as a scope: `state = 698`
/// under `scope[state]` is state 698 through the prefixless `state` link, whose
/// output is that scope and whose data is `<state>`.
pub(crate) fn scope_value_type_ref(
    rule_type: &RuleType,
    value: &str,
    ruleset: &RuleSet,
    type_index: &cwtools_info::TypeIndex,
) -> Option<ReferenceHint> {
    let RuleType::LeafRule {
        right: NewField::ScopeField(scopes),
        ..
    } = rule_type
    else {
        return None;
    };
    ruleset
        .link_inputs
        .iter()
        .filter(|li| li.prefix.is_none() && li.from_data)
        .filter(|li| {
            li.output_scope
                .as_deref()
                .is_some_and(|out| scopes.iter().any(|scope| scope.eq_ignore_ascii_case(out)))
        })
        .flat_map(|li| &li.data_source)
        .filter_map(|ds| ds.strip_prefix('<').and_then(|s| s.strip_suffix('>')))
        .find(|t| {
            type_index
                .instances(t)
                .iter()
                .any(|(_, inst)| inst.name == value)
        })
        .map(|t| ReferenceHint::TypeRef {
            type_name: t.to_string(),
            value: value.to_string(),
        })
}

/// Whether `value` is a member of enum `name`, simple or collected from the
/// workspace (a complex enum such as `country_tags`).
pub(crate) fn enum_has_value(
    ruleset: &RuleSet,
    type_index: &cwtools_info::TypeIndex,
    name: &str,
    value: &str,
) -> bool {
    type_index.complex_enum_values.contains(name, value)
        || ruleset
            .enums
            .iter()
            .any(|e| e.key == name && e.values.iter().any(|v| v.eq_ignore_ascii_case(value)))
}

/// What a key names when a prefixless link takes it as data: `669 = { }` is
/// state 669 through the `<state>` link, and `UKR = { }` is the country tag
/// through the `enum[country_tags]` one.
pub(crate) fn scope_link_key_hint(
    ruleset: &RuleSet,
    type_index: &cwtools_info::TypeIndex,
    key: &str,
) -> Option<ReferenceHint> {
    ruleset
        .link_inputs
        .iter()
        .filter(|li| li.prefix.is_none())
        .flat_map(|li| &li.data_source)
        .find_map(|ds| {
            if let Some(t) = ds.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
                type_index
                    .instances(t)
                    .iter()
                    .any(|(_, inst)| inst.name == key)
                    .then(|| ReferenceHint::TypeRef {
                        type_name: t.to_string(),
                        value: key.to_string(),
                    })
            } else {
                let e = ds.strip_prefix("enum[")?.strip_suffix(']')?;
                enum_has_value(ruleset, type_index, e, key).then(|| ReferenceHint::EnumRef {
                    enum_name: e.to_string(),
                    value: key.to_string(),
                })
            }
        })
}
