use super::common::{
    as_block, child_key_eq, key_len, parent_dir_is, under_dir_segment, walk_blocks,
};
use crate::common::{leaf_value_to_string, value_is_zero};
use crate::ctx::ValidationCtx;
use crate::{ValidationError, error_codes};
use cwtools_index::TypeIndex;
use cwtools_parser::ast::{Child, ParsedFile, Value};
use cwtools_parser::fix::{SuggestedFix, key_token_range};
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::{StringId, StringTable};

pub(super) struct Keys {
    set_empire_name: StringId,
    set_planet_name: StringId,
    if_: StringId,
    else_: StringId,
    else_if: StringId,
    ship_design: StringId,
    global_ship_design: StringId,
    section: StringId,
    component: StringId,
    research_leader: StringId,
}

impl Keys {
    pub(super) fn new(table: &StringTable) -> Self {
        Self {
            set_empire_name: table.intern("set_empire_name").lower,
            set_planet_name: table.intern("set_planet_name").lower,
            if_: table.intern("if").lower,
            else_: table.intern("else").lower,
            else_if: table.intern("else_if").lower,
            ship_design: table.intern("ship_design").lower,
            global_ship_design: table.intern("global_ship_design").lower,
            section: table.intern("section").lower,
            component: table.intern("component").lower,
            research_leader: table.intern("research_leader").lower,
        }
    }
}

pub fn validate_stellaris(
    ast: &ParsedFile,
    ruleset: &RuleSet,
    table: &StringTable,
    file_path: &crate::FilePath,
    logical_path: &str,
    type_index: Option<&TypeIndex>,
    errors: &mut Vec<ValidationError>,
) {
    let in_events = under_dir_segment(logical_path, "events");
    let in_technology = parent_dir_is(logical_path, "common/technology");
    let in_pop_jobs = parent_dir_is(logical_path, "common/pop_jobs");
    let in_component_templates = parent_dir_is(logical_path, "common/component_templates");
    let kw = Keys::new(table);
    // An incomplete index would flag templates it has not seen yet, so it checks nothing.
    let ship_index = type_index.filter(|idx| idx.complete);

    for child in &ast.root_children {
        let Some(block) = as_block(child, ast) else {
            continue;
        };
        if in_events
            && table
                .with_string(block.key_lower, |k| k.ends_with("_event") || k == "event")
                .unwrap_or(false)
        {
            let key = block.key_string_lower(table);
            validate_event_pretriggers(
                &key,
                block.children,
                ast,
                ruleset,
                table,
                file_path,
                errors,
            );
        }
        if in_technology {
            validate_technology(
                block.children,
                block.range.start.line,
                ast,
                table,
                &kw,
                file_path,
                errors,
            );
        }
        if in_pop_jobs {
            validate_pop_job(block.children, ast, ruleset, table, file_path, errors);
        }
        if in_component_templates {
            validate_planet_killer(
                block.children,
                block.range.start.line,
                ast,
                table,
                file_path,
                type_index,
                errors,
            );
        }
        if let Some(idx) = ship_index
            && (block.key_lower == kw.ship_design || block.key_lower == kw.global_ship_design)
        {
            validate_ship_design(block.children, ast, table, &kw, file_path, idx, errors);
        }
    }

    walk_if_else(&ast.root_children, ast, table, &kw, file_path, errors);
}

