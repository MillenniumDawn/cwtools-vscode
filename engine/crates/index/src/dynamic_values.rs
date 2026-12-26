use crate::dec_ref;
use std::collections::HashMap;
use std::sync::Arc;

use rustc_hash::FxHashMap;

use cwtools_parser::ast::{Arena, Child, Leaf, ParsedFile, SourceRange, Value};
use cwtools_parser::unquote;
use cwtools_rules::rules_types::{
    ComplexEnumNameTree, ComplexEnumNameTreeEntry, RuleSet, SCRIPTED_EFFECT_PARAMS, ValueSetBlock,
};
use cwtools_string_table::string_table::{StringId, StringTable};

use crate::{leaf_value_string, path_contains_segment, path_matcher};

type NameValuePair = (Arc<str>, Arc<str>);

#[derive(Debug, Clone, Default)]
pub struct NamedValueIndex {
    by_name: FxHashMap<Arc<str>, FxHashMap<Arc<str>, usize>>,
    per_file: FxHashMap<String, Vec<NameValuePair>>,
}

impl NamedValueIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn merge_file(&mut self, file_uri: &str, items: HashMap<String, Vec<String>>) {
        self.remove_file(file_uri);
        let mut flat: Vec<(Arc<str>, Arc<str>)> = Vec::new();
        for (name, values) in items {
            if values.is_empty() {
                continue;
            }
            // One allocation per distinct name and per distinct value: a file
            // that repeats a flag another file already set shares its string.
            let name_arc = match self.by_name.get_key_value(name.as_str()) {
                Some((existing, _)) => Arc::clone(existing),
                None => Arc::from(name.as_str()),
            };
            let vals = self.by_name.entry(Arc::clone(&name_arc)).or_default();
            for v in values {
                let val_arc = match vals.get_key_value(v.as_str()) {
                    Some((existing, _)) => Arc::clone(existing),
                    None => Arc::from(v.as_str()),
                };
                *vals.entry(Arc::clone(&val_arc)).or_insert(0) += 1;
                flat.push((Arc::clone(&name_arc), val_arc));
            }
        }
        if !flat.is_empty() {
            self.per_file.insert(file_uri.to_string(), flat);
        }
    }

    pub fn remove_file(&mut self, file_uri: &str) {
        let Some(flat) = self.per_file.remove(file_uri) else {
            return;
        };
        for (name, v) in flat {
            if let Some(vals) = self.by_name.get_mut(name.as_ref()) {
                dec_ref(vals, v.as_ref());
                if vals.is_empty() {
                    self.by_name.remove(name.as_ref());
                }
            }
        }
    }

    pub fn values(&self, name: &str) -> impl Iterator<Item = &str> {
        self.by_name
            .get(name)
            .into_iter()
            .flat_map(|m| m.keys().map(Arc::as_ref))
    }

    pub fn contains(&self, name: &str, value: &str) -> bool {
        self.by_name
            .get(name)
            .is_some_and(|m| m.contains_key(value))
    }

    /// The names that have the value `value`.
    pub fn names_with(&self, value: &str) -> impl Iterator<Item = &str> {
        self.by_name
            .iter()
            .filter(move |(_, vals)| vals.contains_key(value))
            .map(|(name, _)| name.as_ref())
    }

    /// The files whose content gave `name` the value `value`, in any case, sorted.
    pub fn files_with(&self, name: &str, value: &str) -> Vec<&str> {
        let mut files: Vec<&str> = self
            .per_file
            .iter()
            .filter(|(_, flat)| {
                flat.iter()
                    .any(|(n, v)| n.as_ref() == name && v.eq_ignore_ascii_case(value))
            })
            .map(|(file, _)| file.as_str())
            .collect();
        files.sort_unstable();
        files
    }

    /// Each name and value that `file_uri` adds, with repeats.
    pub fn values_in_file<'a>(
        &'a self,
        file_uri: &str,
    ) -> impl Iterator<Item = (&'a str, &'a str)> + use<'a> {
        let values = self.per_file.get(file_uri).into_iter().flatten();
        values.map(|(name, value)| (name.as_ref(), value.as_ref()))
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    pub fn export(&self) -> Vec<(String, Vec<String>)> {
        self.by_name
            .iter()
            .map(|(name, vals)| {
                (
                    name.as_ref().to_string(),
                    vals.keys().map(|v| v.as_ref().to_string()).collect(),
                )
            })
            .collect()
    }
}

/// The leaves of `file` that add `name` to the value set `set`, in file order: each
/// `set_country_flag = my_flag`, or `name = my_option` where a type's `name` fills the set.
pub fn value_set_sites(
    file: &ParsedFile,
    ruleset: &RuleSet,
    table: &StringTable,
    set: &str,
    name: &str,
) -> Vec<SourceRange> {
    fn fields_for<'a>(block: &'a ValueSetBlock, set: &str, out: &mut Vec<&'a str>) {
        let fields = block.fields.iter().filter(|(_, ns)| ns == set);
        out.extend(fields.map(|(field, _)| field.as_str()));
        for (_, nested) in &block.blocks {
            fields_for(nested, set, out);
        }
    }
    let mut type_fields = Vec::new();
    for block in ruleset.type_value_set_fields().values() {
        fields_for(block, set, &mut type_fields);
    }
    let mut added = HashMap::new();
    let mut sites: Vec<SourceRange> = file
        .arena
        .leaves
        .iter()
        .filter(|leaf| {
            added.clear();
            value_set_leaf(leaf, file, ruleset, table, &mut added);
            if type_fields
                .iter()
                .any(|field| key_matches(table, leaf.key.normal, field))
            {
                let value = leaf_value_string(&leaf.value, table);
                push_member(&mut added, set.to_string(), &value);
            }
            added
                .get(set)
                .is_some_and(|names| names.iter().any(|n: &String| n.eq_ignore_ascii_case(name)))
        })
        .map(|leaf| leaf.pos)
        .collect();
    sites.sort_unstable_by_key(|site| (site.start.line, site.start.col));
    sites
}

