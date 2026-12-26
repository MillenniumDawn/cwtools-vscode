use super::*;
use crate::ruleset_loader::RuleParseError;
use cwtools_error_codes::CW606_RULES_UNREADABLE_FIELD;
use cwtools_parser::ast::{Leaf, SourcePos};
use std::path::Path;

/// Root blocks that hold names and options, not rules.
pub(crate) const DATA_BLOCKS: [&str; 9] = [
    "types",
    "enums",
    "values",
    "modifiers",
    "modifier_categories",
    "links",
    "scopes",
    "scope_groups",
    "localisation_commands",
];

/// Fields written as one word.
const WORD_FIELDS: [&str; 30] = [
    "scalar",
    "math_expr",
    "bool",
    "int",
    "float",
    "percentage_field",
    "percent_field",
    "localisation",
    "localisation_synced",
    "localisation_inline",
    "filepath",
    "date_field",
    "datetime_field",
    "scope_field",
    "variable_field",
    "int_variable_field",
    "variable_field_32",
    "int_variable_field_32",
    "value_field",
    "int_value_field",
    "portrait_dna_field",
    "portrait_properties_field",
    "ck2_dna_field",
    "ck2_dna_property_field",
    "ir_family_name_field",
    "ir_country_tag_field",
    "colour_field",
    "color_field",
    "ignore_field",
    "stellaris_name_format",
];

/// Fields written `keyword[min..max]` with whole numbers.
const INT_RANGE_FIELDS: [&str; 4] = [
    "int",
    "int_variable_field",
    "int_variable_field_32",
    "int_value_field",
];

/// Fields written `keyword[min..max]` with any numbers.
const FLOAT_RANGE_FIELDS: [&str; 4] = [
    "float",
    "variable_field",
    "variable_field_32",
    "value_field",
];

/// Fields written `keyword[name]`.
const NAME_FIELDS: [&str; 15] = [
    "filepath",
    "enum",
    "complex_enum",
    "value",
    "value_set",
    "scope",
    "event_target",
    "scope_group",
    "alias_keys_field",
    "alias_name",
    "alias_match_left",
    "single_alias_right",
    "icon",
    "stellaris_name_format",
    "colour",
];

/// The `keyword[name]` forms an alias name can hold.
const ALIAS_NAME_FIELDS: [&str; 4] = ["enum", "complex_enum", "value", "value_set"];

const BRACKETS: [char; 4] = ['[', ']', '<', '>'];

#[derive(Clone, Copy)]
enum Side {
    Key,
    Value,
}

/// The fields the converter cannot read. It takes such a field as literal text, or a range without
/// its bounds, so the rule accepts something other than what was written.
pub(crate) fn validate_rule_fields(
    ast: &ParsedFile,
    table: &StringTable,
    path: &Path,
) -> Vec<RuleParseError> {
    let mut check = FieldCheck {
        ast,
        table,
        path,
        errors: Vec::new(),
    };
    for child in &ast.root_children {
        let Child::Leaf(idx) = child else { continue };
        let leaf = &ast.arena.leaves[*idx as usize];
        let key = table.get_string(leaf.key.normal).unwrap_or_default();
        if key == "types" {
            check.types(&leaf.value);
        } else if !DATA_BLOCKS.contains(&key.as_str()) {
            check.report(leaf.pos.start, root_key_problem(&key));
            check.value(leaf);
        }
    }
    check.errors
}

struct FieldCheck<'a> {
    ast: &'a ParsedFile,
    table: &'a StringTable,
    path: &'a Path,
    errors: Vec<RuleParseError>,
}

