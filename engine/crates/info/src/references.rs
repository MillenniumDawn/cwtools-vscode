//! Which names a file uses, and which keys name a type instance: collected here for the
//! [`UseIndex`](crate::use_index::UseIndex) behind find references, rename and code lenses.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use cwtools_index::base_type_name;
use cwtools_parser::ast::{Arena, Child, Leaf, ParsedFile, SourceRange, Value};
use cwtools_rules::rules_types::{
    NewField, NewRule, PatternKind, RootRule, RuleSet, RuleType, TypeType, nested_type_references,
};
use cwtools_string_table::string_table::{StringTable, StringTokens};
use cwtools_validation::Prepared;
use cwtools_validation::position::{FilePositionResolver, RuleBodyMatcher};

use crate::use_index::UseCollector;
use crate::{FileCollector, SourceLocation, path_matcher};

/// One use of a name: the file, where the `key = value` it stands in starts, and
/// where the name itself starts, inside the quotes of a quoted value. Neither
/// position has a length, so each ends where it starts.
#[derive(Debug, Clone)]
pub struct UseSite {
    pub file: Arc<str>,
    pub key: SourceLocation,
    pub value: SourceLocation,
}

/// A use site with its lookup key, used to snapshot one open document's
/// references alongside the parsed AST that produced them.
#[derive(Debug, Clone)]
pub struct IndexedUseSite {
    pub type_name: String,
    pub name: String,
    pub site: UseSite,
}

/// How many characters of the token `raw` come before the byte `start` of the text inside its
/// quotes. A rename keeps them: the opening quote and a prefix such as `sp:` or `GFX_idea_`.
fn chars_before(raw: &str, start: usize) -> usize {
    let text = cwtools_parser::unquote(raw);
    usize::from(text.len() != raw.len()) + text[..start].chars().count()
}

/// A `leaf_key = <type>` mapping extracted from the ruleset's root rules, used
/// to classify type-instance references while indexing. Covers the depth-1
/// `SpecificField(key) = TypeField(Simple(type))` rules. `root_type` is the
/// owning `TypeRule`'s own name (for the path filter); `None` for alias roots,
/// which apply regardless of path and are resolved against their enclosing rule.
#[derive(Debug, Clone)]
pub(crate) struct TypeRefRule {
    ref_type: Arc<str>,
    root_type: Option<Arc<str>>,
}

/// Precompute the leaf-key → referenced-type map from a ruleset. Built once per
/// ruleset load and reused across every file's index pass. Keyed by lowercased
/// leaf key (rule keys match case-insensitively). A `<event.country_event>` is
/// filed under `event`, which the names of all its subtypes share.
pub(crate) fn build_type_ref_keys(ruleset: &RuleSet) -> HashMap<String, Vec<TypeRefRule>> {
    let mut map: HashMap<String, Vec<TypeRefRule>> = HashMap::new();
    if !ruleset.type_reference_rules().is_empty() {
        for (key, entries) in ruleset.type_reference_rules() {
            map.insert(
                key.clone(),
                entries
                    .iter()
                    .map(|entry| TypeRefRule {
                        ref_type: Arc::from(base_type_name(&entry.ref_type)),
                        root_type: entry.root_type.as_deref().map(Arc::from),
                    })
                    .collect(),
            );
        }
        return map;
    }

    // Tests and embedders can construct a RuleSet without calling reindex().
    // Preserve the old scan as a compatibility fallback for that shape.
    let roots = ruleset
        .root_rules
        .iter()
        .map(|root| match root {
            RootRule::TypeRule(name, rule) => (Some(name.as_str()), rule),
            RootRule::AliasRule(_, rule) | RootRule::SingleAliasRule(_, rule) => (None, rule),
        })
        .chain(
            ruleset
                .aliases
                .iter()
                .chain(&ruleset.single_aliases)
                .map(|(_, rule)| (None, rule)),
        );
    for (name, (rule_type, _)) in &ruleset.aliases {
        if let RuleType::LeafRule {
            right: NewField::TypeField(TypeType::Simple(t)),
            ..
        } = rule_type
            && let Some((_, key)) = name.split_once(':')
        {
            map.entry(key.to_ascii_lowercase())
                .or_default()
                .push(TypeRefRule {
                    ref_type: Arc::from(base_type_name(t)),
                    root_type: None,
                });
        }
    }
    let mut nested = Vec::new();
    for (root_type, (rule_type, _)) in roots {
        let rules = match rule_type {
            RuleType::NodeRule { rules, .. } => rules.as_ref(),
            _ => continue,
        };
        let root_type: Option<Arc<str>> = root_type.map(Arc::from);
        for (inner, _) in rules {
            if let RuleType::LeafRule {
                left: NewField::SpecificField(k),
                right: NewField::TypeField(TypeType::Simple(t)),
            } = inner
            {
                map.entry(k.to_ascii_lowercase())
                    .or_default()
                    .push(TypeRefRule {
                        ref_type: Arc::from(base_type_name(t)),
                        root_type: root_type.clone(),
                    });
            } else {
                nested_type_references(inner, &mut nested);
            }
        }
    }
    for (k, t) in nested {
        let entries = map.entry(k.to_ascii_lowercase()).or_default();
        let ref_type = base_type_name(t);
        if !entries.iter().any(|entry| *entry.ref_type == *ref_type) {
            entries.push(TypeRefRule {
                ref_type: Arc::from(ref_type),
                root_type: None,
            });
        }
    }
    map
}

/// Walk a file's AST recording every type-instance reference made by a value: a
/// leaf's or a list entry's where the rules take a `<type>`, and any with a name behind
/// a prefix, as `sp:my_project` and `party_popularity@communism` have. So are the keys
/// that a block's rules take as a `<type>`, and an outermost block that is named after an
/// instance. Other keys that are references go through [`collect_key_uses`]. Records the
/// KEY location and the position of the referenced name itself, so callers never have to
/// re-read the file to recover the value column (#472).
pub(crate) fn collect_type_ref_uses(
    lookup: &FileCollector,
    ast: &ParsedFile,
    table: &StringTable,
    ruleset: &RuleSet,
    logical_path: &str,
    out: &mut UseCollector,
) {
    let prepared = Prepared {
        ruleset,
        table,
        game: None,
        type_index: None,
        modifier_keys: None,
        loc_index: None,
        extra_loc_keys: None,
        inline_scripts: None,
        registry: None,
        scope_checks: false,
        var_checks: false,
    };
    let mut keys = HashMap::new();
    let matches_path = path_matcher(logical_path);
    for (key, entries) in &lookup.type_ref_keys {
        let mut candidates = entries.iter().filter(|entry| match &entry.root_type {
            None => true,
            Some(root) => ruleset
                .type_by_name()
                .get(root.as_ref())
                .is_some_and(|&idx| matches_path(&ruleset.types[idx].path_options)),
        });
        let Some(first) = candidates.next() else {
            continue;
        };
        let kind = if first.root_type.is_none()
            || candidates.any(|candidate| {
                candidate.root_type.is_none() || candidate.ref_type != first.ref_type
            }) {
            TypeRefKind::Contextual
        } else {
            TypeRefKind::Direct(&first.ref_type)
        };
        keys.insert(key.as_str(), kind);
    }
    let mut contextual = vec![false; ast.arena.leaves.len()];
    let mut needs_context = mark_contextual_refs(
        &ast.root_children,
        ast,
        table,
        ruleset,
        &keys,
        &mut contextual,
    );
    let listing = ruleset
        .types_that_list_names()
        .filter(|td| matches_path(&td.path_options));
    if let Some(depth) = listing.map(|td| td.skip_root_key.len()).max() {
        mark_definitions(&ast.root_children, ast, depth, &mut contextual);
        needs_context = true;
    }
    let collector = TypeRefCollector {
        lookup,
        ast,
        prepared: &prepared,
        resolver: FilePositionResolver::new(logical_path, &prepared),
        keys,
        contextual,
    };
    collector.collect(&ast.root_children, None, needs_context, out);
    if let Some(kind) = outermost_block_type(ruleset, logical_path) {
        collect_outermost_blocks(ast, table, kind, out);
    }
}