pub fn collect_complex_enum_values(
    ruleset: &RuleSet,
    parsed: &ParsedFile,
    logical_path: &str,
    table: &StringTable,
) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let matches_path = path_matcher(logical_path);
    for def in &ruleset.complex_enums {
        if !matches_path(&def.path_options) {
            continue;
        }
        let mut values = Vec::new();
        if def.start_from_root {
            walk_name_tree(
                &def.name_tree,
                &parsed.root_children,
                parsed,
                table,
                &mut values,
            );
        } else {
            for child in &parsed.root_children {
                if let Child::Leaf(idx) = child
                    && let Value::Clause(ch) = &parsed.arena.leaves[*idx as usize].value
                {
                    walk_name_tree(&def.name_tree, ch, parsed, table, &mut values);
                }
            }
        }
        if !values.is_empty() {
            out.entry(def.name.clone()).or_default().extend(values);
        }
    }
    if ruleset.supplies_scripted_effect_params() && is_scripted_effect_file(logical_path) {
        let mut params = Vec::new();
        collect_scripted_effect_params(&parsed.root_children, parsed, table, &mut params);
        params.sort_unstable();
        params.dedup();
        if !params.is_empty() {
            out.insert(SCRIPTED_EFFECT_PARAMS.to_string(), params);
        }
    }
    out
}

fn is_scripted_effect_file(logical_path: &str) -> bool {
    let path = logical_path.replace('\\', "/").to_ascii_lowercase();
    ["common/scripted_effects", "common/scripted_triggers"]
        .iter()
        .any(|dir| path_contains_segment(&path, dir))
}

/// Names between each `$` pair in every key and scalar below `children`, and the
/// name in each `[[NAME]` or `[[!NAME]` conditional block header: the parameters
/// a call to the effect or trigger can pass. `$NAME|default$` names `NAME`.
fn collect_scripted_effect_params(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
    out: &mut Vec<String>,
) {
    for child in children {
        let (key, value) = match child {
            Child::Leaf(idx) => {
                let leaf = &ast.arena.leaves[*idx as usize];
                (Some(leaf.key.normal), &leaf.value)
            }
            Child::LeafValue(idx) => (None, &ast.arena.leaf_values[*idx as usize].value),
            Child::Comment(_) => continue,
            Child::ConditionalParam(idx) => {
                // The name in a `[[NAME]` / `[[!NAME]` header is a parameter of
                // its own (#1205).
                if let Some(name) = ast.arena.conditional_params[*idx as usize].name {
                    table.with_string(name.normal, |text| out.push(text.to_string()));
                }
                continue;
            }
        };
        if let Some(key) = key {
            table.with_string(key, |text| push_param_names(text, out));
        }
        match value {
            Value::Clause(inner) => collect_scripted_effect_params(inner, ast, table, out),
            Value::String(t) | Value::QString(t) => {
                table.with_string(t.normal, |text| push_param_names(text, out));
            }
            _ => {}
        }
    }
}

fn push_param_names(text: &str, out: &mut Vec<String>) {
    let mut rest = text;
    while let Some((_, after_open)) = rest.split_once('$') {
        let Some((name, after_close)) = after_open.split_once('$') else {
            break;
        };
        let name = name.split('|').next().unwrap_or(name);
        if !name.is_empty() {
            out.push(name.to_string());
        }
        rest = after_close;
    }
}

/// The name that `raw` sets or reads in the value set `ns`: the part before an `@`, and of an
/// array neither its index nor the scope that holds it. A `global.` stays, because every
/// reader writes it too. The flag `my_flag@ROOT` is `my_flag@`, and one whose `@` the game
/// leaves alone keeps all of its text.
pub fn member_name<'a>(ns: &str, raw: &'a str) -> &'a str {
    let raw = unquote(raw);
    let (name, target) = raw.split_once('@').unwrap_or((raw, ""));
    let is_date = target.starts_with(|c: char| c.is_ascii_digit());
    if ns.ends_with("_flag") && !is_date {
        return if target.is_empty() || stays_in_flag(target) {
            raw
        } else {
            &raw[..=name.len()]
        };
    }
    if ns != "array" {
        return name;
    }
    let name = name.split(['^', '?']).next().unwrap_or_default();
    // `[ROOT.GetTag]_array` has no scope in front.
    let fixed = name.split('[').next().unwrap_or_default();
    let (scope, _) = name.split_at(fixed.rfind(['.', ':']).map_or(0, |at| at + 1));
    if scope.eq_ignore_ascii_case("global.") {
        name
    } else {
        &name[scope.len()..]
    }
}

