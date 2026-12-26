use std::collections::HashSet;
use std::sync::Arc;

#[cfg(test)]
thread_local! {
    static AST_LEAF_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CLASSIFIED_FILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static GRAPH_PREPARATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_ast_leaf_visits() {
    AST_LEAF_VISITS.set(0);
}

#[cfg(test)]
pub(crate) fn ast_leaf_visits() -> usize {
    AST_LEAF_VISITS.get()
}

use cwtools_info::{SourceLocation, UseSite};
use cwtools_parser::ast::{Child, Leaf, ParsedFile, Value};
use cwtools_parser::unquote;
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::StringTable;

use crate::paths::logical_path_from_uri;

#[derive(Debug, Default)]
pub(crate) struct BoundedUseSites {
    pub(crate) sites: Vec<UseSite>,
    pub(crate) total: usize,
}

struct OpenScript {
    uri: String,
    logical_path: String,
    ast: Arc<ParsedFile>,
}

/// One graph request's search inputs. Even buffers with no AST mask the index.
pub(crate) struct PreparedOpenSites<'a> {
    pub(super) open_uris: HashSet<String>,
    scripts: Vec<OpenScript>,
    ruleset: &'a RuleSet,
    patterns: Vec<cwtools_info::TypePatternAlias>,
    table: &'a StringTable,
}

/// Walk open documents' ASTs for use sites of `instance_name`.
///
/// `docs` is a snapshot of `(uri, ast)` pairs rather than the document store
/// itself, so the caller can release the `documents` mutex before the walk —
/// every `did_change` needs that same mutex (#472).
pub(crate) fn scan_use_sites(
    type_name: &str,
    instance_name: &str,
    docs: &[(String, Arc<ParsedFile>)],
    ruleset: &RuleSet,
    workspace_prefix: &Option<Arc<str>>,
    string_table: &StringTable,
    definitions: &[(String, SourceLocation)],
) -> Vec<UseSite> {
    let patterns = cwtools_info::build_type_patterns(ruleset);
    let mut results = Vec::new();
    for (file_uri, ast) in docs {
        let search = TypeRefSearch {
            type_name,
            instance_name,
            file_uri,
            ruleset,
            logical_path: &logical_path_from_uri(file_uri, workspace_prefix),
            table: string_table,
            patterns: &patterns,
            definitions,
            ast,
        };
        results.extend(search.use_sites(search.locations()));
    }
    results
}

impl<'a> PreparedOpenSites<'a> {
    pub(super) fn new(
        docs: Vec<(String, Arc<ParsedFile>)>,
        open_uris: HashSet<String>,
        ruleset: &'a RuleSet,
        workspace_prefix: &Option<Arc<str>>,
        table: &'a StringTable,
    ) -> Self {
        #[cfg(test)]
        GRAPH_PREPARATIONS.set(GRAPH_PREPARATIONS.get() + 1);
        let scripts = docs
            .into_iter()
            .map(|(uri, ast)| OpenScript {
                logical_path: logical_path_from_uri(&uri, workspace_prefix),
                uri,
                ast,
            })
            .collect();
        Self {
            open_uris,
            scripts,
            ruleset,
            patterns: cwtools_info::build_type_patterns(ruleset),
            table,
        }
    }

    /// Retain only `limit` sites but count every match for omission reporting.
    pub(super) fn scan_bounded(
        &self,
        type_name: &str,
        instance_name: &str,
        definitions: &[(String, SourceLocation)],
        limit: usize,
    ) -> BoundedUseSites {
        let mut results = BoundedUseSites::default();
        for script in &self.scripts {
            let search = TypeRefSearch {
                type_name,
                instance_name,
                file_uri: &script.uri,
                ruleset: self.ruleset,
                logical_path: &script.logical_path,
                table: self.table,
                patterns: &self.patterns,
                definitions,
                ast: &script.ast,
            };
            let mut found = search.locations();
            results.total += found.len();
            found.truncate(limit - results.sites.len());
            results.sites.extend(search.use_sites(found));
        }
        results
    }
}

/// What to look for in one file: the reference target plus the rules, table and
/// path needed to classify a candidate.
struct TypeRefSearch<'a> {
    type_name: &'a str,
    instance_name: &'a str,
    file_uri: &'a str,
    ruleset: &'a RuleSet,
    logical_path: &'a str,
    table: &'a StringTable,
    patterns: &'a [cwtools_info::TypePatternAlias],
    definitions: &'a [(String, SourceLocation)],
    ast: &'a ParsedFile,
}

