//! HOI4 provinces that a script names in the block of a state they are not in.

use cwtools_index::{ProvinceCoverage, ProvinceGroup, ProvinceKind, ProvinceList, ProvinceTable};
use cwtools_parser::ast::{Child, Leaf, SourceRange, Value};
use cwtools_parser::fix::key_token_range;
use cwtools_string_table::string_table::{StringId, StringTable};

use super::whole_number;
use crate::common::is_date_shape;
use crate::ctx::ValidationCtx;
use crate::per_game::common::{Block, as_block, assigned_leaf};
use crate::{ValidationError, error_codes};

const STATE: ProvinceGroup = ProvinceGroup::State;

pub(crate) struct Keys {
    /// The effects and triggers that name a province of the state in scope. `damage_building`
    /// and `remove_building` take one in place of the state, so it can be anywhere.
    province_blocks: [StringId; 7],
    /// The fields in which those name it.
    fields: [StringId; 2],
    id: StringId,
    victory_points: StringId,
    buildings: StringId,
    random_list: StringId,
    /// Blocks that leave the scope as it is.
    same_scope: [StringId; 17],
}

impl Keys {
    pub(crate) fn new(table: &StringTable) -> Self {
        let key = |name: &str| table.intern(name).lower;
        Self {
            province_blocks: [
                "add_building_construction",
                "set_building_level",
                "any_province_building_level",
                "free_building_slots",
                "add_province_modifier",
                "remove_province_modifier",
                "create_unit",
            ]
            .map(key),
            fields: ["province", "prioritize_location"].map(key),
            id: key("id"),
            victory_points: key("victory_points"),
            buildings: key("buildings"),
            random_list: key("random_list"),
            same_scope: [
                "if",
                "else_if",
                "else",
                "limit",
                "and",
                "or",
                "not",
                "random",
                "random_list",
                "while_loop_effect",
                "for_loop_effect",
                "hidden_effect",
                "effect_tooltip",
                "hidden_trigger",
                "custom_trigger_tooltip",
                // Of a file in `history/states`.
                "state",
                "history",
            ]
            .map(key),
        }
    }
}

struct Walk<'a, 'e> {
    ctx: &'a ValidationCtx<'a>,
    keys: Keys,
    map: &'a ProvinceTable,
    coverage: &'a ProvinceCoverage,
    errors: &'e mut Vec<ValidationError>,
}

/// `list` is what the file lists itself, when it is a region or state file.
pub(super) fn check(
    ctx: &ValidationCtx,
    map: &ProvinceTable,
    coverage: &ProvinceCoverage,
    list: Option<&ProvinceList>,
    errors: &mut Vec<ValidationError>,
) {
    if !coverage.known(STATE) {
        return;
    }
    let state = list
        .filter(|list| list.group == STATE)
        .and_then(|list| list.id);
    let keys = Keys::new(ctx.table);
    let mut leaves = ctx.ast.arena.leaves.iter();
    if state.is_none() && !leaves.any(|leaf| keys.fields.contains(&leaf.key.lower)) {
        return;
    }
    let mut walk = Walk {
        ctx,
        keys,
        map,
        coverage,
        errors,
    };
    walk.blocks(&ctx.ast.root_children, None, state);
}

impl Walk<'_, '_> {
    /// Checks what stands in the block `parent`, where `state` is in scope as far as is known.
    fn blocks(&mut self, children: &[Child], parent: Option<StringId>, state: Option<u32>) {
        for child in children {
            let Some(block) = as_block(child, self.ctx.ast) else {
                continue;
            };
            if let Some(state) = state {
                for (province, range) in self.provinces(&block) {
                    self.judge(province, range, state);
                }
            }
            let inside = self.state_inside(block.key_lower, parent, state);
            self.blocks(block.children, Some(block.key_lower), inside);
        }
    }

    /// The state in scope in the block `key`, which stands in `parent` where `state` is.
    fn state_inside(
        &self,
        key: StringId,
        parent: Option<StringId>,
        state: Option<u32>,
    ) -> Option<u32> {
        if parent == Some(self.keys.random_list) || self.keys.same_scope.contains(&key) {
            return state;
        }
        self.ctx.table.with_string(key, |key| match key.parse() {
            Ok(id) => self.coverage.defines(STATE, id).then_some(id),
            Err(_) if is_date_shape(key) => state,
            Err(_) => None,
        })?
    }

    /// The provinces that `block` names itself.
    fn provinces(&self, block: &Block<'_>) -> Vec<(u32, SourceRange)> {
        let ast = self.ctx.ast;
        let keys = &self.keys;
        if keys.province_blocks.contains(&block.key_lower) {
            let leaves = |children: &[Child], names: &[StringId]| -> Vec<&Leaf> {
                let leaves = children
                    .iter()
                    .filter_map(|child| assigned_leaf(child, ast));
                leaves
                    .filter(|leaf| names.contains(&leaf.key.lower))
                    .collect()
            };
            return leaves(block.children, &keys.fields)
                .into_iter()
                .flat_map(|leaf| match &leaf.value {
                    // `province = { id = 1 id = 2 }`
                    Value::Clause(children) => leaves(children, &[keys.id]),
                    _ => vec![leaf],
                })
                .filter_map(|leaf| Some((whole_number(&leaf.value)?, leaf.value_pos)))
                .collect();
        }
        if block.key_lower == keys.victory_points {
            // `victory_points = { <province> <points> }`
            let province = block.children.iter().find_map(|child| match child {
                Child::LeafValue(idx) => Some(&ast.arena.leaf_values[*idx as usize]),
                _ => None,
            });
            return province
                .and_then(|province| Some((whole_number(&province.value)?, province.pos)))
                .into_iter()
                .collect();
        }
        if block.key_lower == keys.buildings {
            // `buildings = { <province> = { ... } }`
            return block
                .children
                .iter()
                .filter_map(|child| {
                    let province = as_block(child, ast)?;
                    let start = province.range.start;
                    self.ctx.table.with_string(province.key_lower, |key| {
                        Some((key.parse().ok()?, key_token_range(start, key.len())))
                    })?
                })
                .collect();
        }
        Vec::new()
    }

    fn judge(&mut self, province: u32, range: SourceRange, state: u32) {
        let place = match self.coverage.place_of(STATE, province) {
            Some(other) if other == state => return,
            Some(other) => format!("in state {other}"),
            None if province == 0 || self.coverage.listed(STATE, province) => return,
            None => match self.map.kind(province) {
                Some(ProvinceKind::Sea) => "a sea province".to_string(),
                Some(ProvinceKind::Lake) => "a lake".to_string(),
                // CW289 reports land in no state, and the rules an ID that is not on the map.
                Some(ProvinceKind::Land) | None => return,
            },
        };
        self.errors.push(
            ValidationError::from_code(
                &error_codes::CW305_PROVINCE_OF_ANOTHER_STATE,
                self.ctx.file_path,
                range.start.line,
                range.start.col,
                &[&province.to_string(), &place, &state.to_string()],
            )
            .with_end(range.end),
        );
    }
}