/// The type whose instances give the outermost blocks of a file their names. A block
/// around decisions has the name of their category, which no rule says, because the
/// rules of decisions skip that block.
pub fn outermost_block_type(ruleset: &RuleSet, logical_path: &str) -> Option<&'static str> {
    const CATEGORY: &str = "decision_category";
    let types = ruleset.type_by_name();
    let decision = &ruleset.types[*types.get("decision")?];
    (types.contains_key(CATEGORY) && path_matcher(logical_path)(&decision.path_options))
        .then_some(CATEGORY)
}

/// Record every outermost block as a use of the instance of `kind` that it is named after.
fn collect_outermost_blocks(
    ast: &ParsedFile,
    table: &StringTable,
    kind: &str,
    out: &mut UseCollector,
) {
    for child in &ast.root_children {
        let Child::Leaf(idx) = child else { continue };
        let leaf = &ast.arena.leaves[*idx as usize];
        if !matches!(leaf.value, Value::Clause(_)) {
            continue;
        }
        table.with_string(leaf.key.normal, |raw| {
            let name = (chars_before(raw, 0), cwtools_parser::unquote(raw));
            out.add_typed(leaf.key.normal, kind, name, &leaf.pos, &leaf.pos);
        });
    }
}

#[derive(Clone, Copy)]
enum TypeRefKind<'a> {
    Direct(&'a Arc<str>),
    Contextual,
}

fn type_ref_kind<'a>(keys: &HashMap<&str, TypeRefKind<'a>>, key: &str) -> Option<TypeRefKind<'a>> {
    keys.get(key).copied().or_else(|| {
        key.bytes()
            .any(|b| b.is_ascii_uppercase())
            .then(|| keys.get(key.to_ascii_lowercase().as_str()).copied())
            .flatten()
    })
}

fn mark_contextual_refs(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
    ruleset: &RuleSet,
    keys: &HashMap<&str, TypeRefKind<'_>>,
    contextual: &mut [bool],
) -> bool {
    let mut needed = false;
    for child in children {
        let Child::Leaf(idx) = child else { continue };
        let leaf = &ast.arena.leaves[*idx as usize];
        let inner = match &leaf.value {
            Value::Clause(nested) => {
                let inside = mark_contextual_refs(nested, ast, table, ruleset, keys, contextual);
                inside
                    || !nested.is_empty()
                        && table
                            .with_string(leaf.key.normal, |key| ruleset.lists_type_names(key))
                            .unwrap_or(false)
            }
            Value::String(_) | Value::QString(_) => matches!(
                table
                    .with_string(leaf.key.normal, |key| type_ref_kind(keys, key))
                    .flatten(),
                Some(TypeRefKind::Contextual)
            ),
            _ => false,
        };
        contextual[*idx as usize] = inner;
        needed |= inner;
    }
    needed
}

/// Mark the definitions, which are in `depth` other blocks, and the blocks around them.
fn mark_definitions(children: &[Child], ast: &ParsedFile, depth: usize, contextual: &mut [bool]) {
    for child in children {
        let Child::Leaf(idx) = child else { continue };
        contextual[*idx as usize] = true;
        if let Value::Clause(nested) = &ast.arena.leaves[*idx as usize].value
            && let Some(depth) = depth.checked_sub(1)
        {
            mark_definitions(nested, ast, depth, contextual);
        }
    }
}

struct TypeRefCollector<'a> {
    lookup: &'a FileCollector,
    ast: &'a ParsedFile,
    prepared: &'a Prepared<'a>,
    resolver: FilePositionResolver<'a>,
    keys: HashMap<&'a str, TypeRefKind<'a>>,
    contextual: Vec<bool>,
}

impl TypeRefCollector<'_> {
    fn collect(
        &self,
        children: &[Child],
        rules: Option<&[&NewRule]>,
        needs_context: bool,
        out: &mut UseCollector,
    ) {
        let table = self.prepared.table;
        let ruleset = self.prepared.ruleset;
        let owned_rules = if needs_context && rules.is_none() {
            children
                .iter()
                .find_map(|child| {
                    let Child::Leaf(idx) = child else { return None };
                    let pos = self.ast.arena.leaves[*idx as usize].pos.start;
                    Some(self.resolver.rules_at_pos(
                        self.ast,
                        self.prepared,
                        pos.line,
                        pos.col,
                        false,
                    ))
                })
                .flatten()
                .map(|context| context.child_rules)
        } else {
            None
        };
        let borrowed_rules: Option<Vec<_>> =
            owned_rules.as_ref().map(|rules| rules.iter().collect());
        let rules = rules.or(borrowed_rules.as_deref());
        let matcher = rules.map(RuleBodyMatcher::from_references);
        let listed = field_types(
            rules
                .into_iter()
                .flatten()
                .filter_map(|(rule, _)| match rule {
                    RuleType::LeafValueRule { right } => Some(right),
                    _ => None,
                }),
        );
        let any_rule =
            |holds: fn(&RuleType) -> bool| rules.into_iter().flatten().any(|(rule, _)| holds(rule));
        let open_keys = any_rule(RuleType::is_open_key_type_reference);
        let typed_keys = any_rule(|rule| rule.key_type().is_some());
        let open_lists = any_rule(RuleType::is_open_key_type_list);
        for child in children {
            let (idx, leaf) = match child {
                Child::Leaf(idx) => (*idx as usize, &self.ast.arena.leaves[*idx as usize]),
                Child::LeafValue(idx) => {
                    let entry = &self.ast.arena.leaf_values[*idx as usize];
                    if let Value::String(text) | Value::QString(text) = &entry.value {
                        self.push_refs(text, &entry.pos, &entry.pos, &listed, out);
                    }
                    continue;
                }
                Child::Comment(_) | Child::ConditionalParam(_) => continue,
            };
            let matched = || {
                let matcher = matcher.as_ref()?;
                table.with_string(leaf.key.normal, |key| {
                    matcher.value_rules_for_key(ruleset, None, cwtools_parser::unquote(key))
                })
            };
            let named = typed_keys.then(matched).flatten();
            if let Some(rules) = &named {
                self.push_key_refs(leaf, rules, out);
            }
            let matched = || named.or_else(matched);
            if let Value::Clause(nested) = &leaf.value {
                let needed = self.contextual[idx] || open_lists;
                let inner_rules = needed.then(matched).flatten().map(|matched| {
                    if matched.is_empty() {
                        return scope_rules(rules.unwrap_or_default(), ruleset);
                    }
                    let mut inner = Vec::new();
                    for (rule, _) in matched {
                        if let RuleType::NodeRule { rules, .. } = rule {
                            flatten_type_ref_rules(rules, &mut inner);
                        }
                    }
                    inner
                });
                self.collect(nested, inner_rules.as_deref(), needed, out);
                continue;
            }
            let (Value::String(text) | Value::QString(text)) = &leaf.value else {
                continue;
            };
            let kind = table
                .with_string(leaf.key.normal, |key| type_ref_kind(&self.keys, key))
                .flatten();
            let types = match kind {
                Some(TypeRefKind::Direct(kind)) => vec![&**kind],
                None if !open_keys => Vec::new(),
                Some(TypeRefKind::Contextual) | None => {
                    field_types(matched().into_iter().flatten().filter_map(
                        |(rule, _)| match rule {
                            RuleType::LeafRule { right, .. } => Some(right),
                            _ => None,
                        },
                    ))
                }
            };
            self.push_refs(text, &leaf.value_pos, &leaf.pos, &types, out);
        }
    }

    /// The references the key of `leaf` makes by `rules`, the ones that take it. A key that
    /// one of them spells out names nothing. [`collect_key_uses`] has the names behind a
    /// prefix, and those that are an alias too, as `<building>` is a trigger.
    fn push_key_refs(&self, leaf: &Leaf, rules: &[&NewRule], out: &mut UseCollector) {
        let mut types: Vec<&str> = Vec::new();
        for (rule, _) in rules {
            let kind = rule.key_type().map(base_type_name);
            types.extend(kind.filter(|kind| !types.contains(kind)));
        }
        let ruleset = self.prepared.ruleset;
        self.prepared.table.with_string(leaf.key.normal, |raw| {
            let key = cwtools_parser::unquote(raw);
            if ruleset.prefixed_name(key).is_some()
                || rules.iter().any(|(rule, _)| spells_out(rule, key))
            {
                return;
            }
            let lookup = self.lookup;
            let is_collected = !is_schema_key(&lookup.schema_keys, key);
            let is_alias = |kind| lookup.type_patterns.iter().any(|it| it.is_only(kind));
            types.retain(|kind| !(is_collected && is_alias(kind)));
            for kind in types {
                let name = ruleset.unprefixed_name(kind, key);
                let name = (chars_before(raw, key.len() - name.len()), name);
                out.add_typed(leaf.key.normal, kind, name, &leaf.pos, &leaf.pos);
            }
        });
    }

    /// The references a text value makes: the name behind its prefix, else the text itself as
    /// one of `types`, the ones the rules take there.
    fn push_refs(
        &self,
        value: &StringTokens,
        value_pos: &SourceRange,
        key: &SourceRange,
        types: &[&str],
        out: &mut UseCollector,
    ) {
        let ruleset = self.prepared.ruleset;
        self.prepared.table.with_string(value.normal, |raw| {
            let text = cwtools_parser::unquote(raw);
            if text.is_empty() {
                return;
            }
            let Some(found) = ruleset.prefixed_name(text) else {
                for kind in types {
                    let name = ruleset.unprefixed_name(kind, text);
                    let name = (chars_before(raw, text.len() - name.len()), name);
                    out.add_typed(value.normal, kind, name, key, value_pos);
                }
                return;
            };
            let name = (chars_before(raw, found.start), found.name);
            if found.prefix.takes_keys {
                let read = || Some((name.0, name.1.to_string()));
                out.add_key(value.normal, key, value_pos, read);
                return;
            }
            for kind in &found.prefix.types {
                out.add_typed(value.normal, base_type_name(kind), name, key, value_pos);
            }
        });
    }
}

