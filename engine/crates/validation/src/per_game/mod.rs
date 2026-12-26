use crate::ctx::ValidationCtx;
use crate::{ValidationError, error_codes};
use cwtools_game::constants::Game;

pub mod common;
mod focus_anchors;
pub mod hoi4;
pub mod stellaris;
pub mod structural;

/// Intern every literal the per-game validators compare against an id taken from
/// a parsed AST. Seeding them into a long-lived table up front keeps them out of
/// any per-document overlay region, so the comparison holds whichever handle a
/// document happened to be parsed through (#475). Calling the real constructors
/// is what stops this list from drifting as keywords are added.
pub fn seed_comparison_literals(table: &cwtools_string_table::string_table::StringTable) {
    let _ = structural::Keywords::new(table);
    let _ = hoi4::provinces::Keys::new(table);
    let _ = stellaris::Keys::new(table);
    let _ = hoi4::branches::Keys::new(table);
    let _ = hoi4::redundant_block_defaults(table);
    let _ = hoi4::variants::Keys::new(table);
    let _ = hoi4::equipment_icon_keys(table);
    let _ = hoi4::leader_pictures::effects_and_fields(table);
    let _ = hoi4::prefixed_names::event_target_fields(table);
    let _ = hoi4::unit_texts::keys(table);
}

/// `reported` holds what the rules found in the same file. What a check here says better is
/// removed from it.
pub(crate) fn run_game_validators(
    ctx: &ValidationCtx,
    game: Game,
    reported: &mut Vec<ValidationError>,
) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    let ast = ctx.ast;
    let ruleset = ctx.ruleset;
    let table = ctx.table;
    let file_path = ctx.file_path;
    let logical_path = ctx.logical_path;

    common::validate_common(ctx, &mut errors);

    structural::validate_structural(ast, table, file_path, logical_path, game, &mut errors);

    match game {
        Game::Stellaris => {
            stellaris::validate_stellaris(
                ast,
                ruleset,
                table,
                file_path,
                logical_path,
                ctx.type_index,
                &mut errors,
            );
            stellaris::mark_exempt_technologies(ctx);
        }
        Game::Hoi4 => {
            hoi4::validate_hoi4(ast, ruleset, table, file_path, logical_path, &mut errors);
            // CW285 says that a balance of power does not define the side it names.
            reported.retain(|known| {
                known.code != Some(error_codes::CW504_NAME_NOT_DEFINED.id)
                    || !errors.iter().any(|error| {
                        error.code == Some(error_codes::CW285_UNKNOWN_BOP_SIDE.id)
                            && (known.line, known.col) <= (error.line, error.col)
                            && error.end <= known.end
                    })
            });
            focus_anchors::check(ctx, &mut errors);
            hoi4::provinces::check(ctx, &mut errors);
            hoi4::scripted_gui::check(ctx, &mut errors);
            hoi4::branches::check(ctx, &mut errors);
            hoi4::outer_names::check(ctx, &mut errors);
            hoi4::variants::check(ctx, &mut errors);
            hoi4::map_rows::check(ctx, &mut errors);
            hoi4::events::check(ctx, &mut errors);
            hoi4::leader_pictures::check(ctx, &mut errors);
            hoi4::prefixed_names::check(ctx, reported, &mut errors);
            hoi4::unit_texts::check(ctx, &mut errors);
        }
        _ => {}
    }

    errors
}
