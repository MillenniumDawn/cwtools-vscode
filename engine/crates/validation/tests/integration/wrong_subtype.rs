//! HOI4 names of another subtype than their field takes, such as `activate_mission` with a
//! decision that is no mission.

use std::collections::HashMap;

use cwtools_index::TypeIndex;
use cwtools_validation::Game;

use super::common::{Opts, indexed, ruleset, validate_with};

const RULES: &str = r#"
types = {
    type[decision] = {
        path = "game/common/decisions"
        skip_root_key = any
        subtype[mission] = { days_mission_timeout = scalar }
        subtype[targeted] = { target_trigger = { } }
        subtype[state_targeted] = { state_target = yes }
        ## only_if_not = { targeted state_targeted }
        subtype[non_targeted] = { }
    }
    type[event] = {
        path = "game/events"
        name_field = "id"
        ## type_key_filter = country_event
        subtype[country_event] = { }
        ## type_key_filter = news_event
        subtype[news_event] = { }
    }
    type[equipment] = {
        path = "game/common/units/equipment"
        skip_root_key = equipments
        skip_root_key = duplicate_archetypes
        subtype[archetype_equip] = {
            ## cardinality = 0..1
            is_archetype = yes
        }
        subtype[naval_equip] = { type = screen_ship }
    }
    type[unit] = {
        path = "game/common/units"
        path_strict = yes
        skip_root_key = sub_units
        subtype[ship_unit] = { map_icon_category = ship }
    }
    type[scripted_effect] = { path = "game/common/scripted_effects" }
}
alias[effect:activate_mission] = <decision.mission>
alias[effect:activate_decision] = <decision.non_targeted>
alias[effect:activate_state_decision] = <decision.state_targeted>
alias[effect:mission_or_variable] = <decision.mission>
alias[effect:mission_or_variable] = value[variable]
alias[effect:archetype_or_variant] = <equipment.archetype_equip>
alias[effect:archetype_or_variant] = value[equipment_variant]
alias[effect:country_event] = <event.country_event>
alias[effect:needs_archetype] = <equipment.archetype_equip>
alias[effect:needs_archetype_block] = { archetype = <equipment.archetype_equip> }
alias[effect:needs_picture] = GFX_<equipment.archetype_equip>_icon
alias[effect:destroy_ships] = {
    type = <unit.ship_unit>
    type = <equipment.naval_equip>
}
alias[effect:ship_types] = {
    ## cardinality = 0..inf
    <unit.ship_unit>
    ## cardinality = 0..inf
    <equipment.naval_equip>
}
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
"#;

const FILES: [(&str, &str, &str); 5] = [
    (
        "file://decisions.txt",
        "common/decisions/a.txt",
        "category = {
            my_mission = { days_mission_timeout = 30 }
            my_decision = { }
            my_targeted_decision = { target_trigger = { always = yes } }
        }",
    ),
    (
        "file://events.txt",
        "events/a.txt",
        "country_event = { id = my.1 } news_event = { id = my.2 }",
    ),
    (
        "file://equipment.txt",
        "common/units/equipment/a.txt",
        "equipments = {
            tank = { is_archetype = yes }
            tank_1 = { archetype = tank }
            corvette = { is_archetype = yes type = screen_ship }
        }",
    ),
    (
        "file://copies.txt",
        "common/units/equipment/x.txt",
        "duplicate_archetypes = { flame_tank = { archetype = tank } }",
    ),
    (
        "file://units.txt",
        "common/units/a.txt",
        "sub_units = { infantry = { } destroyer = { map_icon_category = ship } }",
    ),
];

