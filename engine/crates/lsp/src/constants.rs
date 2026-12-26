//! `@` constants. One belongs to the file that defines it.

use cwtools_info::{InfoService, leaf_value_string};
use cwtools_parser::ast::ParsedFile;
use cwtools_string_table::string_table::StringTable;

/// The constants that the script `ast` can use, with their values. They come from the script
/// itself, so one counts as soon as it is typed. Only Stellaris also reads those of
/// `common/scripted_variables` everywhere, whose values the index does not keep.
pub(crate) fn usable_constants(
    ast: &ParsedFile,
    table: &StringTable,
    info: &InfoService,
    language: &str,
) -> impl Iterator<Item = (String, Option<String>)> {
    let own = ast.arena.leaves.iter().filter_map(|leaf| {
        let constant = |key: &str| key.starts_with('@').then(|| key.to_string());
        let name = table.with_string(leaf.key.normal, constant)??;
        Some((name, Some(leaf_value_string(&leaf.value, table))))
    });
    let shares = language.eq_ignore_ascii_case("stellaris");
    let shared = info
        .files
        .iter()
        .filter(move |(uri, _)| shares && uri.contains("/common/scripted_variables/"))
        .filter_map(|(_, file)| file.defined_variables_ns.get("@"))
        .flatten()
        .map(|constant| (constant.name.clone(), None));
    own.chain(shared)
}