/// Whether `rule` has `key` itself as its key, for an alias inside its brackets, and not a
/// pattern that takes it.
fn spells_out(rule: &RuleType, key: &str) -> bool {
    let (RuleType::LeafRule { left, .. } | RuleType::NodeRule { left, .. }) = rule else {
        return false;
    };
    let NewField::SpecificField(own) = left else {
        return false;
    };
    let alias = own
        .strip_prefix("alias[")
        .and_then(|alias| alias.strip_suffix(']')?.split_once(':'));
    alias
        .map_or(own.as_str(), |(_, own)| own)
        .eq_ignore_ascii_case(key)
}

/// The types of the plain `<type>` fields in `fields`, without subtypes, each once.
fn field_types<'a>(fields: impl Iterator<Item = &'a NewField>) -> Vec<&'a str> {
    let mut types = Vec::new();
    for field in fields {
        if let NewField::TypeField(TypeType::Simple(name)) = field {
            let name = base_type_name(name);
            if !types.contains(&name) {
                types.push(name);
            }
        }
    }
    types
}

/// The rules a scope block takes among `rules`. A key that no rule names, such as
/// a character's, can only be a scope there. The type index that would confirm it
/// is still being built when references are collected.
fn scope_rules<'a>(rules: &[&NewRule], ruleset: &'a RuleSet) -> Vec<&'a NewRule> {
    let mut inner = Vec::new();
    for (rule, _) in rules {
        let (RuleType::NodeRule { left, .. } | RuleType::LeafRule { left, .. }) = rule else {
            continue;
        };
        if let NewField::AliasField(category) = left
            && let Some(scope) = ruleset
                .alias_categories()
                .get(category)
                .and_then(|category| category.scope_field_idx)
            && let (_, (RuleType::NodeRule { rules, .. }, _)) = &ruleset.aliases[scope]
        {
            flatten_type_ref_rules(rules, &mut inner);
        }
    }
    inner
}

fn flatten_type_ref_rules<'a>(rules: &'a [NewRule], out: &mut Vec<&'a NewRule>) {
    for rule in rules {
        if let RuleType::SubtypeRule { rules, .. } = &rule.0 {
            flatten_type_ref_rules(rules, out);
        } else {
            out.push(rule);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TypePatternAlias {
    pub(crate) prefix: String,
    pub(crate) suffix: String,
    pub(crate) type_name: Arc<str>,
}

impl TypePatternAlias {
    /// Whether an instance's name alone is the key.
    fn is_only(&self, type_name: &str) -> bool {
        self.prefix.is_empty() && self.suffix.is_empty() && *self.type_name == *type_name
    }

    /// The key that names the instance `name`.
    pub(crate) fn key_for(&self, name: &str) -> String {
        [&self.prefix, name, &self.suffix].concat()
    }

    /// The instance that `key` names, if it is such a key.
    pub(crate) fn name_in<'a>(&self, key: &'a str) -> Option<&'a str> {
        key.strip_prefix(&*self.prefix)?
            .strip_suffix(&*self.suffix)
            .filter(|name| !name.is_empty())
    }

    /// Where the instance's name starts in a key that starts at `key`.
    pub(crate) fn name_location(&self, key: SourceLocation) -> SourceLocation {
        SourceLocation {
            col: key.col.saturating_add(self.prefix.chars().count() as u16),
            ..key
        }
    }
}

/// The keys that name an instance of a type: an alias such as `<scripted_effect>` or
/// `<building>_max_level`, and one with a prefix, as in `sp:my_project = { }`. Compare them
/// with the [`pattern_text`] of a key.
pub(crate) fn build_type_patterns(ruleset: &RuleSet) -> Vec<TypePatternAlias> {
    let aliases = ruleset
        .alias_categories()
        .values()
        .flat_map(|cat| &cat.parsed_patterns)
        .filter(|pat| pat.kind == PatternKind::Type)
        .map(|pat| (&*pat.prefix, &*pat.suffix, &*pat.placeholder_name));
    let prefixed = ruleset.name_prefixes().iter().flat_map(|prefix| {
        let text = if prefix.takes_keys { "" } else { &prefix.text };
        prefix.types.iter().map(move |kind| (text, "", &**kind))
    });
    let mut seen = HashSet::new();
    aliases
        .chain(prefixed)
        .filter_map(|(prefix, suffix, kind)| {
            let type_name = base_type_name(kind);
            let pattern = TypePatternAlias {
                prefix: prefix.to_string(),
                suffix: suffix.to_string(),
                type_name: Arc::from(type_name),
            };
            (ruleset.type_by_name().contains_key(type_name) && seen.insert(pattern.clone()))
                .then_some(pattern)
        })
        .collect()
}