/// Whether HOI4 keeps the `target` of `my_flag@target` as text. It replaces a scope that ends the
/// name, but neither a tag, as in `my_flag@GER`, nor a scope in the middle, as in
/// `my_flag@ROOT_done`.
fn stays_in_flag(target: &str) -> bool {
    let (word, rest) = target.split_at(target.find('_').unwrap_or(target.len()));
    let is_capital_or_digit = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit();
    let is_tag = word.len() == 3 && word.bytes().all(is_capital_or_digit);
    let is_scope = ["ROOT", "THIS", "FROM", "PREV"]
        .iter()
        .any(|scope| word.eq_ignore_ascii_case(scope));
    is_tag || (is_scope && !rest.is_empty())
}

pub(crate) fn push_member(out: &mut HashMap<String, Vec<String>>, ns: String, raw: &str) {
    let name = member_name(&ns, raw);
    if !name.is_empty() {
        let name = name.to_string();
        out.entry(ns).or_default().push(name);
    }
}

/// Whether `leaf` is a HOI4 `meta_effect`, whose `text` runs with parameters filled in.
pub(crate) fn is_meta_effect(leaf: &Leaf, table: &StringTable) -> bool {
    table.with_string(leaf.key.lower, |key| key == "meta_effect") == Some(true)
}

/// Fills the parameters of a `meta_effect` into the names that its `text` adds to `sets`: with
/// `TAG = "[ROOT.GetTag]"`, `[TAG]_REB` is `[ROOT.GetTag]_REB`. The game reads a word without
/// quotes as a variable, so `[YEAR]` can be anything with `YEAR = my_variable`.
pub(crate) fn fill_parameters(
    meta_effect: &[Child],
    arena: &Arena,
    table: &StringTable,
    sets: &mut HashMap<String, Vec<String>>,
) {
    for child in meta_effect {
        let Child::Leaf(idx) = child else { continue };
        let leaf = &arena.leaves[*idx as usize];
        if !matches!(leaf.value, Value::QString(_) | Value::Int(_)) {
            continue;
        }
        let key = table.get_string(leaf.key.normal).unwrap_or_default();
        let (parameter, value) = (format!("[{key}]"), leaf_value_string(&leaf.value, table));
        for (set, names) in &mut *sets {
            for name in names.iter_mut().filter(|name| name.contains(&parameter)) {
                // The value may have a scope, as in `FLAG = "my_flag@ROOT"`.
                let filled = name.replace(&parameter, unquote(&value));
                *name = member_name(set, &filled).to_string();
            }
        }
    }
}

fn push_unquoted_key(out: &mut Vec<String>, table: &StringTable, id: StringId) {
    if let Some(k) = table.get_string(id) {
        out.push(unquote(&k).to_string());
    }
}

fn key_matches(table: &StringTable, id: StringId, key: &str) -> bool {
    key == "scalar"
        || table
            .with_string(id, |s| s.eq_ignore_ascii_case(key))
            .unwrap_or(false)
}

/// Walk one level of a complex-enum name tree against `children`, capturing member
/// names per the marker forms (node key, scalar key, `is_name` value, bare value).
fn walk_name_tree(
    tree: &ComplexEnumNameTree,
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
    out: &mut Vec<String>,
) {
    let ComplexEnumNameTree::Entries(entries) = tree else {
        return;
    };
    for entry in entries {
        match entry {
            ComplexEnumNameTreeEntry::Node {
                key,
                children: inner,
            } => {
                for child in children {
                    let Child::Leaf(idx) = child else { continue };
                    let leaf = &ast.arena.leaves[*idx as usize];
                    let Value::Clause(sub) = &leaf.value else {
                        continue;
                    };
                    if key == "enum_name" {
                        push_unquoted_key(out, table, leaf.key.normal);
                    } else if key_matches(table, leaf.key.normal, key) {
                        walk_name_tree(inner, sub, ast, table, out);
                    }
                }
            }
            ComplexEnumNameTreeEntry::Leaf { key, is_name } => {
                for child in children {
                    let Child::Leaf(idx) = child else { continue };
                    let leaf = &ast.arena.leaves[*idx as usize];
                    if matches!(leaf.value, Value::Clause(_)) {
                        continue;
                    }
                    if *is_name {
                        if key_matches(table, leaf.key.normal, key)
                            && let Value::String(t) | Value::QString(t) = &leaf.value
                            && let Some(v) = table.get_string(t.normal)
                        {
                            out.push(unquote(&v).to_string());
                        }
                    } else if key == "enum_name" {
                        push_unquoted_key(out, table, leaf.key.normal);
                    }
                }
            }
            ComplexEnumNameTreeEntry::BareName => {
                for child in children {
                    let Child::LeafValue(idx) = child else {
                        continue;
                    };
                    let lv = &ast.arena.leaf_values[*idx as usize];
                    if let Value::String(t) | Value::QString(t) = &lv.value
                        && let Some(v) = table.get_string(t.normal)
                    {
                        out.push(unquote(&v).to_string());
                    }
                }
            }
        }
    }
}

/// Takes a value set, a name as written and its place.
pub(crate) type AddName<'a> = dyn FnMut(&str, &str, SourceRange) + 'a;

