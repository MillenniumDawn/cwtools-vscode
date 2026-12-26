use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cwtools_error_codes::{CW601_RULES_UNDEFINED_REFERENCE, CW607_RULES_DEAD_NAME, ErrorCode};
use cwtools_parser::ast::{Child, Leaf, ParsedFile, SourcePos, Value};
use cwtools_string_table::string_table::StringTable;
use rustc_hash::FxHashSet;

use crate::rules_converter::field_parser::field_from_string;
use crate::rules_converter::{
    DATA_BLOCKS, get_alias_settings, nearest, options_from_comments,
    parse_only_if_not_from_comments, value_to_string, with_hint,
};
use crate::rules_types::{
    CwtDefKind, CwtDefPosition, DOLLAR_PARAMS, NameUses, NewField, ParsedAliasPattern, PatternKind,
    RuleSet, SCRIPTED_EFFECT_PARAMS, TypeType, ValueType,
};
use crate::ruleset_loader::RuleParseError;

/// A name in a rules file, to look up once every file is loaded.
pub struct RefCandidate {
    file: Arc<Path>,
    line: u32,
    col: u16,
    kind: RefKind,
    name: String,
}

pub fn collect_reference_candidates(
    path: &Path,
    ast: &ParsedFile,
    table: &StringTable,
    out: &mut Vec<RefCandidate>,
) {
    let mut names = Collector {
        path: path.into(),
        ast,
        table,
        out,
    };
    for child in &ast.root_children {
        names.root(child);
    }
    names.directives();
}

pub fn resolve_reference_candidates(
    candidates: &[RefCandidate],
    ruleset: &RuleSet,
) -> Vec<RuleParseError> {
    let known = KnownNames::new(candidates, ruleset);
    let mut reported = HashSet::new();
    let mut errors = Vec::new();
    for c in candidates {
        let Some((code, message)) = known.problem(c.kind, &c.name) else {
            continue;
        };
        // One missing definition can leave many uses without a meaning.
        if code.id == CW607_RULES_DEAD_NAME.id && !reported.insert((&*c.file, message.clone())) {
            continue;
        }
        errors.push(RuleParseError::new(
            code,
            c.file.to_path_buf(),
            c.line,
            c.col,
            message,
        ));
    }
    errors
}

pub fn validate_ruleset_references(
    files: &[(PathBuf, ParsedFile)],
    ruleset: &RuleSet,
    table: &StringTable,
) -> Vec<RuleParseError> {
    let mut candidates = Vec::new();
    for (path, ast) in files {
        collect_reference_candidates(path, ast, table, &mut candidates);
    }
    resolve_reference_candidates(&candidates, ruleset)
}

/// The alias categories and value sets that `candidates` use.
pub(crate) fn name_uses(candidates: &[RefCandidate]) -> NameUses {
    let mut uses = NameUses::default();
    for c in candidates {
        let names = match c.kind {
            RefKind::AliasCategory => &mut uses.alias_categories,
            RefKind::ReadValueSet => &mut uses.read_value_sets,
            RefKind::FilledValueSet => &mut uses.filled_value_sets,
            _ => continue,
        };
        if !names.contains(&c.name) {
            names.insert(c.name.clone());
        }
    }
    uses
}

pub fn collect_definition_positions(
    path: &Path,
    ast: &ParsedFile,
    table: &StringTable,
    out: &mut Vec<CwtDefPosition>,
) {
    let def = |kind, name: &str, leaf: &cwtools_parser::ast::Leaf| CwtDefPosition {
        kind,
        name: name.to_string(),
        file: path.to_path_buf(),
        line: leaf.pos.start.line,
        col: leaf.pos.start.col,
    };
    for child in &ast.root_children {
        let Child::Leaf(idx) = child else { continue };
        let leaf = &ast.arena.leaves[*idx as usize];
        let raw_key = table.get_string(leaf.key.normal).unwrap_or_default();
        let key = raw_key.trim_matches('"');
        if let Some(name) = bracket_name(key, "single_alias") {
            out.push(def(CwtDefKind::SingleAlias, name, leaf));
            continue;
        }
        let member_kinds: &[(&str, CwtDefKind)] = if key.eq_ignore_ascii_case("types") {
            &[("type", CwtDefKind::Type)]
        } else if key.eq_ignore_ascii_case("enums") {
            &[
                ("complex_enum", CwtDefKind::Enum),
                ("enum", CwtDefKind::Enum),
            ]
        } else {
            continue;
        };
        let Value::Clause(inner) = &leaf.value else {
            continue;
        };
        for c in inner {
            let Child::Leaf(idx) = c else { continue };
            let member = &ast.arena.leaves[*idx as usize];
            let member_key = table.get_string(member.key.normal).unwrap_or_default();
            let member_key = member_key.trim_matches('"');
            for (prefix, kind) in member_kinds {
                if let Some(name) = bracket_name(member_key, prefix) {
                    out.push(def(*kind, name, member));
                    break;
                }
            }
        }
    }
}

