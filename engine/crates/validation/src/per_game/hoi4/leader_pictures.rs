//! Pictures of the leaders that HOI4 effects create. The rules take any text for them, because the
//! game looks for a plain file name in the folder of the country that gets the leader.

use cwtools_index::TypeIndex;
use cwtools_parser::ast::{Leaf, Value};
use cwtools_parser::unquote;
use cwtools_rules::rules_types::{Options, TypeType};
use cwtools_string_table::string_table::{StringId, StringTable};

use crate::ValidationError;
use crate::common::{ends_with_ci, starts_with_ci};
use crate::ctx::ValidationCtx;
use crate::per_game::common::assigned_leaf;
use crate::rule_core::{
    missing_file_error, missing_instance, missing_instance_error, texture_exists,
};

/// The effects that create a leader and their fields for a picture, by lowered id.
pub(in crate::per_game) fn effects_and_fields(
    table: &StringTable,
) -> ([StringId; 5], [StringId; 2]) {
    let effects = [
        "create_corps_commander",
        "create_country_leader",
        "create_field_marshal",
        "create_navy_leader",
        "create_operative_leader",
    ];
    let lowered = |name| table.intern(name).lower;
    (
        effects.map(lowered),
        ["picture", "portrait_path"].map(lowered),
    )
}

/// Reports each picture that does not exist. The base game may have it, so nothing is reported
/// without the base game.
pub(crate) fn check(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    let Some(index) = ctx
        .type_index
        .filter(|index| index.complete && !index.file_index.is_empty())
    else {
        return;
    };
    let (effects, fields) = effects_and_fields(ctx.table);
    // The leaders in one file are mostly of one country, so its folder is tried first.
    let mut last_tag = None;
    for leaf in &ctx.ast.arena.leaves {
        let Value::Clause(children) = &leaf.value else {
            continue;
        };
        if !effects.contains(&leaf.key.lower) {
            continue;
        }
        for child in children {
            let Some(field) =
                assigned_leaf(child, ctx.ast).filter(|field| fields.contains(&field.key.lower))
            else {
                continue;
            };
            let (Value::String(text) | Value::QString(text)) = &field.value else {
                continue;
            };
            let text = ctx.table.get_string(text.normal).unwrap_or_default();
            let name = unquote(&text).trim();
            let known_at_run_time = name.starts_with('@') || name.contains(['$', '[']);
            if name.is_empty() || known_at_run_time {
                continue;
            }
            errors.extend(if starts_with_ci(name, "GFX_") {
                missing_sprite(ctx, field, name)
            } else {
                missing_file(ctx, index, field, name, &mut last_tag)
            });
        }
    }
}

fn missing_sprite(ctx: &ValidationCtx, field: &Leaf, name: &str) -> Option<ValidationError> {
    let sprite = TypeType::Simple("spriteType".to_string());
    let missing = missing_instance(ctx, &sprite, name)?;
    let key = ctx.table.get_string(field.key.normal).unwrap_or_default();
    Some(missing_instance_error(
        ctx,
        &format!("Field '{key}'"),
        &sprite,
        missing,
        &Options::default(),
        field.pos,
    ))
}

/// `last_tag` is the country whose folder had the last picture.
fn missing_file<'a>(
    ctx: &ValidationCtx,
    index: &'a TypeIndex,
    field: &Leaf,
    name: &str,
    last_tag: &mut Option<&'a str>,
) -> Option<ValidationError> {
    let files = &index.file_index;
    let tags = || index.complex_enum_members("country_tags");
    // The game does not mind another extension, and may not mind a missing one. `K.Adenauer` has
    // none.
    let has_extension = [".dds", ".tga", ".png"]
        .iter()
        .any(|extension| ends_with_ci(name, extension));
    let extension = if has_extension { "" } else { ".dds" };
    let name = format!("{name}{extension}");
    let in_folder = |tag: &str| format!("gfx/leaders/{tag}/{name}");
    if tags().next().is_none() || texture_exists(files, &name) {
        return None;
    }
    let found = (*last_tag)
        .into_iter()
        .chain(tags())
        .find(|tag| texture_exists(files, &in_folder(tag)));
    if found.is_some() {
        *last_tag = found;
        return None;
    }
    let (path, on_disk) = if name.contains(['/', '\\']) {
        (name.clone(), files.on_disk_case(&name))
    } else {
        let in_another_case = tags().filter_map(|tag| files.on_disk_case(&in_folder(tag)));
        (in_folder("<TAG>"), in_another_case.min())
    };
    Some(missing_file_error(ctx, &path, on_disk, field.pos))
}