impl FieldCheck<'_> {
    fn report(&mut self, pos: SourcePos, problem: Option<String>) {
        let error = |message| {
            let path = self.path.to_path_buf();
            RuleParseError::new(
                &CW606_RULES_UNREADABLE_FIELD,
                path,
                pos.line,
                pos.col,
                message,
            )
        };
        self.errors.extend(problem.map(error));
    }

    /// Only the subtypes of a type hold rules.
    fn types(&mut self, types: &Value) {
        let Value::Clause(types) = types else { return };
        for child in types {
            let Some(definition) = self.ast.arena.keyed_clause(child) else {
                continue;
            };
            for option in definition.children {
                let Child::Leaf(idx) = option else { continue };
                let key = self.ast.arena.leaves[*idx as usize].key.normal;
                let is_subtype = self
                    .table
                    .with_string(key, |key| key.starts_with("subtype["));
                if is_subtype == Some(true) {
                    self.rules(std::slice::from_ref(option));
                }
            }
        }
    }

    fn rules(&mut self, children: &[Child]) {
        for child in children {
            match child {
                Child::Leaf(idx) => {
                    let leaf = &self.ast.arena.leaves[*idx as usize];
                    self.report(leaf.pos.start, self.key_problem(leaf));
                    self.value(leaf);
                }
                Child::LeafValue(idx) => {
                    let leaf_value = &self.ast.arena.leaf_values[*idx as usize];
                    self.field_or_rules(&leaf_value.value, leaf_value.pos.start);
                }
                Child::Comment(_) | Child::ConditionalParam(_) => {}
            }
        }
    }

    fn value(&mut self, leaf: &Leaf) {
        self.field_or_rules(&leaf.value, leaf.value_pos.start);
    }

    fn field_or_rules(&mut self, value: &Value, pos: SourcePos) {
        match value {
            Value::Clause(children) => self.rules(children),
            Value::String(text) | Value::QString(text) => {
                let problem = |text: &str| field_problem(text, Side::Value);
                self.report(pos, self.table.with_string(text.normal, problem).flatten());
            }
            Value::Float(_) | Value::Int(_) | Value::Bool(_) => {}
        }
    }

    fn key_problem(&self, leaf: &Leaf) -> Option<String> {
        let problem = |key: &str| {
            if key.starts_with("subtype[") {
                let is_closed = extract_bracket_content(key, "subtype").is_some();
                return (!is_closed)
                    .then(|| format!("cwtools cannot read `{key}`, so it skips this block"));
            }
            field_problem(key, Side::Key)
        };
        let problem = self.table.with_string(leaf.key.normal, problem)??;
        // The label of `clause_single_alias[label] = single_alias_right[name]` is no script key.
        (!self.is_single_alias_label(leaf)).then_some(problem)
    }

    fn is_single_alias_label(&self, leaf: &Leaf) -> bool {
        let key = self.table.get_string(leaf.key.normal).unwrap_or_default();
        get_setting_from_string(&key, "clause_single_alias").is_some()
            && value_to_string(&leaf.value, self.table).starts_with("single_alias_right[")
    }
}

/// A root key is an alias or the name of a type.
fn root_key_problem(key: &str) -> Option<String> {
    if let Some((_, name)) = get_alias_settings(key, "alias") {
        return alias_name_problem(&name);
    }
    let (directive, rest) = key.split_once('[')?;
    let meant = nearest(directive, ["alias", "single_alias"])?;
    (meant != directive).then(|| {
        let problem = format!("cwtools cannot read `{key}`, so nothing uses this rule");
        with_hint(problem, Some(format!("{meant}[{rest}")))
    })
}

fn alias_name_problem(name: &str) -> Option<String> {
    let readable = !name.contains(BRACKETS)
        || ParsedAliasPattern::parse(name, 0).is_some_and(|pattern| {
            !pattern.prefix.contains(BRACKETS) && !pattern.suffix.contains(BRACKETS)
        });
    (!readable).then(|| {
        let problem = format!(
            "cwtools cannot read the alias name `{name}`, so it only matches that exact text"
        );
        with_hint(problem, intended_field(name, ALIAS_NAME_FIELDS))
    })
}

fn field_problem(text: &str, side: Side) -> Option<String> {
    let text = text.trim().trim_matches('"');
    let literal = |meant| {
        let problem = format!("cwtools cannot read `{text}`, so it only matches that exact text");
        with_hint(problem, meant)
    };
    if !text.contains(BRACKETS) {
        return misspelled_word(text, side).map(|word| literal(Some(word.to_string())));
    }
    if let Some((keyword, inner)) = text.strip_suffix(']').and_then(|t| t.split_once('[')) {
        if let Some(readable) = range_is_readable(keyword, inner) {
            return (!readable).then(|| {
                format!(
                    "cwtools cannot read the range of `{text}`, so numbers outside it can pass. \
                     Write it as `{keyword}[min..max]`"
                )
            });
        }
        if NAME_FIELDS.contains(&keyword) {
            if inner.is_empty() {
                return Some(format!("cwtools cannot read `{text}`: the name is missing"));
            }
            return inner
                .contains(BRACKETS)
                .then(|| format!("cwtools cannot read `{text}`: `{inner}` is not a name"));
        }
    }
    let readable = match field_from_string(text) {
        NewField::SpecificField(_) => false,
        NewField::TypeField(TypeType::Complex { prefix, suffix, .. }) => {
            !prefix.contains(BRACKETS) && !suffix.contains(BRACKETS)
        }
        _ => true,
    };
    let keywords = || {
        ["subtype"]
            .into_iter()
            .chain(NAME_FIELDS)
            .chain(INT_RANGE_FIELDS)
            .chain(FLOAT_RANGE_FIELDS)
    };
    (!readable).then(|| literal(intended_field(text, keywords())))
}