impl TypeRefSearch<'_> {
    /// The key and name location of every use in the file, in file order.
    fn locations(&self) -> Vec<(SourceLocation, SourceLocation)> {
        let mut keys = Vec::new();
        let named = self.walk(&self.ast.root_children, &mut keys) || self.names_outermost_block();
        let mut sites = if named {
            #[cfg(test)]
            CLASSIFIED_FILES.set(CLASSIFIED_FILES.get() + 1);
            cwtools_info::type_ref_locations(
                self.ast,
                self.table,
                self.ruleset,
                self.logical_path,
                self.type_name,
                self.instance_name,
            )
        } else {
            Vec::new()
        };
        sites.append(&mut keys);
        sites.sort_by_key(|(key, _)| (key.line, key.col));
        sites
    }

    /// Whether an outermost block of the file is named after the target.
    fn names_outermost_block(&self) -> bool {
        let kind = cwtools_info::outermost_block_type(self.ruleset, self.logical_path);
        kind == Some(self.type_name)
            && self.ast.root_children.iter().any(|child| {
                let Child::Leaf(idx) = child else {
                    return false;
                };
                let key = self.ast.arena.leaves[*idx as usize].key.normal;
                self.table
                    .with_string(key, |raw| unquote(raw) == self.instance_name)
                    .unwrap_or(false)
            })
    }

    fn use_sites(
        &self,
        locations: Vec<(SourceLocation, SourceLocation)>,
    ) -> impl Iterator<Item = UseSite> {
        let file: Arc<str> = Arc::from(self.file_uri);
        locations.into_iter().map(move |(key, value)| UseSite {
            file: Arc::clone(&file),
            key,
            value,
        })
    }

    /// Collect the keys that use the target, and tell whether a value ends with
    /// its name. Only then is classifying the file's references worth its cost.
    fn walk(&self, children: &[Child], keys: &mut Vec<(SourceLocation, SourceLocation)>) -> bool {
        let mut named = false;
        for child in children {
            let value = match child {
                Child::Leaf(idx) => {
                    #[cfg(test)]
                    AST_LEAF_VISITS.set(AST_LEAF_VISITS.get() + 1);
                    let leaf = &self.ast.arena.leaves[*idx as usize];
                    keys.extend(self.key_use(leaf));
                    &leaf.value
                }
                Child::LeafValue(idx) => &self.ast.arena.leaf_values[*idx as usize].value,
                Child::Comment(_) | Child::ConditionalParam(_) => continue,
            };
            named |= match value {
                Value::Clause(nested) => self.walk(nested, keys),
                Value::String(text) | Value::QString(text) => self
                    .table
                    .with_string(text.normal, |raw| {
                        unquote(raw).ends_with(self.instance_name)
                    })
                    .unwrap_or(false),
                _ => false,
            };
        }
        named
    }

    /// The locations of `leaf`'s key and of the target's name in it, unless the
    /// leaf is a definition of the target.
    fn key_use(&self, leaf: &Leaf) -> Option<(SourceLocation, SourceLocation)> {
        let key = SourceLocation {
            line: leaf.pos.start.line,
            col: leaf.pos.start.col,
            end: (leaf.pos.end.line, leaf.pos.end.col),
        };
        let name = self
            .table
            .with_string(leaf.key.normal, |text| {
                cwtools_info::name_in_type_pattern(
                    self.patterns,
                    self.type_name,
                    self.instance_name,
                    text,
                    key,
                )
            })
            .flatten()?;
        let is_definition = self
            .definitions
            .iter()
            .any(|(uri, at)| uri == self.file_uri && at.line == key.line && at.col == key.col);
        (!is_definition).then_some((key, name))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use cwtools_parser::parser::parse_string;

    use super::*;
    use crate::navigation::test_rules::type_ref_ruleset;

    /// `my_type` lives under `events/`, which is where `base` is a reference.
    const IN_PATH: &str = "file:///events/test.txt";

    fn scan_at(uri: &str, source: &str) -> Vec<cwtools_info::UseSite> {
        let table = StringTable::new();
        let parsed = parse_string(source, &table);
        let docs = vec![(uri.to_string(), Arc::new(parsed))];
        let ws_uri: Option<Arc<str>> = Some("file:///".into());
        scan_use_sites(
            "my_type",
            "my_instance",
            &docs,
            &type_ref_ruleset(),
            &ws_uri,
            &table,
            &[],
        )
    }

    fn scan(source: &str) -> Vec<cwtools_info::UseSite> {
        scan_at(IN_PATH, source)
    }

    #[test]
    fn test_scan_use_sites() {
        let sites = scan("foo = { base = my_instance }\n");
        assert_eq!(sites.len(), 1, "expected one use site");
        assert_eq!(sites[0].file.as_ref(), IN_PATH);
        // The leaf key `base` starts at column 8, the value at column 15.
        assert_eq!((sites[0].key.line, sites[0].key.col), (1, 8));
        assert_eq!((sites[0].value.line, sites[0].value.col), (1, 15));
    }

    #[test]
    fn scan_use_sites_ignores_a_key_outside_the_rules_that_make_it_a_reference() {
        // The alias rule also names `base`, but alias roots do not apply on
        // their own: an unrelated file has no enclosing rule for the leaf.
        let sites = scan_at("file:///other/test.txt", "foo = { base = my_instance }\n");
        assert!(sites.is_empty(), "not a reference here: {sites:?}");
    }

    #[test]
    fn scan_use_sites_follows_parsed_alias_context() {
        let table = StringTable::new();
        let ruleset = cwtools_rules::rules_converter::ast_to_ruleset(
            &parse_string(
                r#"
types = { type[event] = { path = "game/events" name_field = id } }
event = {
    id = scalar
    metadata = { id = scalar }
    immediate = { alias_name[effect] = alias_match_left[effect] }
}
alias[effect:country_event] = { id = <event> }
"#,
                &table,
            ),
            &table,
        );
        let source = "country_event = {\n\
            id = alpha\n\
            metadata = { id = alpha }\n\
            immediate = { country_event = { id = alpha } }\n\
        }\n";
        let docs = vec![(
            "file:///events/e.txt".to_string(),
            Arc::new(parse_string(source, &table)),
        )];
        let ws_uri: Option<Arc<str>> = Some("file:///".into());
        let sites = scan_use_sites("event", "alpha", &docs, &ruleset, &ws_uri, &table, &[]);
        let lines: Vec<u32> = sites.iter().map(|site| site.key.line).collect();
        assert_eq!(lines, [4], "only the alias use counts: {sites:?}");
    }

    #[test]
    fn bounded_scan_counts_high_fanout_without_materializing_matches() {
        let source: String = (0..64)
            .map(|idx| format!("foo_{idx} = {{ base = my_instance }}\n"))
            .collect();
        let table = StringTable::new();
        let parsed = parse_string(&source, &table);
        let docs = vec![(IN_PATH.to_string(), Arc::new(parsed))];
        let ws_uri: Option<Arc<str>> = Some("file:///".into());
        let ruleset = type_ref_ruleset();
        let prepared = PreparedOpenSites::new(docs, HashSet::new(), &ruleset, &ws_uri, &table);
        let bounded = prepared.scan_bounded("my_type", "my_instance", &[], 3);

        assert_eq!(bounded.sites.len(), 3);
        assert_eq!(bounded.total, 64);
        assert_eq!(bounded.sites[0].key.line, 1);
        assert_eq!(bounded.sites[2].key.line, 3);
    }

    const FANOUT: usize = 64;

    /// One reference per line, each followed by an `other` leaf that names the
    /// target but is not a reference.
    fn fanout_source() -> String {
        (0..FANOUT)
            .map(|idx| format!("foo_{idx} = {{ base = my_instance other = my_instance }}\n"))
            .collect()
    }

    /// `(line, key col, value col)` of each site.
    fn spots(sites: &[cwtools_info::UseSite]) -> Vec<(u32, u16, u16)> {
        sites
            .iter()
            .map(|site| (site.key.line, site.key.col, site.value.col))
            .collect()
    }

    #[test]
    fn high_fanout_scan_keeps_ordered_sites_and_bounded_totals() {
        let source = fanout_source();
        let expected: Vec<(u32, u16, u16)> = (0..FANOUT)
            .map(|idx| {
                let key_col = format!("foo_{idx} = {{ ").len() as u16;
                (idx as u32 + 1, key_col, key_col + 7)
            })
            .collect();
        assert_eq!(spots(&scan(&source)), expected);

        let table = StringTable::new();
        let docs = vec![(IN_PATH.to_string(), Arc::new(parse_string(&source, &table)))];
        let ws_uri: Option<Arc<str>> = Some("file:///".into());
        let ruleset = type_ref_ruleset();
        let prepared = PreparedOpenSites::new(docs, HashSet::new(), &ruleset, &ws_uri, &table);
        let bounded = prepared.scan_bounded("my_type", "my_instance", &[], 5);
        assert_eq!(spots(&bounded.sites), expected[..5]);
        assert_eq!(bounded.total, FANOUT);
    }

    #[test]
    fn several_references_on_one_line_are_told_apart_by_column() {
        let source = "a = { base = my_instance } b = { other = my_instance } \
            c = { base = \"my_instance\" base = my_instance }\n";
        // The quoted reference's name starts one column past its opening quote.
        let expected: Vec<(u32, u16, u16)> = source
            .match_indices("base")
            .zip([7, 8, 7])
            .map(|((col, _), offset)| (1, col as u16, col as u16 + offset))
            .collect();
        assert_eq!(expected.len(), 3);
        assert_eq!(spots(&scan(source)), expected);
    }

    #[test]
    fn a_file_that_never_names_the_target_is_never_classified() {
        let source: String = (0..FANOUT)
            .map(|idx| format!("foo_{idx} = {{ base = other_{idx} }}\n"))
            .collect();
        CLASSIFIED_FILES.set(0);
        let sites = scan(&source);
        assert!(sites.is_empty(), "no value names the target: {sites:?}");
        assert_eq!(CLASSIFIED_FILES.get(), 0);

        assert_eq!(scan("foo = { base = my_instance }\n").len(), 1);
        assert_eq!(CLASSIFIED_FILES.get(), 1);
    }

    #[test]
    fn scan_use_sites_points_inside_the_quotes_of_a_quoted_reference() {
        let sites = scan("foo = { base = \"my_instance\" }\n");
        assert_eq!(sites.len(), 1, "a quoted reference is still a use site");
        // The opening quote is at column 15; the name itself starts at 16, so a
        // caller can highlight the name without re-reading the file (#472).
        assert_eq!((sites[0].value.line, sites[0].value.col), (1, 16));
    }

    fn scripted_effect_ruleset() -> RuleSet {
        let table = StringTable::new();
        cwtools_rules::rules_converter::ast_to_ruleset(
            &parse_string(
                r#"
types = { type[scripted_effect] = { path = "game/common/scripted_effects" } }
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
alias[effect:<scripted_effect>] = yes
"#,
                &table,
            ),
            &table,
        )
    }

    #[test]
    fn scan_use_sites_finds_scripted_effect_call_keys() {
        let table = StringTable::new();
        let parsed = parse_string("my_caller = { my_se = yes }\n", &table);
        let docs = vec![("file:///caller.txt".to_string(), Arc::new(parsed))];
        let ws_uri: Option<Arc<str>> = Some("file:///".into());
        let sites = scan_use_sites(
            "scripted_effect",
            "my_se",
            &docs,
            &scripted_effect_ruleset(),
            &ws_uri,
            &table,
            &[],
        );
        assert_eq!(sites.len(), 1, "expected the my_se = yes call");
        assert_eq!((sites[0].key.line, sites[0].key.col), (1, 14));
        assert_eq!(
            (sites[0].value.line, sites[0].value.col),
            (sites[0].key.line, sites[0].key.col)
        );
    }

    #[test]
    fn scan_use_sites_skips_the_scripted_effect_definition() {
        let table = StringTable::new();
        let parsed = parse_string("my_se = { log = hi }\n", &table);
        let docs = vec![("file:///e.txt".to_string(), Arc::new(parsed))];
        let ws_uri: Option<Arc<str>> = Some("file:///".into());
        let definition = cwtools_info::SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        };
        let sites = scan_use_sites(
            "scripted_effect",
            "my_se",
            &docs,
            &scripted_effect_ruleset(),
            &ws_uri,
            &table,
            &[("file:///e.txt".to_string(), definition)],
        );
        assert!(sites.is_empty(), "the definition is not a use: {sites:?}");
    }
}
