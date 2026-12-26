//! HOI4 files whose outermost blocks are named after something defined elsewhere: a decision
//! category or a country tag.

use cwtools_parser::ast::{SourceRange, Value};
use cwtools_parser::fix::SuggestedFix;
use cwtools_parser::unquote;

use crate::common::key_token_end;
use crate::ctx::ValidationCtx;
use crate::per_game::common::{assigned_leaf, parent_dir_is};
use crate::rule_core::{best_suggestion, unknown_country_tag, unknown_country_tag_error};
use crate::{ValidationError, error_codes};

const DECISION_CATEGORY: &str = "decision_category";

#[derive(Clone, Copy)]
enum NamedAfter {
    DecisionCategory,
    /// Next to blocks such as `default`, which do not look like a country tag.
    Country,
}

impl NamedAfter {
    fn of(logical_path: &str) -> Option<Self> {
        const COUNTRY_FOLDERS: [&str; 4] = [
            "common/names",
            "common/units/names",
            "gfx/interface/equipmentdesigner/graphic_db",
            "portraits",
        ];
        if parent_dir_is(logical_path, "common/decisions") {
            Some(Self::DecisionCategory)
        } else if logical_path.eq_ignore_ascii_case("common/countries/colors.txt")
            || COUNTRY_FOLDERS
                .iter()
                .any(|folder| parent_dir_is(logical_path, folder))
        {
            Some(Self::Country)
        } else {
            None
        }
    }
}

pub(crate) fn check(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    let Some(named_after) = NamedAfter::of(ctx.logical_path) else {
        return;
    };
    for child in &ctx.ast.root_children {
        let Some(leaf) = assigned_leaf(child, ctx.ast) else {
            continue;
        };
        if !matches!(leaf.value, Value::Clause(_)) {
            continue;
        }
        let key = ctx.table.get_string(leaf.key.normal).unwrap_or_default();
        let range = SourceRange {
            start: leaf.pos.start,
            end: key_token_end(leaf, &key, ctx.table),
        };
        errors.extend(match named_after {
            NamedAfter::DecisionCategory => unknown_category(ctx, unquote(&key), range),
            NamedAfter::Country => unknown_country_tag(ctx, unquote(&key))
                .map(|tag| unknown_country_tag_error(ctx, &tag, range)),
        });
    }
}

/// The base game may define the category, so there is no error without the base game.
fn unknown_category(
    ctx: &ValidationCtx,
    name: &str,
    range: SourceRange,
) -> Option<ValidationError> {
    let index = ctx.type_index.filter(|index| index.complete)?;
    let known = index.instances(DECISION_CATEGORY);
    if known.is_empty() || index.contains(DECISION_CATEGORY, name) {
        return None;
    }
    let code = &error_codes::CW500_TYPE_NOT_FOUND;
    let error = ValidationError::from_code_with(
        code,
        code.severity,
        ctx.file_path,
        range.start.line,
        range.start.col,
        format!("Decision category '{name}' is not defined in common/decisions/categories"),
    )
    .with_end(range.end);
    Some(
        match best_suggestion(
            name,
            known.iter().map(|(_, category)| category.name.as_str()),
        ) {
            Some(candidate) => error.with_fix(SuggestedFix::replace(
                cwtools_i18n::format(cwtools_i18n::Key::ActionDidYouMean, &[candidate]),
                range,
                candidate,
            )),
            None => error,
        },
    )
}
