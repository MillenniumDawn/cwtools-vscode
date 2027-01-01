use crate::rules_converter::field_from_string;

#[derive(Debug, Clone, PartialEq)]
pub struct TypeReferenceRule {
    pub ref_type: String,
    pub root_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct SubtypeRuleKeyGroup {
    pub key: String,
    pub leaf_rule_indices: Vec<usize>,
    pub node_rule_indices: Vec<usize>,
    pub node_rule_groups: Vec<Vec<SubtypeRuleKeyGroup>>,
}

/// The value sets that an effect adds names to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueSetEffect {
    /// The first set in its rules.
    pub set: String,
    /// The set for the name in `effect = my_name`. `None` when the effect takes only a block.
    pub text_set: Option<String>,
}

/// Effect names mapped to the value sets they fill.
type ValueSetEffects = rustc_hash::FxHashMap<String, ValueSetEffect>;

/// Effect names mapped to their collected field and value-set namespace pairs.
type ValueSetEffectFields = rustc_hash::FxHashMap<String, Vec<(String, String)>>;

/// The enum of `$PARAM$` names that the engine fills from scripted effect and
/// trigger files when a config uses it without defining it.
pub const SCRIPTED_EFFECT_PARAMS: &str = "scripted_effect_params";

/// The enum of `$PARAM$` keys in scripted effects and triggers. Configs use it
/// without defining it.
pub const DOLLAR_PARAMS: &str = "scripted_effect_params_dollar";

/// The names a rule block and the blocks nested in it add to value sets.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ValueSetBlock {
    /// `key = value_set[ns]`: the value is a name.
    pub fields: Vec<(String, String)>,
    /// The nested blocks by key. `None` stands for every key that is not in `named`, as in
    /// `value[ns] = { ... }`.
    pub blocks: Vec<(Option<String>, ValueSetBlock)>,
    /// `value_set[ns] = ...`: every key is a name, except those in `named`.
    pub keys: Option<String>,
    /// The keys that the rules spell out.
    pub named: Vec<String>,
    /// `value_set[ns]` in a list: every item is a name.
    pub items: Vec<String>,
}

impl ValueSetBlock {
    pub fn is_named(&self, key: &str) -> bool {
        self.named.iter().any(|name| key.eq_ignore_ascii_case(name))
    }

    fn is_empty(&self) -> bool {
        self.fields.is_empty()
            && self.blocks.is_empty()
            && self.keys.is_none()
            && self.items.is_empty()
    }

