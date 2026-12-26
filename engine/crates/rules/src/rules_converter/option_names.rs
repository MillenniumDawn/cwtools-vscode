use super::*;
use crate::ruleset_loader::RuleParseError;
use cwtools_error_codes::CW607_RULES_DEAD_NAME;
use cwtools_parser::ast::SourcePos;
use std::collections::HashSet;
use std::path::Path;

/// The options that the converter reads in each entry of a data block.
const BLOCK_OPTIONS: [(&str, &[&str]); 5] = [
    (
        "types",
        &[
            "path",
            "path_strict",
            "path_file",
            "path_extension",
            "name_field",
            "name_prefix",
            "type_key_prefix",
            "starts_with",
            "skip_root_key",
            "type_per_file",
            "unique",
            "severity",
            "should_be_used",
            "localisation",
            "modifiers",
            "subtype",
        ],
    ),
    (
        "enums",
        &[
            "path",
            "path_strict",
            "path_file",
            "path_extension",
            "start_from_root",
            "name",
        ],
    ),
    (
        "links",
        &[
            "input_scopes",
            "output_scope",
            "prefix",
            "from_data",
            "data_source",
        ],
    ),
    ("scopes", &["aliases", "is_subscope_of"]),
    ("modifier_categories", &["supported_scopes"]),
];

/// Those of a `##` comment.
const COMMENT_OPTIONS: [&str; 22] = [
    "cardinality",
    "severity",
    "scope",
    "push_scope",
    "replace_scope",
    "replace_scopes",
    "error_if_only_match",
    "default_bool",
    "required_instances",
    "required_any_instance",
    "outgoingReferenceLabel",
    "incomingReferenceLabel",
    "type_key_filter",
    "graph_related_types",
    "display_name",
    "abbreviation",
    "starts_with",
    "only_if_not",
    "unique",
    "type_per_file",
    "path_strict",
    "should_be_used",
];

/// Those of a `##` comment without a value.
const COMMENT_FLAGS: [&str; 4] = ["required", "optional", "primary", "explicit"];

/// The scopes that `replace_scope` sets, in any case.
const REPLACED_SCOPES: [&str; 10] = [
    "this",
    "root",
    "from",
    "fromfrom",
    "fromfromfrom",
    "fromfromfromfrom",
    "prev",
    "prevprev",
    "prevprevprev",
    "prevprevprevprev",
];

/// The options whose name is misspelled, so nothing reads them. Other tools have options of their
/// own, so any other name passes.
pub(crate) fn validate_option_names(
    ast: &ParsedFile,
    table: &StringTable,
    path: &Path,
) -> Vec<RuleParseError> {
    let mut check = OptionCheck {
        path,
        reported: HashSet::new(),
        errors: Vec::new(),
    };
    for child in &ast.root_children {
        let Some(block) = ast.arena.keyed_clause(child) else {
            continue;
        };
        let key = table.get_string(block.key.normal).unwrap_or_default();
        let Some((_, known)) = BLOCK_OPTIONS.iter().find(|(name, _)| *name == key) else {
            continue;
        };
        let entries = block.children.iter();
        for entry in entries.filter_map(|child| ast.arena.keyed_clause(child)) {
            for option in entry.children {
                let Child::Leaf(idx) = option else { continue };
                let leaf = &ast.arena.leaves[*idx as usize];
                let key = table.get_string(leaf.key.normal).unwrap_or_default();
                // `subtype[name]`
                let name = key.split('[').next().unwrap_or_default();
                check.option(name, known, leaf.pos.start);
            }
        }
    }
    for comment in &ast.arena.comments {
        let text = ast.arena.comment_text(comment).unwrap_or_default().trim();
        if let Some(option) = text.strip_prefix("##") {
            check.comment(option, comment.pos.start);
        }
    }
    check.errors
}

struct OptionCheck<'a> {
    path: &'a Path,
    reported: HashSet<String>,
    errors: Vec<RuleParseError>,
}

