//! HOI4 names that have to be defined somewhere, such as an advisor slot or a font, and are not.

use cwtools_game::constants::Game;
use cwtools_index::TypeIndex;
use cwtools_parser::ast::SourceRange;
use cwtools_parser::fix::SuggestedFix;
use cwtools_parser::unquote;
use cwtools_string_table::string_table::StringId;

use super::suggest::best_suggestion;
use crate::common::starts_with_ci;
use crate::ctx::ValidationCtx;
use crate::{ValidationError, error_codes};

/// The sets whose names all come from definitions, and what a message calls one of them.
/// Other sets hold numbers or names that come up at run time.
const DEFINITIONS: [(&str, &str); 14] = [
    ("ai_equipment_roles", "AI equipment role"),
    ("ai_template_roles", "AI template role"),
    ("bop_range_id", "balance of power range"),
    ("bop_side", "balance of power side"),
    ("building_tag", "building tag"),
    ("character_advisor_slot", "advisor slot"),
    ("cosmetic_tag", "cosmetic tag"),
    ("difficulty_setting", "difficulty setting"),
    ("division_template_name", "division template"),
    ("font_name", "font"),
    ("game_rule_options", "game rule option"),
    ("idea_slot", "idea slot"),
    ("mio_trait_token", "MIO trait"),
    ("variant_name", "equipment variant"),
];

/// The error for the name `text`, which a rule looks up in `set`, when nothing defines it. The
/// base game may define it, so there is none without the base game. `text_pos` covers the name.
pub(super) fn undefined_name_error(
    ctx: &ValidationCtx,
    set: &str,
    text: StringId,
    pos: SourceRange,
    text_pos: SourceRange,
) -> Option<ValidationError> {
    let (_, label) = DEFINITIONS.iter().find(|(name, _)| *name == set)?;
    let index = ctx.type_index.filter(|index| index.complete)?;
    let text = ctx.table.get_string(text)?;
    let name = unquote(&text);
    // The game completes `[...]` and `$PARAM$`, and looks up `var:my_slot`, only at run time.
    if ctx.game != Some(Game::Hoi4) || name.is_empty() || name.contains(['[', '$', ':', '@']) {
        return None;
    }
    let collected = &index.value_set_values;
    if collected.values(set).next().is_none() || is_defined(ctx, index, set, name) {
        return None;
    }
    let error = ValidationError::from_code(
        &error_codes::CW504_NAME_NOT_DEFINED,
        ctx.file_path,
        pos.start.line,
        pos.start.col,
        &[label, name],
    )
    .with_end(pos.end);
    // `SYR_AUTH_S` and `SYR_AUTH_SS` are different tags, so a similar one is rarely the one meant.
    if set == "cosmetic_tag" {
        return Some(error);
    }
    let listed = ctx.ruleset.values.get(set).into_iter().flatten();
    let known = collected.values(set).chain(listed.map(String::as_str));
    let Some(candidate) = best_suggestion(name, known.filter(|known| !known.contains('['))) else {
        return Some(error);
    };
    let replacement = if text.starts_with('"') || candidate.contains(' ') {
        format!("\"{candidate}\"")
    } else {
        candidate.to_string()
    };
    let title = cwtools_i18n::format(cwtools_i18n::Key::ActionDidYouMean, &[candidate]);
    Some(error.with_fix(SuggestedFix::replace(title, text_pos, replacement)))
}

/// Whether a definition or the rules put `name` in `set`.
pub(super) fn is_defined(ctx: &ValidationCtx, index: &TypeIndex, set: &str, name: &str) -> bool {
    let collected = &index.value_set_values;
    collected.contains(set, name)
        || ctx.ruleset.value_set_lookup(set, name) == Some(true)
        || collected
            .values(set)
            .any(|known| can_be(index, known, name))
}

/// Whether the game can turn `known` into `name`. In `[KIND]_REBEL`, `[KIND]` may become any
/// text, but `[ROOT.GetTag]` only a country tag.
fn can_be(index: &TypeIndex, known: &str, name: &str) -> bool {
    let Some((prefix, rest)) = known.split_once('[') else {
        return known.eq_ignore_ascii_case(name);
    };
    let (built, suffix) = rest.rsplit_once(']').unwrap_or((rest, ""));
    let end = name.len().saturating_sub(suffix.len());
    if end < prefix.len()
        || !starts_with_ci(name, prefix)
        || !crate::common::ends_with_ci(name, suffix)
    {
        return false;
    }
    let command = built.rsplit('.').next().unwrap_or_default();
    if built.contains('[') || !command.eq_ignore_ascii_case("GetTag") {
        return true;
    }
    let (set, tags) = (super::leaf::COUNTRY_TAGS, &index.complex_enum_values);
    let tag = name.get(prefix.len()..end).unwrap_or_default();
    tags.values(set).next().is_none() || tags.contains(set, &tag.to_ascii_uppercase())
}