/// The part of `text` that the patterns of [`build_type_patterns`] describe, and where it
/// starts: without the scope in front of `ROOT.party_popularity@communism`, and only what
/// stands behind the `@` of `modifier@stability_factor`.
fn pattern_text<'t>(ruleset: &RuleSet, text: &'t str) -> (usize, Cow<'t, str>) {
    match ruleset.prefixed_name(text) {
        None => (0, Cow::Borrowed(text)),
        Some(found) if found.prefix.takes_keys => (found.start, Cow::Borrowed(found.name)),
        // A prefix counts in any case, the text of a pattern only in its own.
        Some(found) => {
            let prefix = &found.prefix.text;
            let key = [prefix, found.name].concat();
            (found.start - prefix.len(), Cow::Owned(key))
        }
    }
}

/// An instance that a text can name, going by the text alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameInText<'a> {
    pub type_name: &'a str,
    pub name: &'a str,
    /// How many characters come before the name, the opening quote included.
    pub start: usize,
}

/// What `raw`, a key that `patterns` describe or a value with a prefix, can name.
pub(crate) fn names_in_text<'a>(
    patterns: &'a [TypePatternAlias],
    ruleset: &RuleSet,
    raw: &'a str,
) -> impl Iterator<Item = NameInText<'a>> {
    let text = cwtools_parser::unquote(raw);
    let (start, key) = pattern_text(ruleset, text);
    patterns.iter().filter_map(move |pattern| {
        let len = pattern.name_in(&key)?.len();
        let start = start + pattern.prefix.len();
        Some(NameInText {
            type_name: &pattern.type_name,
            name: &text[start..start + len],
            start: chars_before(raw, start),
        })
    })
}

fn add_schema_field(field: &NewField, keys: &mut HashSet<String>) {
    if let NewField::SpecificField(key) = field {
        keys.insert(key.to_ascii_lowercase());
    }
}

fn collect_schema_fields(rule: &RuleType, keys: &mut HashSet<String>) {
    match rule {
        RuleType::LeafRule { left, right } => {
            add_schema_field(left, keys);
            add_schema_field(right, keys);
        }
        RuleType::NodeRule { left, rules } => {
            add_schema_field(left, keys);
            for (inner, _) in rules.iter() {
                collect_schema_fields(inner, keys);
            }
        }
        RuleType::LeafValueRule { right } => add_schema_field(right, keys),
        RuleType::ValueClauseRule { rules } | RuleType::SubtypeRule { rules, .. } => {
            for (inner, _) in rules.iter() {
                collect_schema_fields(inner, keys);
            }
        }
    }
}

pub(crate) fn build_schema_keys(ruleset: &RuleSet) -> HashSet<String> {
    let mut keys = HashSet::new();
    for cat in ruleset.alias_exact().values() {
        for key in cat.keys() {
            keys.insert(key.to_ascii_lowercase());
        }
    }
    for root in &ruleset.root_rules {
        let (_, (rule, _)) = match root {
            RootRule::TypeRule(name, rule) => (name.as_str(), rule),
            RootRule::AliasRule(name, rule) | RootRule::SingleAliasRule(name, rule) => {
                (name.as_str(), rule)
            }
        };
        collect_schema_fields(rule, &mut keys);
    }
    for (_, (rule, _)) in &ruleset.aliases {
        collect_schema_fields(rule, &mut keys);
    }
    for (_, (rule, _)) in &ruleset.single_aliases {
        collect_schema_fields(rule, &mut keys);
    }
    keys
}

fn is_schema_key(schema: &HashSet<String>, key: &str) -> bool {
    if key.bytes().any(|b| b.is_ascii_uppercase()) {
        schema.contains(&key.to_ascii_lowercase())
    } else {
        schema.contains(key)
    }
}