fn bracket_name<'a>(key: &'a str, prefix: &str) -> Option<&'a str> {
    key.strip_prefix(prefix)?
        .strip_prefix('[')?
        .strip_suffix(']')
}

#[derive(Clone, Copy)]
enum RefKind {
    Type,
    Enum,
    SingleAlias,
    ScopeGroup,
    /// Written `type.subtype`.
    Subtype,
    AliasCategory,
    /// The category that an alias definition belongs to.
    DefinedAlias,
    Scope,
    ReadValueSet,
    FilledValueSet,
    ModifierCategory,
    /// The key of a root rule, which is the name of its type.
    RootRule,
}

struct Collector<'a> {
    path: Arc<Path>,
    ast: &'a ParsedFile,
    table: &'a StringTable,
    out: &'a mut Vec<RefCandidate>,
}

impl<'a> Collector<'a> {
    fn push(&mut self, kind: RefKind, name: &str, pos: SourcePos) {
        self.out.push(RefCandidate {
            file: Arc::clone(&self.path),
            line: pos.line,
            col: pos.col,
            kind,
            name: name.to_string(),
        });
    }

    fn leaf(&self, idx: u32) -> (&'a Leaf, String) {
        let leaf = &self.ast.arena.leaves[idx as usize];
        let key = self.table.get_string(leaf.key.normal).unwrap_or_default();
        (leaf, key)
    }

    fn root(&mut self, child: &Child) {
        let Child::Leaf(idx) = child else {
            return self.child(child, None);
        };
        let (leaf, key) = self.leaf(*idx);
        match key.as_str() {
            "types" => return self.types(&leaf.value),
            "links" | "scopes" | "modifier_categories" => self.scope_lists(&leaf.value),
            "modifiers" => self.modifiers(&leaf.value),
            _ => {}
        }
        if let Some((category, name)) = get_alias_settings(&key, "alias") {
            self.push(RefKind::DefinedAlias, &category, leaf.pos.start);
            self.alias_name(&name, leaf.pos.start);
        } else {
            self.push(RefKind::RootRule, &key, leaf.pos.start);
        }
        self.child(child, Some(&key));
    }

    fn types(&mut self, types: &Value) {
        let Value::Clause(types) = types else { return };
        let arena = &self.ast.arena;
        for definition in types.iter().filter_map(|child| arena.keyed_clause(child)) {
            let key = self.table.get_string(definition.key.normal);
            let key = key.unwrap_or_default();
            let owner = bracket_name(&key, "type").unwrap_or_default();
            for option in definition.children {
                match option {
                    Child::Comment(idx) => {
                        let comment = &arena.comments[*idx as usize];
                        let text = arena.comment_text(comment).unwrap_or_default();
                        for name in parse_only_if_not_from_comments(&[text.trim().to_string()]) {
                            let name = format!("{owner}.{name}");
                            self.push(RefKind::Subtype, &name, comment.pos.start);
                        }
                    }
                    Child::Leaf(idx) => {
                        let (leaf, key) = self.leaf(*idx);
                        if key == "modifiers" {
                            self.modifiers(&leaf.value);
                        }
                        // Not the key, since `subtype[joint] = { }` defines the name.
                        self.value(leaf, Some(owner));
                    }
                    Child::LeafValue(_) | Child::ConditionalParam(_) => {}
                }
            }
        }
    }