/// Whether `keyword[inner]` has bounds the converter can read. `None` if `keyword` takes none.
fn range_is_readable(keyword: &str, inner: &str) -> Option<bool> {
    let is_bound: fn(&str) -> bool = if INT_RANGE_FIELDS.contains(&keyword) {
        |bound| parse_int_sentinel(bound.trim()).is_some()
    } else if FLOAT_RANGE_FIELDS.contains(&keyword) {
        |bound| parse_float_sentinel(bound.trim()).is_some()
    } else {
        return None;
    };
    let bounds = inner.split_once("..");
    Some(bounds.is_some_and(|(min, max)| is_bound(min) && is_bound(max)))
}

pub(crate) fn with_hint(problem: String, meant: Option<impl std::fmt::Display>) -> String {
    match meant {
        Some(meant) => format!("{problem}. Did you mean `{meant}`?"),
        None => problem,
    }
}

/// The one-word field `text` misspells.
fn misspelled_word(text: &str, side: Side) -> Option<&'static str> {
    if WORD_FIELDS.contains(&text) {
        return None;
    }
    let words = WORD_FIELDS.into_iter().filter(|word| match side {
        // Scripts have keys such as `localization` and `boot`.
        Side::Key => *word == "scalar" || word.contains("_field"),
        // `inf` is a value.
        Side::Value => *word != "int",
    });
    nearest(text, words)
}

/// The field with brackets that `text` looks like. `keywords` are the ones it can be.
fn intended_field(text: &str, keywords: impl IntoIterator<Item = &'static str>) -> Option<String> {
    let Some((keyword, rest)) = text.split_once('[') else {
        let name = text.trim_matches(['<', '>']);
        let is_name = !name.is_empty() && !name.contains(BRACKETS);
        return is_name.then(|| format!("<{name}>"));
    };
    let (name, rest) = rest.split_once(']').unwrap_or((rest, ""));
    // Any more text behind the bracket was meant to say something.
    if name.is_empty() || name.contains(BRACKETS) || !matches!(rest, "" | "," | "." | ";") {
        return None;
    }
    match nearest(keyword, keywords) {
        Some(keyword) => Some(format!("{keyword}[{name}]")).filter(|meant| meant != text),
        None => WORD_FIELDS.contains(&keyword).then(|| keyword.to_string()),
    }
}

/// The word at most one letter away from `text`, or two for a long word.
pub(crate) fn nearest<'a>(text: &str, words: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    words
        .into_iter()
        .filter(|word| starts_alike(text, word))
        .filter(|word| word.len().abs_diff(text.len()) <= 2)
        .map(|word| (letters_apart(text, word), word))
        .filter(|(distance, word)| *distance <= if word.len() < 10 { 1 } else { 2 })
        .min()
        .map(|(_, word)| word)
}

/// Whether `text` has the first letter of `word`, so that `pool` does not stand for `bool`. That
/// letter can be missing or swapped with the second.
fn starts_alike(text: &str, word: &str) -> bool {
    let same = |a: Option<&u8>, b: Option<&u8>| match (a, b) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    };
    let (text, word) = (text.as_bytes(), word.as_bytes());
    let swapped = same(text.first(), word.get(1)) && same(text.get(1), word.first());
    let missing = text.eq_ignore_ascii_case(word.get(1..).unwrap_or_default());
    same(text.first(), word.first()) || swapped || missing
}