/// Pass on the names that `children` give the value sets of `block`, at any depth.
pub(crate) fn collect_value_set_block(
    block: &ValueSetBlock,
    children: &[Child],
    arena: &Arena,
    table: &StringTable,
    add: &mut AddName,
) {
    for child in children {
        let Child::Leaf(idx) = child else { continue };
        let leaf = &arena.leaves[*idx as usize];
        let (Value::String(t) | Value::QString(t)) = &leaf.value else {
            continue;
        };
        let ns = table
            .with_string(leaf.key.normal, |key| {
                block
                    .fields
                    .iter()
                    .find(|(field, _)| key.eq_ignore_ascii_case(field))
                    .map(|(_, ns)| ns)
            })
            .flatten();
        if let Some(ns) = ns {
            table.with_string(t.normal, |v| add(ns, v, leaf.pos));
        }
    }
    collect_indirect_names(block, children, arena, table, add);
}

/// `collect_value_set_block` without the direct fields: only keys and list items that are names
/// themselves, such as `my_array` in `add_to_array = { my_array = 1 }`, and nested blocks.
fn collect_indirect_names(
    block: &ValueSetBlock,
    children: &[Child],
    arena: &Arena,
    table: &StringTable,
    add: &mut AddName,
) {
    for child in children {
        if let Child::LeafValue(idx) = child {
            let item = &arena.leaf_values[*idx as usize];
            if let Value::String(t) | Value::QString(t) = &item.value {
                for ns in &block.items {
                    table.with_string(t.normal, |v| add(ns, v, item.pos));
                }
            }
        }
        let Child::Leaf(idx) = child else { continue };
        let leaf = &arena.leaves[*idx as usize];
        if let Some(ns) = &block.keys {
            table.with_string(leaf.key.normal, |key| {
                if !block.is_named(key) {
                    add(ns, key, leaf.pos);
                }
            });
        }
        let Value::Clause(sub) = &leaf.value else {
            continue;
        };
        for (key, nested) in &block.blocks {
            let matches = table.with_string(leaf.key.normal, |k| match key {
                Some(key) => k.eq_ignore_ascii_case(key),
                None => !block.is_named(k),
            });
            if matches == Some(true) {
                collect_value_set_block(nested, sub, arena, table, add);
            }
        }
    }
}

/// Add the names HOI4 gives the advisors of a `generate_character` block:
/// `<token_base>_<idea_token>`, with the slot in place of a missing token.
fn collect_generated_advisors(
    children: &[Child],
    arena: &Arena,
    table: &StringTable,
    out: &mut HashMap<String, Vec<String>>,
) {
    let text = |children: &[Child], key: &str| {
        children.iter().find_map(|child| {
            let Child::Leaf(idx) = child else { return None };
            let leaf = &arena.leaves[*idx as usize];
            let (Value::String(t) | Value::QString(t)) = &leaf.value else {
                return None;
            };
            key_matches(table, leaf.key.normal, key)
                .then(|| table.with_string(t.normal, |v| unquote(v).to_string()))
                .flatten()
        })
    };
    let Some(base) = text(children, "token_base") else {
        return;
    };
    for clause in children.iter().filter_map(|c| arena.keyed_clause(c)) {
        if key_matches(table, clause.key.normal, "advisor")
            && let Some(token) =
                text(clause.children, "idea_token").or_else(|| text(clause.children, "slot"))
        {
            push_member(out, "advisor_token".to_string(), &format!("{base}_{token}"));
        }
    }
}