    /// The scopes that the entries of a data block name.
    fn scope_lists(&mut self, block: &Value) {
        let Value::Clause(entries) = block else {
            return;
        };
        let arena = &self.ast.arena;
        for entry in entries.iter().filter_map(|child| arena.keyed_clause(child)) {
            for option in entry.children {
                let Child::Leaf(idx) = option else { continue };
                let (leaf, key) = self.leaf(*idx);
                match key.as_str() {
                    "input_scopes" | "is_subscope_of" | "supported_scopes" => self.scopes(leaf),
                    "output_scope" => {
                        let name = value_to_string(&leaf.value, self.table);
                        // With `value` or `bool` the link leads to no scope.
                        if name != "value" && name != "bool" {
                            self.push(RefKind::Scope, &name, leaf.pos.start);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn scopes(&mut self, list: &Leaf) {
        let Value::Clause(names) = &list.value else {
            let name = value_to_string(&list.value, self.table);
            return self.push(RefKind::Scope, &name, list.pos.start);
        };
        for name in names {
            if let Child::LeafValue(idx) = name {
                let name = &self.ast.arena.leaf_values[*idx as usize];
                let text = value_to_string(&name.value, self.table);
                self.push(RefKind::Scope, &text, name.pos.start);
            }
        }
    }

    /// The category of each modifier.
    fn modifiers(&mut self, modifiers: &Value) {
        let Value::Clause(modifiers) = modifiers else {
            return;
        };
        for modifier in modifiers {
            let Child::Leaf(idx) = modifier else { continue };
            let leaf = &self.ast.arena.leaves[*idx as usize];
            if matches!(leaf.value, Value::Clause(_)) {
                // Those of a subtype.
                self.modifiers(&leaf.value);
            } else {
                let category = value_to_string(&leaf.value, self.table);
                self.push(RefKind::ModifierCategory, &category, leaf.pos.start);
            }
        }
    }

    /// `owner` is the type whose subtypes `subtype[...]` names.
    fn child(&mut self, child: &Child, owner: Option<&str>) {
        match child {
            Child::Leaf(idx) => {
                let (leaf, key) = self.leaf(*idx);
                let pos = leaf.pos.start;
                if let (Some(owner), Some(name)) = (owner, bracket_name(&key, "subtype")) {
                    let name = name.strip_prefix('!').unwrap_or(name);
                    self.push(RefKind::Subtype, &format!("{owner}.{name}"), pos);
                }
                self.field(&key, pos);
                self.value(leaf, owner);
            }
            Child::LeafValue(idx) => {
                let leaf_value = &self.ast.arena.leaf_values[*idx as usize];
                self.field_or_children(&leaf_value.value, leaf_value.pos.start, owner);
            }
            Child::Comment(_) | Child::ConditionalParam(_) => {}
        }
    }

    fn value(&mut self, leaf: &Leaf, owner: Option<&str>) {
        self.field_or_children(&leaf.value, leaf.pos.start, owner);
    }

    fn field_or_children(&mut self, value: &Value, pos: SourcePos, owner: Option<&str>) {
        if let Value::Clause(children) = value {
            for child in children {
                self.child(child, owner);
            }
        } else {
            self.field(&value_to_string(value, self.table), pos);
        }
    }

    fn field(&mut self, text: &str, pos: SourcePos) {
        let (kind, name) = match field_from_string(text) {
            NewField::TypeField(TypeType::Simple(name) | TypeType::Complex { name, .. }) => {
                return self.type_name(&name, pos);
            }
            NewField::ValueField(ValueType::Enum(name)) => (RefKind::Enum, name),
            NewField::SingleAliasField(name) => (RefKind::SingleAlias, name),
            NewField::ScopeGroupField(name) => (RefKind::ScopeGroup, name),
            NewField::AliasField(name) | NewField::AliasValueKeysField(name) => {
                (RefKind::AliasCategory, name)
            }
            NewField::VariableGetField(name) => (RefKind::ReadValueSet, name),
            NewField::VariableSetField(name) => (RefKind::FilledValueSet, name),
            NewField::ScopeField(names) => {
                for name in names {
                    self.push(RefKind::Scope, &name, pos);
                }
                return;
            }
            _ => return,
        };
        self.push(kind, &name, pos);
    }

    fn type_name(&mut self, name: &str, pos: SourcePos) {
        let (base, subtype) = name.split_once('.').unwrap_or((name, ""));
        self.push(RefKind::Type, base, pos);
        if !subtype.is_empty() {
            self.push(RefKind::Subtype, name, pos);
        }
    }

    fn alias_name(&mut self, name: &str, pos: SourcePos) {
        let Some(pattern) = ParsedAliasPattern::parse(name, 0) else {
            return;
        };
        let kind = match pattern.kind {
            PatternKind::Type => return self.type_name(&pattern.placeholder_name, pos),
            PatternKind::Enum => RefKind::Enum,
            PatternKind::Value if name.contains("value_set[") => RefKind::FilledValueSet,
            PatternKind::Value => RefKind::ReadValueSet,
            PatternKind::Any => return,
        };
        self.push(kind, &pattern.placeholder_name, pos);
    }

    fn directives(&mut self) {
        let arena = &self.ast.arena;
        for comment in &arena.comments {
            let text = arena.comment_text(comment).unwrap_or_default().trim();
            if !text.starts_with("##") {
                continue;
            }
            let options = options_from_comments(&[text.to_string()], false);
            let pos = comment.pos.start;
            let required = options.required_instances.iter();
            for required in required.filter(|required| !required.is_localisation()) {
                self.push(RefKind::Type, &required.type_name, pos);
            }
            for scope in &options.required_scopes {
                self.push(RefKind::Scope, scope, pos);
            }
            let pushed = options.push_scope.unwrap_or_default();
            for scope in pushed.trim_matches(['{', '}']).split_whitespace() {
                self.push(RefKind::Scope, scope, pos);
            }
            if let Some(replaced) = options.replace_scopes {
                let named = replaced.root.iter().chain(&replaced.this);
                for scope in named.chain(&replaced.froms).chain(&replaced.prevs) {
                    self.push(RefKind::Scope, scope, pos);
                }
            }
        }
    }
}

struct KnownNames<'a> {
    ruleset: &'a RuleSet,
    single_aliases: FxHashSet<&'a str>,
    /// `None` if the rules declare no scopes.
    scopes: Option<FxHashSet<String>>,
    /// The uses in the files at hand, which can be newer than the ruleset.
    uses: NameUses,
}

impl<'a> KnownNames<'a> {
    fn new(candidates: &[RefCandidate], ruleset: &'a RuleSet) -> Self {
        let mut uses = name_uses(candidates);
        uses.extend(&ruleset.name_uses);
        Self {
            ruleset,
            single_aliases: ruleset
                .single_aliases
                .iter()
                .map(|(name, _)| name.as_str())
                .collect(),
            scopes: ruleset.known_scopes(),
            uses,
        }
    }

    fn problem(&self, kind: RefKind, name: &str) -> Option<(&'static ErrorCode, String)> {
        let undefined = |is_defined: bool, kind: &str| {
            let message = || format!("rule references undefined {kind} `{name}`");
            (!is_defined).then(|| (&CW601_RULES_UNDEFINED_REFERENCE, message()))
        };
        let dead = match kind {
            RefKind::Type => return undefined(self.is_type(name), "type"),
            RefKind::Enum => return undefined(self.is_enum(name), "enum"),
            RefKind::SingleAlias => {
                return undefined(self.single_aliases.contains(name), "single_alias");
            }
            RefKind::ScopeGroup => {
                let is_defined = self.ruleset.scope_groups.contains_key(name);
                return undefined(is_defined, "scope_group").or_else(|| {
                    let message = self.scope_group_problem(name)?;
                    Some((&CW601_RULES_UNDEFINED_REFERENCE, message))
                });
            }
            // CW606 reports a field with more behind its name.
            _ if name.contains(']') => None,
            RefKind::Subtype => self.subtype_problem(name),
            RefKind::AliasCategory => self.alias_category_problem(name),
            RefKind::DefinedAlias => self.defined_alias_problem(name),
            RefKind::Scope => self.scope_problem(name),
            RefKind::ReadValueSet => self.read_value_set_problem(name),
            RefKind::FilledValueSet => self.filled_value_set_problem(name),
            RefKind::ModifierCategory => self.modifier_category_problem(name),
            RefKind::RootRule => self.root_rule_problem(name),
        };
        dead.map(|message| (&CW607_RULES_DEAD_NAME, message))
    }

    // The game supplies the names in the next two, not the config (#1008).
    fn is_type(&self, name: &str) -> bool {
        self.ruleset.type_by_name().contains_key(name) || name == "modifier"
    }

    fn is_enum(&self, name: &str) -> bool {
        self.ruleset.enum_by_name().contains_key(name)
            || self.ruleset.complex_enums.iter().any(|c| c.name == name)
            || [SCRIPTED_EFFECT_PARAMS, DOLLAR_PARAMS].contains(&name)
    }

    fn scope_group_problem(&self, name: &str) -> Option<String> {
        if let Some(bad) = self.ruleset.invalid_scope_group_members.get(name) {
            Some(format!(
                "scope_group `{name}` contains undefined scope `{bad}`"
            ))
        } else if self.ruleset.scope_group_members(name).is_none() {
            Some(format!("rule references empty scope_group `{name}`"))
        } else {
            None
        }
    }

    fn subtype_problem(&self, name: &str) -> Option<String> {
        let (owner, subtype) = name.split_once('.')?;
        let types = || self.ruleset.types.iter().filter(|td| td.name == owner);
        let subtypes = || types().flat_map(|td| &td.subtypes).map(|st| &*st.name);
        // An unknown type has its own error.
        if types().next().is_none() || subtypes().any(|known| known == subtype) {
            return None;
        }
        let problem = format!("type `{owner}` has no subtype `{subtype}`");
        Some(with_hint(problem, nearest(subtype, subtypes())))
    }

    fn alias_category_problem(&self, name: &str) -> Option<String> {
        let categories = self.ruleset.alias_categories();
        // `modifiers` lists the names of this one.
        if categories.contains_key(name) || name == "modifier" {
            return None;
        }
        let problem = format!("no alias has the category `{name}`, so this takes anything");
        let known = categories.keys().map(String::as_str);
        Some(with_hint(problem, nearest(name, known)))
    }

    fn defined_alias_problem(&self, category: &str) -> Option<String> {
        let used = &self.uses.alias_categories;
        // The checks for Stellaris read these.
        if used.contains(category) || category.ends_with("_pre_trigger") {
            return None;
        }
        let problem = format!("no rule uses aliases of the category `{category}`");
        let known = used.iter().map(String::as_str);
        Some(with_hint(problem, nearest(category, known)))
    }

    fn scope_problem(&self, name: &str) -> Option<String> {
        let scopes = self.scopes.as_ref()?;
        let name = name.trim();
        if name.is_empty() || scopes.contains(&name.to_ascii_lowercase()) {
            return None;
        }
        let problem = format!("`scopes` does not define the scope `{name}`");
        let known = scopes.iter().map(String::as_str);
        Some(with_hint(problem, nearest(name, known)))
    }

    fn read_value_set_problem(&self, name: &str) -> Option<String> {
        let filled = &self.uses.filled_value_sets;
        if filled.contains(name) || self.ruleset.values.contains_key(name) {
            return None;
        }
        let problem = format!("no rule fills the value set `{name}`");
        let known = filled.iter().chain(self.ruleset.values.keys());
        let known = known.map(String::as_str);
        Some(with_hint(problem, nearest(name, known)))
    }

    /// Only a misspelled name, since rules also collect names that nothing reads.
    fn filled_value_set_problem(&self, name: &str) -> Option<String> {
        let read = &self.uses.read_value_sets;
        if read.contains(name) {
            return None;
        }
        let meant = nearest(name, read.iter().map(String::as_str))?;
        let problem = format!("no rule reads the value set `{name}`");
        Some(with_hint(problem, Some(meant)))
    }

    fn modifier_category_problem(&self, name: &str) -> Option<String> {
        let categories = &self.ruleset.modifier_categories;
        if categories.is_empty() || categories.contains_key(name) {
            return None;
        }
        let problem = format!("`modifier_categories` does not define the category `{name}`");
        let known = categories.keys().map(String::as_str);
        Some(with_hint(problem, nearest(name, known)))
    }

    /// Only a name that stands for a type without rules, since the root also holds blocks for
    /// other tools.
    fn root_rule_problem(&self, name: &str) -> Option<String> {
        let types = &self.ruleset.types;
        let is_known = |known: &str| known == name;
        if name.contains('[')
            || DATA_BLOCKS.into_iter().any(is_known)
            || types.iter().any(|td| is_known(&td.name))
        {
            return None;
        }
        let has_rules = self.ruleset.root_type_rules_idx();
        let without_rules = || types.iter().filter(|td| !has_rules.contains_key(&td.name));
        let with_key = without_rules().find(|td| {
            let keys = td.type_key_filter.as_ref();
            keys.is_some_and(|(keys, excluded)| !excluded && keys.iter().any(|key| key == name))
        });
        let meant = match with_key {
            Some(td) => td.name.as_str(),
            None => {
                let names = without_rules().map(|td| td.name.as_str());
                nearest(name, names.chain(DATA_BLOCKS))?
            }
        };
        let problem = format!("no type has the name `{name}`, so nothing uses this rule");
        Some(with_hint(problem, Some(meant)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules_converter::ast_to_ruleset;
    use cwtools_parser::parser::parse_string;

    fn check(src: &str) -> Vec<RuleParseError> {
        let table = StringTable::new();
        let parsed = parse_string(src, &table);
        let ruleset = ast_to_ruleset(&parsed, &table);
        let files = vec![(PathBuf::from("test.cwt"), parsed)];
        validate_ruleset_references(&files, &ruleset, &table)
    }

    #[test]
    fn collects_definition_positions_by_kind() {
        let src = "types = {\n    type[focus] = { path = \"common/national_focus\" }\n}\n\
                   enums = {\n    enum[stat] = { army navy }\n    complex_enum[cats] = { path = \"common/c\" name = { x } }\n}\n\
                   single_alias[block] = { a = bool }\n";
        let table = StringTable::new();
        let parsed = parse_string(src, &table);
        let mut out = Vec::new();
        collect_definition_positions(&PathBuf::from("defs.cwt"), &parsed, &table, &mut out);
        let find = |kind: CwtDefKind, name: &str| {
            out.iter()
                .find(|d| d.kind == kind && d.name == name)
                .unwrap_or_else(|| panic!("missing {:?} {}, got {:?}", kind, name, out))
        };
        assert_eq!(find(CwtDefKind::Type, "focus").line, 2);
        assert_eq!(find(CwtDefKind::Enum, "stat").line, 5);
        assert_eq!(find(CwtDefKind::Enum, "cats").line, 6);
        assert_eq!(find(CwtDefKind::SingleAlias, "block").line, 8);
        assert!(out.iter().all(|d| d.file == Path::new("defs.cwt")));
    }

    #[test]
    fn flags_undefined_type_reference_but_not_defined_one() {
        let src = "types = {\n    type[foo] = { path = \"common/foo\" }\n}\n\
                   some_rule = {\n    a = <foo>\n    b = <undefined_type>\n}\n";
        let errors = check(src);
        assert!(
            errors.iter().any(|e| e.message.contains("undefined_type")),
            "should flag undefined type, got: {:?}",
            errors
        );
        assert!(
            !errors.iter().any(|e| e.message.contains("`foo`")),
            "must NOT flag the defined type `foo`, got: {:?}",
            errors
        );
    }

    #[test]
    fn required_instances_must_name_a_defined_type() {
        let rules = |name: &str| {
            format!(
                "types = {{ type[thing] = {{ path = \"game/common\" }} }}\n\
                 thing = {{\n\t## required_instances = {{ {name} = x_$ }}\n\ta = scalar\n}}\n"
            )
        };
        assert!(check(&rules("thing")).is_empty());
        assert!(check(&rules("localisation")).is_empty());
        let errors = check(&rules("thnig"));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].message.contains("thnig"), "{errors:?}");
    }

    #[test]
    fn defined_type_reference_is_clean() {
        let src = "types = {\n    type[foo] = { path = \"common/foo\" }\n}\n\
                   r = { a = <foo> }\n";
        assert!(check(src).is_empty(), "got: {:?}", check(src));
    }

    #[test]
    fn recognizes_stellaris_hook_definitions_without_hiding_other_missing_names() {
        let src = "rules = {\n\
            modifier = <modifier>\n\
            params = enum[scripted_effect_params]\n\
            alias_name[effect] = alias_match_left[effect]\n\
            missing_type = <missing_type>\n\
            missing_enum = enum[missing_enum]\n\
        }\n\
        alias[effect:enum[scripted_effect_params_dollar]] = scalar\n";
        let errors = check(src);

        assert_eq!(errors.len(), 2, "only unknown refs should fire: {errors:?}");
        assert!(errors.iter().any(|e| e.message.contains("`missing_type`")));
        assert!(errors.iter().any(|e| e.message.contains("`missing_enum`")));
    }

    #[test]
    fn type_subtype_reference_resolves_to_base_type() {
        let src = "types = {\n    type[decision] = { path = \"common/decisions\" subtype[timed] = {} }\n}\n\
                   r = { a = <decision.timed> }\n";
        assert!(check(src).is_empty(), "got: {:?}", check(src));
    }

    /// Rules in which every name leads somewhere.
    const NAMES: &str = r#"types = {
    type[focus] = {
        path = "game/common/national_focus"
        subtype[joint] = { }
        ## only_if_not = { joint }
        subtype[shared] = { }
        localisation = { subtype[shared] = { name = "$" } }
        modifiers = { "$_cost" = country subtype[joint] = { "$_time" = state } }
    }
    ## type_key_filter = style
    type[focus_style] = { path = "game/common/national_focus" }
    ## type_key_filter <> style
    type[focus_tree] = { path = "game/common/national_focus" }
}
enums = { enum[size] = { big small } }
values = { value[day] = { monday } }
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } is_subscope_of = { Country } }
}
links = {
    owner = { input_scopes = { state } output_scope = country }
    stability = { input_scopes = country output_scope = value }
    has_owner = { input_scopes = state output_scope = bool }
}
modifier_categories = { country = { supported_scopes = { country } } state = { } }
modifiers = { stability_factor = country }
focus = {
    subtype[joint] = { a = <focus.joint> }
    subtype[!joint] = { a = <focus.shared> }
    ## push_scope = { country state }
    ## replace_scope = { this = country root = state from = no_scope prev = any }
    b = { alias_name[effect] = alias_match_left[effect] }
    alias_name[modifier] = alias_match_left[modifier]
    alias_keys_field[effect] = scope[state]
    c = value[flag]
    d = value[flag]
    e = value[day]
}
focus_style = { }
focus_tree = { }
## scope = { country State }
alias[effect:set_flag] = value_set[flag]
alias[effect:value_set[flag]] = enum[size]
alias[effect:<focus.shared>] = value_set[unread]
alias[country_pre_trigger:is_ai] = bool
localisation_links = { }
"#;

    #[test]
    fn names_that_lead_somewhere_are_clean() {
        let errors = check(NAMES);
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn each_name_that_leads_nowhere_is_reported() {
        let no_subtype = "type `focus` has no subtype";
        let no_scope = "`scopes` does not define the scope";
        let no_category = "`modifier_categories` does not define the category";
        for (name, typo, expected) in [
            ("= { joint }", "= { jiont }", format!("{no_subtype} `jiont`. Did you mean `joint`?")),
            ("{ subtype[shared]", "{ subtype[sharde]", format!("{no_subtype} `sharde`. Did you mean `shared`?")),
            ("country subtype[joint]", "country subtype[other]", format!("{no_subtype} `other`")),
            ("subtype[!joint]", "subtype[!oint]", format!("{no_subtype} `oint`. Did you mean `joint`?")),
            ("<focus.joint>", "<focus.ojint>", format!("{no_subtype} `ojint`. Did you mean `joint`?")),
            ("effect:<focus.shared>", "effect:<focus.old>", format!("{no_subtype} `old`")),
            ("is_subscope_of = { Country }", "is_subscope_of = { Contry }", format!("{no_scope} `Contry`. Did you mean `country`?")),
            ("input_scopes = { state }", "input_scopes = { sate }", format!("{no_scope} `sate`. Did you mean `state`?")),
            ("input_scopes = country", "input_scopes = value", format!("{no_scope} `value`")),
            ("output_scope = country", "output_scope = planet", format!("{no_scope} `planet`")),
            ("supported_scopes = { country }", "supported_scopes = { countri }", format!("{no_scope} `countri`. Did you mean `country`?")),
            ("push_scope = { country state }", "push_scope = { country stat }", format!("{no_scope} `stat`. Did you mean `state`?")),
            ("this = country", "this = coutry", format!("{no_scope} `coutry`. Did you mean `country`?")),
            ("root = state", "root = statee", format!("{no_scope} `statee`. Did you mean `state`?")),
            ("from = no_scope", "from = nowhere", format!("{no_scope} `nowhere`")),
            ("prev = any", "prev = ayn", format!("{no_scope} `ayn`. Did you mean `any`?")),
            ("## scope = { country State }", "## scope = { country Sttae }", format!("{no_scope} `Sttae`. Did you mean `state`?")),
            ("scope[state]", "scope[stte]", format!("{no_scope} `stte`. Did you mean `state`?")),
            ("factor = country", "factor = contry", format!("{no_category} `contry`. Did you mean `country`?")),
            ("_time\" = state", "_time\" = naval", format!("{no_category} `naval`")),
            ("alias_name[effect]", "alias_name[efect]", "no alias has the category `efect`, so this takes anything. Did you mean `effect`?".into()),
            ("alias_match_left[effect]", "alias_match_left[trigger]", "no alias has the category `trigger`, so this takes anything".into()),
            ("alias_keys_field[effect]", "alias_keys_field[effects]", "no alias has the category `effects`, so this takes anything. Did you mean `effect`?".into()),
            ("alias[effect:set_flag]", "alias[efect:set_flag]", "no rule uses aliases of the category `efect`. Did you mean `effect`?".into()),
            ("alias[country_pre", "alias[trigger:country_pre", "no rule uses aliases of the category `trigger`".into()),
            ("c = value[flag]", "c = value[flga]", "no rule fills the value set `flga`. Did you mean `flag`?".into()),
            ("e = value[day]", "e = value[month]", "no rule fills the value set `month`".into()),
            ("= value_set[flag]", "= value_set[falg]", "no rule reads the value set `falg`. Did you mean `flag`?".into()),
            ("effect:value_set[flag]", "effect:value_set[flags]", "no rule reads the value set `flags`. Did you mean `flag`?".into()),
            ("effect:<focus.shared>", "effect:value[flaag]", "no rule fills the value set `flaag`. Did you mean `flag`?".into()),
            ("\nfocus_style = ", "\nstyle = ", "no type has the name `style`, so nothing uses this rule. Did you mean `focus_style`?".into()),
            ("\nfocus_tree = ", "\nfocustree = ", "no type has the name `focustree`, so nothing uses this rule. Did you mean `focus_tree`?".into()),
            ("\nmodifiers = ", "\nmodifers = ", "no type has the name `modifers`, so nothing uses this rule. Did you mean `modifiers`?".into()),
        ] {
            let rules = NAMES.replacen(name, typo, 1);
            let line = rules[..rules.find(typo).expect(name)].matches('\n').count() + 1;
            let line = line + usize::from(typo.starts_with('\n'));
            let errors = check(&rules);
            let found = errors.iter().map(|e| (e.code, e.line, &e.message));
            let expected = [("CW607", line as u32, &expected)];
            assert_eq!(found.collect::<Vec<_>>(), expected, "{typo}");
        }
    }

    #[test]
    fn a_name_that_leads_nowhere_is_reported_once_per_file() {
        let table = StringTable::new();
        let rules = "scopes = { Country = { } }\n## scope = planet\nalias[a:b] = scope[planet]\n\
                     ## push_scope = ship\nc = { alias_name[a] = scope[planet] }\n";
        let files =
            ["a.cwt", "b.cwt"].map(|name| (PathBuf::from(name), parse_string(rules, &table)));
        let ruleset = ast_to_ruleset(&files[0].1, &table);
        let errors = validate_ruleset_references(&files, &ruleset, &table);
        let found = errors
            .iter()
            .map(|e| (e.file.to_str(), e.line, &*e.message));
        assert_eq!(
            found.collect::<Vec<_>>(),
            [
                (
                    Some("a.cwt"),
                    3,
                    "`scopes` does not define the scope `planet`"
                ),
                (
                    Some("a.cwt"),
                    4,
                    "`scopes` does not define the scope `ship`"
                ),
                (
                    Some("b.cwt"),
                    3,
                    "`scopes` does not define the scope `planet`"
                ),
                (
                    Some("b.cwt"),
                    4,
                    "`scopes` does not define the scope `ship`"
                ),
            ]
        );
    }

    #[test]
    fn a_name_is_not_reported_without_the_definitions_or_a_readable_field() {
        for rules in [
            "## scope = contry\na = scope[contry]\nlinks = { b = { input_scopes = { c } } }\n",
            "modifiers = { a = contry }\n",
            "scopes = { Country = { } }\na = scope[country].value[array]\n",
            // The rules of `on_action` are there, so this block has another use.
            "types = { type[on_action] = { } }\non_action = { }\non_actions = { }\n",
            // `style` is the key that is not for this type.
            "types = {\n## type_key_filter <> style\ntype[focus_tree] = { }\n}\nstyle = { }\n",
        ] {
            let errors = check(rules);
            assert!(errors.is_empty(), "{rules}: {errors:?}");
        }
        // One problem for a subtype of an undefined type.
        let errors = check("a = <focus.joint>\n");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].code, "CW601");
    }

    /// An open file is checked against the rules as they were loaded, without what is typed since.
    #[test]
    fn a_subtype_is_not_reported_where_it_is_defined() {
        let table = StringTable::new();
        let types = |subtypes: &str| format!("types = {{ type[focus] = {{ {subtypes} }} }}\n");
        let mut loaded = ast_to_ruleset(&parse_string(&types("path = \"a\""), &table), &table);
        loaded.reindex();
        let typed =
            types("subtype[joint] = { }\n## only_if_not = { jiont }\nsubtype[shared] = { }");
        let files = [(PathBuf::from("a.cwt"), parse_string(&typed, &table))];
        let errors = validate_ruleset_references(&files, &loaded, &table);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].message.contains("jiont"), "{errors:?}");
    }

    #[test]
    fn split_collect_resolve_matches_combined_across_files() {
        use crate::ruleset_loader::merge_ruleset;
        let table = StringTable::new();
        let a_src = "types = {\n    type[foo] = { path = \"common/foo\" }\n}\n";
        let b_src = "r = {\n    a = <foo>\n    b = <bar>\n}\n";
        let a = parse_string(a_src, &table);
        let b = parse_string(b_src, &table);

        let mut merged = ast_to_ruleset(&a, &table);
        merge_ruleset(&mut merged, ast_to_ruleset(&b, &table));
        merged.reindex();

        let files = vec![(PathBuf::from("a.cwt"), a), (PathBuf::from("b.cwt"), b)];

        let combined = validate_ruleset_references(&files, &merged, &table);

        let mut candidates = Vec::new();
        for (path, ast) in &files {
            collect_reference_candidates(path, ast, &table, &mut candidates);
        }
        let split = resolve_reference_candidates(&candidates, &merged);

        let key = |e: &RuleParseError| (e.file.clone(), e.line, e.col, e.message.clone());
        assert_eq!(
            combined.iter().map(key).collect::<Vec<_>>(),
            split.iter().map(key).collect::<Vec<_>>(),
            "split path must match combined path exactly (order included)",
        );
        assert_eq!(split.len(), 1, "only <bar> should fire, got: {:?}", split);
        assert!(split[0].message.contains("`bar`"));
        assert!(!combined.iter().any(|e| e.message.contains("`foo`")));
    }
}
