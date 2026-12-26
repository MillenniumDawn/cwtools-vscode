//! A block whose name is a near miss for one the rules know, such as `spriteTyp = { ... }`.
//! No type takes it, so nothing in it was checked and nothing said why. Also a value-set
//! leaf rule, which used to accept any block and hide the mistakes in it.

use cwtools_validation::Game;

use super::common::{Opts, validate};

const RULES: &str = r#"
types = {
    type[sprite] = {
        path = "game/interface"
        skip_root_key = spriteTypes
        path_extension = .gfx
        name_field = "name"
        ## type_key_filter = spriteType
        subtype[plain] = { }
        ## type_key_filter = textSpriteType
        subtype[text] = { }
    }
    type[sprite_name] = {
        path = "game/interface"
        skip_root_key = spriteTypes
        path_extension = .gfx
        name_field = "name"
    }
    ## type_key_filter = containerWindowType
    type[window] = {
        path = "game/interface"
        skip_root_key = guiTypes
        path_extension = .gui
        name_field = "name"
    }
    type[event] = {
        path = "game/events"
        name_field = "id"
        ## type_key_filter = country_event
        subtype[country] = { }
        ## type_key_filter = news_event
        subtype[news] = { }
        subtype[hidden] = { hidden = yes }
    }
    type[equipment] = {
        path = "game/common/units/equipment"
        skip_root_key = equipments
        skip_root_key = duplicate_archetypes
    }
    type[idea] = {
        path = "game/common/ideas"
        ## type_key_filter = special
        subtype[special] = { }
    }
}
sprite = { name = scalar }
window = { name = scalar }
event = {
    id = scalar
    ## cardinality = 0..1
    is_triggered_only = yes
    ## cardinality = 0..1
    hidden = bool
}
idea = {
    ## cardinality = 0..inf
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:set_country_flag] = value_set[country_flag]
alias[effect:set_country_flag] = {
    flag = value_set[country_flag]
    value = int
    ## cardinality = 0..1
    days = int
}
"#;

fn findings_in(path: &str, script: &str, game: Game) -> Vec<String> {
    let opts = Opts {
        path,
        game: Some(game),
        ..Opts::DEFAULT
    };
    validate(RULES, script, &opts)
        .iter()
        .map(|e| {
            let fix = e.fix.as_ref().map(|f| format!(" -> {}", f.title));
            format!(
                "{} {}{}",
                e.line,
                e.code.unwrap_or("-"),
                fix.unwrap_or_default()
            )
        })
        .collect()
}

fn findings(path: &str, script: &str) -> Vec<String> {
    findings_in(path, script, Game::Hoi4)
}

const NONE: [&str; 0] = [];

#[test]
fn a_misspelled_wrapper_is_reported() {
    assert_eq!(
        findings(
            "interface/a.gfx",
            "spriteType = { spriteType = { name = a } }"
        ),
        ["1 CW262 -> Did you mean 'spriteTypes'?"]
    );
    assert_eq!(
        findings("interface/a.gui", "guTypes = { }"),
        ["1 CW262 -> Did you mean 'guiTypes'?"]
    );
}

#[test]
fn each_wrapper_of_a_type_is_known() {
    let script = "equipments = { }\nduplicate_archetypes = { }\nequpments = { }\n\
                  duplicate_archetype = { }\nother = { }";
    assert_eq!(
        findings("common/units/equipment/a.txt", script),
        [
            "3 CW262 -> Did you mean 'equipments'?",
            "4 CW262 -> Did you mean 'duplicate_archetypes'?"
        ]
    );
}

#[test]
fn a_misspelled_block_in_a_wrapper_is_reported() {
    let gfx = "spriteTypes = {\n\tspritTyp = { name = a }\n\ttextSpritType = { name = b }\n}";
    assert_eq!(
        findings("interface/a.gfx", gfx),
        [
            "2 CW262 -> Did you mean 'spriteType'?",
            "3 CW262 -> Did you mean 'textSpriteType'?"
        ]
    );
    assert_eq!(
        findings("interface/a.gui", "guiTypes = { containerWindwType = { } }"),
        ["1 CW262 -> Did you mean 'containerWindowType'?"]
    );
}

#[test]
fn a_misspelled_event_is_reported() {
    assert_eq!(
        findings(
            "events/a.txt",
            "add_namespace = a\ncontry_event = { id = a.1 is_triggered_only = yes }"
        ),
        ["2 CW262 -> Did you mean 'country_event'?"]
    );
}

#[test]
fn known_names_pass_in_any_case() {
    let gfx = "SpriteTypes = { spritetype = { name = a } TextSpriteType = { name = b } }";
    assert_eq!(findings("interface/a.gfx", gfx), NONE);
    assert_eq!(
        findings(
            "events/a.txt",
            "country_event = { id = a.1 is_triggered_only = yes } news_event = { id = a.2 is_triggered_only = yes }"
        ),
        NONE
    );
}

#[test]
fn a_block_the_rules_do_not_list_passes() {
    let gui = "guiTypes = { windowType = { } positionType = { } }";
    assert_eq!(findings("interface/a.gui", gui), NONE);
    assert_eq!(findings("interface/a.gfx", "objectTypes = { }"), NONE);
}

#[test]
fn a_type_keyed_by_its_own_name_takes_any_name() {
    assert_eq!(findings("common/ideas/a.txt", "specail = { }"), NONE);
}

#[test]
fn mistakes_in_a_flag_block_are_reported() {
    let script = "a = {
set_country_flag = { flag_x = a value = 1 }
set_country_flag = { flag = a value = 1 dayz = 1 }
set_country_flag = { flag = a value = 1 days = 5 }
set_country_flag = a
}";
    assert_eq!(
        findings("common/ideas/a.txt", script),
        [
            "2 CW263 -> Did you mean 'flag'?",
            "2 CW242",
            "3 CW263 -> Did you mean 'days'?"
        ]
    );
}

#[test]
fn block_names_are_only_checked_for_hoi4() {
    let gfx = "spriteTypes = { spritTyp = { name = a } }";
    assert_eq!(findings_in("interface/a.gfx", gfx, Game::Stellaris), NONE);
}