impl OptionCheck<'_> {
    fn comment(&mut self, option: &str, pos: SourcePos) {
        let Some((name, value)) = option.split_once('=') else {
            return self.option(option.trim(), &COMMENT_FLAGS, pos);
        };
        let name = name.trim();
        self.option(name, &COMMENT_OPTIONS, pos);
        if name == "replace_scope" || name == "replace_scopes" {
            let pairs = directive_value(value.trim()).trim_start_matches('{');
            let before_equals = pairs.split('=').rev().skip(1);
            for scope in before_equals.filter_map(|part| part.split_whitespace().last()) {
                self.option(&scope.to_ascii_lowercase(), &REPLACED_SCOPES, pos);
            }
        }
    }

    fn option(&mut self, name: &str, known: &[&str], pos: SourcePos) {
        if known.contains(&name) {
            return;
        }
        let Some(meant) = nearest(name, known.iter().copied()) else {
            return;
        };
        // One name can be on every rule of a file.
        if self.reported.insert(name.to_string()) {
            let problem = format!("cwtools does not read the option `{name}`");
            self.errors.push(RuleParseError::new(
                &CW607_RULES_DEAD_NAME,
                self.path.to_path_buf(),
                pos.line,
                pos.col,
                with_hint(problem, Some(meant)),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::parser::parse_string;

    /// The line of each misspelled option in `rules`, with the name it stands for.
    fn problems(rules: &str) -> Vec<(u32, String, String)> {
        let table = StringTable::new();
        let ast = parse_string(rules, &table);
        assert!(ast.errors.is_empty(), "{:?}", ast.errors);
        validate_option_names(&ast, &table, Path::new("test.cwt"))
            .into_iter()
            .map(|error| {
                let names: Vec<_> = error.message.split('`').collect();
                assert_eq!(error.code, "CW607");
                assert_eq!(names[0], "cwtools does not read the option ");
                assert_eq!(names[2], ". Did you mean ");
                (error.line, names[1].to_string(), names[3].to_string())
            })
            .collect()
    }

    /// `name` without the letter in its middle.
    fn misspell(name: &str) -> String {
        let middle = name.len() / 2;
        format!("{}{}", &name[..middle], &name[middle + 1..])
    }

    #[test]
    fn each_option_is_known_and_a_typo_in_it_is_reported() {
        let mut places = Vec::new();
        for (block, options) in BLOCK_OPTIONS {
            let entry = |name: &str| format!("{block} = {{\n\tx = {{ {name} = a }}\n}}\n");
            places.extend(
                options
                    .iter()
                    .map(|name| (*name, entry(name), entry(&misspell(name)))),
            );
        }
        for name in COMMENT_OPTIONS {
            let comment = |name: &str| format!("r = {{\n\t## {name} = {{ a }}\n\ta = int\n}}\n");
            places.push((name, comment(name), comment(&misspell(name))));
        }
        for name in COMMENT_FLAGS {
            let comment = |name: &str| format!("r = {{\n\t##{name}\n\ta = int\n}}\n");
            places.push((name, comment(name), comment(&misspell(name))));
        }
        for name in REPLACED_SCOPES {
            let comment =
                |name: &str| format!("\n##replace_scopes = {{ this = a {name} = b }} # c\n");
            places.push((name, comment(name), comment(&misspell(name))));
        }
        for (name, good, bad) in places {
            assert_eq!(problems(&good), [], "{good}");
            let found = problems(&bad);
            assert_eq!(found.len(), 1, "{bad}: {found:?}");
            // `from`, `fromfrom` and so on are one word apart.
            assert_eq!((found[0].0, &*found[0].2), (2, name), "{bad}");
        }
    }

    #[test]
    fn typos_of_every_shape_are_reported() {
        for (comment, typo, meant) in [
            ("## scopes = country", "scopes", "scope"),
            ("##Scope = country", "Scope", "scope"),
            ("## cardinaltiy = 0..1", "cardinaltiy", "cardinality"),
            ("## ardinality = 0..1", "ardinality", "cardinality"),
            (
                "## required_instance = { a = $ }",
                "required_instance",
                "required_instances",
            ),
            ("## Optional", "Optional", "optional"),
            ("## replace_scope = {tihs = a root = b}", "tihs", "this"),
            (
                "## replace_scope = { THIS = a FROM.FROM = b }",
                "from.from",
                "fromfrom",
            ),
        ] {
            let expected = [(1, typo.to_string(), meant.to_string())];
            assert_eq!(
                problems(&format!("{comment}\na = int\n")),
                expected,
                "{comment}"
            );
        }
        let type_option = "types = { type[a] = { subtpe[b] = { } skip_root_keys = c } }";
        assert_eq!(
            problems(type_option),
            [
                (1, "subtpe".into(), "subtype".into()),
                (1, "skip_root_keys".into(), "skip_root_key".into())
            ]
        );
    }

    #[test]
    fn other_names_and_text_pass() {
        let rules = "## event_type = country
## type_key_filter <> a
## this option takes one of a = b
## optional, unless c
### scopes = country
# scopes = country
## replace_scope = { ROOT = a FROMFROM = b } # form = c
a = { pth = int }
types = { type[a] = { images = b base_type = c } }
links = { a = { type = scope desc = b from_argument = yes } }
enums = { enum[a] = { pth } }
pth = { a = { pth = int } }
";
        assert_eq!(problems(rules), []);
    }

    #[test]
    fn a_misspelled_option_is_reported_once() {
        let rules = "## scopes = a\nalias[a:b] = int\n## scopes = b\nalias[a:c] = int\n";
        assert_eq!(problems(rules), [(1, "scopes".into(), "scope".into())]);
    }
}
