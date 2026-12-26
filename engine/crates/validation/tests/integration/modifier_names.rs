//! HOI4 modifier names where the rules ask for one with `alias_keys_field[modifier]`: the fields of
//! a dynamic modifier and the lists of an operation. They used to accept any name.

use std::collections::HashMap;

use cwtools_index::{SourceLocation, TypeIndex, TypeInstance};
use cwtools_validation::{Game, build_modifier_keys};

use super::common::{Opts, ruleset, validate_with};

const RULES: &str = r#"
types = {
    type[dynamic_modifier] = { path = "game/common/dynamic_modifiers" }
    type[building] = { path = "game/common/buildings" }
    type[modifier_definition] = { path = "game/common/modifier_definitions" }
}
modifiers = {
    stability_factor = country
    production_speed_<building>_factor = country
}
dynamic_modifier = {
    ## cardinality = 0..1
    icon = scalar
    ## cardinality = 0..inf
    alias_keys_field[modifier] = variable_field
    ## cardinality = 0..inf
    cost_modifiers = {
        ## cardinality = 0..inf
        alias_keys_field[modifier]
        ## cardinality = 0..inf
        alias_keys_field[leader_modifier]
    }
    ## cardinality = 0..inf
    leader_modifiers = {
        ## cardinality = 0..inf
        alias_keys_field[leader_modifier]
    }
    ## cardinality = 0..inf
    other_names = {
        ## cardinality = 0..inf
        alias_keys_field[category_without_rules]
    }
}
alias[modifier:<modifier_definition>] = float
alias[leader_modifier:skill_factor] = float
"#;

fn index() -> TypeIndex {
    let named = |(type_name, name): (&str, &str)| {
        let location = SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        };
        let instance = TypeInstance {
            name: name.to_string(),
            location,
            primary_loc_key: None,
            required_loc_keys: Vec::new(),
        };
        (type_name.to_string(), vec![instance])
    };
    let mut idx = TypeIndex::new();
    let types = [
        ("building", "dockyard"),
        ("modifier_definition", "my_modifier"),
    ];
    idx.merge("file://defs.txt", HashMap::from(types.map(named)));
    idx.var_index.add_name("my_var");
    idx.complete = true;
    idx
}

/// `line code message` of every finding for a dynamic modifier with `body`, without what the
/// message expects instead.
fn findings(body: &str, game: Game) -> Vec<String> {
    let (table, ruleset) = ruleset(RULES);
    let idx = index();
    let modifiers = build_modifier_keys(&ruleset, &idx);
    let opts = Opts {
        path: "common/dynamic_modifiers/a.txt",
        game: Some(game),
        type_index: Some(&idx),
        modifier_keys: Some(&modifiers),
        ..Opts::DEFAULT
    };
    validate_with(&table, &ruleset, &format!("m = {{\n{body}\n}}\n"), &opts)
        .iter()
        .map(|e| {
            let message = e.message.split(", expected").next().unwrap_or_default();
            format!("{} {} {message}", e.line - 1, e.code.unwrap_or("-"))
        })
        .collect()
}

#[test]
fn a_name_that_is_no_modifier_is_reported() {
    let body = "stabilty_factor = 0.1
production_speed_dockyrd_factor = my_var
my_modifer = 0.1
skill_factor = 0.1
cost_modifiers = { stabilty_factor }
cost_modifiers = { skill_factr \"my_modifer\" }
leader_modifiers = { stability_factor }";
    assert_eq!(
        findings(body, Game::Hoi4),
        [
            "1 CW263 Unexpected field 'stabilty_factor'",
            "2 CW263 Unexpected field 'production_speed_dockyrd_factor'",
            "3 CW263 Unexpected field 'my_modifer'",
            "4 CW263 Unexpected field 'skill_factor'",
            "5 CW264 Unexpected bare value 'stabilty_factor'",
            "6 CW264 Unexpected bare value 'skill_factr'",
            "6 CW264 Unexpected bare value '\"my_modifer\"'",
            "7 CW264 Unexpected bare value 'stability_factor'",
        ]
    );
    assert_eq!(findings(body, Game::Stellaris), Vec::<String>::new());
}

#[test]
fn modifiers_and_names_that_only_the_game_can_complete_pass() {
    let body = "stability_factor = 0.1
Stability_Factor = my_var
production_speed_dockyard_factor = my_var
my_modifier = 0.1
$MODIFIER$ = 0.1
cost_modifiers = { Stability_Factor my_modifier skill_factor $MODIFIER$ }
other_names = { anything }";
    assert_eq!(findings(body, Game::Hoi4), Vec::<String>::new());
}

/// The rule for the value still applies, also to a modifier that only the list of modifiers has.
#[test]
fn the_variable_of_a_modifier_is_still_checked() {
    let found = findings("stability_factor = not_set", Game::Hoi4);
    assert_eq!(found, ["1 CW246 The variable not_set has not been set"]);
}