/// How many letters to add, drop, replace or swap with the next to turn `a` into `b`, ignoring
/// case.
fn letters_apart(a: &str, b: &str) -> usize {
    let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut rows: Vec<Vec<usize>> = vec![(0..=b.len()).collect()];
    for i in 1..=a.len() {
        let mut row = vec![i];
        for j in 1..=b.len() {
            let replaced = rows[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
            let mut best = replaced.min(rows[i - 1][j] + 1).min(row[j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            row.push(best);
        }
        rows.push(row);
    }
    rows[a.len()][b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::parser::parse_string;

    /// The line, column and message of each problem in `rules`.
    fn problems(rules: &str) -> Vec<(u32, u16, String)> {
        let table = StringTable::new();
        let ast = parse_string(rules, &table);
        assert!(ast.errors.is_empty(), "{:?}", ast.errors);
        validate_rule_fields(&ast, &table, Path::new("test.cwt"))
            .into_iter()
            .map(|error| (error.line, error.col, error.message))
            .collect()
    }

    /// The one problem of `field` as a value, and of the same text as an entry of a list.
    fn problem(field: &str) -> String {
        let value = problems(&format!("thing = {{ a = {field} }}"));
        let entry = problems(&format!("thing = {{ {field} }}"));
        assert_eq!(value.len(), 1, "{field}: {value:?}");
        assert_eq!(value[0].2, entry[0].2);
        value.into_iter().next().unwrap().2
    }

    #[test]
    fn a_misspelled_field_is_reported_with_the_one_it_looks_like() {
        for (field, meant) in [
            ("vale[flag]", "value[flag]"),
            ("scop[country]", "scope[country]"),
            ("single_alias_rigth[x]", "single_alias_right[x]"),
            ("enum[colors", "enum[colors]"),
            ("enum[colors],", "enum[colors]"),
            ("scope[project].", "scope[project]"),
            ("float[1..2", "float[1..2]"),
            ("date_field[y.m]", "date_field"),
            ("<thing", "<thing>"),
            ("thing>", "<thing>"),
            ("variable_feild", "variable_field"),
            ("variable_field,", "variable_field"),
            ("localization", "localisation"),
            ("Scalar", "scalar"),
            ("scalr", "scalar"),
            ("boool", "bool"),
            ("flaot", "float"),
        ] {
            let expected = format!(
                "cwtools cannot read `{field}`, so it only matches that exact text. \
                 Did you mean `{meant}`?"
            );
            assert_eq!(problem(field), expected);
        }
    }

    #[test]
    fn a_field_like_no_other_is_reported_without_a_guess() {
        for field in [
            "value_set[flag].x",
            "prefix_enum[colors]",
            "<thing>:value[step]",
            "value_float[0.0..1.0]",
        ] {
            let expected =
                format!("cwtools cannot read `{field}`, so it only matches that exact text");
            assert_eq!(problem(field), expected);
        }
    }

    #[test]
    fn a_name_that_cannot_be_one_is_reported() {
        assert_eq!(
            problem("scope[country].value[flag]"),
            "cwtools cannot read `scope[country].value[flag]`: `country].value[flag` is not a name"
        );
        assert_eq!(
            problem("value[]"),
            "cwtools cannot read `value[]`: the name is missing"
        );
    }

    #[test]
    fn a_range_needs_two_bounds() {
        for (field, keyword) in [
            ("int[1-100]", "int"),
            ("int[5]", "int"),
            ("int[0..1.5]", "int"),
            ("float[0.0...1.0]", "float"),
            ("variable_field[0..a]", "variable_field"),
            ("int_value_field[1...99]", "int_value_field"),
        ] {
            let expected = format!(
                "cwtools cannot read the range of `{field}`, so numbers outside it can pass. \
                 Write it as `{keyword}[min..max]`"
            );
            assert_eq!(problem(field), expected);
        }
    }

    #[test]
    fn every_listed_field_is_one_the_converter_reads() {
        let reads = |field: &str| !matches!(field_from_string(field), NewField::SpecificField(_));
        for word in WORD_FIELDS {
            assert!(reads(word), "{word}");
        }
        for keyword in NAME_FIELDS {
            assert!(reads(&format!("{keyword}[x]")), "{keyword}");
        }
        for keyword in INT_RANGE_FIELDS.into_iter().chain(FLOAT_RANGE_FIELDS) {
            assert!(reads(&format!("{keyword}[0..inf]")), "{keyword}");
        }
        for keyword in ALIAS_NAME_FIELDS {
            let pattern = ParsedAliasPattern::parse(&format!("{keyword}[x]"), 0);
            assert!(pattern.is_some(), "{keyword}");
        }
    }

    #[test]
    fn fields_and_plain_names_are_left_alone() {
        let fields: Vec<String> = WORD_FIELDS
            .into_iter()
            .map(str::to_string)
            .chain(NAME_FIELDS.map(|keyword| format!("{keyword}[x]")))
            .chain(INT_RANGE_FIELDS.map(|keyword| format!("{keyword}[-5..inf]")))
            .chain(FLOAT_RANGE_FIELDS.map(|keyword| format!("{keyword}[-inf..0.5]")))
            .chain(
                [
                    "<thing>",
                    "<thing.big>",
                    "GFX_<thing>_big",
                    "\"scalar\"",
                    "inf",
                    "yes",
                    "0.5",
                    "pool",
                    "scale",
                    "country",
                ]
                .map(str::to_string),
            )
            .collect();
        for field in &fields {
            let rules = format!("thing = {{ {field} = {field} {field} }}");
            assert_eq!(problems(&rules), [], "{field}");
        }
        let keys = "thing = { localization = scalar boot = bool floats = float }";
        assert_eq!(problems(keys), []);
    }

    #[test]
    fn keys_and_nested_rules_are_checked_where_they_stand() {
        let rules = "thing = {\n\tsubtype[big] = {\n\t\tscalr = {\n\t\t\tenm[x] = int\n\t\t}\n\t}\n\t{ a = vale[y] }\n}\n";
        let found: Vec<_> = problems(rules)
            .into_iter()
            .map(|(line, col, message)| (line, col, message.split('`').nth(1).unwrap().to_string()))
            .collect();
        assert_eq!(
            found,
            [
                (3, 2, "scalr".to_string()),
                (4, 3, "enm[x]".to_string()),
                (7, 7, "vale[y]".to_string()),
            ]
        );
    }

    #[test]
    fn only_the_subtypes_of_a_type_hold_rules() {
        let rules = "types = {\n\ttype[thing] = {\n\t\tpath = \"vale[x]\"\n\t\tlocalisation = { name = scalr }\n\t\tsubtype[big] = {\n\t\t\ta = vale[y]\n\t\t}\n\t}\n}\nenums = { enum[words] = { scalr vale[x] } }\nvalues = { value[flag] = { boool } }\n";
        let found = problems(rules);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].0, found[0].1), (6, 7));
    }

    #[test]
    fn a_subtype_without_its_bracket_is_skipped() {
        for rules in [
            "thing = {\n\tsubtype[big = { a = int }\n}\n",
            "types = { type[thing] = {\n\tsubtype[big = { a = int }\n} }\n",
        ] {
            let found = problems(rules);
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!(
                found[0],
                (
                    2,
                    1,
                    "cwtools cannot read `subtype[big`, so it skips this block".to_string()
                )
            );
        }
    }

    #[test]
    fn alias_names_take_fewer_fields() {
        for name in [
            "add_flag",
            "<thing>",
            "add_<thing>_factor",
            "enum[x]",
            "value[x]_mult",
            "scope_field",
        ] {
            let rules = format!("alias[effect:{name}] = int\nsingle_alias[x] = int\n");
            assert_eq!(problems(&rules), [], "{name}");
        }
        for (name, hint) in [
            ("enm[x]", " Did you mean `enum[x]`?"),
            ("scope[country]", ""),
            ("<thing>_<other>", ""),
        ] {
            let found = problems(&format!("alias[effect:{name}] = int\n"));
            let expected = format!(
                "cwtools cannot read the alias name `{name}`, so it only matches that exact text"
            );
            let expected = if hint.is_empty() {
                expected
            } else {
                format!("{expected}.{hint}")
            };
            assert_eq!(found, [(1, 0, expected)], "{name}");
        }
    }

    #[test]
    fn a_misspelled_alias_is_no_type() {
        assert_eq!(
            problems("alais[effect:x] = int\nmacro[x] = { a = int }\nthing = { a = int }\n"),
            [(
                1,
                0,
                "cwtools cannot read `alais[effect:x]`, so nothing uses this rule. \
                 Did you mean `alias[effect:x]`?"
                    .to_string()
            )]
        );
    }

    #[test]
    fn a_single_alias_label_is_no_field() {
        let label = "thing = { clause_single_alias[a] = single_alias_right[b] }";
        assert_eq!(problems(label), []);
        let no_label = "thing = { clause_single_alias[a] = int }";
        assert_eq!(problems(no_label).len(), 1);
    }
}
