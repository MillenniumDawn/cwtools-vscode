use std::sync::Arc;

use cwtools_info::{FileCollector, NameInText, PositionElement, ReferenceHint};
use cwtools_parser::ast::{Child, ParsedFile, SourcePos, Value};
use cwtools_rules::rules_types::{
    NewField, NewRule, Options, RuleSet, RuleType, TypeType, ValueType,
};
use cwtools_string_table::string_table::StringTable;
use cwtools_validation::position::{LeafAtPos, RuleContext};

pub(crate) struct CursorResolution {
    pub(crate) rctx: RuleContext,
    pub(crate) ruleset: Arc<RuleSet>,
    /// How many characters of the key or value are in front of the cursor.
    pub(crate) offset: usize,
}

/// The rule for the outermost block whose key is at `(line, col)`, where such blocks are
/// named after something defined elsewhere. The rule files start inside the block.
pub(crate) fn outermost_block_rule(
    ast: &ParsedFile,
    table: &StringTable,
    ruleset: &RuleSet,
    logical_path: &str,
    (line, col): (u32, u16),
) -> Option<RuleContext> {
    let named_after = cwtools_info::outermost_block_type(ruleset, logical_path)?;
    let (block, None) = cwtools_info::leaf_at_position(ast, line, col)? else {
        return None;
    };
    let on_key = (line, col) < (block.value_pos.start.line, block.value_pos.start.col);
    if !on_key || !matches!(block.value, Value::Clause(_)) {
        return None;
    }
    let rule = RuleType::NodeRule {
        left: NewField::TypeField(TypeType::Simple(named_after.to_string())),
        rules: Arc::default(),
    };
    Some(RuleContext {
        value_rules: vec![(rule, Options::default())],
        leaf: Some(LeafAtPos {
            key: table.get_string(block.key.normal)?,
            value: String::new(),
            in_value: false,
            line: block.pos.start.line,
            col: block.pos.start.col,
        }),
        ..RuleContext::default()
    })
}

/// The blocks that are open at `cursor`, outermost first: the key of each and what is in it.
/// `None` where a value is due, so that no block can start.
pub(crate) fn open_blocks<'a>(
    file: &'a ParsedFile,
    table: &StringTable,
    cursor: (u32, u16),
) -> Option<Vec<(String, &'a [Child])>> {
    let at = |pos: SourcePos| (pos.line, pos.col);
    let mut blocks = Vec::new();
    let mut children = &file.root_children[..];
    while let Some((leaf, key)) = children.iter().rev().find_map(|child| {
        let Child::Leaf(idx) = child else { return None };
        let leaf = &file.arena.leaves[*idx as usize];
        let (line, col) = at(leaf.pos.start);
        if cursor <= (line, col) || at(leaf.value_pos.end) < cursor {
            return None;
        }
        let key = table.get_string(leaf.key.normal)?;
        let past_key = (line, col + key.chars().count() as u16) < cursor;
        past_key.then_some((leaf, key))
    }) {
        match &leaf.value {
            Value::Clause(nested) if at(leaf.value_pos.start) < cursor => {
                blocks.push((key, &nested[..]));
                children = nested;
            }
            _ => return None,
        }
    }
    Some(blocks)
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

impl RuleCursorInfo {
    /// The value under the cursor when byte `at` of `line` is between its quotes.
    pub(crate) fn quoted_value<'a>(&self, line: &'a str, at: usize) -> Option<&'a str> {
        let (PositionElement::Leaf { value, .. } | PositionElement::LeafValue { value }) =
            &self.element;
        let start = line[..at].rfind('"')? + 1;
        let quoted = line[start..].split('"').next()?;
        (quoted == cwtools_parser::unquote(value)).then_some(quoted)
    }
}

/// What the text at a position names by its rules: the key when the cursor is on it and
/// something has that name, else the value, else the key.
pub(crate) fn hint_from_rules(
    leaf: &LeafAtPos,
    rules: &[NewRule],
    ruleset: &RuleSet,
    type_index: &cwtools_info::TypeIndex,
) -> ReferenceHint {
    let known = |hint: &ReferenceHint| names_something(hint, ruleset, type_index);
    let of_key = rules
        .iter()
        .map(|(rule, _)| hint_from_rule_left(rule, &leaf.key));
    let of_value = rules
        .iter()
        .map(|(rule, _)| hint_from_rule_right(rule, &leaf.value, ruleset));
    let key = (!leaf.key.is_empty()).then(|| first_known(of_key, known));
    let key = key.flatten();
    match key {
        Some(key) if !leaf.in_value && known(&key) => key,
        key => first_known(of_value, known)
            .or(key)
            .unwrap_or(ReferenceHint::Unknown),
    }
}

/// The first of `hints`, unless it is a name that nothing has and another one is `known`: a
/// subdoctrine takes both `enum[unit_category]` and `<unit>` as keys, and `remove_idea` both a
/// variable and an idea.
fn first_known(
    mut hints: impl Iterator<Item = ReferenceHint>,
    known: impl Fn(&ReferenceHint) -> bool,
) -> Option<ReferenceHint> {
    let first = hints.find(|hint| !matches!(hint, ReferenceHint::Unknown))?;
    let is_name = matches!(
        first,
        ReferenceHint::TypeRef { .. }
            | ReferenceHint::EnumRef { .. }
            | ReferenceHint::Variable { .. }
    );
    if !is_name || known(&first) {
        return Some(first);
    }
    hints.find(known).or(Some(first))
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
        // The key of an alias rule stands in its `alias[modifier:...]` brackets.
        NewField::TypeField(TypeType::Complex {
            prefix,
            name,
            suffix,
        }) if prefix.starts_with("alias[") => {
            let prefix = prefix.split_once(':').map_or("", |(_, prefix)| prefix);
            let suffix = suffix.strip_suffix(']').unwrap_or(suffix);
            affixed_hint(prefix, name, suffix, key)
        }
        NewField::TypeField(_) | NewField::ValueField(ValueType::Enum(_)) => {
            field_to_hint_simple(left, key)
        }
        _ => ReferenceHint::Unknown,
    }
}