/// Capture a value-set member for one leaf whose key names a set. Returns the namespace so
/// the caller can skip a `variable` subtree; `None` means no set, or a loop such as
/// `for_each_loop`, which names a variable and holds effects (`crate::collect` relies on it).
pub(crate) fn value_set_leaf(
    leaf: &Leaf,
    ast: &ParsedFile,
    ruleset: &RuleSet,
    table: &StringTable,
    out: &mut HashMap<String, Vec<String>>,
) -> Option<String> {
    let effect = table
        .with_string(leaf.key.lower, |key| ruleset.value_set_effects().get(key))
        .flatten();
    let ns = effect.map(|effect| effect.set.clone());
    match (&leaf.value, ns.as_deref()) {
        (_, Some("variable")) => {}
        (Value::String(t) | Value::QString(t), Some(_)) => {
            // Other blocks can have a field of the same name, which only reads the set:
            // `division_template` in `delete_unit_template_and_units`.
            if let Some(set) = effect.and_then(|effect| effect.text_set.as_ref()) {
                table.with_string(t.normal, |v| push_member(out, set.clone(), v));
            }
        }
        (Value::Clause(sub), Some(n)) => {
            let nested = table
                .with_string(leaf.key.lower, |key| {
                    ruleset.value_set_effect_blocks().get(key)
                })
                .flatten();
            if let Some(block) = nested {
                collect_indirect_names(block, sub, &ast.arena, table, &mut |ns, name, _| {
                    push_member(out, ns.to_string(), name);
                });
                if key_matches(table, leaf.key.normal, "generate_character") {
                    collect_generated_advisors(sub, &ast.arena, table, out);
                }
            }
            // Block form: the member is the value of the child bound to
            // `value_set[ns]` in the rules (e.g. `flag`, `token_base`, `id`).
            let bindings = table
                .with_string(leaf.key.lower, |key| {
                    ruleset.value_set_effect_fields().get(key).cloned()
                })
                .flatten();
            if let Some(bindings) = bindings.filter(|b| !b.is_empty()) {
                // Capture every binding field's value into its declared set.
                // A single block can bind several sets (different keys → sets).
                for c in sub {
                    let Child::Leaf(cidx) = c else { continue };
                    let cl = &ast.arena.leaves[*cidx as usize];
                    let (Value::String(t) | Value::QString(t)) = &cl.value else {
                        continue;
                    };
                    for (field, field_ns) in &bindings {
                        if field_ns != "variable" && key_matches(table, cl.key.normal, field) {
                            table.with_string(t.normal, |v| push_member(out, field_ns.clone(), v));
                        }
                    }
                }
            } else {
                // No binding-field info: fall back to the fixed-key heuristic for the
                // common flag/name/token block shapes.
                const NAME_KEYS: &[&str] = &["flag", "name", "token", "var", "variable"];
                for c in sub {
                    let Child::Leaf(cidx) = c else { continue };
                    let cl = &ast.arena.leaves[*cidx as usize];
                    let is_name_key = table
                        .with_string(cl.key.normal, |s| {
                            NAME_KEYS.iter().any(|k| s.eq_ignore_ascii_case(k))
                        })
                        .unwrap_or(false);
                    if is_name_key
                        && let Value::String(t) | Value::QString(t) = &cl.value
                        && table
                            .with_string(t.normal, |v| push_member(out, n.to_string(), v))
                            .is_some()
                    {
                        break;
                    }
                }
            }
        }
        _ => {}
    }
    ns.filter(|n| {
        n != "variable"
            || !table
                .with_string(leaf.key.lower, |key| ruleset.effect_holds_effects(key))
                .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_converter::ast_to_ruleset;

    fn ruleset_from(cwt: &str, table: &StringTable) -> RuleSet {
        let parsed = parse_string(cwt, table);
        ast_to_ruleset(&parsed, table)
    }

    #[test]
    fn a_value_repeated_across_files_is_stored_once_and_outlives_one_file() {
        let items = || HashMap::from([("flag".to_string(), vec!["shared".to_string()])]);
        let mut index = NamedValueIndex::new();
        index.merge_file("a.txt", items());
        index.merge_file("b.txt", items());

        let (name_a, value_a) = &index.per_file["a.txt"][0];
        let (name_b, value_b) = &index.per_file["b.txt"][0];
        assert!(Arc::ptr_eq(name_a, name_b));
        assert!(Arc::ptr_eq(value_a, value_b));

        index.remove_file("a.txt");
        assert!(index.contains("flag", "shared"));
        index.remove_file("b.txt");
        assert!(index.is_empty());
    }

    #[test]
    fn complex_enums_share_one_path_only_when_there_are_probes() {
        use crate::path_match::NORMALIZATIONS;
        let table = StringTable::new();
        let file = parse_string("BRA = brazil", &table);
        let mut rules = ruleset_from(
            r#"enums = {
                complex_enum[tags] = { path = "game/common/tags" path_strict = yes path_file = tags.txt start_from_root = yes name = { enum_name = scalar } }
                complex_enum[other] = { path = "game/common/tags" path_extension = .gui start_from_root = yes name = { enum_name = scalar } }
            }"#,
            &table,
        );
        let path = r"DLC\pack/Common\Tags/TAGS.TXT";
        NORMALIZATIONS.set(0);
        let got = collect_complex_enum_values(&rules, &file, path, &table);
        assert_eq!(got, HashMap::from([("tags".into(), vec!["BRA".into()])]));
        assert_eq!(NORMALIZATIONS.get(), 1);
        rules.complex_enums.clear();
        NORMALIZATIONS.set(0);
        assert!(collect_complex_enum_values(&rules, &file, path, &table).is_empty());
        assert_eq!(NORMALIZATIONS.get(), 0);
    }

    #[test]
    fn complex_enum_bare_name_captures_values() {
        // The equipment_stat shape: descend a specific key, capture bare values.
        let table = StringTable::new();
        let rs = ruleset_from(
            r#"
enums = {
    complex_enum[equipment_stat] = {
        path = "game/common"
        path_file = "script_enums.txt"
        start_from_root = yes
        name = {
            script_enum_equipment_stat = {
                enum_name
            }
        }
    }
}
"#,
            &table,
        );
        let file = parse_string(
            "script_enum_equipment_stat = {\n\tbuild_cost_ic\n\treliability\n}\n",
            &table,
        );
        let got = collect_complex_enum_values(&rs, &file, "common/script_enums.txt", &table);
        let vals = got.get("equipment_stat").expect("collected");
        assert!(
            vals.contains(&"build_cost_ic".to_string()),
            "got {:?}",
            vals
        );
        assert!(vals.contains(&"reliability".to_string()));
    }

    #[test]
    fn complex_enum_name_in_key_scalar_captures_keys() {
        // The country_tags shape: `enum_name = scalar` captures leaf keys.
        let table = StringTable::new();
        let rs = ruleset_from(
            r#"
enums = {
    complex_enum[country_tags] = {
        path = "game/common/country_tags"
        start_from_root = yes
        name = {
            enum_name = scalar
        }
    }
}
"#,
            &table,
        );
        let file = parse_string(
            "BRA = \"countries/Brazil.txt\"\nGER = \"countries/Germany.txt\"\n",
            &table,
        );
        let got =
            collect_complex_enum_values(&rs, &file, "common/country_tags/00_tags.txt", &table);
        let vals = got.get("country_tags").expect("collected");
        assert!(vals.contains(&"BRA".to_string()), "got {:?}", vals);
        assert!(vals.contains(&"GER".to_string()));
    }

    #[test]
    fn complex_enum_scalar_wildcard_and_block_name() {
        // The idea_name shape: wildcard descend, `enum_name = {}` captures
        // clause keys; scalar siblings (designer = yes) are NOT captured.
        let table = StringTable::new();
        let rs = ruleset_from(
            r#"
enums = {
    complex_enum[idea_name] = {
        path = "game/common/ideas"
        name = {
            scalar = {
                enum_name = {
                }
            }
        }
    }
}
"#,
            &table,
        );
        let file = parse_string(
            "ideas = {\n\tcountry = {\n\t\tdesigner = yes\n\t\tmy_idea = { cost = 1 }\n\t}\n}\n",
            &table,
        );
        let got = collect_complex_enum_values(&rs, &file, "common/ideas/test.txt", &table);
        let vals = got.get("idea_name").expect("collected");
        assert!(vals.contains(&"my_idea".to_string()), "got {:?}", vals);
        assert!(!vals.contains(&"designer".to_string()), "got {:?}", vals);
    }

    const PARAMS_CALL_RULE: &str =
        "alias[effect:<scripted_effect>] = { enum[scripted_effect_params] = scalar }\n";

    fn scripted_effect_params(rule: &str, source: &str, logical_path: &str) -> Vec<String> {
        let table = StringTable::new();
        let rs = ruleset_from(rule, &table);
        let file = parse_string(source, &table);
        let mut got = collect_complex_enum_values(&rs, &file, logical_path, &table);
        let mut params = got.remove("scripted_effect_params").unwrap_or_default();
        params.sort();
        params
    }

    #[test]
    fn scripted_effect_params_are_the_dollar_names_in_scripted_files() {
        let source = "my_effect = {\n\tset_country_flag = $FLAG$\n\tif = {\n\t\tlimit = { $LIMIT_KEY$ = yes }\n\t\tcustom_tooltip = \"$TOOLTIP|none$ and $FLAG$\"\n\t}\n\t$NODE$ = { add_x = $AMOUNT$ }\n\tdangling = \"cost $5\"\n}\n";
        let expected = ["AMOUNT", "FLAG", "LIMIT_KEY", "NODE", "TOOLTIP"];
        for path in [
            "common/scripted_effects/a.txt",
            "common/scripted_triggers/b.txt",
            "Common\\Scripted_Effects\\c.txt",
            "dlc/dlc001/common/scripted_effects/d.txt",
            "/other/mod/common/scripted_triggers/e.txt",
        ] {
            assert_eq!(
                scripted_effect_params(PARAMS_CALL_RULE, source, path),
                expected,
                "{path}"
            );
        }
        for path in ["common/ideas/a.txt", "common/scripted_effects_old/a.txt"] {
            assert!(
                scripted_effect_params(PARAMS_CALL_RULE, source, path).is_empty(),
                "{path}"
            );
        }
    }

    #[test]
    fn scripted_effect_params_include_conditional_blocks() {
        // Both kinds of name count: block headers and `$` pairs, even when one
        // block contributes both (#1205).
        let source = "my_effect = {\n\t[[ONLY_COND] set_country_flag = yes ]\n\t[[!NEGATED]\n\t\tadd_x = 1\n\t]\n\tnested = { [[DEEP] add_y = 1 ] }\n\t[[BOTH] set_country_flag = $BOTH$ ]\n}\n";
        assert_eq!(
            scripted_effect_params(PARAMS_CALL_RULE, source, "common/scripted_triggers/a.txt"),
            ["BOTH", "DEEP", "NEGATED", "ONLY_COND"]
        );
    }

    #[test]
    fn scripted_effect_params_ignore_bracket_text_in_scalars_and_quotes() {
        // Only a parsed `[[NAME]` block names a parameter; `[[`-shaped text in
        // an ordinary value or a quoted string is not a block (#1205).
        let source = "my_effect = {\n\tflag = \"[[NOT_A_PARAM]\"\n\tbare = [[ALSO_NOT]\n\tplain = a]b\n\tnamed = $REAL$\n}\n";
        assert_eq!(
            scripted_effect_params(PARAMS_CALL_RULE, source, "common/scripted_triggers/a.txt"),
            ["REAL"]
        );
    }

    #[test]
    fn scripted_effect_params_are_left_to_a_config_that_defines_them() {
        let source = "my_effect = { set_country_flag = $FLAG$ }\n";
        let path = "common/scripted_effects/a.txt";
        let defined = format!(
            "{PARAMS_CALL_RULE}enums = {{ enum[scripted_effect_params] = {{ alpha beta }} }}\n"
        );
        assert!(scripted_effect_params(&defined, source, path).is_empty());
        let unused = "alias[effect:<scripted_effect>] = { amount = int }\n";
        assert!(scripted_effect_params(unused, source, path).is_empty());
    }

    #[test]
    fn value_set_members_scalar_block_and_datestamp() {
        let table = StringTable::new();
        let mut rs = ruleset_from(
            r#"
alias[effect:set_country_flag] = value_set[country_flag]
alias[effect:set_country_flag] = {
    flag = value_set[country_flag]
    value = int
}
"#,
            &table,
        );
        rs.reindex();
        let file = parse_string(
            "my_effect = {\n\tset_country_flag = simple_flag\n\tset_country_flag = stamped_flag@1936.1.1\n\tset_country_flag = { flag = block_flag value = 2 }\n}\n",
            &table,
        );
        let got = crate::collect_variables_and_value_sets(&file, &rs, &table, None).value_sets;
        let vals = got.get("country_flag").expect("collected");
        assert!(vals.contains(&"simple_flag".to_string()), "got {:?}", vals);
        assert!(vals.contains(&"stamped_flag".to_string()));
        assert!(vals.contains(&"block_flag".to_string()));
    }

    #[test]
    fn the_parameters_of_a_meta_effect_are_filled_into_its_names() {
        let table = StringTable::new();
        let rs = ruleset_from(
            "alias[effect:set_cosmetic_tag] = value_set[cosmetic_tag]\n\
             alias[effect:set_country_flag] = value_set[country_flag]\n\
             alias[effect:add_to_array] = { value_set[array] = scalar }\n",
            &table,
        );
        let file = parse_string(
            r#"my_effect = {
    meta_effect = {
        text = {
            if = {
                limit = { always = yes }
                set_cosmetic_tag = [TAG]_[KIND]_[LEVEL]
            }
            set_cosmetic_tag = [OTHER]_REB
            set_cosmetic_tag = union_[YEAR]
            set_country_flag = [FLAG]
            add_to_array = { [ARRAY] = THIS }
            meta_effect = { text = { set_cosmetic_tag = EFS_[TAG] } TAG = "GER" }
        }
        TAG = "[ROOT.GetTag]"
        KIND = "AUTH"
        LEVEL = 2
        YEAR = election_year
        FLAG = "my_flag@ROOT"
        ARRAY = "ROOT.my_array"
    }
}"#,
            &table,
        );
        let got = crate::collect_variables_and_value_sets(&file, &rs, &table, None).value_sets;
        let mut names = got["cosmetic_tag"].clone();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "EFS_GER",
                "[OTHER]_REB",
                "[ROOT.GetTag]_AUTH_2",
                "union_[YEAR]"
            ]
        );
        // Only a flag keeps its `@`, which stands for any scope.
        assert_eq!(got["country_flag"], ["my_flag@"]);
        assert_eq!(got["array"], ["my_array"]);
    }

    #[test]
    fn a_name_goes_into_every_set_its_field_fills() {
        let table = StringTable::new();
        let rs = ruleset_from(
            r#"
alias[gui:iconType] = {
    name = value_set[icon_name]
    name = value_set[gui_element_name]
}
"#,
            &table,
        );
        let file = parse_string(
            "guiTypes = { containerWindowType = { name = w iconType = { name = \"my_icon\" } } }\n",
            &table,
        );
        let got = crate::collect_variables_and_value_sets(&file, &rs, &table, None).value_sets;
        let icon = vec!["my_icon".to_string()];
        assert_eq!(
            got,
            HashMap::from([
                ("icon_name".to_string(), icon.clone()),
                ("gui_element_name".to_string(), icon),
            ])
        );
    }

    /// Stellaris gives a planet its flags in `planet = { flags = { ... } }`, but `planet = prev`
    /// elsewhere names no flag.
    #[test]
    fn a_block_outside_effects_does_not_make_its_key_fill_a_set() {
        let table = StringTable::new();
        let rs = ruleset_from(
            "alias[planet_initializer:planet] = { flags = { value_set[planet_flag] } }\n",
            &table,
        );
        let file = parse_string("e = { planet = prev }\n", &table);
        let got = crate::collect_variables_and_value_sets(&file, &rs, &table, None).value_sets;
        assert_eq!(got, HashMap::new());
    }

    #[test]
    fn value_set_member_in_a_block_nested_in_an_effect() {
        let table = StringTable::new();
        let rs = ruleset_from(
            r#"
alias[effect:add_advisor_role] = {
    activate = bool
    advisor = {
        idea_token = value_set[advisor_token]
    }
}
"#,
            &table,
        );
        let file = parse_string(
            "add_advisor_role = {\n\tactivate = yes\n\tadvisor = { idea_token = my_chief }\n}\n",
            &table,
        );
        let got = crate::collect_variables_and_value_sets(&file, &rs, &table, None).value_sets;
        assert_eq!(
            got.get("advisor_token"),
            Some(&vec!["my_chief".to_string()])
        );
    }

    #[test]
    fn a_field_named_like_an_effect_with_only_a_block_names_nothing() {
        // `division_template` in `create_unit` picks a template, it does not make one.
        let table = StringTable::new();
        let rs = ruleset_from(
            r#"
alias[effect:division_template] = { name = value_set[division_template_name] }
alias[effect:create_unit] = { division_template = value[division_template_name] }
"#,
            &table,
        );
        let file = parse_string(
            "division_template = { name = \"Made\" }\ncreate_unit = { division_template = \"Picked\" }\n",
            &table,
        );
        let got = crate::collect_variables_and_value_sets(&file, &rs, &table, None).value_sets;
        let made = HashMap::from([(
            "division_template_name".to_string(),
            vec!["Made".to_string()],
        )]);
        assert_eq!(got, made);
    }

    #[test]
    fn arrays_are_collected_from_both_forms_without_their_scope() {
        let table = StringTable::new();
        let rs = ruleset_from(
            r#"
alias[effect:add_to_array] = { array = value_set[array] value = scalar }
alias[effect:resize_array] = { value_set[array] = int value = int }
alias[effect:remove_from_array] = { value[array] = scalar }
"#,
            &table,
        );
        let file = parse_string(
            r#"
add_to_array = { array = ROOT.long_form value = 1 }
add_to_array = { array = global.members value = THIS }
resize_array = { short_form = 5 value = 0 }
resize_array = { var:my_card.scoped@FROM = 5 }
resize_array = { indexed^ROOT.num = 5 }
resize_array = { [ROOT.GetTag]_list = 5 }
remove_from_array = { read_only = 1 }
"#,
            &table,
        );
        let got = crate::collect_variables_and_value_sets(&file, &rs, &table, None).value_sets;
        assert_eq!(
            got["array"],
            [
                "long_form",
                "global.members",
                "short_form",
                "scoped",
                "indexed",
                "[ROOT.GetTag]_list"
            ]
        );
    }

    #[test]
    fn a_generated_advisor_is_named_after_its_character() {
        let table = StringTable::new();
        let rs = ruleset_from(
            r#"
alias[effect:generate_character] = {
    token_base = value_set[character_token]
    advisor = {
        slot = scalar
        idea_token = value_set[advisor_token]
    }
}
"#,
            &table,
        );
        let file = parse_string(
            "generate_character = {\n\ttoken_base = intel_head\n\tadvisor = { idea_token = advisor slot = political_advisor }\n}\ngenerate_character = {\n\tadvisor = { slot = \"army_chief\" }\n\ttoken_base = \"old_guard\"\n}\n",
            &table,
        );
        let got = crate::collect_variables_and_value_sets(&file, &rs, &table, None).value_sets;
        let tokens = got.get("advisor_token").expect("advisor_token collected");
        for name in ["intel_head_advisor", "old_guard_army_chief"] {
            assert!(tokens.contains(&name.to_string()), "{name}: {tokens:?}");
        }
    }

    #[test]
    fn value_set_member_under_nonobvious_block_key() {
        // The member lives under `token_base`, which is NOT one of the fixed NAME_KEYS
        // guesses, so the collector must read the field bound to `value_set[character_token]`
        // and must NOT capture the sibling `name = localisation` value as a token.
        let table = StringTable::new();
        let mut rs = ruleset_from(
            r#"
alias[effect:generate_character] = {
    token_base = value_set[character_token]
    name = localisation
}
"#,
            &table,
        );
        rs.reindex();
        let file = parse_string(
            "my_effect = {\n\tgenerate_character = {\n\t\ttoken_base = empowered_legislative\n\t\tname = NAME_x\n\t}\n}\n",
            &table,
        );
        let got = crate::collect_variables_and_value_sets(&file, &rs, &table, None).value_sets;
        let tokens = got
            .get("character_token")
            .expect("character_token collected");
        assert!(
            tokens.contains(&"empowered_legislative".to_string()),
            "token_base value must be collected, got {tokens:?}",
        );
        assert!(
            !tokens.contains(&"NAME_x".to_string()),
            "the name= sibling must not be collected as a token, got {tokens:?}",
        );
    }

    #[test]
    fn named_value_index_refcounts_per_file() {
        let mut idx = NamedValueIndex::new();
        let items = |v: &str| HashMap::from([("country_flag".to_string(), vec![v.to_string()])]);
        idx.merge_file("a.txt", items("shared"));
        idx.merge_file("b.txt", items("shared"));
        idx.remove_file("a.txt");
        assert!(idx.values("country_flag").any(|v| v == "shared"));
        idx.remove_file("b.txt");
        assert!(idx.values("country_flag").next().is_none());
    }

    #[test]
    fn clone_is_independent() {
        let mut idx = NamedValueIndex::new();
        idx.merge_file(
            "a.txt",
            HashMap::from([("country_flag".to_string(), vec!["a_flag".to_string()])]),
        );
        let snap = idx.clone();
        let mut mutated = snap.clone();
        mutated.merge_file(
            "b.txt",
            HashMap::from([("country_flag".to_string(), vec!["b_flag".to_string()])]),
        );
        assert!(!idx.contains("country_flag", "b_flag"));
        assert!(mutated.contains("country_flag", "b_flag"));
        assert!(snap.contains("country_flag", "a_flag"));
        assert!(!snap.contains("country_flag", "b_flag"));
        idx.remove_file("a.txt");
        assert!(!idx.contains("country_flag", "a_flag"));
        assert!(snap.contains("country_flag", "a_flag"));
    }

    #[test]
    fn clone_multi_namespace_is_independent() {
        let mut idx = NamedValueIndex::new();
        idx.merge_file(
            "a.txt",
            HashMap::from([
                ("country_flag".to_string(), vec!["a_flag".to_string()]),
                ("global_flag".to_string(), vec!["g_flag".to_string()]),
            ]),
        );
        let snap = idx.clone();
        let mut mutated = snap.clone();
        mutated.merge_file(
            "b.txt",
            HashMap::from([("country_flag".to_string(), vec!["b_flag".to_string()])]),
        );
        assert!(!idx.contains("country_flag", "b_flag"));
        assert!(mutated.contains("country_flag", "b_flag"));
        assert!(snap.contains("global_flag", "g_flag"));
        let snap_export = snap.export();
        let idx_export = idx.export();
        assert_eq!(snap_export.len(), idx_export.len());
    }
}
