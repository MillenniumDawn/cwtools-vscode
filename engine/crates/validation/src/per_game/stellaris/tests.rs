use super::*;
use cwtools_index::{SourceLocation, TypeInstance};
use cwtools_parser::parser::parse_string;
use cwtools_rules::rules_types::{NewField, Options, RuleType, ValueType};

/// The multi-pass check this function replaced, kept as the oracle.
fn technology_is_exempt_oracle(children: &[Child], ast: &ParsedFile, table: &StringTable) -> bool {
    let has = |key: &str| children.iter().any(|c| child_key_eq(c, ast, table, key));
    if has("prereqfor_desc") || has("modifier") || has("feature_flags") {
        return true;
    }
    if children.iter().any(|c| {
        let Child::Leaf(idx) = c else { return false };
        let leaf = &ast.arena.leaves[*idx as usize];
        child_key_eq(c, ast, table, "weight") && value_is_zero(&leaf.value)
    }) {
        return true;
    }
    children.iter().any(|c| {
        let Some(block) = as_block(c, ast) else {
            return false;
        };
        table
            .with_string(block.key_lower, |k| k == "weight_modifier")
            .unwrap_or(false)
            && block.children.iter().any(|wc| {
                let Child::Leaf(idx) = wc else { return false };
                let leaf = &ast.arena.leaves[*idx as usize];
                child_key_eq(wc, ast, table, "factor") && value_is_zero(&leaf.value)
            })
    })
}

#[test]
fn technology_exemption_matches_the_multi_pass_oracle() {
    let cases = [
        ("prereqfor_desc = x", true),
        ("Modifier = x", true),
        ("feature_flags = x", true),
        ("modifier = { }", true),
        ("modifier = { a = 1 }", true),
        ("prereqfor_desc = { title = t }", true),
        ("weight = 0", true),
        ("weight = 0.0", true),
        ("WEIGHT = 0", true),
        ("weight = 5", false),
        ("weight = { 0 }", false),
        ("factor = 0", false),
        ("weight_modifier = 0", false),
        ("weight_modifier = { factor = 0 }", true),
        ("Weight_Modifier = { FACTOR = 0.0 }", true),
        ("weight_modifier = { factor = 2 }", false),
        ("weight_modifier = { modifier = { factor = 0 } }", false),
        (
            "weight_modifier = { factor = 2 } weight_modifier = { factor = 0 }",
            true,
        ),
        (
            "weight = 5 weight_modifier = { factor = 2 } cost = 3",
            false,
        ),
        (
            "cost = 3 area = physics tier = 1 weight = 1 feature_flags = y",
            true,
        ),
        ("", false),
    ];
    for (body, expected) in cases {
        let table = StringTable::new();
        let ast = parse_string(&format!("tech = {{ {body} }}\n"), &table);
        let block = as_block(&ast.root_children[0], &ast).expect("tech is a block");
        let oracle = technology_is_exempt_oracle(block.children, &ast, &table);
        assert_eq!(oracle, expected, "oracle on `{body}`");
        assert_eq!(
            technology_is_exempt(block.children, &ast, &table),
            oracle,
            "single pass on `{body}`"
        );
    }
}

const EVENTS: &str = "events/test.txt";
const TECH: &str = "common/technology/test.txt";
const POP_JOBS: &str = "common/pop_jobs/test.txt";
const COMPONENTS: &str = "common/component_templates/test.txt";

fn codes_at(path: &str, script: &str) -> Vec<(String, u32, u16)> {
    codes_with(path, script, &RuleSet::new(), None)
}

fn ruleset_with_pretriggers(categories: &[(&str, &[&str])]) -> RuleSet {
    let mut rs = RuleSet::new();
    for (scope, names) in categories {
        for name in *names {
            let alias_name = format!("{scope}_pre_trigger:{name}");
            rs.aliases.push((
                alias_name,
                (
                    RuleType::LeafRule {
                        left: NewField::SpecificField(name.to_string()),
                        right: NewField::ValueField(ValueType::Bool),
                    },
                    Options::default(),
                ),
            ));
        }
    }
    rs.reindex();
    rs
}

