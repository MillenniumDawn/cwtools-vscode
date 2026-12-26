//! HOI4 equipment that is asked for as a variant of another type than the one
//! `create_equipment_variant` made it for. The game finds no such variant then.

use cwtools_index::leaf_value_string;
use cwtools_parser::ast::Leaf;
use cwtools_parser::unquote;
use cwtools_string_table::string_table::{StringId, StringTable};

use crate::ctx::ValidationCtx;
use crate::per_game::common::{assigned_leaf, walk_blocks};
use crate::{ValidationError, error_codes};

/// The types that can have variants. An archetype stands for several of them.
const EQUIPMENT: &str = "equipment.regular_equip";

pub(crate) struct Keys {
    /// The fields that name a variant.
    names: [StringId; 3],
    equipment: StringId,
}

impl Keys {
    pub(crate) fn new(table: &StringTable) -> Self {
        let names = ["variant_name", "version_name", "equipment_variant"];
        Self {
            names: names.map(|name| table.intern(name).lower),
            equipment: table.intern("type").lower,
        }
    }
}

/// The base game may create the variant for that type too, so nothing is said without it.
pub(crate) fn check(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    let Some(index) = ctx.type_index.filter(|index| index.complete) else {
        return;
    };
    let keys = Keys::new(ctx.table);
    let text = |leaf: &Leaf| unquote(&leaf_value_string(&leaf.value, ctx.table)).to_string();
    walk_blocks(&ctx.ast.root_children, ctx.ast, &mut |block| {
        let field = |keys: &[StringId]| {
            let mut leaves = block
                .children
                .iter()
                .filter_map(|c| assigned_leaf(c, ctx.ast));
            leaves.find(|leaf| keys.contains(&leaf.key.lower))
        };
        let Some(leaf) = field(&keys.names) else {
            return;
        };
        let name = text(leaf);
        // `force_equipment_variants` and the ships and air wings of `history/units` name the
        // type as the key of the block.
        let equipment =
            field(&[keys.equipment]).map_or_else(|| block.key_string_lower(ctx.table), text);
        // CW504 reports a name that nothing creates.
        let types = index.other_types_of_variant(&equipment, &name);
        // CW500 reports a misspelled type, and one that a script puts together at run time may
        // turn out to be the right one.
        let mut all = types.iter().copied().chain([equipment.as_str()]);
        if types.is_empty() || !all.all(|equipment| index.contains(EQUIPMENT, equipment)) {
            return;
        }
        errors.push(
            ValidationError::from_code(
                &error_codes::CW505_VARIANT_OF_OTHER_TYPE,
                ctx.file_path,
                leaf.value_pos.start.line,
                leaf.value_pos.start.col,
                &[&name, &types.join(" and "), &equipment],
            )
            .with_end(leaf.value_pos.end),
        );
    });
}
