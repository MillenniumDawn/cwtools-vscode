//! The uses of names in open files. The index can be behind the text in the editor, so it is
//! only asked about files that are not open.

use std::collections::HashSet;
use std::sync::Arc;

use cwtools_info::{CurrentUses, InfoService, UseSite};
use cwtools_parser::ast::ParsedFile;
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::StringTable;

use crate::paths::logical_path_from_uri;

#[cfg(test)]
thread_local! {
    /// The files whose uses were read outside of the index.
    pub(crate) static READ_FILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The open files and the names they use now.
pub(crate) struct OpenUses {
    uris: HashSet<String>,
    uses: CurrentUses,
}

impl OpenUses {
    pub(super) fn new(uris: HashSet<String>, uses: CurrentUses) -> Self {
        Self { uris, uses }
    }

    pub(super) fn add(
        &mut self,
        uri: &str,
        ast: &ParsedFile,
        table: &StringTable,
        ruleset: &RuleSet,
        workspace_prefix: &Option<Arc<str>>,
    ) {
        #[cfg(test)]
        READ_FILES.set(READ_FILES.get() + 1);
        let logical_path = logical_path_from_uri(uri, workspace_prefix);
        self.uses.add(uri, ast, table, ruleset, &logical_path);
    }

    pub(super) fn uses(&self) -> &CurrentUses {
        &self.uses
    }

    /// The first `limit` uses of an instance, open files first, and how many there are.
    pub(crate) fn find(
        &self,
        info: &InfoService,
        type_name: &str,
        name: &str,
        limit: usize,
    ) -> (Vec<UseSite>, usize) {
        let open = info.current_uses_of(&self.uses, type_name, name);
        let closed = info
            .uses_of(type_name, name)
            .filter(|site| !self.uris.contains(&*site.file));
        let mut sites = open.chain(closed);
        let first: Vec<_> = sites.by_ref().take(limit).collect();
        let total = first.len() + sites.count();
        (first, total)
    }
}

#[cfg(test)]
mod tests {
    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_converter::ast_to_ruleset;

    use super::*;
    use crate::navigation::test_rules::type_ref_ruleset;

    /// `my_type` lives under `events/`, which is where `base` is a reference.
    const IN_PATH: &str = "file:///events/test.txt";

    /// The first `limit` uses that `find` gives for one open file, and how many there are.
    fn find(
        info: &InfoService,
        ruleset: &RuleSet,
        (type_name, name): (&str, &str),
        (uri, source): (&str, &str),
        limit: usize,
    ) -> (Vec<UseSite>, usize) {
        let table = StringTable::new();
        let uris = HashSet::from([uri.to_string()]);
        let mut open = OpenUses::new(uris, info.current_uses(ruleset));
        let ast = parse_string(source, &table);
        open.add(uri, &ast, &table, ruleset, &Some("file:///".into()));
        open.find(info, type_name, name, limit)
    }

    fn scan_at(uri: &str, source: &str) -> Vec<UseSite> {
        let target = ("my_type", "my_instance");
        let info = InfoService::new();
        find(
            &info,
            &type_ref_ruleset(),
            target,
            (uri, source),
            usize::MAX,
        )
        .0
    }

    /// `(line, key col, value col)` of each site.
    fn spots(sites: &[UseSite]) -> Vec<(u32, u16, u16)> {
        sites
            .iter()
            .map(|site| (site.key.line, site.key.col, site.value.col))
            .collect()
    }

    #[test]
    fn a_reference_is_found_with_its_key_and_its_name() {
        let sites = scan_at(IN_PATH, "foo = { base = my_instance }\n");
        assert_eq!(sites[0].file.as_ref(), IN_PATH);
        assert_eq!(spots(&sites), [(1, 8, 15)]);
    }

    #[test]
    fn a_key_outside_the_rules_that_make_it_a_reference_is_none() {
        // The alias rule also names `base`, but alias roots do not apply on
        // their own: an unrelated file has no enclosing rule for the leaf.
        let sites = scan_at("file:///other/test.txt", "foo = { base = my_instance }\n");
        assert!(sites.is_empty(), "not a reference here: {sites:?}");
    }

    #[test]
    fn a_reference_follows_the_alias_it_is_in() {
        let table = StringTable::new();
        let ruleset = ast_to_ruleset(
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
        let file = ("file:///events/e.txt", source);
        let info = InfoService::new();
        let (sites, _) = find(&info, &ruleset, ("event", "alpha"), file, usize::MAX);
        let lines: Vec<u32> = sites.iter().map(|site| site.key.line).collect();
        assert_eq!(lines, [4], "only the alias use counts: {sites:?}");
    }

    const FANOUT: usize = 64;

    #[test]
    fn a_limit_keeps_the_first_sites_in_order_and_counts_the_rest() {
        // One reference per line, each followed by an `other` leaf that names the target
        // but is not a reference.
        let source: String = (0..FANOUT)
            .map(|idx| format!("foo_{idx} = {{ base = my_instance other = my_instance }}\n"))
            .collect();
        let expected: Vec<(u32, u16, u16)> = (0..FANOUT)
            .map(|idx| {
                let key_col = format!("foo_{idx} = {{ ").len() as u16;
                (idx as u32 + 1, key_col, key_col + 7)
            })
            .collect();
        assert_eq!(spots(&scan_at(IN_PATH, &source)), expected);

        let target = ("my_type", "my_instance");
        let info = InfoService::new();
        let (sites, total) = find(&info, &type_ref_ruleset(), target, (IN_PATH, &source), 5);
        assert_eq!(spots(&sites), expected[..5]);
        assert_eq!(total, FANOUT);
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
        let mut found = spots(&scan_at(IN_PATH, source));
        found.sort_unstable();
        assert_eq!(found, expected);
    }

    #[test]
    fn a_call_is_found_and_the_definition_it_calls_is_not() {
        let table = StringTable::new();
        let ruleset = ast_to_ruleset(
            &parse_string(
                r#"
types = { type[scripted_effect] = { path = "game/common/scripted_effects" } }
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
alias[effect:<scripted_effect>] = yes
"#,
                &table,
            ),
            &table,
        );
        let path = "common/scripted_effects/e.txt";
        let source = "my_se = { log = hi }\nmy_caller = { my_se = yes }\n";
        let mut info = InfoService::new();
        let ast = parse_string(source, &table);
        info.index_file_with_path("file:///e.txt", &ast, &table, &ruleset, path);
        let target = ("scripted_effect", "my_se");
        let file = ("file:///e.txt", source);
        let (sites, total) = find(&info, &ruleset, target, file, usize::MAX);
        assert_eq!(spots(&sites), [(2, 14, 14)]);
        assert_eq!(total, 1, "the index has the same call");
    }
}