fn index_with(entries: &[(&str, &str)]) -> TypeIndex {
    let mut per_type: std::collections::HashMap<String, Vec<TypeInstance>> = Default::default();
    for (ty, name) in entries {
        per_type
            .entry((*ty).to_string())
            .or_default()
            .push(TypeInstance {
                name: (*name).to_string(),
                location: SourceLocation {
                    line: 0,
                    col: 0,
                    end: (0, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            });
    }
    let mut idx = TypeIndex::new();
    idx.merge("test://config.txt", per_type);
    idx.complete = true;
    idx
}

fn codes_with(
    path: &str,
    script: &str,
    ruleset: &RuleSet,
    type_index: Option<&TypeIndex>,
) -> Vec<(String, u32, u16)> {
    let table = StringTable::new();
    let ast = parse_string(script, &table);
    let mut errors = Vec::new();
    validate_stellaris(
        &ast,
        ruleset,
        &table,
        &path.into(),
        path,
        type_index,
        &mut errors,
    );
    errors
        .into_iter()
        .filter_map(|e| e.code.map(|c| (c.to_string(), e.line, e.col)))
        .collect()
}

fn has_code(codes: &[(String, u32, u16)], code: &str) -> bool {
    codes.iter().any(|(c, _, _)| c == code)
}

#[test]
fn cw253_fix_renames_key_to_set_name() {
    use cwtools_parser::fix::apply_edits;
    let src = "set_empire_name = { key = \"NAME\" }\n";
    let table = StringTable::new();
    let ast = parse_string(src, &table);
    let ruleset = RuleSet::new();
    let mut errors = Vec::new();
    validate_stellaris(
        &ast,
        &ruleset,
        &table,
        &"events/test.txt".into(),
        "events/test.txt",
        None,
        &mut errors,
    );

    let err = errors
        .iter()
        .find(|e| e.code == Some("CW253"))
        .expect("CW253 emitted");
    let fix = err.fix.as_ref().expect("CW253 carries a fix");
    let fixed = apply_edits(src, &fix.edits);
    assert_eq!(fixed, "set_name = { key = \"NAME\" }\n");

    let ast2 = parse_string(&fixed, &table);
    let mut errors2 = Vec::new();
    validate_stellaris(
        &ast2,
        &ruleset,
        &table,
        &"events/test.txt".into(),
        "events/test.txt",
        None,
        &mut errors2,
    );
    assert!(
        !errors2.iter().any(|e| e.code == Some("CW253")),
        "CW253 must be gone after applying the fix"
    );
}

fn count_code(codes: &[(String, u32, u16)], code: &str) -> usize {
    codes.iter().filter(|(c, _, _)| c == code).count()
}

#[test]
fn child_key_eq_is_case_insensitive() {
    let table = StringTable::new();
    let ast = parse_string("root = {\n IF = {}\n Trigger = {}\n}\n", &table);
    let block = as_block(&ast.root_children[0], &ast).expect("root is a block");
    assert!(
        block
            .children
            .iter()
            .any(|c| child_key_eq(c, &ast, &table, "if")),
        "`IF` should match expected `if`"
    );
    assert!(
        block
            .children
            .iter()
            .any(|c| child_key_eq(c, &ast, &table, "trigger")),
        "`Trigger` should match expected `trigger`"
    );
}

#[test]
fn pre_trigger_inside_trigger_is_cw120() {
    let rs = ruleset_with_pretriggers(&[("planet", &["is_ai"])]);
    let c = codes_with(
        EVENTS,
        "planet_event = {\n\
             mean_time_to_happen = { years = 5 }\n\
             trigger = { is_ai = yes }\n\
             }\n",
        &rs,
        None,
    );
    assert!(
        has_code(&c, "CW120"),
        "pre-trigger inside trigger block should emit CW120, got: {:?}",
        c
    );
    assert_eq!(
        count_code(&c, "CW120"),
        1,
        "exactly one diagnostic per pretrigger leaf, got: {:?}",
        c
    );
}

#[test]
fn pre_trigger_at_root_is_clean() {
    let rs = ruleset_with_pretriggers(&[("planet", &["is_ai"])]);
    let c = codes_with(
        EVENTS,
        "planet_event = {\n\
             mean_time_to_happen = { years = 5 }\n\
             is_ai = yes\n\
             }\n",
        &rs,
        None,
    );
    assert!(!has_code(&c, "CW120"), "got: {:?}", c);
}

#[test]
fn pre_trigger_wrong_scope_event_is_clean() {
    let rs = ruleset_with_pretriggers(&[("planet", &["is_ai"])]);
    let c = codes_with(
        EVENTS,
        "fleet_event = {\n\
             mean_time_to_happen = { years = 5 }\n\
             trigger = { is_ai = yes }\n\
             }\n",
        &rs,
        None,
    );
    assert!(
        !has_code(&c, "CW120"),
        "fleet_event has no pretrigger category, got: {:?}",
        c
    );
}

#[test]
fn pre_trigger_scope_sets_are_separate() {
    let rs = ruleset_with_pretriggers(&[("pop", &["is_enslaved"]), ("planet", &["is_ai"])]);
    let planet = codes_with(
        EVENTS,
        "planet_event = { is_triggered_only = yes trigger = { is_enslaved = yes } }\n",
        &rs,
        None,
    );
    assert!(!has_code(&planet, "CW120"), "got: {:?}", planet);
    let pop = codes_with(
        EVENTS,
        "pop_event = { is_triggered_only = yes trigger = { is_enslaved = yes } }\n",
        &rs,
        None,
    );
    assert!(has_code(&pop, "CW120"), "got: {:?}", pop);
}

#[test]
fn pop_group_event_uses_pop_pretriggers() {
    let rs = ruleset_with_pretriggers(&[("pop", &["is_being_purged"])]);
    let c = codes_with(
        EVENTS,
        "pop_group_event = { is_triggered_only = yes trigger = { is_being_purged = yes } }\n",
        &rs,
        None,
    );
    assert!(has_code(&c, "CW120"), "got: {:?}", c);
}

#[test]
fn empty_pretrigger_map_emits_no_cw120() {
    let c = codes_at(
        EVENTS,
        "planet_event = {\n\
             mean_time_to_happen = { years = 5 }\n\
             trigger = { is_ai = yes }\n\
             }\n",
    );
    assert!(!has_code(&c, "CW120"), "got: {:?}", c);
}

#[test]
fn pre_trigger_nested_in_limit_does_not_fire() {
    let rs = ruleset_with_pretriggers(&[("planet", &["is_ai"])]);
    let c = codes_with(
        EVENTS,
        "planet_event = { is_triggered_only = yes trigger = { limit = { is_ai = yes } } }\n",
        &rs,
        None,
    );
    assert!(!has_code(&c, "CW120"), "got: {:?}", c);
}

#[test]
fn pop_job_possible_pretrigger_is_cw120() {
    let rs = ruleset_with_pretriggers(&[("pop", &["is_enslaved"])]);
    let c = codes_with(
        POP_JOBS,
        "my_job = { possible = { is_enslaved = yes } }\n",
        &rs,
        None,
    );
    assert!(
        has_code(&c, "CW120"),
        "pop pretrigger inside a job's possible block should emit CW120, got: {:?}",
        c
    );
}

#[test]
fn pop_job_check_only_runs_in_pop_jobs_dir() {
    let rs = ruleset_with_pretriggers(&[("pop", &["is_enslaved"])]);
    let c = codes_with(
        "common/edicts/test.txt",
        "my_edict = { possible = { is_enslaved = yes } }\n",
        &rs,
        None,
    );
    assert!(!has_code(&c, "CW120"), "got: {:?}", c);
}

#[test]
fn set_empire_name_is_cw253() {
    let c = codes_at(EVENTS, "foo = { set_empire_name = { key = \"X\" } }\n");
    assert!(has_code(&c, "CW253"), "got: {:?}", c);
}

#[test]
fn set_planet_name_is_cw253() {
    let c = codes_at(EVENTS, "foo = { set_planet_name = { key = \"Y\" } }\n");
    assert!(has_code(&c, "CW253"), "got: {:?}", c);
}

#[test]
fn deprecated_nested_else_is_cw236() {
    let c = codes_at(EVENTS, "foo = { if = { limit = { } else = { a = 1 } } }\n");
    assert!(has_code(&c, "CW236"), "got: {:?}", c);
}

#[test]
fn ambiguous_if_with_else_and_inner_if_is_cw237() {
    let c = codes_at(
        EVENTS,
        "foo = { if = { limit = { } if = { a = 1 } else = { b = 2 } } }\n",
    );
    assert!(has_code(&c, "CW237"), "got: {:?}", c);
}

#[test]
fn cw237_relates_the_nested_else() {
    let table = StringTable::new();
    let ast = parse_string(
        "foo = {\n    if = {\n        if = { a = 1 }\n        else = { b = 2 }\n    }\n}\n",
        &table,
    );
    let mut errors = Vec::new();
    validate_stellaris(
        &ast,
        &RuleSet::new(),
        &table,
        &EVENTS.into(),
        EVENTS,
        None,
        &mut errors,
    );

    let err = errors
        .iter()
        .find(|e| e.code == Some("CW237"))
        .expect("CW237 emitted");

    let related = &err.related;
    assert_eq!(related.len(), 1, "got: {related:?}");
    assert_eq!((related[0].line, related[0].col), (4, 8));
    assert_eq!(related[0].end, (4, 8 + "else".len() as u16));
}

#[test]
fn technology_without_category_is_cw110() {
    let c = codes_at(TECH, "tech_my_thing = { cost = 100 }\n");
    assert!(
        has_code(&c, "CW110"),
        "tech without category should emit CW110, got: {:?}",
        c
    );
}

#[test]
fn technology_with_category_block_is_clean() {
    let c = codes_at(
        TECH,
        "tech_my_thing = { cost = 100 category = { physics } }\n",
    );
    assert!(!has_code(&c, "CW110"), "got: {:?}", c);
}

#[test]
fn technology_with_scalar_category_is_clean() {
    let c = codes_at(TECH, "tech_my_thing = { cost = 100 Category = physics }\n");
    assert!(!has_code(&c, "CW110"), "got: {:?}", c);
}

#[test]
fn technology_with_empty_category_is_cw110() {
    let c = codes_at(TECH, "tech_my_thing = { cost = 100 category = { } }\n");
    assert!(has_code(&c, "CW110"), "got: {:?}", c);
}

#[test]
fn any_root_key_in_technology_dir_is_a_tech() {
    let c = codes_at(TECH, "oddly_named_tech = { cost = 100 }\n");
    assert!(has_code(&c, "CW110"), "got: {:?}", c);
}

#[test]
fn technology_check_skips_category_subdir() {
    let c = codes_at(
        "common/technology/category/test.txt",
        "physics = { led_by = \"x\" }\n",
    );
    assert!(!has_code(&c, "CW110"), "got: {:?}", c);
}

#[test]
fn tech_key_outside_technology_dir_is_not_checked() {
    let c = codes_at("common/scripted_effects/test.txt", "tech_thing = { }\n");
    assert!(!has_code(&c, "CW110"), "got: {:?}", c);
}

#[test]
fn nested_research_leader_without_area_is_cw108() {
    let c = codes_at(
        TECH,
        "tech_my_thing = {\n\
             area = physics\n\
             category = { physics }\n\
             weight_modifier = { research_leader = { modifier = { factor = 2 } } }\n\
             }\n",
    );
    assert!(
        has_code(&c, "CW108"),
        "nested research_leader without area should emit CW108, got: {:?}",
        c
    );
}

#[test]
fn nested_research_leader_with_matching_area_is_clean() {
    let c = codes_at(
        TECH,
        "tech_my_thing = {\n\
             area = physics\n\
             category = { physics }\n\
             weight_modifier = { research_leader = { area = physics } }\n\
             }\n",
    );
    assert!(
        !has_code(&c, "CW108") && !has_code(&c, "CW109"),
        "got: {:?}",
        c
    );
}

#[test]
fn research_leader_area_mismatch_is_cw109() {
    let c = codes_at(
        TECH,
        "tech_my_thing = {\n\
             area = physics\n\
             category = { physics }\n\
             weight_modifier = { research_leader = { area = society } }\n\
             }\n",
    );
    assert!(
        has_code(&c, "CW109"),
        "research_leader area disagreeing with the tech should emit CW109, got: {:?}",
        c
    );
}

#[test]
fn root_research_leader_outside_technology_is_not_checked() {
    let c = codes_at(EVENTS, "research_leader = { name = \"Dr. Smith\" }\n");
    assert!(!has_code(&c, "CW108"), "got: {:?}", c);
}

const PK_TEMPLATE: &str = "weapon_component_template = {\n\
         key = \"PLANET_KILLER_TEST\"\n\
         type = planet_killer\n\
         }\n";

#[test]
fn planet_killer_missing_on_action_and_trigger_is_cw250() {
    let idx = index_with(&[
        ("on_action", "on_game_start"),
        ("scripted_trigger", "some_trigger"),
    ]);
    let c = codes_with(COMPONENTS, PK_TEMPLATE, &RuleSet::new(), Some(&idx));
    assert_eq!(
        count_code(&c, "CW250"),
        2,
        "missing on_action AND scripted trigger, got: {:?}",
        c
    );
}

#[test]
fn planet_killer_with_both_hooks_is_clean() {
    let idx = index_with(&[
        ("on_action", "on_destroy_planet_with_PLANET_KILLER_TEST"),
        (
            "scripted_trigger",
            "can_destroy_planet_with_PLANET_KILLER_TEST",
        ),
    ]);
    let c = codes_with(COMPONENTS, PK_TEMPLATE, &RuleSet::new(), Some(&idx));
    assert!(!has_code(&c, "CW250"), "got: {:?}", c);
}

#[test]
fn planet_killer_boolean_key_reads_as_script_spelling() {
    let idx = index_with(&[
        ("on_action", "on_destroy_planet_with_yes"),
        ("scripted_trigger", "can_destroy_planet_with_yes"),
    ]);
    let c = codes_with(
        COMPONENTS,
        "weapon_component_template = {\n\
             key = yes\n\
             type = planet_killer\n\
             }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    assert!(!has_code(&c, "CW250"), "got: {:?}", c);
}

#[test]
fn planet_killer_missing_only_trigger_is_one_cw250() {
    let idx = index_with(&[
        ("on_action", "on_destroy_planet_with_PLANET_KILLER_TEST"),
        ("scripted_trigger", "some_other_trigger"),
    ]);
    let c = codes_with(COMPONENTS, PK_TEMPLATE, &RuleSet::new(), Some(&idx));
    assert_eq!(count_code(&c, "CW250"), 1, "got: {:?}", c);
}

#[test]
fn non_planet_killer_component_is_not_checked() {
    let idx = index_with(&[
        ("on_action", "on_game_start"),
        ("scripted_trigger", "some_trigger"),
    ]);
    let c = codes_with(
        COMPONENTS,
        "weapon_component_template = { key = \"GUN\" type = instant }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    assert!(!has_code(&c, "CW250"), "got: {:?}", c);
}

#[test]
fn planet_killer_incomplete_index_stays_quiet() {
    let mut idx = index_with(&[("on_action", "on_game_start")]);
    idx.complete = false;
    let c = codes_with(COMPONENTS, PK_TEMPLATE, &RuleSet::new(), Some(&idx));
    assert!(!has_code(&c, "CW250"), "got: {:?}", c);
}

#[test]
fn planet_killer_outside_component_templates_is_not_checked() {
    let idx = index_with(&[
        ("on_action", "on_game_start"),
        ("scripted_trigger", "some_trigger"),
    ]);
    let c = codes_with(EVENTS, PK_TEMPLATE, &RuleSet::new(), Some(&idx));
    assert!(!has_code(&c, "CW250"), "got: {:?}", c);
}

#[test]
fn ship_design_section_template_not_found_is_cw227() {
    let idx = index_with(&[("section_template", "SSM_known_01")]);
    let c = codes_with(
        EVENTS,
        "ship_design = { section = { template = \"SSM_unknown_01\" slot = \"A\" } }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    assert!(
        has_code(&c, "CW227"),
        "unknown section template should emit CW227, got: {:?}",
        c
    );
}

#[test]
fn ship_design_boolean_template_is_reported_as_script_spelling() {
    let idx = index_with(&[("section_template", "SSM_known_01")]);
    let table = StringTable::new();
    let ast = parse_string(
        "ship_design = { section = { template = yes slot = \"A\" } }\n",
        &table,
    );
    let mut errors = Vec::new();
    validate_stellaris(
        &ast,
        &RuleSet::new(),
        &table,
        &EVENTS.into(),
        EVENTS,
        Some(&idx),
        &mut errors,
    );
    let err = errors
        .iter()
        .find(|e| e.code == Some("CW227"))
        .expect("CW227 emitted");
    assert!(err.message.contains("yes"), "got: {}", err.message);
}

#[test]
fn ship_design_known_section_template_is_clean() {
    let idx = index_with(&[("section_template", "SSM_known_01")]);
    let c = codes_with(
        EVENTS,
        "ship_design = { section = { template = \"SSM_known_01\" slot = \"A\" } }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    assert!(!has_code(&c, "CW227"), "got: {:?}", c);
}

#[test]
fn ship_design_component_template_not_found_is_cw229() {
    let idx = index_with(&[("component_template", "WEAPON_known")]);
    let c = codes_with(
        EVENTS,
        "ship_design = { component = { template = \"WEAPON_unknown\" slot = \"X\" } }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    assert!(
        has_code(&c, "CW229"),
        "unknown component template should emit CW229, got: {:?}",
        c
    );
}

#[test]
fn ship_design_default_section_templates_are_exempt() {
    let idx = index_with(&[("section_template", "SSM_known_01")]);
    let c = codes_with(
        EVENTS,
        "ship_design = { section = { template = \"DEFAULT_COLONIZATION_SECTION\" slot = \"A\" } }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    assert!(!has_code(&c, "CW227"), "got: {:?}", c);
}

#[test]
fn ship_design_empty_type_index_stays_quiet() {
    let mut idx = index_with(&[]);
    idx.complete = true;
    let c = codes_with(
        EVENTS,
        "ship_design = { section = { template = \"SSM_known_01\" slot = \"A\" } }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    assert!(!has_code(&c, "CW227"), "got: {:?}", c);
}

#[test]
fn ship_design_incomplete_index_stays_quiet() {
    let mut idx = index_with(&[("section_template", "SSM_known_01")]);
    idx.complete = false;
    let c = codes_with(
        EVENTS,
        "ship_design = { section = { template = \"SSM_vanilla_thing\" slot = \"A\" } }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    assert!(!has_code(&c, "CW227"), "got: {:?}", c);
}

#[test]
fn ship_design_walker_skips_non_ship_design_root() {
    let idx = index_with(&[("section_template", "SSM_known_01")]);
    let c = codes_with(
        EVENTS,
        "foo = { section = { template = \"X\" slot = \"A\" } }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    assert!(
        !has_code(&c, "CW227") && !has_code(&c, "CW229"),
        "non-ship-design blocks shouldn't fire ship-design validators, got: {:?}",
        c
    );
}

#[test]
fn global_ship_design_is_checked_and_errors_keep_source_order() {
    let idx = index_with(&[
        ("section_template", "SSM_known_01"),
        ("component_template", "WEAPON_known"),
    ]);
    let c = codes_with(
        "common/global_ship_designs/test.txt",
        "global_ship_design = {\n\
             component = { template = \"WEAPON_bad\" slot = \"X\" }\n\
             section = { template = \"SSM_bad\" slot = \"A\" }\n\
             }\n\
             ship_design = {\n\
             section = { template = \"SSM_bad2\" slot = \"A\" }\n\
             }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    let got: Vec<_> = c
        .iter()
        .map(|(code, line, _)| (code.as_str(), *line))
        .collect();
    assert_eq!(got, [("CW229", 2), ("CW227", 3), ("CW227", 6)]);
}

#[test]
fn ship_design_default_section_names_are_exempt_in_any_case() {
    let idx = index_with(&[("section_template", "SSM_known_01")]);
    let c = codes_with(
        EVENTS,
        "ship_design = {\n\
             section = { template = \"default_construction_section\" slot = \"A\" }\n\
             section = { template = \"DEFAULT_COLONIZATION_SECTION\" slot = \"B\" }\n\
             component = { template = \"DEFAULT_COLONIZATION_SECTION\" slot = \"C\" }\n\
             }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    assert!(!has_code(&c, "CW227"), "got: {c:?}");
}

#[test]
fn ship_design_empty_bucket_silences_only_its_own_code() {
    let idx = index_with(&[("component_template", "WEAPON_known")]);
    let c = codes_with(
        EVENTS,
        "ship_design = {\n\
             section = { template = \"SSM_unknown\" slot = \"A\" }\n\
             component = { template = \"WEAPON_unknown\" slot = \"X\" }\n\
             }\n",
        &RuleSet::new(),
        Some(&idx),
    );
    assert!(!has_code(&c, "CW227"), "got: {c:?}");
    assert_eq!(count_code(&c, "CW229"), 1, "got: {c:?}");
}

#[test]
fn ship_design_no_type_index_skips_silently() {
    let c = codes_at(
        EVENTS,
        "ship_design = { section = { template = \"X\" slot = \"A\" } }\n",
    );
    assert!(
        !has_code(&c, "CW227") && !has_code(&c, "CW229"),
        "without a type index, ship-design validators should stay quiet, got: {:?}",
        c
    );
}