fn walk_if_else(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
    kw: &Keys,
    file_path: &crate::FilePath,
    errors: &mut Vec<ValidationError>,
) {
    walk_blocks(children, ast, &mut |block| {
        let key = block.key_lower;
        let block_children = block.children;
        let line = block.range.start.line;
        let col = block.range.start.col;

        if key == kw.set_empire_name || key == kw.set_planet_name {
            let key_range = key_token_range(block.range.start, key_len(table, key));
            let fix = SuggestedFix::replace(
                cwtools_i18n::t(cwtools_i18n::Key::ActionRenameToSetName),
                key_range,
                "set_name",
            );
            errors.push(
                ValidationError::from_code(
                    &error_codes::CW253_DEPRECATED_SET_NAME,
                    file_path,
                    line,
                    col,
                    &[],
                )
                .with_fix(fix)
                .with_end(key_range.end),
            );
        }

        if key == kw.if_ || key == kw.else_if {
            let has_else = block_children
                .iter()
                .any(|c| child_key_eq(c, ast, table, "else"));
            let has_if = block_children
                .iter()
                .any(|c| child_key_eq(c, ast, table, "if"));
            let key_end = key_token_range(block.range.start, key_len(table, key)).end;

            if has_else && !has_if {
                errors.push(
                    ValidationError::from_code(
                        &error_codes::CW236_DEPRECATED_ELSE,
                        file_path,
                        line,
                        col,
                        &[],
                    )
                    .with_end(key_end),
                );
            }

            if key == kw.if_ && has_else && has_if {
                let else_range = block_children
                    .iter()
                    .filter_map(|c| as_block(c, ast))
                    .find(|b| b.key_lower == kw.else_)
                    .map(|b| key_token_range(b.range.start, key_len(table, b.key_lower)));
                let mut err = ValidationError::from_code(
                    &error_codes::CW237_AMBIGUOUS_IF_ELSE,
                    file_path,
                    line,
                    col,
                    &[],
                )
                .with_end(key_end);
                if let Some(range) = else_range {
                    err = err.with_related("this else changed which if it binds to", range);
                }
                errors.push(err);
            }
        }
    });
}

fn event_pretriggers<'a>(
    event_key: &str,
    ruleset: &'a RuleSet,
) -> Option<&'a rustc_hash::FxHashSet<String>> {
    let scope = event_key.strip_suffix("_event")?;
    let scope = if scope == "pop_group" { "pop" } else { scope };
    ruleset.pretriggers().get(scope)
}

fn validate_event_pretriggers(
    event_key: &str,
    children: &[Child],
    ast: &ParsedFile,
    ruleset: &RuleSet,
    table: &StringTable,
    file_path: &crate::FilePath,
    errors: &mut Vec<ValidationError>,
) {
    let Some(pretriggers) = event_pretriggers(event_key, ruleset) else {
        return;
    };
    for child in children {
        if !child_key_eq(child, ast, table, "trigger") {
            continue;
        }
        let Some(trigger) = as_block(child, ast) else {
            continue;
        };
        flag_pretriggers(trigger.children, ast, pretriggers, table, file_path, errors);
    }
}

fn flag_pretriggers(
    children: &[Child],
    ast: &ParsedFile,
    pretriggers: &rustc_hash::FxHashSet<String>,
    table: &StringTable,
    file_path: &crate::FilePath,
    errors: &mut Vec<ValidationError>,
) {
    for tc in children {
        let Child::Leaf(idx) = tc else { continue };
        let leaf = &ast.arena.leaves[*idx as usize];
        if matches!(leaf.value, Value::Clause(_)) {
            continue;
        }
        let leaf_key = table.get_string(leaf.key.lower).unwrap_or_default();
        if pretriggers.contains(&leaf_key) {
            let code = &error_codes::CW120_POSSIBLE_PRETRIGGER;
            errors.push(
                ValidationError::from_code(
                    code,
                    file_path,
                    leaf.pos.start.line,
                    leaf.pos.start.col,
                    &[&leaf_key],
                )
                .with_end(leaf.pos.end),
            );
        }
    }
}

fn validate_pop_job(
    children: &[Child],
    ast: &ParsedFile,
    ruleset: &RuleSet,
    table: &StringTable,
    file_path: &crate::FilePath,
    errors: &mut Vec<ValidationError>,
) {
    let Some(pretriggers) = ruleset.pretriggers().get("pop") else {
        return;
    };
    for child in children {
        if !child_key_eq(child, ast, table, "possible") {
            continue;
        }
        let Some(possible) = as_block(child, ast) else {
            continue;
        };
        flag_pretriggers(
            possible.children,
            ast,
            pretriggers,
            table,
            file_path,
            errors,
        );
    }
}