/// `line code` of every finding for `body` inside a scripted effect.
fn findings(body: &str, game: Game, change: impl Fn(&mut TypeIndex)) -> Vec<String> {
    let (table, ruleset) = ruleset(RULES);
    let mut idx = indexed(&ruleset, &table, &FILES);
    idx.var_index.add_name("my_variable");
    let variants = ("equipment_variant".to_string(), vec!["my_tank".to_string()]);
    idx.value_set_values
        .merge_file("file://variants.txt", HashMap::from([variants]));
    change(&mut idx);
    let opts = Opts {
        path: "common/scripted_effects/a.txt",
        game: Some(game),
        type_index: Some(&idx),
        ..Opts::DEFAULT
    };
    let script = format!("e = {{\n{body}\n}}\n");
    validate_with(&table, &ruleset, &script, &opts)
        .iter()
        .map(|e| format!("{} {}", e.line - 1, e.code.unwrap_or("-")))
        .collect()
}

const WRONG: &str = "activate_mission = my_decision
activate_decision = my_targeted_decision
mission_or_variable = my_decision
archetype_or_variant = tank_1
needs_archetype = tank_1
needs_archetype_block = { archetype = flame_tank_1 }
needs_picture = GFX_tank_1_icon
destroy_ships = { type = tank }
ship_types = { destroyer infantry corvette tank }";

#[test]
fn names_of_another_subtype_are_reported() {
    let found = findings(WRONG, Game::Hoi4, |_| {});
    let lines = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "9"];
    assert_eq!(found, lines.map(|line| format!("{line} CW503")));
}

#[test]
fn the_message_names_both_subtypes() {
    let (table, ruleset) = ruleset(RULES);
    let idx = indexed(&ruleset, &table, &FILES);
    let opts = Opts {
        path: "common/scripted_effects/a.txt",
        game: Some(Game::Hoi4),
        type_index: Some(&idx),
        ..Opts::DEFAULT
    };
    let script = "e = { activate_mission = my_decision }";
    let messages = validate_with(&table, &ruleset, script, &opts);
    let messages: Vec<&str> = messages.iter().map(|e| &*e.message).collect();
    assert_eq!(
        messages,
        [
            "Field 'activate_mission' references 'my_decision', which is a known 'decision' \
             but not a 'decision.mission'"
        ]
    );
}

#[test]
fn names_of_the_subtype_and_names_built_at_run_time_pass() {
    let body = "activate_mission = my_mission
activate_mission = MY_MISSION
activate_mission = var:my_decision
activate_decision = my_decision
activate_decision = my_mission
mission_or_variable = my_mission
mission_or_variable = my_variable
archetype_or_variant = flame_tank
archetype_or_variant = my_tank
needs_archetype = flame_tank
needs_archetype_block = { archetype = tank }
needs_picture = GFX_tank_icon
destroy_ships = { type = destroyer }
destroy_ships = { type = corvette }
ship_types = { destroyer corvette }";
    assert!(findings(body, Game::Hoi4, |_| {}).is_empty());
}

#[test]
fn an_unknown_name_is_still_an_unknown_name() {
    let body = "activate_mission = no_such_mission
needs_archetype = flame_tank_2
ship_types = { no_such_ship }";
    let found = findings(body, Game::Hoi4, |_| {});
    assert_eq!(found, ["1 CW500", "2 CW500", "3 CW500"]);
}

/// The game does not tell them apart.
#[test]
fn either_effect_fires_a_country_or_a_news_event() {
    let body = "country_event = my.1
country_event = my.2
country_event = my.3";
    assert_eq!(findings(body, Game::Hoi4, |_| {}), ["3 CW222"]);
}

#[test]
fn a_subtype_without_a_single_instance_takes_every_known_name() {
    let body = "activate_state_decision = my_decision
activate_state_decision = no_such_decision";
    assert_eq!(findings(body, Game::Hoi4, |_| {}), ["2 CW500"]);
}

#[test]
fn subtypes_are_not_checked_without_the_base_game_or_in_other_games() {
    assert!(findings(WRONG, Game::Hoi4, |idx| idx.complete = false).is_empty());
    assert!(findings(WRONG, Game::Stellaris, |_| {}).is_empty());
}