    /// The set named `variable` counts only with `variables`: the effects that set variables
    /// are read elsewhere.
    fn read(&mut self, rules: &[NewRule], variables: bool) {
        let set = |field: &NewField| match field {
            NewField::VariableSetField(ns) if variables || ns != "variable" => Some(ns.clone()),
            _ => None,
        };
        for (rule, _) in rules {
            let left = match rule {
                RuleType::LeafRule { left, .. } | RuleType::NodeRule { left, .. } => left,
                RuleType::SubtypeRule { rules, .. } => {
                    self.read(rules, variables);
                    continue;
                }
                RuleType::LeafValueRule { right } => {
                    self.items.extend(set(right));
                    continue;
                }
                RuleType::ValueClauseRule { .. } => continue,
            };
            let key = match left {
                NewField::SpecificField(key) => Some(key.clone()),
                _ => None,
            };
            self.named.extend(key.clone());
            self.keys = set(left).or(self.keys.take());
            match rule {
                RuleType::LeafRule { right, .. } => {
                    self.fields.extend(key.zip(set(right)));
                }
                RuleType::NodeRule { rules, .. } => {
                    let mut nested = ValueSetBlock::default();
                    nested.read(rules, variables);
                    if !nested.is_empty() {
                        self.blocks.push((key, nested));
                    }
                }
                _ => {}
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuleSet {
    pub types: Vec<TypeDefinition>,
    pub aliases: Vec<(String, NewRule)>,
    pub single_aliases: Vec<(String, NewRule)>,
    pub enums: Vec<EnumDefinition>,
    pub complex_enums: Vec<ComplexEnumDef>,
    pub root_rules: Vec<RootRule>,
    pub values: rustc_hash::FxHashMap<String, Vec<String>>,
    pub modifiers: Vec<(String, String)>,
    pub modifier_categories: rustc_hash::FxHashMap<String, Vec<String>>,
    pub scope_links: rustc_hash::FxHashSet<String>,
    pub scope_inputs: Vec<ScopeInput>,
    pub scope_groups: rustc_hash::FxHashMap<String, Vec<String>>,
    pub(crate) invalid_scope_group_members: rustc_hash::FxHashMap<String, String>,
    pub link_inputs: Vec<LinkInput>,
    pub folders: Vec<String>,
    pub localisation_commands: rustc_hash::FxHashSet<String>,
    alias_exact: rustc_hash::FxHashMap<String, rustc_hash::FxHashMap<String, Vec<usize>>>,
    alias_categories: rustc_hash::FxHashMap<String, AliasCategoryIndex>,
    type_by_name: rustc_hash::FxHashMap<String, usize>,
    enum_by_name: rustc_hash::FxHashMap<String, usize>,
    type_rules_idx: rustc_hash::FxHashMap<String, usize>,
    root_type_rules_idx: rustc_hash::FxHashMap<String, Vec<usize>>,
    type_reference_rules: rustc_hash::FxHashMap<String, Vec<TypeReferenceRule>>,
    type_list_keys: rustc_hash::FxHashSet<String>,
    type_list_definitions: Vec<usize>,
    name_prefixes: Vec<NamePrefix>,
    value_set_effects: ValueSetEffects,
    value_set_effect_fields: rustc_hash::FxHashMap<String, Vec<(String, String)>>,
    type_value_set_fields: rustc_hash::FxHashMap<usize, ValueSetBlock>,
    value_set_effect_blocks: rustc_hash::FxHashMap<String, ValueSetBlock>,
    effects_with_effects: rustc_hash::FxHashSet<String>,
    scope_value_sets: Vec<String>,
    enum_values_lower: Vec<rustc_hash::FxHashSet<String>>,
    enum_has_at: Vec<bool>,
    value_sets: rustc_hash::FxHashMap<String, rustc_hash::FxHashSet<String>>,
    rule_body_candidate_indexes: RuleBodyCandidateIndexCache,
    builtin_variable_bases: rustc_hash::FxHashSet<String>,
    builtin_variable_prefixes: Vec<String>,
    pretriggers: rustc_hash::FxHashMap<String, rustc_hash::FxHashSet<String>>,
    subtype_rule_key_groups: Vec<Vec<Vec<SubtypeRuleKeyGroup>>>,
    supplies_scripted_effect_params: bool,
    required_instances: Vec<(Option<String>, RequiredInstance)>,
    pub def_positions: Vec<CwtDefPosition>,
    pub(crate) name_uses: NameUses,
}

/// The alias categories and value sets that some rule uses.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct NameUses {
    pub(crate) alias_categories: rustc_hash::FxHashSet<String>,
    pub(crate) read_value_sets: rustc_hash::FxHashSet<String>,
    pub(crate) filled_value_sets: rustc_hash::FxHashSet<String>,
}

impl NameUses {
    pub(crate) fn extend(&mut self, other: &Self) {
        for (names, more) in [
            (&mut self.alias_categories, &other.alias_categories),
            (&mut self.read_value_sets, &other.read_value_sets),
            (&mut self.filled_value_sets, &other.filled_value_sets),
        ] {
            names.extend(more.iter().cloned());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CwtDefKind {
    Type,
    Enum,
    SingleAlias,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CwtDefPosition {
    pub kind: CwtDefKind,
    pub name: String,
    pub file: std::path::PathBuf,
    pub line: u32,
    pub col: u16,
}

use cwtools_game::scope_registry::ANY_SCOPE_NAMES;
pub use cwtools_game::scope_registry::{LinkInput, ScopeInput};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PatternKind {
    Type,
    Enum,
    Value,
    /// `alias[category:scalar]`: any key.
    Any,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedAliasPattern {
    pub alias_idx: usize,
    pub prefix: String,
    pub suffix: String,
    pub kind: PatternKind,
    pub placeholder_name: String,
}

impl ParsedAliasPattern {
    pub fn parse(rest: &str, alias_idx: usize) -> Option<Self> {
        if rest == "scalar" {
            return Some(ParsedAliasPattern {
                alias_idx,
                prefix: String::new(),
                suffix: String::new(),
                kind: PatternKind::Any,
                placeholder_name: String::new(),
            });
        }
        if let Some(open) = rest.find('<') {
            let close = open + rest[open..].find('>')?;
            return Some(ParsedAliasPattern {
                alias_idx,
                prefix: rest[..open].to_string(),
                suffix: rest[close + 1..].to_string(),
                kind: PatternKind::Type,
                placeholder_name: rest[open + 1..close].to_string(),
            });
        }
        let markers: &[(&str, PatternKind)] = &[
            ("value_set[", PatternKind::Value),
            ("complex_enum[", PatternKind::Enum),
            ("value[", PatternKind::Value),
            ("enum[", PatternKind::Enum),
        ];
        let mut found: Option<(usize, usize, usize, usize, PatternKind)> = None;
        for (marker, kind) in markers {
            if let Some(open) = rest.find(marker) {
                let inner = open + marker.len();
                let close = inner + rest[inner..].find(']')?;
                let earlier = found.as_ref().is_none_or(|&(o, ..)| open < o);
                if earlier {
                    found = Some((open, inner, close, close + 1, *kind));
                }
            }
        }
        let (open, inner, close, after, kind) = found?;
        Some(ParsedAliasPattern {
            alias_idx,
            prefix: rest[..open].to_string(),
            suffix: rest[after..].to_string(),
            kind,
            placeholder_name: rest[inner..close].to_string(),
        })
    }
}

/// A start of a text that a name follows, whatever the rules take in the text's place: `sp:` of a
/// link or `party_popularity@` of a built-in variable.
#[derive(Debug, Clone, PartialEq)]
pub struct NamePrefix {
    pub text: String,
    /// The types that the name can be an instance of.
    pub types: Vec<String>,
    /// Whether the name can also be a key with another name in it, such as
    /// `production_speed_<building>_factor` behind `modifier@`.
    pub takes_keys: bool,
}

/// What [`RuleSet::prefixed_name`] finds in a text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrefixedName<'r, 't> {
    pub prefix: &'r NamePrefix,
    pub name: &'t str,
    /// Where the name starts in the text.
    pub start: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AliasCategoryIndex {
    /// Non-pattern aliases in declaration order, used for plain-key completion.
    pub plain_alias_indices: Vec<usize>,
    pub parsed_patterns: Vec<ParsedAliasPattern>,
    pub scope_field_idx: Option<usize>,
    pattern_buckets: AliasPatternBuckets,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct RuleBodyCandidateIndex {
    specific_by_hash: rustc_hash::FxHashMap<u64, Vec<usize>>,
    non_specific: Vec<usize>,
    cardinalities: Vec<KeyCardinality>,
    cardinality_by_hash: rustc_hash::FxHashMap<u64, Vec<u32>>,
    has_leaf_value: bool,
    has_value_clause: bool,
}

/// Bounds for one distinct specific key of a rule body, merged over every rule
/// that spells the key (ASCII case-insensitively). `rule_index` is the first
/// such rule, which names the key.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyCardinality {
    pub rule_index: usize,
    pub min: i32,
    pub max: i32,
    pub strict_min: bool,
    pub severity: Option<Severity>,
}

#[derive(Debug, Clone, Default)]
struct RuleBodyCandidateIndexCache {
    indexes:
        rustc_hash::FxHashMap<(usize, usize), (RuleBody, std::sync::Arc<RuleBodyCandidateIndex>)>,
    /// Each ruleset body that nests a `SubtypeRule`, flattened once, keyed by
    /// the original body's identity (#1669).
    flattened: rustc_hash::FxHashMap<(usize, usize), (RuleBody, RuleBody)>,
    /// Each ruleset body with a `SubtypeRule` at any depth, keyed the same way.
    with_subtypes: rustc_hash::FxHashMap<(usize, usize), RuleBody>,
}

impl PartialEq for RuleBodyCandidateIndexCache {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl RuleBodyCandidateIndex {
    pub fn from_rules(body: &[NewRule]) -> Self {
        let mut index = Self::default();
        for (rule_index, (rule_type, opts)) in body.iter().enumerate() {
            match rule_type {
                RuleType::LeafValueRule { .. } => index.has_leaf_value = true,
                RuleType::ValueClauseRule { .. } => index.has_value_clause = true,
                _ => {}
            }
            let Some(key) = specific_rule_key(rule_type) else {
                index.non_specific.push(rule_index);
                continue;
            };
            let hash = rule_body_key_hash(key);
            index
                .specific_by_hash
                .entry(hash)
                .or_default()
                .push(rule_index);
            if let Some(i) = index.find_cardinality(body, hash, key) {
                let card = &mut index.cardinalities[i];
                card.min = card.min.min(opts.min);
                card.max = card.max.max(opts.max);
                card.strict_min = card.strict_min && opts.strict_min;
            } else {
                index
                    .cardinality_by_hash
                    .entry(hash)
                    .or_default()
                    .push(index.cardinalities.len() as u32);
                index.cardinalities.push(KeyCardinality {
                    rule_index,
                    min: opts.min,
                    max: opts.max,
                    strict_min: opts.strict_min,
                    severity: opts.severity.clone(),
                });
            }
        }
        index
    }

    fn find_cardinality(&self, body: &[NewRule], hash: u64, key: &str) -> Option<usize> {
        self.cardinality_by_hash
            .get(&hash)?
            .iter()
            .map(|&i| i as usize)
            .find(|&i| {
                body.get(self.cardinalities[i].rule_index)
                    .and_then(|(rule_type, _)| specific_rule_key(rule_type))
                    .is_some_and(|name| name.eq_ignore_ascii_case(key))
            })
    }

    /// Distinct specific keys of `body`, in first-appearance order.
    pub fn cardinalities(&self) -> &[KeyCardinality] {
        &self.cardinalities
    }

    /// The position in `cardinalities` of `key`, which must be the body this index was built from.
    pub fn cardinality_index(&self, body: &[NewRule], key: &str) -> Option<usize> {
        self.find_cardinality(body, rule_body_key_hash(key), key)
    }

    pub fn has_leaf_value(&self) -> bool {
        self.has_leaf_value
    }

    pub fn has_value_clause(&self) -> bool {
        self.has_value_clause
    }

    pub fn specific_indices_for_key(&self, key: &str) -> &[usize] {
        self.specific_by_hash
            .get(&rule_body_key_hash(key))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn non_specific_indices(&self) -> &[usize] {
        &self.non_specific
    }
}

fn specific_rule_key(rule_type: &RuleType) -> Option<&str> {
    match rule_type {
        RuleType::LeafRule {
            left: NewField::SpecificField(key),
            ..
        }
        | RuleType::NodeRule {
            left: NewField::SpecificField(key),
            ..
        } => Some(key.as_str()),
        _ => None,
    }
}

fn rule_body_key_hash(key: &str) -> u64 {
    use std::hash::Hasher;
    let mut hasher = rustc_hash::FxHasher::default();
    hasher.write_usize(key.len());
    for byte in key.bytes() {
        hasher.write_u8(byte.to_ascii_lowercase());
    }
    hasher.finish()
}

impl AliasCategoryIndex {
    /// Whether an `alias[category:scalar]` takes every key.
    pub fn takes_any_key(&self) -> bool {
        self.parsed_patterns
            .iter()
            .any(|pattern| pattern.kind == PatternKind::Any)
    }

    /// The patterns whose prefix can match `key`, in declaration order.
    pub fn patterns_for_key<'a>(&'a self, key: &str) -> AliasPatternCandidates<'a> {
        self.pattern_buckets
            .patterns_for_key(&self.parsed_patterns, key)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
struct AliasPatternBuckets {
    unprefixed: Vec<usize>,
    by_first_byte: rustc_hash::FxHashMap<u8, Vec<usize>>,
}

impl AliasPatternBuckets {
    fn for_patterns(patterns: &[ParsedAliasPattern]) -> Self {
        let mut buckets = Self::default();
        for (idx, pattern) in patterns.iter().enumerate() {
            match pattern.prefix.as_bytes().first() {
                Some(first) => buckets.by_first_byte.entry(*first).or_default().push(idx),
                None => buckets.unprefixed.push(idx),
            }
        }
        buckets
    }

    fn patterns_for_key<'a>(
        &'a self,
        patterns: &'a [ParsedAliasPattern],
        key: &str,
    ) -> AliasPatternCandidates<'a> {
        let keyed = key
            .as_bytes()
            .first()
            .and_then(|first| self.by_first_byte.get(first))
            .map(Vec::as_slice)
            .unwrap_or_default();
        AliasPatternCandidates {
            patterns,
            unprefixed: &self.unprefixed,
            keyed,
            unprefixed_pos: 0,
            keyed_pos: 0,
        }
    }
}

pub struct AliasPatternCandidates<'a> {
    patterns: &'a [ParsedAliasPattern],
    unprefixed: &'a [usize],
    keyed: &'a [usize],
    unprefixed_pos: usize,
    keyed_pos: usize,
}

impl<'a> Iterator for AliasPatternCandidates<'a> {
    type Item = &'a ParsedAliasPattern;

    fn next(&mut self) -> Option<Self::Item> {
        let unprefixed_idx = self.unprefixed.get(self.unprefixed_pos).copied();
        let keyed_idx = self.keyed.get(self.keyed_pos).copied();
        let idx = match (unprefixed_idx, keyed_idx) {
            (Some(a), Some(b)) if a < b => {
                self.unprefixed_pos += 1;
                a
            }
            (Some(_), Some(b)) => {
                self.keyed_pos += 1;
                b
            }
            (Some(a), None) => {
                self.unprefixed_pos += 1;
                a
            }
            (None, Some(b)) => {
                self.keyed_pos += 1;
                b
            }
            (None, None) => return None,
        };
        self.patterns.get(idx)
    }
}

fn normalize_path_lower(p: &str) -> String {
    if p.contains('\\') {
        p.replace('\\', "/").trim_matches('/').to_ascii_lowercase()
    } else {
        p.trim_matches('/').to_ascii_lowercase()
    }
}

fn normalize_path_options(opts: &mut PathOptions) {
    opts.paths_lower = opts.paths.iter().map(|p| normalize_path_lower(p)).collect();
    opts.path_file_lower = opts.path_file.as_deref().map(|s| s.to_ascii_lowercase());
    opts.path_ext_lower = opts.path_extension.as_deref().map(|s| {
        let s = s.to_ascii_lowercase();
        s.strip_prefix('.').map(|t| t.to_string()).unwrap_or(s)
    });
}

#[doc(hidden)]
pub fn build_subtype_rule_key_groups(rules: &[NewRule]) -> Vec<SubtypeRuleKeyGroup> {
    let mut groups = Vec::<SubtypeRuleKeyGroup>::new();
    let mut group_by_key = rustc_hash::FxHashMap::<String, usize>::default();
    for (rule_index, (rule, _)) in rules.iter().enumerate() {
        let (key, is_leaf) = match rule {
            RuleType::LeafRule {
                left: NewField::SpecificField(key),
                ..
            } => (Some(key.as_str()), true),
            RuleType::NodeRule {
                left: NewField::SpecificField(key),
                ..
            } => (Some(key.as_str()), false),
            _ => (None, false),
        };
        let Some(key) = key else { continue };
        let group_index = if let Some(&group_index) = group_by_key.get(key) {
            group_index
        } else {
            let group_index = groups.len();
            groups.push(SubtypeRuleKeyGroup {
                key: key.to_string(),
                leaf_rule_indices: Vec::new(),
                node_rule_indices: Vec::new(),
                node_rule_groups: Vec::new(),
            });
            group_by_key.insert(key.to_string(), group_index);
            group_index
        };
        let group = &mut groups[group_index];
        if is_leaf {
            group.leaf_rule_indices.push(rule_index);
        } else {
            group.node_rule_indices.push(rule_index);
        }
    }

    for group in &mut groups {
        for &rule_index in &group.node_rule_indices {
            let nested = match &rules[rule_index].0 {
                RuleType::NodeRule { rules: inner, .. } => build_subtype_rule_key_groups(inner),
                _ => Vec::new(),
            };
            group.node_rule_groups.push(nested);
        }
    }
    groups
}

impl Default for RuleSet {
    fn default() -> Self {
        Self::new()
    }
}

/// The alias categories whose keys fill a value set wherever they stand.
const VALUE_SET_CATEGORIES: [&str; 3] = ["effect", "trigger", "gui"];

impl RuleSet {
    /// Invalid groups are config errors, not an alternative spelling of `scope[any]`.
    pub fn scope_group_members(&self, name: &str) -> Option<&[String]> {
        if self.invalid_scope_group_members.contains_key(name) {
            return None;
        }
        self.scope_groups
            .get(name)
            .filter(|members| !members.is_empty())
            .map(Vec::as_slice)
    }

    /// The lowercase names a rule can use for a scope. `None` without any declaration, since a
    /// partial config cannot prove a name is invalid.
    pub(crate) fn known_scopes(&self) -> Option<rustc_hash::FxHashSet<String>> {
        if self.scope_inputs.is_empty() {
            return None;
        }
        let mut known: rustc_hash::FxHashSet<_> = self
            .scope_inputs
            .iter()
            .flat_map(|s| std::iter::once(&s.name).chain(&s.aliases))
            .map(|s| s.to_ascii_lowercase())
            .collect();
        // ScopeRegistry::id_of recognizes these even without a declaration.
        known.extend(ANY_SCOPE_NAMES.map(str::to_owned));
        known.insert("invalid".to_owned());
        Some(known)
    }

    /// Cross-file group validity is computed once after all scope names and aliases are known.
    fn index_scope_groups(&mut self) {
        self.invalid_scope_group_members.clear();
        if self.scope_groups.is_empty() {
            return;
        }
        let Some(known) = self.known_scopes() else {
            return;
        };
        for (group, members) in &self.scope_groups {
            if let Some(bad) = members
                .iter()
                .find(|s| !known.contains(&s.trim().to_ascii_lowercase()))
            {
                self.invalid_scope_group_members
                    .insert(group.clone(), bad.clone());
            }
        }
    }

    pub fn expected_scopes<'a>(&'a self, field: &'a NewField) -> Option<&'a [String]> {
        match field {
            NewField::ScopeField(scopes) => Some(scopes),
            NewField::ScopeGroupField(name) => self.scope_group_members(name),
            _ => None,
        }
    }

    pub fn new() -> Self {
        Self {
            types: Vec::new(),
            aliases: Vec::new(),
            single_aliases: Vec::new(),
            enums: Vec::new(),
            complex_enums: Vec::new(),
            root_rules: Vec::new(),
            values: rustc_hash::FxHashMap::default(),
            modifiers: Vec::new(),
            modifier_categories: rustc_hash::FxHashMap::default(),
            scope_links: rustc_hash::FxHashSet::default(),
            scope_inputs: Vec::new(),
            scope_groups: rustc_hash::FxHashMap::default(),
            invalid_scope_group_members: rustc_hash::FxHashMap::default(),
            link_inputs: Vec::new(),
            folders: Vec::new(),
            localisation_commands: rustc_hash::FxHashSet::default(),
            alias_exact: rustc_hash::FxHashMap::default(),
            alias_categories: rustc_hash::FxHashMap::default(),
            type_by_name: rustc_hash::FxHashMap::default(),
            enum_by_name: rustc_hash::FxHashMap::default(),
            type_rules_idx: rustc_hash::FxHashMap::default(),
            root_type_rules_idx: rustc_hash::FxHashMap::default(),
            type_reference_rules: rustc_hash::FxHashMap::default(),
            type_list_keys: rustc_hash::FxHashSet::default(),
            type_list_definitions: Vec::new(),
            name_prefixes: Vec::new(),
            value_set_effects: rustc_hash::FxHashMap::default(),
            value_set_effect_fields: rustc_hash::FxHashMap::default(),
            type_value_set_fields: rustc_hash::FxHashMap::default(),
            value_set_effect_blocks: rustc_hash::FxHashMap::default(),
            effects_with_effects: rustc_hash::FxHashSet::default(),
            scope_value_sets: Vec::new(),
            enum_values_lower: Vec::new(),
            enum_has_at: Vec::new(),
            value_sets: rustc_hash::FxHashMap::default(),
            rule_body_candidate_indexes: RuleBodyCandidateIndexCache::default(),
            builtin_variable_bases: rustc_hash::FxHashSet::default(),
            builtin_variable_prefixes: Vec::new(),
            pretriggers: rustc_hash::FxHashMap::default(),
            subtype_rule_key_groups: Vec::new(),
            supplies_scripted_effect_params: false,
            required_instances: Vec::new(),
            def_positions: Vec::new(),
            name_uses: NameUses::default(),
        }
    }

    pub fn reindex(&mut self) {
        self.index_scope_groups();
        let mut normalized_enums = Vec::with_capacity(self.enums.len());
        let mut enum_by_name = rustc_hash::FxHashMap::default();
        let mut enum_values_lower = Vec::with_capacity(self.enums.len());
        for EnumDefinition {
            key,
            description,
            values,
        } in self.enums.drain(..)
        {
            let idx = if let Some(&idx) = enum_by_name.get(&key) {
                idx
            } else {
                let idx = normalized_enums.len();
                enum_by_name.insert(key.clone(), idx);
                normalized_enums.push(EnumDefinition {
                    key,
                    description,
                    values: Vec::new(),
                });
                enum_values_lower.push(rustc_hash::FxHashSet::default());
                idx
            };
            for value in values {
                if enum_values_lower[idx].insert(value.to_ascii_lowercase()) {
                    normalized_enums[idx].values.push(value);
                }
            }
        }
        self.enums = normalized_enums;
        self.enum_by_name = enum_by_name;
        self.enum_values_lower = enum_values_lower;

        self.alias_exact.clear();
        self.alias_categories.clear();
        self.pretriggers.clear();
        (self.value_set_effects, self.value_set_effect_fields) =
            self.value_set_effect_definitions();
        for (i, (name, _)) in self.aliases.iter().enumerate() {
            if let Some((cat, key)) = name.split_once(':') {
                if let Some(scope) = cat.strip_suffix("_pre_trigger") {
                    self.pretriggers
                        .entry(scope.to_ascii_lowercase())
                        .or_default()
                        .insert(key.to_ascii_lowercase());
                }
                self.alias_exact
                    .entry(cat.to_string())
                    .or_default()
                    .entry(key.to_string())
                    .or_default()
                    .push(i);
                let lower_cat = cat.to_ascii_lowercase();
                let lower_key = key.to_ascii_lowercase();
                if lower_cat != cat || lower_key != key {
                    self.alias_exact
                        .entry(lower_cat)
                        .or_default()
                        .entry(lower_key)
                        .or_default()
                        .push(i);
                }
            }
            if let Some((cat, rest)) = name.split_once(':') {
                let entry = self.alias_categories.entry(cat.to_string()).or_default();
                if rest == "scope_field" {
                    entry.scope_field_idx = Some(i);
                } else if let Some(parsed) = ParsedAliasPattern::parse(rest, i) {
                    entry.parsed_patterns.push(parsed);
                } else {
                    entry.plain_alias_indices.push(i);
                }
            }
        }
        for category in self.alias_categories.values_mut() {
            category.pattern_buckets = AliasPatternBuckets::for_patterns(&category.parsed_patterns);
        }
        for td in &mut self.types {
            normalize_path_options(&mut td.path_options);
        }
        for ce in &mut self.complex_enums {
            normalize_path_options(&mut ce.path_options);
        }
        self.type_by_name.clear();
        for (i, td) in self.types.iter().enumerate() {
            self.type_by_name.entry(td.name.clone()).or_insert(i);
        }
        self.enum_has_at = self
            .enums
            .iter()
            .map(|e| e.values.iter().any(|v| v.starts_with('@')))
            .collect();
        self.value_sets = self
            .values
            .iter()
            .map(|(k, vs)| {
                (
                    k.clone(),
                    vs.iter().map(|v| v.to_ascii_lowercase()).collect(),
                )
            })
            .collect();
        self.builtin_variable_bases.clear();
        self.builtin_variable_prefixes.clear();
        for member in self.values.get("variable").into_iter().flatten() {
            let (start, is_prefix) = builtin_variable_start(member);
            let start = start.to_ascii_lowercase();
            if is_prefix {
                self.builtin_variable_prefixes.push(start);
            } else {
                self.builtin_variable_bases.insert(start);
            }
        }
        self.type_rules_idx.clear();
        self.root_type_rules_idx.clear();
        self.type_reference_rules.clear();
        for (i, root_rule) in self.root_rules.iter().enumerate() {
            if let RootRule::TypeRule(name, _) = root_rule {
                self.type_rules_idx.entry(name.clone()).or_insert(i);
                self.root_type_rules_idx
                    .entry(name.clone())
                    .or_default()
                    .push(i);
            }
        }
        self.type_value_set_fields = self.type_value_set_field_definitions();
        self.value_set_effect_blocks = self.value_set_effect_block_definitions();
        self.effects_with_effects = self.effects_with_effects_definitions();
        self.scope_value_sets = self.scope_value_set_definitions();
        let reference_roots = self
            .root_rules
            .iter()
            .map(|root| match root {
                RootRule::TypeRule(name, rule) => (Some(name.as_str()), rule),
                RootRule::AliasRule(_, rule) | RootRule::SingleAliasRule(_, rule) => (None, rule),
            })
            .chain(
                self.aliases
                    .iter()
                    .chain(&self.single_aliases)
                    .map(|(_, rule)| (None, rule)),
            );
        // `alias[effect:add_ideas] = <idea>` makes `add_ideas` a reference with no
        // block around it, so the key comes from the alias name.
        for (name, (rule_type, _)) in &self.aliases {
            if let RuleType::LeafRule {
                right: NewField::TypeField(TypeType::Simple(ref_type)),
                ..
            } = rule_type
                && let Some((_, key)) = name.split_once(':')
            {
                self.type_reference_rules
                    .entry(key.to_ascii_lowercase())
                    .or_default()
                    .push(TypeReferenceRule {
                        ref_type: ref_type.clone(),
                        root_type: None,
                    });
            }
        }
        let mut nested = Vec::new();
        for (root_type, (rule_type, _)) in reference_roots {
            let RuleType::NodeRule { rules, .. } = rule_type else {
                continue;
            };
            for (inner, _) in rules.iter() {
                if let RuleType::LeafRule {
                    left: NewField::SpecificField(key),
                    right: NewField::TypeField(TypeType::Simple(ref_type)),
                } = inner
                {
                    self.type_reference_rules
                        .entry(key.to_ascii_lowercase())
                        .or_default()
                        .push(TypeReferenceRule {
                            ref_type: ref_type.clone(),
                            root_type: root_type.map(str::to_string),
                        });
                } else {
                    nested_type_references(inner, &mut nested);
                }
            }
        }
        // A reference inside a block, such as `path = { leads_to_tech = <technology> }`,
        // counts only where the rules put it, so it carries no root type.
        for (key, ref_type) in nested {
            let entries = self
                .type_reference_rules
                .entry(key.to_ascii_lowercase())
                .or_default();
            if !entries.iter().any(|entry| entry.ref_type == *ref_type) {
                entries.push(TypeReferenceRule {
                    ref_type: ref_type.clone(),
                    root_type: None,
                });
            }
        }
        self.type_list_keys = self.type_list_key_definitions();
        self.type_list_definitions = (0..self.types.len())
            .filter(|&idx| {
                let roots = self.root_type_rules_idx.get(&self.types[idx].name);
                roots.into_iter().flatten().any(|&root| {
                    matches!(
                        &self.root_rules[root],
                        RootRule::TypeRule(_, (RuleType::NodeRule { rules, .. }, _))
                            if body_lists_type_names(rules)
                    )
                })
            })
            .collect();
        self.name_prefixes = self.name_prefix_definitions();
        self.subtype_rule_key_groups = self
            .types
            .iter()
            .map(|type_def| {
                type_def
                    .subtypes
                    .iter()
                    .map(|subtype| {
                        if subtype.type_key_filter.is_empty() && subtype.type_key_field.is_none() {
                            build_subtype_rule_key_groups(&subtype.rules)
                        } else {
                            Vec::new()
                        }
                    })
                    .collect()
            })
            .collect();
        self.rule_body_candidate_indexes = build_rule_body_candidate_indexes(self);
        self.required_instances = self.required_instance_definitions();
        self.supplies_scripted_effect_params = self.uses_undefined_enum(SCRIPTED_EFFECT_PARAMS);
    }

    /// Whether the engine fills `scripted_effect_params` from the workspace:
    /// some rule uses the enum and the config defines no enum of that name.
    pub fn supplies_scripted_effect_params(&self) -> bool {
        self.supplies_scripted_effect_params
    }

    /// Every `## required_instances` and `## required_any_instance` entry in the rules, with the
    /// key of the field or list it is on, or `None` for a subtype, which names them from the
    /// definition's own key.
    pub fn required_instances(&self) -> &[(Option<String>, RequiredInstance)] {
        self.assert_reindexed();
        &self.required_instances
    }

    fn required_instance_definitions(&self) -> Vec<(Option<String>, RequiredInstance)> {
        let mut out = Vec::new();
        for subtype in self.types.iter().flat_map(|td| &td.subtypes) {
            for required in &subtype.required_instances {
                out.push((None, required.clone()));
            }
        }
        for root in &self.root_rules {
            let (RootRule::AliasRule(_, rule)
            | RootRule::SingleAliasRule(_, rule)
            | RootRule::TypeRule(_, rule)) = root;
            collect_required_instances(rule, None, &mut out);
        }
        for (name, rule) in self.aliases.iter().chain(&self.single_aliases) {
            let key = name.split_once(':').map(|(_, key)| key);
            collect_required_instances(rule, key, &mut out);
        }
        out
    }

    fn uses_undefined_enum(&self, name: &str) -> bool {
        let root_rules = self.root_rules.iter().map(|root| match root {
            RootRule::AliasRule(_, rule)
            | RootRule::SingleAliasRule(_, rule)
            | RootRule::TypeRule(_, rule) => rule,
        });
        !self.enum_by_name.contains_key(name)
            && !self.complex_enums.iter().any(|def| def.name == name)
            && self
                .aliases
                .iter()
                .chain(&self.single_aliases)
                .map(|(_, rule)| rule)
                .chain(root_rules)
                .any(|(rule_type, _)| rule_uses_enum(rule_type, name))
    }

    #[doc(hidden)]
    pub fn subtype_rule_key_groups_for(
        &self,
        type_def: &TypeDefinition,
        subtype_index: usize,
    ) -> Option<&[SubtypeRuleKeyGroup]> {
        let same_type = |index: usize| {
            self.types
                .get(index)
                .is_some_and(|candidate| std::ptr::eq(candidate, type_def))
        };
        let type_index = self
            .type_by_name
            .get(&type_def.name)
            .copied()
            .filter(|&index| same_type(index))
            .or_else(|| {
                self.types
                    .iter()
                    .position(|candidate| std::ptr::eq(candidate, type_def))
            })?;
        self.subtype_rule_key_groups
            .get(type_index)?
            .get(subtype_index)
            .map(Vec::as_slice)
    }

    pub fn type_reference_rules_for_key(&self, key: &str) -> Option<&[TypeReferenceRule]> {
        let rules = if key.bytes().any(|b| b.is_ascii_uppercase()) {
            self.type_reference_rules.get(&key.to_ascii_lowercase())
        } else {
            self.type_reference_rules.get(key)
        }?;
        Some(rules.as_slice())
    }

    pub fn enum_values_contains_ci(&self, idx: usize, value: &str) -> bool {
        match self.enum_values_lower.get(idx) {
            Some(set) => {
                if value.bytes().any(|b| b.is_ascii_uppercase()) {
                    set.contains(&value.to_ascii_lowercase() as &str)
                } else {
                    set.contains(value)
                }
            }
            None => self.enums[idx]
                .values
                .iter()
                .any(|v| v.eq_ignore_ascii_case(value)),
        }
    }

    pub fn enum_has_at_constant(&self, idx: usize) -> bool {
        match self.enum_has_at.get(idx) {
            Some(&b) => b,
            None => self.enums[idx].values.iter().any(|v| v.starts_with('@')),
        }
    }

    pub fn value_set_lookup(&self, name: &str, value: &str) -> Option<bool> {
        if let Some(set) = self.value_sets.get(name)
            && !set.is_empty()
        {
            return Some(if value.bytes().any(|b| b.is_ascii_uppercase()) {
                set.contains(&value.to_ascii_lowercase() as &str)
            } else {
                set.contains(value)
            });
        }
        match self.values.get(name) {
            Some(vs) if !vs.is_empty() => Some(vs.iter().any(|v| v.eq_ignore_ascii_case(value))),
            _ => None,
        }
    }

    pub fn is_builtin_variable_base(&self, base: &str) -> bool {
        if self.builtin_variable_bases.is_empty() {
            return self.values.get("variable").is_some_and(|members| {
                members.iter().any(|member| {
                    let (start, is_prefix) = builtin_variable_start(member);
                    (is_prefix || base.len() == start.len())
                        && base
                            .get(..start.len())
                            .is_some_and(|b| b.eq_ignore_ascii_case(start))
                })
            });
        }
        let known = |base: &str| {
            self.builtin_variable_bases.contains(base)
                || self
                    .builtin_variable_prefixes
                    .iter()
                    .any(|prefix| base.starts_with(prefix.as_str()))
        };
        if !base.bytes().any(|b| b.is_ascii_uppercase()) {
            return known(base);
        }
        thread_local! {
            static LOWER_BUF: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
        }
        LOWER_BUF.with(|buf| {
            let mut buf = buf.borrow_mut();
            buf.clear();
            buf.extend(base.chars().map(|c| c.to_ascii_lowercase()));
            known(&buf)
        })
    }

    /// What the game takes behind the `@` of its variable `name`, such as `<resource>` for
    /// `resource_produced`. Empty when the name is not one of the game's.
    pub fn variable_targets(&self, name: &str) -> Vec<NewField> {
        let mut targets = Vec::new();
        for member in self.values.get("variable").into_iter().flatten() {
            let Some((_, target)) = member
                .split_once('@')
                .filter(|(base, _)| base.eq_ignore_ascii_case(name))
            else {
                continue;
            };
            let target = field_from_string(target);
            if let NewField::ValueField(ValueType::Enum(name)) = &target
                && let Some(&idx) = self.enum_by_name.get(name)
            {
                // `production_speed_<building>_factor` stands for a name per building.
                let values = self.enums[idx].values.iter();
                let patterns = values.filter(|value| value.contains('<'));
                targets.extend(patterns.map(|pattern| field_from_string(pattern)));
            }
            // `modifier@enum[idea_slot]_cost_factor` is a pattern and no name.
            let is_pattern =
                matches!(&target, NewField::SpecificField(name) if name.contains(['[', '<']));
            if !is_pattern {
                targets.push(target);
            }
        }
        targets
    }

    fn assert_reindexed(&self) {
        debug_assert!(
            self.type_by_name.iter().all(|(name, &idx)| {
                self.types
                    .get(idx)
                    .is_some_and(|td| td.name.as_str() == name.as_str())
            }) && self
                .types
                .iter()
                .enumerate()
                .all(|(i, td)| { self.type_by_name.get(&td.name).is_some_and(|&idx| idx <= i) })
                && self.enums.len() == self.enum_by_name.len()
                && (self.aliases.is_empty() || !self.alias_exact.is_empty())
                && self.enums.len() == self.enum_values_lower.len()
                && self.enums.len() == self.enum_has_at.len()
                && self.values.len() == self.value_sets.len(),
            "RuleSet used without reindex: derived indexes are stale"
        );
    }

    pub fn alias_exact(
        &self,
    ) -> &rustc_hash::FxHashMap<String, rustc_hash::FxHashMap<String, Vec<usize>>> {
        self.assert_reindexed();
        &self.alias_exact
    }

    pub fn alias_categories(&self) -> &rustc_hash::FxHashMap<String, AliasCategoryIndex> {
        self.assert_reindexed();
        &self.alias_categories
    }

    pub fn rule_body_candidate_index(
        &self,
        body: &[NewRule],
    ) -> Option<&std::sync::Arc<RuleBodyCandidateIndex>> {
        self.rule_body_candidate_indexes
            .indexes
            .get(&(body.as_ptr() as usize, body.len()))
            .map(|(_, index)| index)
    }

    /// `body` with its nested `SubtypeRule`s flattened, when `body` is a
    /// ruleset body that has any. The flattened body has its own candidate
    /// index when it is wide enough. Bodies built during validation miss.
    pub fn flattened_subtype_body(&self, body: &[NewRule]) -> Option<&RuleBody> {
        self.rule_body_candidate_indexes
            .flattened
            .get(&(body.as_ptr() as usize, body.len()))
            .map(|(_, flat)| flat)
    }

    /// Whether `body` is a ruleset body with a `SubtypeRule` in it or in one of its blocks.
    /// Bodies built during validation miss.
    pub fn has_subtype_rules(&self, body: &[NewRule]) -> bool {
        self.rule_body_candidate_indexes
            .with_subtypes
            .contains_key(&(body.as_ptr() as usize, body.len()))
    }

    pub fn type_by_name(&self) -> &rustc_hash::FxHashMap<String, usize> {
        self.assert_reindexed();
        &self.type_by_name
    }

    /// The instance `value` names when it is written with the type's whole
    /// `name_prefix`: `GFX_idea_army` names the `idea_picture` `army`. Any other
    /// value, or a type without a prefix, names itself.
    pub fn unprefixed_name<'v>(&self, type_name: &str, value: &'v str) -> &'v str {
        self.type_by_name
            .get(type_name)
            .and_then(|&idx| self.types.get(idx)?.name_prefix.as_deref())
            .and_then(|prefix| {
                let head = value.get(..prefix.len())?;
                let rest = &value[prefix.len()..];
                (head.eq_ignore_ascii_case(prefix) && !rest.is_empty()).then_some(rest)
            })
            .unwrap_or(value)
    }

    pub fn enum_by_name(&self) -> &rustc_hash::FxHashMap<String, usize> {
        self.assert_reindexed();
        &self.enum_by_name
    }

    pub fn type_rules_idx(&self) -> &rustc_hash::FxHashMap<String, usize> {
        self.assert_reindexed();
        &self.type_rules_idx
    }

    /// Root type-rule indices grouped by type name. This derived lookup lets
    /// per-file collectors select applicable roots without rebuilding a map
    /// from `root_rules` for every indexed file.
    pub fn root_type_rules_idx(&self) -> &rustc_hash::FxHashMap<String, Vec<usize>> {
        self.assert_reindexed();
        &self.root_type_rules_idx
    }

    pub fn type_reference_rules(&self) -> &rustc_hash::FxHashMap<String, Vec<TypeReferenceRule>> {
        self.assert_reindexed();
        &self.type_reference_rules
    }

    /// Whether a block under `key` holds type names as plain entries, as keys, or under keys
    /// the rules leave open, as `traits = { brave }`, `set_technology = { radio = 1 }` and
    /// `modules = { slot_1 = gun }` do.
    pub fn lists_type_names(&self, key: &str) -> bool {
        if key.bytes().any(|b| b.is_ascii_uppercase()) {
            self.type_list_keys.contains(&*key.to_ascii_lowercase())
        } else {
            self.type_list_keys.contains(key)
        }
    }

    /// The types whose definitions hold type names in the same way, right below their own key:
    /// `my_tech = { infantry = { ... } }`.
    pub fn types_that_list_names(&self) -> impl Iterator<Item = &TypeDefinition> {
        self.type_list_definitions
            .iter()
            .map(|&idx| &self.types[idx])
    }

    fn type_list_key_definitions(&self) -> rustc_hash::FxHashSet<String> {
        fn read(key: Option<&str>, rule: &RuleType, out: &mut rustc_hash::FxHashSet<String>) {
            let (key, rules) = match rule {
                RuleType::NodeRule {
                    left: NewField::SpecificField(own),
                    rules,
                } => (key.or(Some(own)), rules),
                RuleType::NodeRule { rules, .. } => (key, rules),
                RuleType::ValueClauseRule { rules } | RuleType::SubtypeRule { rules, .. } => {
                    (None, rules)
                }
                RuleType::LeafRule { .. } | RuleType::LeafValueRule { .. } => return,
            };
            if let Some(key) = key
                && body_lists_type_names(rules)
            {
                out.insert(key.to_ascii_lowercase());
            }
            for (inner, _) in rules.iter() {
                read(None, inner, out);
            }
        }
        let mut out = rustc_hash::FxHashSet::default();
        for root in &self.root_rules {
            let (RootRule::TypeRule(_, rule)
            | RootRule::AliasRule(_, rule)
            | RootRule::SingleAliasRule(_, rule)) = root;
            read(None, &rule.0, &mut out);
        }
        // `alias[effect:add_ideas] = { <idea> }` has its key in the alias name.
        for (name, (rule, _)) in &self.aliases {
            read(name.split_once(':').map(|(_, key)| key), rule, &mut out);
        }
        for (_, (rule, _)) in &self.single_aliases {
            read(None, rule, &mut out);
        }
        out
    }

    /// The name that `text` has behind a [`NamePrefix`]: `my_project` in `sp:my_project`, and
    /// `communism` in `ROOT.party_popularity@communism`.
    pub fn prefixed_name<'r, 't>(&'r self, text: &'t str) -> Option<PrefixedName<'r, 't>> {
        if !text.contains([':', '@']) {
            return None;
        }
        let links = text.match_indices(['.', ':']).map(|(at, _)| at + 1);
        std::iter::once(0).chain(links).find_map(|at| {
            let prefix = self.name_prefixes.iter().find(|prefix| {
                text[at..]
                    .get(..prefix.text.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(&prefix.text))
            })?;
            let start = at + prefix.text.len();
            let name = text[start..].split(['.', '?', '^', '|']).next()?;
            (!name.is_empty()).then_some(PrefixedName {
                prefix,
                name,
                start,
            })
        })
    }

    pub fn name_prefixes(&self) -> &[NamePrefix] {
        self.assert_reindexed();
        &self.name_prefixes
    }

    fn name_prefix_definitions(&self) -> Vec<NamePrefix> {
        let of_links = self.link_inputs.iter().flat_map(|link| {
            let types = link
                .data_source
                .iter()
                .filter_map(|source| source.strip_prefix('<')?.strip_suffix('>'));
            let prefix = link.prefix.as_deref().filter(|prefix| !prefix.is_empty());
            types.filter_map(move |kind| Some((prefix?.to_string(), Some(kind.to_string()))))
        });
        let variables = self.values.get("variable").into_iter().flatten();
        let of_variables = variables.filter_map(|member| {
            let pattern = ParsedAliasPattern::parse(member, 0)
                .filter(|pattern| pattern.prefix.ends_with([':', '@']))?;
            let has_names_in_it = || {
                self.enum_by_name
                    .get(&pattern.placeholder_name)
                    .is_some_and(|&idx| self.enums[idx].values.iter().any(|v| v.contains('<')))
            };
            match pattern.kind {
                PatternKind::Type => Some((pattern.prefix, Some(pattern.placeholder_name))),
                PatternKind::Enum if has_names_in_it() => Some((pattern.prefix, None)),
                _ => None,
            }
        });
        let mut out: Vec<NamePrefix> = Vec::new();
        for (text, kind) in of_links.chain(of_variables) {
            let known = out.iter().position(|prefix| prefix.text == text);
            let known = known.unwrap_or_else(|| {
                out.push(NamePrefix {
                    text,
                    types: Vec::new(),
                    takes_keys: false,
                });
                out.len() - 1
            });
            let prefix = &mut out[known];
            prefix.takes_keys |= kind.is_none();
            let new = kind.filter(|kind| !prefix.types.contains(kind));
            prefix.types.extend(new);
        }
        out
    }

    /// Derive the value-set collection rules from aliases. This can be used before
    /// reindexing, when the cached lookup maps are not yet available.
    pub fn value_set_effect_definitions(&self) -> (ValueSetEffects, ValueSetEffectFields) {
        fn first_value_set_ns(rule: &RuleType) -> Option<&str> {
            fn of_field(f: &NewField) -> Option<&str> {
                match f {
                    NewField::VariableSetField(ns) => Some(ns.as_str()),
                    _ => None,
                }
            }
            match rule {
                RuleType::LeafRule { left, right } => of_field(left).or_else(|| of_field(right)),
                RuleType::LeafValueRule { right } => of_field(right),
                RuleType::NodeRule { left, rules } => of_field(left)
                    .or_else(|| rules.iter().find_map(|(rt, _)| first_value_set_ns(rt))),
                RuleType::ValueClauseRule { rules } | RuleType::SubtypeRule { rules, .. } => {
                    rules.iter().find_map(|(rt, _)| first_value_set_ns(rt))
                }
            }
        }
        fn collect_binding_fields(
            rule: &RuleType,
            enums: &[EnumDefinition],
            out: &mut Vec<(String, String)>,
        ) {
            match rule {
                RuleType::LeafRule {
                    left: NewField::SpecificField(key),
                    right: NewField::VariableSetField(ns),
                } => out.push((key.to_ascii_lowercase(), ns.clone())),
                // EU4 `export_to_variable` takes `which` or `variable_name`.
                RuleType::LeafRule {
                    left: NewField::ValueField(ValueType::Enum(name)),
                    right: NewField::VariableSetField(ns),
                } => out.extend(
                    enums
                        .iter()
                        .filter(|definition| definition.key == *name)
                        .flat_map(|definition| &definition.values)
                        .map(|key| (key.to_ascii_lowercase(), ns.clone())),
                ),
                RuleType::NodeRule { left, rules } => {
                    if let NewField::SpecificField(key) = left {
                        for (rt, _) in rules.iter() {
                            if let RuleType::LeafValueRule {
                                right: NewField::VariableSetField(ns),
                            } = rt
                            {
                                out.push((key.to_ascii_lowercase(), ns.clone()));
                            }
                        }
                    }
                    for (rt, _) in rules.iter() {
                        collect_binding_fields(rt, enums, out);
                    }
                }
                RuleType::ValueClauseRule { rules } | RuleType::SubtypeRule { rules, .. } => {
                    for (rt, _) in rules.iter() {
                        collect_binding_fields(rt, enums, out);
                    }
                }
                _ => {}
            }
        }
        let mut effects = rustc_hash::FxHashMap::default();
        let mut fields: rustc_hash::FxHashMap<String, Vec<(String, String)>> =
            rustc_hash::FxHashMap::default();
        for (name, (rule, _)) in &self.aliases {
            if let Some((category, key)) = name.split_once(':')
                && VALUE_SET_CATEGORIES.contains(&category)
            {
                if let Some(ns) = first_value_set_ns(rule) {
                    let effect =
                        effects
                            .entry(key.to_ascii_lowercase())
                            .or_insert_with(|| ValueSetEffect {
                                set: ns.to_string(),
                                text_set: None,
                            });
                    if matches!(rule, RuleType::LeafRule { .. }) {
                        effect.text_set.get_or_insert_with(|| ns.to_string());
                    }
                }
                let mut bindings = Vec::new();
                collect_binding_fields(rule, &self.enums, &mut bindings);
                if !bindings.is_empty() {
                    fields
                        .entry(key.to_ascii_lowercase())
                        .or_default()
                        .extend(bindings);
                }
            }
        }
        (effects, fields)
    }

    /// `key = value_set[ns]` fields in a type's body, its subtype blocks and the blocks
    /// nested in them, such as `slot = value_set[idea_slot]` in HOI4's `idea_category` or
    /// `advisor = { idea_token = value_set[advisor_token] }` in its `character`.
    /// Keyed by index into `types`.
    pub fn type_value_set_fields(&self) -> &rustc_hash::FxHashMap<usize, ValueSetBlock> {
        self.assert_reindexed();
        &self.type_value_set_fields
    }

    fn type_value_set_field_definitions(&self) -> rustc_hash::FxHashMap<usize, ValueSetBlock> {
        self.type_value_set_blocks()
            .into_iter()
            .filter_map(|(name, block)| Some((*self.type_by_name.get(&name)?, block)))
            .collect()
    }

    fn type_value_set_blocks(&self) -> rustc_hash::FxHashMap<String, ValueSetBlock> {
        let mut by_type = rustc_hash::FxHashMap::<String, ValueSetBlock>::default();
        for root in &self.root_rules {
            if let RootRule::TypeRule(name, (RuleType::NodeRule { rules, .. }, _)) = root {
                by_type.entry(name.clone()).or_default().read(rules, true);
            }
        }
        by_type.retain(|_, block| !block.is_empty());
        by_type
    }

    /// The blocks that collection reads for types, effects and triggers, by their name.
    /// Like [`Self::value_set_effect_definitions`], this works before reindexing.
    pub fn value_set_block_definitions(&self) -> Vec<(String, ValueSetBlock)> {
        self.type_value_set_blocks()
            .into_iter()
            .chain(self.value_set_effect_block_definitions())
            .collect()
    }

    /// The same for effects and triggers, keyed by lowercase name. Kept only where a nested
    /// block declares a name, such as `advisor` in HOI4's `add_advisor_role`, or the keys are
    /// names, as in `add_to_array = { my_array = 1 }`. `value_set_effect_fields` covers the
    /// direct fields.
    pub fn value_set_effect_blocks(&self) -> &rustc_hash::FxHashMap<String, ValueSetBlock> {
        self.assert_reindexed();
        &self.value_set_effect_blocks
    }

    fn value_set_effect_block_definitions(&self) -> rustc_hash::FxHashMap<String, ValueSetBlock> {
        let mut by_key = rustc_hash::FxHashMap::<String, ValueSetBlock>::default();
        for (name, (rule, _)) in &self.aliases {
            if let Some((category, key)) = name.split_once(':')
                && VALUE_SET_CATEGORIES.contains(&category)
                && let RuleType::NodeRule { rules, .. } = rule
            {
                by_key
                    .entry(key.to_ascii_lowercase())
                    .or_default()
                    .read(rules, false);
            }
        }
        by_key.retain(|_, block| {
            !block.blocks.is_empty() || block.keys.is_some() || !block.items.is_empty()
        });
        by_key
    }

    /// Whether the effect `key` (lowercase) takes a block of other effects, as HOI4's
    /// `for_each_loop` does.
    pub fn effect_holds_effects(&self, key: &str) -> bool {
        self.assert_reindexed();
        self.effects_with_effects.contains(key)
    }

    /// The value sets whose members are scopes themselves, from links like
    /// `data_source = value[event_target]`. Each is listed once.
    pub fn scope_value_sets(&self) -> &[String] {
        self.assert_reindexed();
        &self.scope_value_sets
    }

    fn scope_value_set_definitions(&self) -> Vec<String> {
        let mut sets: Vec<String> = self
            .link_inputs
            .iter()
            .filter(|link| link.from_data)
            .flat_map(|link| &link.data_source)
            .filter_map(|source| source.strip_prefix("value[")?.strip_suffix(']'))
            .map(|set| set.trim().to_string())
            .collect();
        sets.sort_unstable();
        sets.dedup();
        sets
    }

    fn effects_with_effects_definitions(&self) -> rustc_hash::FxHashSet<String> {
        fn takes_effects(rules: &[NewRule]) -> bool {
            rules.iter().any(|(rule, _)| match rule {
                RuleType::LeafRule { left, .. } => {
                    matches!(left, NewField::AliasField(category) if category == "effect")
                }
                RuleType::NodeRule { rules, .. } | RuleType::SubtypeRule { rules, .. } => {
                    takes_effects(rules)
                }
                _ => false,
            })
        }
        self.aliases
            .iter()
            .filter_map(|(name, (rule, _))| {
                let key = name.strip_prefix("effect:")?;
                matches!(rule, RuleType::NodeRule { rules, .. } if takes_effects(rules))
                    .then(|| key.to_ascii_lowercase())
            })
            .collect()
    }

    pub fn value_set_effects(&self) -> &ValueSetEffects {
        self.assert_reindexed();
        &self.value_set_effects
    }

    pub fn value_set_effect_fields(&self) -> &rustc_hash::FxHashMap<String, Vec<(String, String)>> {
        self.assert_reindexed();
        &self.value_set_effect_fields
    }

    pub fn enum_values_lower(&self) -> &[rustc_hash::FxHashSet<String>] {
        self.assert_reindexed();
        &self.enum_values_lower
    }

    pub fn enum_has_at(&self) -> &[bool] {
        self.assert_reindexed();
        &self.enum_has_at
    }

    pub fn value_sets(&self) -> &rustc_hash::FxHashMap<String, rustc_hash::FxHashSet<String>> {
        self.assert_reindexed();
        &self.value_sets
    }

    pub fn builtin_variable_bases(&self) -> &rustc_hash::FxHashSet<String> {
        self.assert_reindexed();
        &self.builtin_variable_bases
    }

    pub fn pretriggers(&self) -> &rustc_hash::FxHashMap<String, rustc_hash::FxHashSet<String>> {
        self.assert_reindexed();
        &self.pretriggers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_keys_that_take_type_names() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let ruleset = crate::rules_converter::ast_to_ruleset(
            &cwtools_parser::parser::parse_string(
                r#"
                leader = {
                    Traits = {
                        ## cardinality = 0..inf
                        <trait>
                    }
                    slots = { subtype[any] = { inner = { subtype[deep] = { <module.engine> } } } }
                    parts = { enum[slot] = <module> }
                    random_events = { int = 0 int = <event> }
                    colors = { int }
                    fields = { trait = <trait> }
                    wings = { int = { <plane> = { amount = int } } }
                    places = { int = { size = int } }
                }
                alias[effect:add_ideas] = <idea>
                alias[effect:add_ideas] = { <idea> }
                alias[effect:remove_idea] = <idea>
                alias[effect:set_technology] = { <tech> = int }
                single_alias[named] = { modules = { <module> } }
                "#,
                &table,
            ),
            &table,
        );
        for (key, expected) in [
            ("traits", true),
            ("TRAITS", true),
            ("inner", true),
            ("parts", true),
            ("random_events", true),
            ("add_ideas", true),
            ("modules", true),
            ("set_technology", true),
            ("wings", true),
            ("places", false),
            ("slots", false),
            ("colors", false),
            ("fields", false),
            ("remove_idea", false),
        ] {
            assert_eq!(ruleset.lists_type_names(key), expected, "{key}");
        }
    }

    #[test]
    fn a_name_behind_a_prefix_is_found_with_its_types() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let ruleset = crate::rules_converter::ast_to_ruleset(
            &cwtools_parser::parser::parse_string(
                r#"
                links = {
                    owner = { output_scope = country }
                    sp = { from_data = yes prefix = sp: data_source = <project> }
                    token = { from_data = yes prefix = token: data_source = <idea> data_source = <project> }
                    flag = { from_data = yes prefix = flag: data_source = value[flag] }
                    state = { from_data = yes data_source = <state> }
                }
                enums = {
                    enum[modifier] = { stability_factor production_speed_<building>_factor }
                    enum[slot] = { economy }
                }
                values = {
                    value[variable] = {
                        popularity@<ideology>
                        popularity@ruling_party
                        opinion@enum[slot]
                        modifier@enum[modifier]
                        modifier@enum[slot]_cost_factor
                        modifier@<modifier_definition>
                        constant:<constant>
                        constant:<constant>.enum[slot]
                        sabotaged_<resource>
                    }
                }
                "#,
                &table,
            ),
            &table,
        );
        for (text, name, start, types, takes_keys) in [
            ("sp:laser", "laser", 3, "project", false),
            ("SP:laser", "laser", 3, "project", false),
            ("token:a", "a", 6, "idea project", false),
            ("ROOT.sp:laser.size", "laser", 8, "project", false),
            ("popularity@left", "left", 11, "ideology", false),
            ("GER.Popularity@left?0", "left", 15, "ideology", false),
            ("var:popularity@left^1", "left", 15, "ideology", false),
            ("état.popularity@left", "left", 17, "ideology", false),
            ("modifier@a", "a", 9, "modifier_definition", true),
            ("constant:xp.economy", "xp", 9, "constant", false),
        ] {
            let found = ruleset.prefixed_name(text).expect(text);
            assert_eq!((found.name, found.start), (name, start), "{text}");
            assert_eq!(found.prefix.types.join(" "), types, "{text}");
            assert_eq!(found.prefix.takes_keys, takes_keys, "{text}");
        }
        for text in [
            "sp:",
            "sp",
            "laser",
            "flag:a",
            "état:x",
            "owner",
            "popularity",
            "popularity@",
            "my_popularity@left",
            "opinion@economy",
            "sabotaged_oil",
            "a.b:c",
        ] {
            assert_eq!(ruleset.prefixed_name(text), None, "{text}");
        }
    }

    #[test]
    fn alias_category_index_separates_plain_keys_without_reordering_overloads() {
        let mut ruleset = RuleSet::new();
        for name in [
            "effect:first",
            "effect:<focus>",
            "effect:scope_field",
            "effect:second",
            "effect:first",
            "parameter:scalar",
        ] {
            ruleset.aliases.push((
                name.to_string(),
                (
                    RuleType::LeafRule {
                        left: NewField::SpecificField(name.to_string()),
                        right: NewField::ScalarField,
                    },
                    Options::default(),
                ),
            ));
        }
        ruleset.reindex();

        let category = &ruleset.alias_categories()["effect"];
        assert_eq!(category.plain_alias_indices, [0, 3, 4]);
        assert_eq!(category.parsed_patterns.len(), 1);
        assert_eq!(category.parsed_patterns[0].alias_idx, 1);
        assert_eq!(category.scope_field_idx, Some(2));
        assert!(!category.takes_any_key());

        let any_key = &ruleset.alias_categories()["parameter"];
        assert!(any_key.plain_alias_indices.is_empty());
        assert!(any_key.takes_any_key());
    }

    #[test]
    fn builtin_variable_base_matches_across_suffixes() {
        let mut ruleset = RuleSet::new();
        ruleset.values.insert(
            "variable".to_string(),
            vec![
                "party_popularity@<ideology>".to_string(),
                "Faction_Leader".to_string(),
            ],
        );
        ruleset.reindex();

        assert!(ruleset.is_builtin_variable_base("party_popularity"));
        assert!(ruleset.is_builtin_variable_base("faction_leader"));
        assert!(ruleset.is_builtin_variable_base("FACTION_LEADER"));
        assert!(!ruleset.is_builtin_variable_base("party_popularity@social_democrat"));
        assert!(!ruleset.is_builtin_variable_base("unrelated_var"));
    }

    #[test]
    fn variable_targets_leave_out_patterns() {
        let mut ruleset = RuleSet::new();
        let members = [
            "modifier@enum[modifier]",
            "modifier@enum[idea_slot]_cost_factor",
            "modifier@fixed",
            "resource_produced@<resource>",
        ];
        ruleset
            .values
            .insert("variable".to_string(), members.map(String::from).to_vec());
        ruleset.reindex();

        assert_eq!(
            ruleset.variable_targets("Modifier"),
            [
                NewField::ValueField(ValueType::Enum("modifier".to_string())),
                NewField::SpecificField("fixed".to_string()),
            ]
        );
    }

    #[test]
    fn builtin_variable_families_match_by_their_fixed_start() {
        let mut ruleset = RuleSet::new();
        ruleset.values.insert(
            "variable".to_string(),
            [
                "sabotaged_<resource>",
                "ambition_area_enum[country_tags]",
                "preparing_for_war_with_scope[country]",
                "province_controllers^enum[provinces]",
            ]
            .map(String::from)
            .to_vec(),
        );

        for reindexed in [false, true] {
            if reindexed {
                ruleset.reindex();
            }
            for name in [
                "sabotaged_oil",
                "SABOTAGED_OIL",
                "ambition_area_GER",
                "preparing_for_war_with_ROOT",
                "province_controllers",
            ] {
                assert!(ruleset.is_builtin_variable_base(name), "{name}");
            }
            for name in ["sabotage_oil", "ambition_are", "province_controllers_x"] {
                assert!(!ruleset.is_builtin_variable_base(name), "{name}");
            }
        }
    }

    #[test]
    fn builtin_variable_base_fallback_without_reindex() {
        let mut ruleset = RuleSet::new();
        ruleset.values.insert(
            "variable".to_string(),
            vec!["party_popularity@<ideology>".to_string()],
        );
        assert!(ruleset.is_builtin_variable_base("party_popularity"));
        assert!(!ruleset.is_builtin_variable_base("unrelated_var"));
    }

    #[test]
    fn value_set_lookup_matches_members_regardless_of_ascii_case() {
        let mut ruleset = RuleSet::new();
        ruleset.values.insert(
            "idea_slot".to_string(),
            vec![
                "political_power".to_string(),
                "UPPER_SLOT".to_string(),
                "Mixed_Case".to_string(),
                "étape".to_string(),
            ],
        );
        ruleset.values.insert("empty_set".to_string(), Vec::new());
        ruleset.reindex();

        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "political_power"),
            Some(true)
        );
        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "POLITICAL_POWER"),
            Some(true)
        );
        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "upper_slot"),
            Some(true)
        );
        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "UPPER_SLOT"),
            Some(true)
        );
        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "mixed_case"),
            Some(true)
        );
        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "Mixed_Case"),
            Some(true)
        );
        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "MIXED_case"),
            Some(true)
        );
        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "stability_cost"),
            Some(false)
        );
        assert_eq!(ruleset.value_set_lookup("idea_slot", "ÉTAPE"), Some(false));
        assert_eq!(
            ruleset.value_set_lookup("unknown_slot", "political_power"),
            None
        );
        assert_eq!(
            ruleset.value_set_lookup("empty_set", "political_power"),
            None
        );

        let expected = vec![
            "political_power".to_string(),
            "UPPER_SLOT".to_string(),
            "Mixed_Case".to_string(),
            "étape".to_string(),
        ];
        assert_eq!(ruleset.values.get("idea_slot"), Some(&expected));
    }

    #[test]
    fn value_set_lookup_fallback_without_reindex_is_case_insensitive() {
        let mut ruleset = RuleSet::new();
        ruleset
            .values
            .insert("idea_slot".to_string(), vec!["Political_Power".to_string()]);
        ruleset.values.insert("empty_set".to_string(), Vec::new());

        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "political_power"),
            Some(true)
        );
        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "Political_Power"),
            Some(true)
        );
        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "POLITICAL_POWER"),
            Some(true)
        );
        assert_eq!(
            ruleset.value_set_lookup("idea_slot", "unrelated"),
            Some(false)
        );
        assert_eq!(
            ruleset.value_set_lookup("empty_set", "political_power"),
            None
        );
        assert_eq!(
            ruleset.value_set_lookup("unknown_set", "political_power"),
            None
        );
    }

    #[test]
    #[should_panic(expected = "RuleSet used without reindex")]
    fn assert_reindexed_rejects_partially_built_alias_indexes() {
        let mut ruleset = RuleSet::new();
        ruleset.aliases.push((
            "effect:test".to_string(),
            (
                RuleType::LeafValueRule {
                    right: NewField::ScalarField,
                },
                Options::default(),
            ),
        ));
        let _ = ruleset.alias_exact();
    }

    #[test]
    fn reindex_precomputes_subtype_key_groups_recursively() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let parsed = cwtools_parser::parser::parse_string(
            r#"
                types = { type[thing] = { path = "common/thing" subtype[match] = { marker = yes nested = { enabled = yes } } } }
            "#,
            &table,
        );
        let ruleset = crate::rules_converter::ast_to_ruleset(&parsed, &table);
        let type_def = &ruleset.types[0];
        let groups = ruleset
            .subtype_rule_key_groups_for(type_def, 0)
            .expect("reindexed subtype rules have key groups");
        assert_eq!(
            groups
                .iter()
                .map(|group| group.key.as_str())
                .collect::<Vec<_>>(),
            ["marker", "nested"]
        );
        assert_eq!(groups[1].node_rule_groups[0][0].key, "enabled");

        let cloned_ruleset = ruleset.clone();
        let cloned_type = &cloned_ruleset.types[0];
        assert_eq!(
            cloned_ruleset.subtype_rule_key_groups_for(cloned_type, 0),
            Some(groups)
        );
    }

    #[test]
    fn reindex_caches_wide_rule_bodies_nested_under_subtypes() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let fields = (0..=RULE_BODY_INDEX_MIN_RULES)
            .map(|i| format!("field_{i} = yes"))
            .collect::<Vec<_>>()
            .join("\n");
        let source = format!(
            "types = {{ type[thing] = {{ path = \"common/thing\" subtype[match] = {{ nested = {{ {fields} }} }} }} }}"
        );
        let parsed = cwtools_parser::parser::parse_string(&source, &table);
        let ruleset = crate::rules_converter::ast_to_ruleset(&parsed, &table);
        let nested_body = match &ruleset.types[0].subtypes[0].rules[0].0 {
            RuleType::NodeRule { rules, .. } => rules,
            other => panic!("expected nested node rule, found {other:?}"),
        };
        assert_eq!(nested_body.len(), RULE_BODY_INDEX_MIN_RULES + 1);
        assert!(ruleset.rule_body_candidate_index(nested_body).is_some());
    }

    #[test]
    fn subtype_rules_are_found_at_any_depth() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let parsed = cwtools_parser::parser::parse_string(
            r#"
            types = {
                type[plain] = { path = "common/plain" }
                type[direct] = { path = "common/direct" subtype[small] = { small = yes } }
                type[nested] = { path = "common/nested" subtype[small] = { small = yes } }
                type[shared] = { path = "common/shared" subtype[small] = { small = yes } }
            }
            single_alias[entry] = { scalar = { subtype[!small] = { b = int } } }
            plain = { list = { scalar = { a = int } } }
            direct = { a = int subtype[small] = { b = int } }
            nested = { a = int list = single_alias_right[entry] }
            shared = { list = single_alias_right[entry] }
        "#,
            &table,
        );
        let mut ruleset = crate::rules_converter::ast_to_ruleset(&parsed, &table);
        crate::post_process::post_process(&mut ruleset);
        ruleset.reindex();
        let found = |name: &str| match &ruleset.root_rules[ruleset.type_rules_idx()[name]] {
            RootRule::TypeRule(_, (RuleType::NodeRule { rules, .. }, _)) => {
                ruleset.has_subtype_rules(rules)
            }
            other => panic!("expected the rules of a type, found {other:?}"),
        };
        assert!(!found("plain"));
        assert!(["direct", "nested", "shared"].into_iter().all(found));
    }

    #[test]
    fn reference_rules_include_aliases_that_are_a_bare_type() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let parsed = cwtools_parser::parser::parse_string(
            r#"
            types = { type[idea] = { path = "common/ideas" } }
            alias[effect:add_ideas] = <idea>
            alias[effect:add_ideas] = { <idea> }
            alias[effect:add_ideas] = value[variable]
            alias[effect:log] = scalar
        "#,
            &table,
        );
        let rules = crate::rules_converter::ast_to_ruleset(&parsed, &table);
        assert_eq!(
            rules.type_reference_rules_for_key("add_ideas"),
            Some(
                [TypeReferenceRule {
                    ref_type: "idea".to_string(),
                    root_type: None
                }]
                .as_slice()
            )
        );
        assert_eq!(rules.type_reference_rules_for_key("log"), None);
    }

    #[test]
    fn reference_rules_include_references_inside_blocks() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let parsed = cwtools_parser::parser::parse_string(
            r#"
            types = {
                type[technology] = { path = "common/technologies" }
                type[event] = { path = "events" }
            }
            technology = {
                parent = <technology>
                path = { leads_to_tech = <technology> }
                subtype[special] = { folder = { name = <technology> } }
            }
            alias[effect:war] = { outcome = { on_win = <event> parent = <technology> } }
        "#,
            &table,
        );
        let rules = crate::rules_converter::ast_to_ruleset(&parsed, &table);
        let contextual = |ref_type: &str| {
            Some(
                [TypeReferenceRule {
                    ref_type: ref_type.to_string(),
                    root_type: None,
                }]
                .to_vec(),
            )
        };
        let lookup = |key| rules.type_reference_rules_for_key(key).map(<[_]>::to_vec);
        assert_eq!(lookup("leads_to_tech"), contextual("technology"));
        assert_eq!(lookup("name"), contextual("technology"));
        assert_eq!(lookup("on_win"), contextual("event"));
        // Already a reference at the top of the type, so nothing is added for it.
        assert_eq!(
            lookup("parent"),
            Some(vec![TypeReferenceRule {
                ref_type: "technology".to_string(),
                root_type: Some("technology".to_string()),
            }])
        );
    }

    #[test]
    fn reference_rules_include_parsed_aliases_and_single_aliases() {
        let table = cwtools_string_table::string_table::StringTable::new();
        let parsed = cwtools_parser::parser::parse_string(
            r#"
            types = { type[event] = { path = "events" } }
            event = { parent = <event> }
            alias[effect:country_event] = { id = <event.country> }
            single_alias[planet_event] = { ID = <event.planet> }
        "#,
            &table,
        );
        let rules = crate::rules_converter::ast_to_ruleset(&parsed, &table);
        assert_eq!(
            rules.type_reference_rules_for_key("id"),
            Some(
                [
                    TypeReferenceRule {
                        ref_type: "event.country".to_string(),
                        root_type: None
                    },
                    TypeReferenceRule {
                        ref_type: "event.planet".to_string(),
                        root_type: None
                    },
                ]
                .as_slice()
            )
        );
        assert_eq!(
            rules.type_reference_rules_for_key("PARENT"),
            Some(
                [TypeReferenceRule {
                    ref_type: "event".to_string(),
                    root_type: Some("event".to_string())
                },]
                .as_slice()
            )
        );
    }

    #[test]
    fn base_name_strips_only_the_subtype_qualifier() {
        let simple = |n: &str| TypeType::Simple(n.to_string()).base_name().to_string();
        assert_eq!(simple("equipment"), "equipment");
        assert_eq!(simple("equipment.naval_equip"), "equipment");
        assert_eq!(simple("a.b.c"), "a");

        let complex = |n: &str| {
            TypeType::Complex {
                prefix: "GFX_".to_string(),
                name: n.to_string(),
                suffix: "_icon".to_string(),
            }
            .base_name()
            .to_string()
        };
        assert_eq!(complex("thing"), "thing");
        assert_eq!(complex("thing.fancy"), "thing");
    }
}