fn validate_ship_design(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
    kw: &Keys,
    file_path: &crate::FilePath,
    type_index: &TypeIndex,
    errors: &mut Vec<ValidationError>,
) {
    const DEFAULT_SECTION_TEMPLATES: &[&str] = &[
        "DEFAULT_COLONIZATION_SECTION",
        "DEFAULT_CONSTRUCTION_SECTION",
    ];
    for grandchild in children {
        let Some(gc_block) = as_block(grandchild, ast) else {
            continue;
        };
        let gc_key = gc_block.key_lower;
        let (type_name, code) = if gc_key == kw.section {
            (
                "section_template",
                &error_codes::CW227_UNKNOWN_SECTION_TEMPLATE,
            )
        } else if gc_key == kw.component {
            (
                "component_template",
                &error_codes::CW229_UNKNOWN_COMPONENT_TEMPLATE,
            )
        } else {
            continue;
        };
        let Some(template) = child_scalar(gc_block.children, ast, table, "template") else {
            continue;
        };
        if type_name == "section_template"
            && DEFAULT_SECTION_TEMPLATES
                .iter()
                .any(|d| d.eq_ignore_ascii_case(&template))
        {
            continue;
        }
        if type_index.instances(type_name).is_empty() || type_index.contains(type_name, &template) {
            continue;
        }
        errors.push(
            ValidationError::from_code(
                code,
                file_path,
                gc_block.range.start.line,
                gc_block.range.start.col,
                &[&template],
            )
            .with_end(key_token_range(gc_block.range.start, key_len(table, gc_key)).end),
        );
    }
}

fn validate_technology(
    children: &[Child],
    tech_line: u32,
    ast: &ParsedFile,
    table: &StringTable,
    kw: &Keys,
    file_path: &crate::FilePath,
    errors: &mut Vec<ValidationError>,
) {
    if !technology_has_category(children, ast, table) {
        errors.push(ValidationError::from_code(
            &error_codes::CW110_TECH_CAT_MISSING,
            file_path,
            tech_line,
            0,
            &[],
        ));
    }

    let tech_area = child_scalar(children, ast, table, "area").unwrap_or_default();
    walk_research_leaders(children, &tech_area, ast, table, kw, file_path, errors);
}

fn technology_has_category(children: &[Child], ast: &ParsedFile, table: &StringTable) -> bool {
    for c in children {
        let Child::Leaf(idx) = c else { continue };
        let leaf = &ast.arena.leaves[*idx as usize];
        let is_cat = table
            .with_string(leaf.key.normal, |k| k.eq_ignore_ascii_case("category"))
            .unwrap_or(false);
        if !is_cat {
            continue;
        }
        let has_value = match &leaf.value {
            Value::Clause(cs) => cs.iter().any(|m| matches!(m, Child::LeafValue(_))),
            Value::String(t) | Value::QString(t) => table
                .with_string(t.normal, |s| !s.is_empty())
                .unwrap_or(false),
            _ => false,
        };
        if has_value {
            return true;
        }
    }
    false
}

fn walk_research_leaders(
    children: &[Child],
    tech_area: &str,
    ast: &ParsedFile,
    table: &StringTable,
    kw: &Keys,
    file_path: &crate::FilePath,
    errors: &mut Vec<ValidationError>,
) {
    walk_blocks(children, ast, &mut |block| {
        if block.key_lower == kw.research_leader {
            let key_end = key_token_range(block.range.start, key_len(table, block.key_lower)).end;
            match child_scalar(block.children, ast, table, "area") {
                None => {
                    let code = &error_codes::CW108_RESEARCH_LEADER_AREA;
                    errors.push(
                        ValidationError::from_code(
                            code,
                            file_path,
                            block.range.start.line,
                            block.range.start.col,
                            &[],
                        )
                        .with_end(key_end),
                    );
                }
                Some(leader_area)
                    if !tech_area.is_empty() && !leader_area.eq_ignore_ascii_case(tech_area) =>
                {
                    let code = &error_codes::CW109_RESEARCH_LEADER_TECH;
                    errors.push(
                        ValidationError::from_code(
                            code,
                            file_path,
                            block.range.start.line,
                            block.range.start.col,
                            &[&leader_area, tech_area],
                        )
                        .with_end(key_end),
                    );
                }
                _ => {}
            }
        }
    });
}