/// The instance of `type_name` that `value` names between `prefix` and `suffix`.
fn affixed_hint(prefix: &str, type_name: &str, suffix: &str, value: &str) -> ReferenceHint {
    let inner = value
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(suffix))
        .unwrap_or(value);
    ReferenceHint::TypeRef {
        type_name: type_name.to_string(),
        value: inner.to_string(),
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
            | NewField::ValueField(
                ValueType::Float { .. }
                | ValueType::Int { .. }
                | ValueType::Percent
                | ValueType::MathExpr,
            )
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
        }) => affixed_hint(prefix, name, suffix, value),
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
        NewField::ScopeField(_) | NewField::ScopeGroupField(_) => ReferenceHint::ScopeName {
            name: value.to_string(),
        },
        NewField::TypeField(TypeType::Simple(t)) => ReferenceHint::TypeRef {
            type_name: t.clone(),
            value: ruleset.unprefixed_name(t, value).to_string(),
        },
        other => field_to_hint_simple(other, value),
    }
}

/// The instances that the text at a position can name by itself: behind a prefix, as in
/// `sp:my_project` and `party_popularity@communism`, or in a key of a block that takes the
/// keys of an alias as names, as a dynamic modifier takes `communism_drift`.
fn names_in_leaf<'a>(
    leaf: &'a LeafAtPos,
    rules: &[NewRule],
    collector: &'a FileCollector,
    ruleset: &RuleSet,
) -> impl Iterator<Item = NameInText<'a>> {
    let takes_alias_keys = |(rule, _): &NewRule| {
        let (RuleType::LeafRule { left, .. } | RuleType::NodeRule { left, .. }) = rule else {
            return false;
        };
        matches!(left, NewField::AliasValueKeysField(_))
    };
    let (text, is_key) = if leaf.in_value {
        (&leaf.value, false)
    } else {
        (&leaf.key, rules.iter().any(takes_alias_keys))
    };
    collector.names_in_text(ruleset, text, is_key)
}

/// The existing instance that the text at a position names by itself, as [`names_in_leaf`]
/// tells, when the cursor is on that name, `offset` characters into the text. The whole word
/// counts, and so does the `sp` of `sp:my_project`.
pub(crate) fn named_hint(
    leaf: &LeafAtPos,
    rules: &[NewRule],
    offset: usize,
    collector: &FileCollector,
    ruleset: &RuleSet,
    type_index: &cwtools_info::TypeIndex,
) -> Option<ReferenceHint> {
    let text = if leaf.in_value {
        &leaf.value
    } else {
        &leaf.key
    };
    let text: Vec<char> = text.chars().collect();
    let is_word = |c: &&char| c.is_alphanumeric() || **c == '_';
    let words_before = |end: usize| text[..end].iter().rev().take_while(is_word).count();
    let found = names_in_leaf(leaf, rules, collector, ruleset).find(|found| {
        let mut start = found.start - words_before(found.start);
        if start > 0 && text[start - 1] == ':' {
            start -= 1 + words_before(start - 1);
        }
        let end = found.start + text[found.start..].iter().take_while(is_word).count();
        (start..=end).contains(&offset) && type_index.contains(found.type_name, found.name)
    })?;
    Some(ReferenceHint::TypeRef {
        type_name: found.type_name.to_string(),
        value: found.name.to_string(),
    })
}

/// Whether the text at a position refers to an instance of `type_name`, by the rules that
/// take it or by itself.
pub(crate) fn refers_to(
    context: &RuleContext,
    type_name: &str,
    collector: &FileCollector,
    ruleset: &RuleSet,
) -> bool {
    let Some(leaf) = &context.leaf else {
        return false;
    };
    let by_rule = |(rule, _): &NewRule| {
        let hint = if leaf.in_value {
            hint_from_rule_right(rule, &leaf.value, ruleset)
        } else {
            hint_from_rule_left(rule, &leaf.key)
        };
        matches!(hint, ReferenceHint::TypeRef { type_name: found, .. }
            if cwtools_info::base_type_name(&found) == type_name)
    };
    context.value_rules.iter().any(by_rule)
        || names_in_leaf(leaf, &context.value_rules, collector, ruleset)
            .any(|found| found.type_name == type_name)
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

/// Whether `hint` is a name that the index or the rules know.
pub(crate) fn names_something(
    hint: &ReferenceHint,
    ruleset: &RuleSet,
    type_index: &cwtools_info::TypeIndex,
) -> bool {
    match hint {
        ReferenceHint::TypeRef { type_name, value } => {
            type_index.contains(type_name, cwtools_parser::unquote(value))
        }
        ReferenceHint::EnumRef { enum_name, value } => {
            let value = cwtools_parser::unquote(value);
            enum_has_value(ruleset, type_index, enum_name, value)
        }
        _ => false,
    }
}

/// What a key names when a link without a prefix takes it as data: `669 = { }` is state 669
/// through the `<state>` link, and `UKR = { }` is the country tag through the
/// `enum[country_tags]` one.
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