impl From<&Severity> for cwtools_error_codes::ErrorSeverity {
    fn from(sev: &Severity) -> Self {
        match sev {
            Severity::Error => Self::Error,
            Severity::Warning => Self::Warning,
            Severity::Information => Self::Information,
            Severity::Hint => Self::Hint,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeDefinition {
    pub name: String,
    pub name_field: Option<String>,
    pub path_options: PathOptions,
    pub subtypes: Vec<SubTypeDefinition>,
    pub type_key_filter: Option<(Vec<String>, bool)>,
    pub skip_root_key: Vec<SkipRootKey>,
    pub starts_with: Option<String>,
    pub type_per_file: bool,
    pub key_prefix: Option<String>,
    /// `name_prefix = GFX_idea_`: only names that begin with it are instances,
    /// and they are named without it, for values the game completes with a
    /// prefix (an idea's `picture = x` is the sprite `GFX_idea_x`).
    pub name_prefix: Option<String>,
    pub warning_only: bool,
    pub unique: bool,
    pub should_be_referenced: bool,
    pub localisation: Vec<TypeLocalisation>,
    pub graph_related_types: Vec<String>,
    pub modifiers: Vec<TypeModifier>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PathOptions {
    pub paths: Vec<String>,
    pub path_strict: bool,
    pub path_file: Option<String>,
    pub path_extension: Option<String>,
    pub paths_lower: Vec<String>,
    pub path_file_lower: Option<String>,
    pub path_ext_lower: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SubTypeDefinition {
    pub name: String,
    pub display_name: Option<String>,
    pub abbreviation: Option<String>,
    pub rules: Vec<NewRule>,
    pub type_key_field: Option<String>,
    pub starts_with: Option<String>,
    pub push_scope: Option<String>,
    pub localisation: Vec<TypeLocalisation>,
    pub only_if_not: Vec<String>,
    pub modifiers: Vec<TypeModifier>,
    pub type_key_filter: Vec<String>,
    /// Instances each definition of this subtype needs, named from its own key.
    pub required_instances: Vec<RequiredInstance>,
    pub severity: Option<Severity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    Equals,
    NotEquals,
}

impl MatchKind {
    pub fn from_equals(is_equals: bool) -> Self {
        if is_equals {
            MatchKind::Equals
        } else {
            MatchKind::NotEquals
        }
    }

    pub fn is_equals(self) -> bool {
        matches!(self, MatchKind::Equals)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SkipRootKey {
    SpecificKey(String),
    AnyKey,
    MultipleKeys(Vec<String>, MatchKind),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeLocalisation {
    pub name: String,
    pub prefix: String,
    pub suffix: String,
    pub required: bool,
    pub optional: bool,
    pub explicit_field: Option<String>,
    pub replace_scopes: Option<ReplaceScopes>,
    pub primary: bool,
}

impl TypeLocalisation {
    pub fn is_required_name_derived(&self) -> bool {
        self.required && !self.optional && self.explicit_field.is_none()
    }

    pub fn required_explicit_field(&self) -> Option<&str> {
        if !self.required || self.optional {
            return None;
        }
        self.explicit_field.as_deref()
    }

    pub fn derived_key(&self, name: &str) -> String {
        format!("{}{}{}", self.prefix, name, self.suffix)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeModifier {
    pub prefix: String,
    pub suffix: String,
    pub is_template: bool,
    pub category: String, // ModifierCategory simplified
    pub documentation: Option<String>,
    pub explicit: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReplaceScopes {
    pub root: Option<String>,
    pub this: Option<String>,
    pub froms: Vec<String>,
    pub prevs: Vec<String>,
}

pub type NewRule = (RuleType, Options);

pub type RuleBody = std::sync::Arc<[NewRule]>;

impl RuleType {
    /// Whether this is a `<type>` under a key the rules leave open, such as
    /// `enum[slot] = <module>` or `int = <event>`.
    pub fn is_open_key_type_reference(&self) -> bool {
        matches!(
            self,
            RuleType::LeafRule {
                left,
                right: NewField::TypeField(TypeType::Simple(_)),
            } if left.is_open_key()
        )
    }

    /// The type whose names this takes as keys, as in `<technology> = int`.
    pub fn key_type(&self) -> Option<&str> {
        match self {
            RuleType::LeafRule {
                left: NewField::TypeField(TypeType::Simple(name)),
                ..
            }
            | RuleType::NodeRule {
                left: NewField::TypeField(TypeType::Simple(name)),
                ..
            } => Some(name),
            _ => None,
        }
    }

    /// Whether this is a block under an open key that lists type names, as
    /// `<state> = { <equipment> = { ... } }` is.
    pub fn is_open_key_type_list(&self) -> bool {
        matches!(
            self,
            RuleType::NodeRule { left, rules } if left.is_open_key() && body_lists_type_names(rules)
        )
    }
}

impl NewField {
    fn is_open_key(&self) -> bool {
        !matches!(self, NewField::SpecificField(_) | NewField::AliasField(_))
    }
}

/// Whether a block with these rules has type names anywhere but in a field of its own, such as
/// `trait = <trait>`.
pub fn body_lists_type_names(rules: &[NewRule]) -> bool {
    rules.iter().any(|(rule, _)| match rule {
        RuleType::LeafValueRule {
            right: NewField::TypeField(TypeType::Simple(_)),
        } => true,
        RuleType::SubtypeRule { rules, .. } => body_lists_type_names(rules),
        _ => {
            rule.key_type().is_some()
                || rule.is_open_key_type_reference()
                || rule.is_open_key_type_list()
        }
    })
}

/// The `key = <type>` rules anywhere inside `rule`'s blocks, its subtypes
/// included, as `(key, type)`.
pub fn nested_type_references<'a>(rule: &'a RuleType, out: &mut Vec<(&'a str, &'a String)>) {
    match rule {
        RuleType::LeafRule {
            left: NewField::SpecificField(key),
            right: NewField::TypeField(TypeType::Simple(ref_type)),
        } => out.push((key.as_str(), ref_type)),
        RuleType::NodeRule { rules, .. }
        | RuleType::ValueClauseRule { rules }
        | RuleType::SubtypeRule { rules, .. } => {
            for (inner, _) in rules.iter() {
                nested_type_references(inner, out);
            }
        }
        RuleType::LeafRule { .. } | RuleType::LeafValueRule { .. } => {}
    }
}

/// Bodies at or below this size are cheaper to scan than to index. Reindexing
/// still walks them so any wide nested Arc body receives a reusable index.
pub const RULE_BODY_INDEX_MIN_RULES: usize = 8;

/// Replace each `SubtypeRule` in `rules` with its own rules, recursively.
pub fn flatten_nested_subtype_rules(rules: &[NewRule]) -> Vec<NewRule> {
    let mut out: Vec<NewRule> = Vec::with_capacity(rules.len());
    for (rt, opts) in rules {
        if let RuleType::SubtypeRule {
            rules: st_rules, ..
        } = rt
        {
            out.extend(flatten_nested_subtype_rules(st_rules));
        } else {
            out.push((rt.clone(), opts.clone()));
        }
    }
    out
}

fn build_rule_body_candidate_indexes(ruleset: &RuleSet) -> RuleBodyCandidateIndexCache {
    fn identity(body: &RuleBody) -> (usize, usize) {
        (
            std::sync::Arc::as_ptr(body) as *const NewRule as usize,
            body.len(),
        )
    }

    fn index_body(body: &RuleBody, cache: &mut RuleBodyCandidateIndexCache) {
        if body.len() > RULE_BODY_INDEX_MIN_RULES {
            cache.indexes.insert(
                identity(body),
                (
                    std::sync::Arc::clone(body),
                    std::sync::Arc::new(RuleBodyCandidateIndex::from_rules(body)),
                ),
            );
        }
    }

    /// Whether `body` has a `SubtypeRule` at any depth.
    fn add_body(
        body: &RuleBody,
        cache: &mut RuleBodyCandidateIndexCache,
        visited: &mut rustc_hash::FxHashSet<(usize, usize)>,
    ) -> bool {
        if !visited.insert(identity(body)) {
            return cache.with_subtypes.contains_key(&identity(body));
        }
        index_body(body, cache);
        let mut with_subtypes = body
            .iter()
            .any(|(rule, _)| matches!(rule, RuleType::SubtypeRule { .. }));
        if with_subtypes {
            let flat: RuleBody = flatten_nested_subtype_rules(body).into();
            index_body(&flat, cache);
            cache
                .flattened
                .insert(identity(body), (std::sync::Arc::clone(body), flat));
        }
        for (rule_type, _) in body.iter() {
            with_subtypes |= add_rule(rule_type, cache, visited);
        }
        if with_subtypes {
            cache
                .with_subtypes
                .insert(identity(body), std::sync::Arc::clone(body));
        }
        with_subtypes
    }

    fn add_rule(
        rule_type: &RuleType,
        cache: &mut RuleBodyCandidateIndexCache,
        visited: &mut rustc_hash::FxHashSet<(usize, usize)>,
    ) -> bool {
        match rule_type {
            RuleType::NodeRule { rules, .. }
            | RuleType::ValueClauseRule { rules }
            | RuleType::SubtypeRule { rules, .. } => add_body(rules, cache, visited),
            RuleType::LeafRule { .. } | RuleType::LeafValueRule { .. } => false,
        }
    }

    let mut indexes = RuleBodyCandidateIndexCache::default();
    let mut visited = rustc_hash::FxHashSet::default();
    for (_, (rule_type, _)) in ruleset.aliases.iter().chain(&ruleset.single_aliases) {
        add_rule(rule_type, &mut indexes, &mut visited);
    }
    for type_def in &ruleset.types {
        for subtype in &type_def.subtypes {
            for (rule_type, _) in &subtype.rules {
                add_rule(rule_type, &mut indexes, &mut visited);
            }
        }
    }
    for root_rule in &ruleset.root_rules {
        match root_rule {
            RootRule::AliasRule(_, (rule_type, _))
            | RootRule::SingleAliasRule(_, (rule_type, _))
            | RootRule::TypeRule(_, (rule_type, _)) => {
                add_rule(rule_type, &mut indexes, &mut visited);
            }
        }
    }
    indexes
}

/// `key` is the script key where the rule's own left side does not name it: that of an alias, or
/// of the list a value is in.
fn collect_required_instances(
    (rule_type, opts): &NewRule,
    key: Option<&str>,
    out: &mut Vec<(Option<String>, RequiredInstance)>,
) {
    let key = key.or(match rule_type {
        RuleType::LeafRule {
            left: NewField::SpecificField(key),
            ..
        }
        | RuleType::NodeRule {
            left: NewField::SpecificField(key),
            ..
        } => Some(key),
        _ => None,
    });
    match rule_type {
        RuleType::LeafRule { .. } | RuleType::LeafValueRule { .. } => {
            if let Some(key) = key {
                for required in &opts.required_instances {
                    let entry = (Some(key.to_string()), required.clone());
                    if !out.contains(&entry) {
                        out.push(entry);
                    }
                }
            }
        }
        RuleType::NodeRule { rules, .. }
        | RuleType::ValueClauseRule { rules }
        | RuleType::SubtypeRule { rules, .. } => {
            for rule in rules.iter() {
                let is_list_value = matches!(rule.0, RuleType::LeafValueRule { .. });
                collect_required_instances(rule, key.filter(|_| is_list_value), out);
            }
        }
    }
}

/// The fixed start of a built-in variable, and whether the game adds more to it: `opinion` for
/// `opinion@enum[country_tags]`, but `sabotaged_` for `sabotaged_<resource>`.
fn builtin_variable_start(member: &str) -> (&str, bool) {
    let name = member.split(['@', '^']).next().unwrap_or(member);
    let pattern = ["<", "enum[", "scope["]
        .into_iter()
        .filter_map(|open| name.find(open))
        .min();
    (&name[..pattern.unwrap_or(name.len())], pattern.is_some())
}

fn rule_uses_enum(rule_type: &RuleType, name: &str) -> bool {
    let is_enum = |field: &NewField| matches!(field, NewField::ValueField(ValueType::Enum(used)) if used == name);
    let body_uses_enum =
        |rules: &RuleBody| rules.iter().any(|(inner, _)| rule_uses_enum(inner, name));
    match rule_type {
        RuleType::LeafRule { left, right } => is_enum(left) || is_enum(right),
        RuleType::LeafValueRule { right } => is_enum(right),
        RuleType::NodeRule { left, rules } => is_enum(left) || body_uses_enum(rules),
        RuleType::ValueClauseRule { rules } | RuleType::SubtypeRule { rules, .. } => {
            body_uses_enum(rules)
        }
    }
}

#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq)]
pub enum RuleType {
    NodeRule {
        left: NewField,
        rules: RuleBody,
    },
    LeafRule {
        left: NewField,
        right: NewField,
    },
    LeafValueRule {
        right: NewField,
    },
    ValueClauseRule {
        rules: RuleBody,
    },
    SubtypeRule {
        name: String,
        positive: bool,
        rules: RuleBody,
    },
}

#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq)]
pub enum NewField {
    ValueField(ValueType),
    SpecificField(String),
    ScalarField,
    TypeField(TypeType),
    ScopeField(Vec<String>),
    ScopeGroupField(String),
    LocalisationField {
        synced: bool,
        is_inline: bool,
    },
    FilepathField {
        prefix: Option<String>,
        extension: Option<String>,
    },
    IconField(String),
    AliasValueKeysField(String),
    AliasField(String),
    SingleAliasField(String),
    VariableSetField(String),
    VariableGetField(String),
    VariableField {
        is_int: bool,
        is_32bit: bool,
        min: f64,
        max: f64,
    },
    ValueScopeMarkerField {
        is_int: bool,
        min: f64,
        max: f64,
    },
    ValueScopeField {
        is_int: bool,
        min: f64,
        max: f64,
    },
    MarkerField(Marker),
    IgnoreMarkerField,
    IgnoreField(Box<NewField>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ValueType {
    Enum(String),
    Float { min: f64, max: f64 },
    Bool,
    Int { min: i32, max: i32 },
    Percent,
    Date,
    DateTime,
    StlNameFormat(String),
    MathExpr,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeType {
    Simple(String),
    Complex {
        prefix: String,
        name: String,
        suffix: String,
    },
}

impl TypeType {
    pub fn base_name(&self) -> &str {
        let name = match self {
            TypeType::Simple(n) => n.as_str(),
            TypeType::Complex { name, .. } => name.as_str(),
        };
        name.split_once('.').map_or(name, |(base, _)| base)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Marker {
    ClauseSingleAlias,
    ColourField,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReferenceDetail {
    Outgoing(String),
    Incoming(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    pub min: i32,
    pub max: i32,
    pub strict_min: bool,
    /// Set when the rule has a `## cardinality` of its own.
    pub explicit_cardinality: bool,
    pub leafvalue: bool,
    /// Set only when a value field in the CWT schema is explicitly quoted.
    pub value_required_quotes: bool,
    pub description: Option<String>,
    pub push_scope: Option<String>,
    pub replace_scopes: Option<Box<ReplaceScopes>>,
    pub severity: Option<Severity>,
    pub required_scopes: Vec<String>,
    pub comparison: bool,
    pub reference_details: Option<Box<ReferenceDetail>>,
    pub error_if_only_match: Option<String>,
    pub default_bool: Option<bool>,
    pub required_instances: Vec<RequiredInstance>,
    /// The game fills in the `[NAME]`s in this block before it runs it.
    pub meta_text: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            min: 0,
            max: 1000,
            strict_min: true,
            explicit_cardinality: false,
            leafvalue: false,
            value_required_quotes: false,
            description: None,
            push_scope: None,
            replace_scopes: None,
            severity: None,
            required_scopes: Vec::new(),
            comparison: false,
            reference_details: None,
            error_if_only_match: None,
            default_bool: None,
            required_instances: Vec::new(),
            meta_text: false,
        }
    }
}

/// An instance or localisation key the game looks up by a name it builds from the value, such as
/// `GFX_unit_<sprite>_icon_medium_black`. `## required_instances` lists the ones it needs,
/// `## required_any_instance` the ones of which it needs any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredInstance {
    pub type_name: String,
    pub prefix: String,
    pub suffix: String,
    /// One of the names is enough, among those with this set on the same field or subtype.
    pub any: bool,
}

impl RequiredInstance {
    pub fn name_for(&self, value: &str) -> String {
        format!("{}{value}{}", self.prefix, self.suffix)
    }

    /// Whether the name is a localisation key, which no type lists.
    pub fn is_localisation(&self) -> bool {
        self.type_name == "localisation"
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Severity {
    Error,
    Warning,
    Information,
    Hint,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDefinition {
    pub key: String,
    pub description: String,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComplexEnumDef {
    pub name: String,
    pub description: String,
    pub path_options: PathOptions,
    pub name_tree: ComplexEnumNameTree,
    pub start_from_root: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ComplexEnumNameTree {
    Empty,
    Entries(Vec<ComplexEnumNameTreeEntry>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ComplexEnumNameTreeEntry {
    Leaf {
        key: String,
        is_name: bool,
    },
    Node {
        key: String,
        children: ComplexEnumNameTree,
    },
    BareName,
}

#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq)]
pub enum RootRule {
    AliasRule(String, NewRule),
    SingleAliasRule(String, NewRule),
    TypeRule(String, NewRule),
}

#[cfg(test)]
mod alias_pattern_index_tests {
    use super::{
        AliasPatternBuckets, LinkInput, NamePrefix, NewField, Options, ParsedAliasPattern,
        PatternKind, RULE_BODY_INDEX_MIN_RULES, RootRule, RuleBody, RuleSet, RuleType,
    };
    use std::sync::Arc;

    fn pattern(prefix: &str, idx: usize) -> ParsedAliasPattern {
        ParsedAliasPattern {
            alias_idx: idx,
            prefix: prefix.to_string(),
            suffix: String::new(),
            kind: PatternKind::Type,
            placeholder_name: "type".to_string(),
        }
    }

    #[test]
    fn prefix_buckets_return_candidates_in_original_order() {
        let patterns = [
            pattern("", 0),
            pattern("other_", 1),
            pattern("foo_", 2),
            pattern("f", 3),
            pattern("", 4),
        ];
        let buckets = AliasPatternBuckets::for_patterns(&patterns);

        let candidates: Vec<_> = buckets
            .patterns_for_key(&patterns, "foo_bar")
            .map(|pattern| pattern.alias_idx)
            .collect();
        assert_eq!(candidates, [0, 2, 3, 4]);
        assert_eq!(
            buckets
                .patterns_for_key(&patterns, "other_value")
                .map(|pattern| pattern.alias_idx)
                .collect::<Vec<_>>(),
            [0, 1, 4]
        );
        assert_eq!(
            buckets
                .patterns_for_key(&patterns, "")
                .map(|pattern| pattern.alias_idx)
                .collect::<Vec<_>>(),
            [0, 4]
        );
    }

    #[test]
    fn rule_body_candidate_cache_survives_ruleset_clone() {
        let body: RuleBody = (0..=RULE_BODY_INDEX_MIN_RULES)
            .map(|i| {
                (
                    RuleType::LeafRule {
                        left: NewField::SpecificField(if i == 0 {
                            "icon".to_string()
                        } else {
                            format!("field_{i}")
                        }),
                        right: NewField::ScalarField,
                    },
                    Options::default(),
                )
            })
            .collect::<Vec<_>>()
            .into();
        let parent_body: RuleBody = vec![(
            RuleType::NodeRule {
                left: NewField::SpecificField("nested".to_string()),
                rules: Arc::clone(&body),
            },
            Options::default(),
        )]
        .into();
        let top = RuleType::NodeRule {
            left: NewField::SpecificField("thing".to_string()),
            rules: Arc::clone(&parent_body),
        };
        let mut ruleset = RuleSet::new();
        ruleset.root_rules.push(RootRule::TypeRule(
            "thing".to_string(),
            (top, Options::default()),
        ));
        ruleset.reindex();

        assert!(ruleset.rule_body_candidate_index(&parent_body).is_none());
        let original = ruleset
            .rule_body_candidate_index(&body)
            .expect("reindex skips small bodies but reaches wide descendants");
        assert_eq!(original.specific_indices_for_key("ICON"), [0]);
        assert!(original.non_specific_indices().is_empty());
        assert!(ruleset.rule_body_candidate_index(&body[..1]).is_none());

        let cloned = ruleset.clone();
        let cloned_body = match &cloned.root_rules[0] {
            RootRule::TypeRule(_, (RuleType::NodeRule { rules, .. }, _)) => match &rules[0].0 {
                RuleType::NodeRule { rules, .. } => rules,
                _ => unreachable!("test parent body contains a node"),
            },
            _ => unreachable!("test root is a node body"),
        };
        let cloned_index = cloned
            .rule_body_candidate_index(cloned_body)
            .expect("cloned Arc body keeps its cached identity");
        assert!(Arc::ptr_eq(original, cloned_index));
    }

    #[test]
    fn candidate_index_merges_cardinality_per_key_ignoring_case() {
        let rule = |key: &str, min: i32, max: i32, strict_min: bool| {
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField(key.to_string()),
                    right: NewField::ScalarField,
                },
                Options {
                    min,
                    max,
                    strict_min,
                    ..Options::default()
                },
            )
        };
        let body = vec![
            rule("Icon", 1, 1, true),
            (
                RuleType::LeafValueRule {
                    right: NewField::ScalarField,
                },
                Options::default(),
            ),
            rule("other", 0, 1, false),
            rule("ICON", 0, 3, false),
        ];
        let index = super::RuleBodyCandidateIndex::from_rules(&body);
        let cards = index.cardinalities();
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].rule_index, 0);
        assert_eq!(
            (cards[0].min, cards[0].max, cards[0].strict_min),
            (0, 3, false)
        );
        assert_eq!(index.cardinality_index(&body, "iCoN"), Some(0));
        assert_eq!(index.cardinality_index(&body, "OTHER"), Some(1));
        assert_eq!(index.cardinality_index(&body, "missing"), None);
        assert!(index.has_leaf_value());
        assert!(!index.has_value_clause());
    }

    #[test]
    fn links_with_one_prefix_take_the_types_of_each() {
        let link = |prefix: Option<&str>, sources: &[&str]| LinkInput {
            name: "link".to_string(),
            output_scope: None,
            input_scopes: Vec::new(),
            prefix: prefix.map(str::to_string),
            from_data: true,
            data_source: sources.iter().map(|source| source.to_string()).collect(),
            is_value: false,
        };
        let mut ruleset = RuleSet::new();
        ruleset.link_inputs = vec![
            link(Some("sp:"), &["<special_project>"]),
            link(Some("var:"), &["value[variable]"]),
            link(None, &["<state>"]),
            link(Some("sp:"), &["<raid>", "enum[tags]"]),
        ];
        ruleset.reindex();
        assert_eq!(
            ruleset.name_prefixes(),
            [NamePrefix {
                text: "sp:".to_string(),
                types: vec!["special_project".to_string(), "raid".to_string()],
                takes_keys: false,
            }]
        );
    }

    #[test]
    fn reindex_replaces_cached_rule_body_indexes() {
        let old_body: RuleBody = (0..=RULE_BODY_INDEX_MIN_RULES)
            .map(|i| {
                (
                    RuleType::LeafRule {
                        left: NewField::SpecificField(format!("old_{i}")),
                        right: NewField::ScalarField,
                    },
                    Options::default(),
                )
            })
            .collect::<Vec<_>>()
            .into();
        let mut ruleset = RuleSet::new();
        ruleset.root_rules.push(RootRule::TypeRule(
            "thing".to_string(),
            (
                RuleType::NodeRule {
                    left: NewField::SpecificField("thing".to_string()),
                    rules: Arc::clone(&old_body),
                },
                Options::default(),
            ),
        ));
        ruleset.reindex();
        assert!(ruleset.rule_body_candidate_index(&old_body).is_some());

        let new_body: RuleBody = (0..=RULE_BODY_INDEX_MIN_RULES)
            .map(|i| {
                (
                    RuleType::LeafRule {
                        left: NewField::SpecificField(format!("new_{i}")),
                        right: NewField::ScalarField,
                    },
                    Options::default(),
                )
            })
            .collect::<Vec<_>>()
            .into();
        ruleset.root_rules[0] = RootRule::TypeRule(
            "thing".to_string(),
            (
                RuleType::NodeRule {
                    left: NewField::SpecificField("thing".to_string()),
                    rules: Arc::clone(&new_body),
                },
                Options::default(),
            ),
        );
        ruleset.reindex();
        assert!(ruleset.rule_body_candidate_index(&old_body).is_none());
        assert!(ruleset.rule_body_candidate_index(&new_body).is_some());
    }
}