fn validate_planet_killer(
    children: &[Child],
    block_line: u32,
    ast: &ParsedFile,
    table: &StringTable,
    file_path: &crate::FilePath,
    type_index: Option<&TypeIndex>,
    errors: &mut Vec<ValidationError>,
) {
    let Some(type_index) = type_index else {
        return;
    };
    if !type_index.complete {
        return;
    }
    let is_planet_killer = child_scalar(children, ast, table, "type")
        .is_some_and(|t| t.eq_ignore_ascii_case("planet_killer"));
    if !is_planet_killer {
        return;
    }
    let Some(key) = child_scalar(children, ast, table, "key") else {
        return;
    };

    let code = &error_codes::CW250_PLANET_KILLER_MISSING;
    let checks: &[(&str, &str, &str)] = &[
        ("on_action", "on_action", "on_destroy_planet_with_"),
        (
            "scripted_trigger",
            "scripted trigger",
            "can_destroy_planet_with_",
        ),
    ];
    for (type_name, label, prefix) in checks {
        if type_index.instances(type_name).is_empty() {
            continue;
        }
        let wanted = format!("{prefix}{key}");
        if !type_index.contains(type_name, &wanted) {
            errors.push(ValidationError::from_code(
                code,
                file_path,
                block_line,
                0,
                &[&format!("Planet killer {key} is missing {label} {wanted}")],
            ));
        }
    }
}

pub(super) fn mark_exempt_technologies(ctx: &ValidationCtx) {
    if !ctx.tracks_type_uses(crate::references::TECHNOLOGY)
        || !parent_dir_is(ctx.logical_path, "common/technology")
    {
        return;
    }
    for child in &ctx.ast.root_children {
        let Some(block) = as_block(child, ctx.ast) else {
            continue;
        };
        if technology_is_exempt(block.children, ctx.ast, ctx.table) {
            let key = block.key_string_lower(ctx.table);
            ctx.mark_type_use(crate::references::TECHNOLOGY, &key);
        }
    }
}

/// One short-circuiting pass over the technology's children, one key lookup
/// each. A zero `factor` counts only directly inside `weight_modifier`.
fn technology_is_exempt(children: &[Child], ast: &ParsedFile, table: &StringTable) -> bool {
    enum Exemption {
        Yes,
        No,
        CheckWeightModifier,
    }

    children.iter().any(|c| {
        let Child::Leaf(idx) = c else { return false };
        let leaf = &ast.arena.leaves[*idx as usize];
        let exemption = table.with_string(leaf.key.lower, |key| match key {
            "prereqfor_desc" | "modifier" | "feature_flags" => Exemption::Yes,
            "weight" if value_is_zero(&leaf.value) => Exemption::Yes,
            "weight_modifier" => Exemption::CheckWeightModifier,
            _ => Exemption::No,
        });
        // Drop the string-table read guard before any child key lookup.
        match exemption {
            Some(Exemption::Yes) => true,
            Some(Exemption::CheckWeightModifier) => as_block(c, ast).is_some_and(|block| {
                block.children.iter().any(|wc| {
                    let Child::Leaf(idx) = wc else { return false };
                    let leaf = &ast.arena.leaves[*idx as usize];
                    child_key_eq(wc, ast, table, "factor") && value_is_zero(&leaf.value)
                })
            }),
            Some(Exemption::No) | None => false,
        }
    })
}

fn child_scalar(
    children: &[Child],
    ast: &ParsedFile,
    table: &StringTable,
    key: &str,
) -> Option<String> {
    for c in children {
        let Child::Leaf(idx) = c else { continue };
        let leaf = &ast.arena.leaves[*idx as usize];
        let matches_key = table
            .with_string(leaf.key.normal, |k| k.eq_ignore_ascii_case(key))
            .unwrap_or(false);
        if !matches_key {
            continue;
        }
        return match &leaf.value {
            Value::String(t) | Value::QString(t) => Some(
                table
                    .get_string(t.normal)
                    .unwrap_or_default()
                    .trim_matches('"')
                    .to_string(),
            ),
            Value::Bool(_) | Value::Int(_) | Value::Float(_) => {
                Some(leaf_value_to_string(&leaf.value, table))
            }
            _ => None,
        };
    }
    None
}

#[cfg(test)]
mod tests;
