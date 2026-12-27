//! The division of HOI4's `create_unit`, which is script inside a text:
//! `division = "name = \"1st Brigade\" division_template = \"Armored Brigade\""`.

use cwtools_parser::ast::{Leaf, Value};
use cwtools_parser::parser::parse_string_at;
use cwtools_parser::unquote;
use cwtools_rules::rules_types::{Options, RuleType};
use cwtools_string_table::string_table::{StringId, StringTable};

use crate::ValidationError;
use crate::ctx::ValidationCtx;
use crate::per_game::common::assigned_leaf;
use crate::rule_core::validate_children;

/// The `single_alias` of the rules that describes the script in the text.
const TEXT_RULES: &str = "create_unit_division";

/// `create_unit` and its field with the text, by lowered id.
pub(in crate::per_game) fn keys(table: &StringTable) -> [StringId; 2] {
    ["create_unit", "division"].map(|key| table.intern(key).lower)
}

pub(crate) fn check(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    let mut blocks = ctx.ruleset.single_aliases.iter();
    let Some((_, (RuleType::NodeRule { rules, .. }, _))) =
        blocks.find(|(name, _)| name == TEXT_RULES)
    else {
        return;
    };
    let [create_unit, division] = keys(ctx.table);
    for effect in &ctx.ast.arena.leaves {
        if effect.key.lower == create_unit
            && let Value::Clause(fields) = &effect.value
        {
            let fields = fields.iter().filter_map(|f| assigned_leaf(f, ctx.ast));
            for field in fields.filter(|field| field.key.lower == division) {
                check_text(ctx, field, rules, errors);
            }
        }
    }
}

fn check_text(
    ctx: &ValidationCtx,
    field: &Leaf,
    rules: &[(RuleType, Options)],
    errors: &mut Vec<ValidationError>,
) {
    let Value::QString(text) = &field.value else {
        return;
    };
    let text = ctx.table.get_string(text.normal).unwrap_or_default();
    let text = unquote(&text);
    let mut start = field.value_pos.start;
    start.col = start.col.saturating_add(1);
    let ast = parse_string_at(text, ctx.table, start);
    let syntax_errors = ast.errors.iter();
    let mut found: Vec<_> = syntax_errors
        .map(|error| ValidationError::from_parse_error(error, ctx.file_path))
        .collect();
    if found.is_empty() {
        let (script, begin) = (ctx.for_inline_body(&ast), (start.line, start.col));
        // Only a `meta_effect` can have a `[NAME]` in here, so there is no need to look for one.
        script.in_meta_text.set(true);
        let fields = &ast.root_children;
        validate_children(&script, fields, rules, &mut None, begin, &mut found);
    }

    // Each quote in the text has a `\` in the file, which moves what comes after it.
    let in_file = |(line, col): (u32, u16)| {
        let row = text.lines().nth((line - start.line) as usize);
        let first = if line == start.line { start.col } else { 0 };
        let before = row.unwrap_or_default().chars();
        let before = before.take(col.saturating_sub(first).into());
        let quotes = before.filter(|c| *c == '"').count() as u16;
        (line, col.saturating_add(quotes))
    };
    for mut error in found {
        // One `\` in the text may be two in the file, so a fix could miss its place.
        if text.contains('\\') {
            error.fix = None;
        }
        (error.line, error.col) = in_file((error.line, error.col));
        error.end = error.end.map(in_file);
        for edit in error.fix.iter_mut().flat_map(|fix| &mut fix.edits) {
            for pos in [&mut edit.range.start, &mut edit.range.end] {
                (pos.line, pos.col) = in_file((pos.line, pos.col));
            }
            edit.replacement = edit.replacement.replace('"', "\\\"");
        }
        errors.push(error);
    }
}