/// Walk a file's AST recording every key that no rule names. Any of them may be an
/// instance that [`build_type_patterns`] takes as a key.
pub(crate) fn collect_key_uses(
    children: &[Child],
    arena: &Arena,
    table: &StringTable,
    ruleset: &RuleSet,
    schema: &HashSet<String>,
    out: &mut UseCollector,
) {
    for child in children {
        let Child::Leaf(idx) = child else { continue };
        let leaf = &arena.leaves[*idx as usize];
        out.add_key(leaf.key.normal, &leaf.pos, &leaf.pos, || {
            let raw = table.get_string(leaf.key.normal)?;
            let (start, key) = pattern_text(ruleset, cwtools_parser::unquote(&raw));
            (!key.is_empty() && !is_schema_key(schema, &key))
                .then(|| (chars_before(&raw, start), key.into_owned()))
        });
        if let Value::Clause(ch) = &leaf.value {
            collect_key_uses(ch, arena, table, ruleset, schema, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use cwtools_index::base_type_name;
    use cwtools_parser::ast::{Child, ParsedFile, Value};
    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_converter::ast_to_ruleset;
    use cwtools_rules::rules_types::{NewField, RuleSet, RuleType, TypeType};
    use cwtools_string_table::string_table::StringTable;
    use cwtools_validation::Prepared;
    use cwtools_validation::position::FilePositionResolver;

    use super::{TypeRefKind, collect_type_ref_uses, mark_contextual_refs};
    use crate::use_index::UseCollector;
    use crate::{
        CollectedTypeInstances, FileCollector, InfoService, SourceLocation, TypeInstance, UseSite,
        collect_type_instances,
    };

    type TypeRef = (String, String, (u32, u16), (u32, u16));

    /// Type, name, key and name position of every reference a value makes, sorted by name.
    fn type_refs(
        ast: &ParsedFile,
        table: &StringTable,
        rules: &RuleSet,
        path: &str,
    ) -> Vec<TypeRef> {
        let mut uses = UseCollector::default();
        let lookup = FileCollector::new(rules, Arc::default());
        collect_type_ref_uses(&lookup, ast, table, rules, path, &mut uses);
        let mut found = Vec::new();
        for uses in uses.finish("a.txt").groups() {
            let kind = uses.kind.expect("a value has a type");
            found.extend(uses.sites().map(|UseSite { key, value, .. }| {
                let (key, value) = ((key.line, key.col), (value.line, value.col));
                (kind.to_string(), uses.name.to_string(), key, value)
            }));
        }
        found.sort();
        found
    }

    /// The file and line of each use, in the order the service gives them.
    fn uses(service: &InfoService, type_name: &str, name: &str) -> Vec<(String, u32)> {
        service
            .uses_of(type_name, name)
            .map(|site| (site.file.to_string(), site.key.line))
            .collect()
    }

    #[test]
    fn shared_reference_keys_respect_strict_paths_and_filename_filters() {
        let table = StringTable::new();
        let rules = ast_to_ruleset(
            &parse_string(
                r#"types = {
                    type[event] = { path = "game/events" path_strict = yes path_file = main.txt }
                    type[other] = { path = "game/events" path_extension = .gui }
                }
                event = { owner = <country> }
                other = { owner = <state> }"#,
                &table,
            ),
            &table,
        );
        let ast = parse_string("entry = { OWNER = target }", &table);
        for (path, expected) in [
            (r"DLC\pack/Events\MAIN.txt", Some("country")),
            ("events/main.GUI", Some("state")),
            ("events/nested/main.txt", None),
            ("events/other.txt", None),
        ] {
            let refs = type_refs(&ast, &table, &rules, path);
            let actual: Vec<&str> = refs.iter().map(|(kind, ..)| kind.as_str()).collect();
            assert_eq!(actual, expected.as_slice(), "{path}");
        }
    }

    #[test]
    fn shared_reference_keys_follow_the_enclosing_rule_in_either_alias_order() {
        let table = StringTable::new();
        let schema = r#"
            types = {
                type[event] = { path = "events" name_field = id }
                type[planet] = { path = "planets" }
            }
            event = {
                id = scalar
                metadata = { id = scalar }
                immediate = { alias_name[effect] = alias_match_left[effect] }
            }
        "#;
        let aliases = [
            "alias[effect:country_event] = { id = <event.country> id = <event.country> }",
            "alias[effect:planet_event] = { id = <planet.gas> }",
        ];
        let source = "country_event = {\n\
            id = shared\n\
            metadata = { id = shared }\n\
            immediate = {\n\
                country_event = { id = shared }\n\
                planet_event = { ID = shared }\n\
            }\n\
        }";
        let ast = parse_string(source, &table);
        let cases = [
            (aliases.to_vec(), vec![("event", 5), ("planet", 6)]),
            (
                aliases.into_iter().rev().collect(),
                vec![("event", 5), ("planet", 6)],
            ),
            (vec![aliases[0]], vec![("event", 5)]),
        ];
        for (order, expected) in cases {
            let rules = ast_to_ruleset(
                &parse_string(&format!("{schema} {}", order.join("\n")), &table),
                &table,
            );
            let mut service = InfoService::new();
            service.index_file_with_path("events.txt", &ast, &table, &rules, "events/a.txt");
            for &(kind, line) in &expected {
                assert_eq!(
                    uses(&service, kind, "shared"),
                    [("events.txt".to_string(), line)],
                    "{kind}"
                );
            }
            let indexed = service.file_reference_sites("events.txt");
            let open = service.file_reference_sites_for_ast(
                "events.txt",
                &ast,
                &table,
                &rules,
                "events/a.txt",
            );
            for sites in [indexed, open] {
                let mut actual: Vec<_> = sites
                    .iter()
                    .map(|site| {
                        assert_eq!(site.name, "shared");
                        (site.type_name.as_str(), site.site.key.line)
                    })
                    .collect();
                actual.sort_unstable();
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn a_block_under_a_key_no_rule_names_is_read_as_a_scope() {
        let table = StringTable::new();
        let schema = |scope_field: &str| {
            format!(
                r#"
                types = {{ type[event] = {{ path = "events" }} type[trait] = {{ path = "traits" }} }}
                event = {{
                    immediate = {{ alias_name[effect] = alias_match_left[effect] }}
                    metadata = {{ add_trait = <trait> }}
                }}
                alias[effect:add_trait] = <trait>
                alias[effect:add_role] = {{ traits = {{ <trait> }} }}
                {scope_field}
            "#
            )
        };
        let source = "my_event = {\n\
            immediate = {\n\
                my_general = { add_trait = brave }\n\
                my_general = { other_general = { add_role = { traits = { brave } } } }\n\
                add_role = { my_general = { add_trait = not_a_reference } }\n\
            }\n\
            metadata = { my_general = { add_trait = not_a_reference } }\n\
        }";
        let ast = parse_string(source, &table);
        let scope = "alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }";
        for (scope_field, expected) in [(scope, vec![("brave", 3), ("brave", 4)]), ("", vec![])] {
            let rules = ast_to_ruleset(&parse_string(&schema(scope_field), &table), &table);
            let refs = type_refs(&ast, &table, &rules, "events/a.txt");
            let found: Vec<_> = refs
                .iter()
                .map(|(_, name, _, value)| (name.as_str(), value.0))
                .collect();
            assert_eq!(found, expected, "{scope_field:?}");
        }
    }

    #[test]
    fn an_alias_that_is_a_bare_type_is_a_reference_next_to_its_other_overloads() {
        let table = StringTable::new();
        let schema = r#"
            types = { type[idea] = { path = "common/ideas" } type[focus] = { path = "common/national_focus" skip_root_key = focus_tree } }
            focus = { completion_reward = { alias_name[effect] = alias_match_left[effect] } }
            idea = { }
            alias[effect:log] = scalar
            alias[effect:add_ideas] = <idea>
            alias[effect:add_ideas] = { <idea> }
            alias[effect:add_ideas] = value[variable]
            alias[effect:swap_ideas] = { remove_idea = <idea> add_idea = <idea> }
        "#;
        let source = "focus_tree = { focus = { completion_reward = {\n\
            log = x\n\
            add_ideas = my_idea\n\
            swap_ideas = { remove_idea = my_idea add_idea = other }\n\
        } } }";
        let rules = ast_to_ruleset(&parse_string(schema, &table), &table);
        let ast = parse_string(source, &table);
        let refs = type_refs(&ast, &table, &rules, "common/national_focus/a.txt");
        let found: Vec<_> = refs
            .iter()
            .map(|(kind, name, key, _)| (kind.as_str(), name.as_str(), key.0))
            .collect();
        assert_eq!(
            found,
            [
                ("idea", "my_idea", 3),
                ("idea", "my_idea", 4),
                ("idea", "other", 4)
            ]
        );
    }

    #[test]
    fn contextual_markers_exclude_direct_references_and_unrelated_branches() {
        let table = StringTable::new();
        let ast = parse_string(
            "root = { metadata = { base = direct id = 4 } immediate = { country_event = { ID = used } } }",
            &table,
        );
        let direct: Arc<str> = Arc::from("event");
        let keys = HashMap::from([
            ("id", TypeRefKind::Contextual),
            ("base", TypeRefKind::Direct(&direct)),
        ]);
        let mut marked = vec![false; ast.arena.leaves.len()];
        assert!(mark_contextual_refs(
            &ast.root_children,
            &ast,
            &table,
            &RuleSet::new(),
            &keys,
            &mut marked
        ));
        let names: HashSet<_> = ast
            .arena
            .leaves
            .iter()
            .zip(&marked)
            .filter(|(_, marked)| **marked)
            .map(|(leaf, _)| table.get_string(leaf.key.normal).expect("interned key"))
            .collect();
        assert_eq!(
            names,
            HashSet::from(["root", "immediate", "country_event", "ID"].map(String::from))
        );
        marked.fill(false);
        assert!(!mark_contextual_refs(
            &ast.root_children,
            &ast,
            &table,
            &RuleSet::new(),
            &HashMap::new(),
            &mut marked
        ));
        assert!(marked.iter().all(|marked| !marked));
    }

    #[test]
    fn contextual_batch_walk_matches_point_resolution_across_entity_layouts() {
        let cases = [
            (
                "siblings",
                "",
                "events/a.txt",
                r#"obj = {
                id = definition
                metadata = { id = not_a_reference }
                immediate = {
                    country_event = { id = first planet = second }
                    planet_event = { ID = third }
                    country_event = { id = "quoted name" }
                    unknown = { country_event = { id = not_a_reference } }
                }
            }"#,
                4,
            ),
            (
                "recursive alias",
                "",
                "events/a.txt",
                "obj = { immediate = { if = { country_event = { id = one } if = { planet_event = { id = two } } } } }",
                2,
            ),
            (
                "nested subtype rules",
                "",
                "events/a.txt",
                "obj = { immediate = { nested = { id = one } } }",
                1,
            ),
            (
                "wrapper",
                "skip_root_key = wrapper",
                "events/a.txt",
                "wrapper = { one = { immediate = { country_event = { id = first } } } two = { immediate = { planet_event = { id = second } } } }",
                2,
            ),
            (
                "nested wrapper",
                "skip_root_key = { groups any }",
                "events/a.txt",
                "groups = { tier = { one = { immediate = { country_event = { id = first } } } } }",
                1,
            ),
            (
                "per file",
                "type_per_file = yes",
                "events/a.txt",
                "id = definition\nimmediate = { country_event = { id = first planet = second } }",
                2,
            ),
            (
                "active subtypes",
                "subtype[country] = { kind = country } subtype[planet] = { kind = planet }",
                "events/a.txt",
                "one = { kind = country typed = { send = { id = first } } } two = { kind = planet typed = { send = { id = second } } }",
                2,
            ),
            (
                "empty first block",
                "",
                "events/a.txt",
                "obj = { metadata = {} immediate = { country_event = { id = first } } }",
                1,
            ),
            (
                "outside path",
                "",
                "unmatched/a.txt",
                "obj = { immediate = { country_event = { id = ignored } } }",
                0,
            ),
            ("empty", "", "events/a.txt", "", 0),
            (
                "lists",
                "",
                "events/a.txt",
                r#"obj = {
                metadata = { add_ideas = { not_a_reference } }
                immediate = {
                    add_ideas = first
                    add_ideas = { second "third" 4 }
                    if = { add_all = { fifth } unknown = { not_a_reference } }
                }
            }"#,
                4,
            ),
            (
                "keys the rules leave open",
                "",
                "events/a.txt",
                r#"obj = {
                metadata = { parts = { front = not_a_reference } }
                immediate = {
                    create = { parts = { front = first rear = second no_slot = not_a_reference } }
                    parts = { front = not_a_reference }
                    random_events = { 100 = third 50 = 0 id = not_a_reference }
                }
            }"#,
                3,
            ),
            (
                "keys that are names",
                "",
                "events/a.txt",
                r#"obj = {
                metadata = { first = 1 set_ideas = { not_a_reference = 1 } }
                immediate = {
                    set_ideas = { first = 1 "second" = 1 popup = yes }
                    wings = { third = { fourth = { amount = 1 } } }
                    parts = { fifth = 1 }
                }
            }"#,
                4,
            ),
            (
                "keys that are names right below a definition",
                "",
                "techs/a.txt",
                r#"technologies = {
                obj = {
                    first = { need = { second = 1 } }
                    dependencies = { third = 1 }
                    cost = 4
                    country_event = { id = fourth }
                }
                other = { fifth = { size = 1 } }
            }"#,
                5,
            ),
        ];
        for (case, options, path, source, count) in cases {
            let table = StringTable::new();
            let schema = format!(
                r#"
                types = {{
                    type[event] = {{ path = "events" name_field = id {options} }}
                    type[idea] = {{ path = "ideas" }}
                    type[planet] = {{ path = "planets" }}
                    type[tech] = {{ path = "techs" skip_root_key = technologies }}
                }}
                tech = {{
                    cost = int
                    dependencies = {{ <tech> = int }}
                    <planet.gas> = {{ size = int need = {{ <idea> = int }} }}
                    alias_name[effect] = alias_match_left[effect]
                }}
                event = {{
                    id = scalar
                    kind = scalar
                    metadata = {{ id = scalar }}
                    immediate = {{ alias_name[effect] = alias_match_left[effect] }}
                    subtype[country] = {{ typed = {{ alias_name[country_effect] = alias_match_left[country_effect] }} }}
                    subtype[planet] = {{ typed = {{ alias_name[planet_effect] = alias_match_left[planet_effect] }} }}
                }}
                alias[effect:country_event] = {{ id = <event.country> id = <event.country> planet = <planet.gas> }}
                alias[effect:planet_event] = {{ id = <planet.gas> }}
                alias[effect:if] = {{ alias_name[effect] = alias_match_left[effect] }}
                alias[effect:nested] = {{ subtype[a] = {{ subtype[b] = {{ id = <planet.gas> }} }} }}
                alias[effect:add_ideas] = <idea>
                alias[effect:add_ideas] = {{ <idea> }}
                alias[effect:add_all] = {{ subtype[a] = {{ <idea> }} }}
                alias[effect:create] = {{ parts = {{ enum[slot] = <planet.gas> }} }}
                alias[effect:random_events] = {{ int = <event.country> }}
                alias[effect:set_ideas] = {{ <idea> = int popup = bool }}
                alias[effect:wings] = {{ <planet> = {{ <idea> = {{ amount = int }} }} }}
                enums = {{ enum[slot] = {{ front rear }} }}
                alias[country_effect:send] = {{ id = <event.country> }}
                alias[planet_effect:send] = {{ id = <planet.gas> }}
            "#
            );
            let rules = ast_to_ruleset(&parse_string(&schema, &table), &table);
            let ast = parse_string(source, &table);
            let prepared = Prepared {
                ruleset: &rules,
                table: &table,
                game: None,
                type_index: None,
                modifier_keys: None,
                loc_index: None,
                extra_loc_keys: None,
                inline_scripts: None,
                registry: None,
                scope_checks: false,
                var_checks: false,
            };
            let resolver = FilePositionResolver::new(path, &prepared);
            let mut expected = Vec::new();
            for leaf in &ast.arena.leaves {
                let at = (leaf.pos.start.line, leaf.pos.start.col);
                let context = resolver.rules_at_pos(&ast, &prepared, at.0, at.1, false);
                let rules = context.map(|context| context.value_rules);
                let raw = table.get_string(leaf.key.normal).expect("interned key");
                let name = cwtools_parser::unquote(&raw);
                // An effect or a field of that name.
                if ["country_event", "cost", "dependencies"].contains(&name) {
                    continue;
                }
                for (rule, _) in rules.iter().flatten() {
                    if let Some(kind) = rule.key_type() {
                        let start = at.1 + u16::from(name.len() != raw.len());
                        expected.push((
                            base_type_name(kind).to_string(),
                            name.to_string(),
                            at,
                            (at.0, start),
                        ));
                    }
                }
            }
            let mut children: Vec<_> = ast.root_children.iter().rev().collect();
            while let Some(child) = children.pop() {
                let (value, pos, value_pos) = match child {
                    Child::Leaf(idx) => {
                        let leaf = &ast.arena.leaves[*idx as usize];
                        (&leaf.value, &leaf.pos, &leaf.value_pos)
                    }
                    Child::LeafValue(idx) => {
                        let entry = &ast.arena.leaf_values[*idx as usize];
                        (&entry.value, &entry.pos, &entry.pos)
                    }
                    _ => continue,
                };
                if let Value::Clause(nested) = value {
                    children.extend(nested.iter().rev());
                }
                let (Value::String(token) | Value::QString(token)) = value else {
                    continue;
                };
                let raw = table.get_string(token.normal).expect("interned value");
                let name = cwtools_parser::unquote(&raw);
                if name.is_empty() {
                    continue;
                }
                let Some(context) = resolver.rules_at_pos(
                    &ast,
                    &prepared,
                    value_pos.start.line,
                    value_pos.start.col,
                    false,
                ) else {
                    continue;
                };
                let mut kinds = HashSet::new();
                for (rule, _) in context.value_rules {
                    if let RuleType::LeafRule { right, .. } | RuleType::LeafValueRule { right } =
                        rule
                        && let NewField::TypeField(TypeType::Simple(kind)) = right
                        && kinds.insert(kind.clone())
                    {
                        let start = value_pos.start.col + u16::from(name.len() != raw.len());
                        expected.push((
                            base_type_name(&kind).to_string(),
                            name.to_string(),
                            (pos.start.line, pos.start.col),
                            (value_pos.start.line, start),
                        ));
                    }
                }
            }
            assert_eq!(expected.len(), count, "point resolver: {case}");
            expected.sort();
            assert_eq!(type_refs(&ast, &table, &rules, path), expected, "{case}");
        }
    }

    const RULES: &str = r#"
types = {
    type[scripted_effect] = { path = "game/common/scripted_effects" }
    type[decision] = { path = "game/common/decisions" }
}
decision = {
    complete_effect = { alias_name[effect] = alias_match_left[effect] }
}
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
alias[effect:<scripted_effect>] = yes
alias[effect:log] = scalar
"#;

    fn indexed(files: &[(&str, &str, &str)]) -> InfoService {
        let table = StringTable::new();
        let rules = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let mut svc = InfoService::new();
        for &(uri, logical_path, source) in files {
            svc.index_file_with_path(
                uri,
                &parse_string(source, &table),
                &table,
                &rules,
                logical_path,
            );
        }
        svc
    }

    #[test]
    fn the_block_around_decisions_is_a_use_of_their_category() {
        let table = StringTable::new();
        let schema = r#"
            types = {
                type[decision_category] = { path = "common/decisions/categories" }
                type[decision] = { path = "common/decisions" path_strict = yes skip_root_key = any }
                type[idea] = { path = "common/ideas" }
            }
            decision = { unlock = <decision_category> }
        "#;
        let rules = ast_to_ruleset(&parse_string(schema, &table), &table);
        let mut service = InfoService::new();
        for (path, source) in [
            ("common/decisions/categories/a.txt", "economy = { }\n"),
            (
                "common/decisions/a.txt",
                "economy = {\n\
                 a_decision = { unlock = economy }\n\
                 economy = { }\n\
                 }\n\
                 economy = { }\n\
                 economy_two = { }\n\
                 \"economy\" = { }\n",
            ),
            ("common/ideas/a.txt", "economy = { }\n"),
        ] {
            let ast = parse_string(source, &table);
            service.index_file_with_path(path, &ast, &table, &rules, path);
        }
        assert_eq!(
            uses(&service, "decision_category", "economy"),
            [1, 2, 5, 7].map(|line| ("common/decisions/a.txt".to_string(), line))
        );
    }

    #[test]
    fn a_scripted_effect_call_is_a_use_and_its_definition_is_not() {
        let service = indexed(&[
            (
                "e.txt",
                "common/scripted_effects/e.txt",
                "my_se = { log = hi }\nmy_caller = { my_se = yes }\n",
            ),
            (
                "d.txt",
                "common/decisions/d.txt",
                "my_dec = {\n    complete_effect = {\n        my_se = yes\n    }\n}\n",
            ),
        ]);
        let sites: Vec<_> = service
            .uses_of("scripted_effect", "my_se")
            .map(|UseSite { file, key, value }| {
                assert_eq!((key.line, key.col), (value.line, value.col));
                (file.to_string(), key.line, key.col)
            })
            .collect();
        assert_eq!(
            sites,
            [("e.txt".to_string(), 2, 14), ("d.txt".to_string(), 3, 8)]
        );
    }

    #[test]
    fn a_name_change_matters_to_open_buffers_only_if_some_key_has_the_name() {
        let effects = "common/scripted_effects/e.txt";
        let mut service = indexed(&[
            ("caller.txt", "common/decisions/d.txt", "MY_SE = yes\n"),
            ("other.txt", effects, "unused = { log = hi }\n"),
        ]);
        service.type_index.take_instance_name_changes();
        let definition = |name: &str| {
            HashMap::from([(
                "scripted_effect".to_string(),
                vec![TypeInstance {
                    name: name.to_string(),
                    location: SourceLocation {
                        line: 1,
                        col: 0,
                        end: (1, 0),
                    },
                    primary_loc_key: None,
                    required_loc_keys: Vec::new(),
                }],
            )])
        };

        let index = Arc::make_mut(&mut service.type_index);
        index.merge("new.txt", definition("nobody_calls_it"));
        assert!(!service.take_key_name_changes());

        let index = Arc::make_mut(&mut service.type_index);
        index.merge("new.txt", definition("my_se"));
        let snapshot = Arc::clone(&service.type_index);
        assert!(service.take_key_name_changes());
        assert!(!service.take_key_name_changes(), "a change counts once");
        assert!(Arc::ptr_eq(&snapshot, &service.type_index));
        drop(snapshot);

        // The same exports again are no change.
        let index = Arc::make_mut(&mut service.type_index);
        index.begin_file_replacement("new.txt");
        index.remove_file("new.txt");
        index.merge("new.txt", definition("my_se"));
        index.finish_file_replacement("new.txt");
        assert!(!service.take_key_name_changes());

        Arc::make_mut(&mut service.type_index).remove_file("new.txt");
        assert!(service.take_key_name_changes());
    }

    #[test]
    fn a_call_is_a_use_whenever_its_definition_comes_or_goes() {
        let table = StringTable::new();
        let rules = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let mut service = indexed(&[("caller.txt", "common/decisions/d.txt", "my_se = yes\n")]);
        for _ in 0..2 {
            assert_eq!(uses(&service, "scripted_effect", "my_se"), []);
            assert!(service.file_reference_sites("caller.txt").is_empty());

            service.index_file_with_path(
                "e.txt",
                &parse_string("my_se = { log = hi }\n", &table),
                &table,
                &rules,
                "common/scripted_effects/e.txt",
            );
            assert_eq!(
                uses(&service, "scripted_effect", "my_se"),
                [("caller.txt".to_string(), 1)]
            );
            assert_eq!(service.file_reference_sites("caller.txt").len(), 1);
            service.clear_file("e.txt");
        }
    }

    #[test]
    fn a_key_that_the_rules_name_is_no_use() {
        let service = indexed(&[(
            "e.txt",
            "common/scripted_effects/e.txt",
            "log = { log = hi }\nmy_se = { log = hi }\n",
        )]);
        assert_eq!(uses(&service, "scripted_effect", "log"), []);
        assert_eq!(uses(&service, "scripted_effect", "my_se"), []);
    }

    /// `<building> = int` and `alias[trigger:<building>]` both take the key, and a name that
    /// the rules spell out somewhere is no key for the alias.
    #[test]
    fn a_key_that_a_rule_and_an_alias_take_is_one_use() {
        let table = StringTable::new();
        let schema = r#"
            types = {
                type[building] = { path = "buildings" }
                type[state] = { path = "states" }
            }
            building = { }
            state = {
                buildings = { <building> = int }
                limit = { alias_name[trigger] = alias_match_left[trigger] }
            }
            alias[trigger:<building>] = int
            alias[trigger:dam] = int
        "#;
        let rules = ast_to_ruleset(&parse_string(schema, &table), &table);
        let mut service = InfoService::new();
        for (path, source) in [
            ("buildings/a.txt", "mill = { }\ndam = { }\n"),
            (
                "states/a.txt",
                "a = {\nbuildings = { mill = 1 dam = 1 }\nlimit = { mill = 1 dam = 1 }\n}\n",
            ),
        ] {
            service.index_file_with_path(path, &parse_string(source, &table), &table, &rules, path);
        }
        let used = |lines: &[u32]| {
            lines
                .iter()
                .map(|line| ("states/a.txt".to_string(), *line))
                .collect::<Vec<_>>()
        };
        assert_eq!(uses(&service, "building", "mill"), used(&[2, 3]));
        assert_eq!(uses(&service, "building", "dam"), used(&[2]));
        assert_eq!(service.file_reference_sites("states/a.txt").len(), 3);
    }

    /// The name behind a prefix is a use in a value and in a key, whatever scope or default
    /// value stands around it. Names are the same in any spelling.
    #[test]
    fn a_name_behind_a_prefix_is_a_use_in_values_and_keys() {
        let table = StringTable::new();
        let schema = r#"
            types = {
                type[party] = { path = "parties" }
                type[building] = { path = "buildings" }
                type[project] = { path = "projects" }
                type[action] = { path = "actions" }
            }
            party = { }
            building = { }
            project = { }
            action = { alias_name[effect] = alias_match_left[effect] }
            alias[effect:log] = scalar
            alias[effect:sp:<project>] = { alias_name[effect] = alias_match_left[effect] }
            alias[effect:value_field] = scalar
            alias[effect:<building>_cost] = scalar
            links = { sp = { from_data = yes prefix = sp: data_source = <project> } }
            enums = { enum[modifier] = { <building>_cost speed } }
            values = { value[variable] = { popularity@<party> modifier@enum[modifier] } }
        "#;
        let rules = ast_to_ruleset(&parse_string(schema, &table), &table);
        let action = "act = {\n\
            log = popularity@left\n\
            log = \"ROOT.Popularity@LEFT?0\"\n\
            popularity@left = 1\n\
            var:popularity@Left^1 = 1\n\
            my_popularity@left = 1\n\
            log = left\n\
            log = sp:laser\n\
            SP:laser = { \"sp:LASER\" = { } }\n\
            log = modifier@mill_cost\n\
            ROOT.modifier@mill_cost = 1\n\
            mill_cost = 1\n\
            log = mill_cost\n\
        }\n";
        let ast = parse_string(action, &table);
        let mut service = InfoService::new();
        for (path, source) in [
            ("parties/a.txt", "Left = { }\n"),
            ("buildings/a.txt", "mill = { }\n"),
            ("projects/a.txt", "laser = { }\n"),
        ] {
            service.index_file_with_path(path, &parse_string(source, &table), &table, &rules, path);
        }
        service.index_file_with_path("act.txt", &ast, &table, &rules, "actions/a.txt");
        let mut current = service.current_uses(&rules);
        current.add("act.txt", &ast, &table, &rules, "actions/a.txt");

        let places = |sites: &mut dyn Iterator<Item = UseSite>| {
            let mut places: Vec<_> = sites
                .map(|site| (site.value.line, site.value.col))
                .collect();
            places.sort_unstable();
            places
        };
        let party = vec![(2, 17), (3, 23), (4, 11), (5, 15)];
        let project = vec![(8, 9), (9, 3), (9, 17)];
        let building = vec![(10, 15), (11, 14), (12, 0)];
        let mut by_name = Vec::new();
        for (kind, name, expected) in [
            ("party", "left", party),
            ("project", "laser", project),
            ("building", "mill", building),
        ] {
            assert_eq!(places(&mut service.uses_of(kind, name)), expected, "{kind}");
            let open = &mut service.current_uses_of(&current, kind, name);
            assert_eq!(places(open), expected, "{kind} as it is now");
            by_name.extend(expected.into_iter().map(|place| (kind.to_string(), place)));
        }
        let mut by_file: Vec<_> = service
            .file_reference_sites("act.txt")
            .into_iter()
            .map(|found| {
                (
                    found.type_name,
                    (found.site.value.line, found.site.value.col),
                )
            })
            .collect();
        by_file.sort();
        by_name.sort();
        assert_eq!(by_file, by_name);

        // The same names, found from the text of one place.
        let collector = service.file_collector(&rules);
        for (raw, is_key, expected) in [
            ("popularity@left", false, Some(("party", "left", 11))),
            (
                "\"ROOT.Popularity@LEFT?0\"",
                false,
                Some(("party", "LEFT", 17)),
            ),
            ("SP:laser", true, Some(("project", "laser", 3))),
            (
                "ROOT.modifier@mill_cost",
                false,
                Some(("building", "mill", 14)),
            ),
            ("mill_cost", true, Some(("building", "mill", 0))),
            ("mill_cost", false, None),
            ("left", true, None),
        ] {
            let mut found = collector.names_in_text(&rules, raw, is_key);
            let first = found.next().map(|it| (it.type_name, it.name, it.start));
            assert_eq!(first, expected, "{raw}");
            assert_eq!(found.next(), None, "{raw}");
        }
    }

    /// A key names an instance in any case, but the text around the name only in its
    /// own, and the same key can name an instance of two types.
    #[test]
    fn looking_up_a_name_and_listing_a_file_find_the_same_keys() {
        let table = StringTable::new();
        let rules = RULES.replace(
            "alias[effect:log]",
            "alias[effect:pre_<scripted_effect>_post] = yes
             alias[effect:pre_<decision>_post] = yes
             alias[effect:log]",
        );
        let rules = ast_to_ruleset(&parse_string(&rules, &table), &table);
        let mut service = InfoService::new();
        for (uri, path, source) in [
            (
                "effects.txt",
                "common/scripted_effects/e.txt",
                "foo = { log = hi }\npre_foo_post = { FOO = yes }\n",
            ),
            (
                "decisions.txt",
                "common/decisions/d.txt",
                "Foo = { complete_effect = {\n\
                    pre_FOO_post = yes\n\
                    Pre_foo_post = yes\n\
                    pre__post = yes\n\
                    pre_bar_post = yes\n\
                    foo = yes\n\
                } }\n",
            ),
        ] {
            let ast = parse_string(source, &table);
            service.index_file_with_path(uri, &ast, &table, &rules, path);
        }

        let mut by_name = Vec::new();
        for (kind, name) in [
            ("scripted_effect", "foo"),
            ("scripted_effect", "pre_foo_post"),
            ("decision", "foo"),
        ] {
            by_name.extend(service.uses_of(kind, name).map(|site| {
                let (line, col) = (site.value.line, site.value.col);
                (kind.to_string(), name.to_string(), site.file, line, col)
            }));
        }
        by_name.sort();
        let mut by_file: Vec<_> = ["effects.txt", "decisions.txt"]
            .into_iter()
            .flat_map(|uri| service.file_reference_sites(uri))
            .map(|found| {
                let (line, col) = (found.site.value.line, found.site.value.col);
                let name = found.name.to_ascii_lowercase();
                (found.type_name, name, found.site.file, line, col)
            })
            .collect();
        by_file.sort();
        assert_eq!(by_name, by_file);

        let found: Vec<_> = by_name
            .iter()
            .map(|(kind, name, file, line, col)| (&**kind, &**name, &**file, *line, *col))
            .collect();
        assert_eq!(
            found,
            [
                ("decision", "foo", "decisions.txt", 2, 4),
                ("decision", "foo", "effects.txt", 2, 4),
                ("scripted_effect", "foo", "decisions.txt", 1, 0),
                ("scripted_effect", "foo", "decisions.txt", 2, 4),
                ("scripted_effect", "foo", "decisions.txt", 6, 0),
                ("scripted_effect", "foo", "effects.txt", 2, 4),
                ("scripted_effect", "foo", "effects.txt", 2, 17),
                ("scripted_effect", "pre_foo_post", "decisions.txt", 2, 0),
                ("scripted_effect", "pre_foo_post", "decisions.txt", 3, 0),
            ]
        );
    }

    #[test]
    fn after_a_ruleset_reload_only_its_own_patterns_make_a_key_a_use() {
        let table = StringTable::new();
        let old_rules = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let reloaded = RULES.replace("alias[effect:<scripted", "alias[effect:do_<scripted");
        let new_rules = ast_to_ruleset(&parse_string(&reloaded, &table), &table);
        let definition = parse_string("my_se = { log = hi }\n", &table);
        let bare_call = parse_string("my_se = yes\n", &table);
        let prefixed_call = parse_string("do_my_se = yes\n", &table);

        // Collected under the old patterns, which take any key, and merged
        // after the reload.
        let mut svc = InfoService::new();
        let stale = svc.file_collector(&old_rules).collect(
            "stale.txt",
            &bare_call,
            &table,
            &old_rules,
            "common/decisions/stale.txt",
            CollectedTypeInstances {
                instances: collect_type_instances(
                    &old_rules,
                    &bare_call,
                    "common/decisions/stale.txt",
                    &table,
                ),
                ..CollectedTypeInstances::default()
            },
        );
        svc.update_ruleset_data(HashSet::new());
        for (uri, ast, logical_path) in [
            ("e.txt", &definition, "common/scripted_effects/e.txt"),
            ("bare.txt", &bare_call, "common/decisions/bare.txt"),
            ("caller.txt", &prefixed_call, "common/decisions/caller.txt"),
        ] {
            svc.index_file_with_path(uri, ast, &table, &new_rules, logical_path);
        }
        assert!(!svc.merge_collected_file(stale, false));
        assert_eq!(
            uses(&svc, "scripted_effect", "my_se"),
            [("caller.txt".to_string(), 1)]
        );
    }
}
