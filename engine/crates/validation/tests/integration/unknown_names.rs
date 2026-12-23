//! HOI4 country tags, states, characters and ideas that nothing defines (#1821). The rules also
//! allow scopes and variables in most of these places, which used to accept any name.

use std::collections::HashMap;

use cwtools_index::{SourceLocation, TypeIndex, TypeInstance};
use cwtools_validation::Game;

use super::common::{Opts, validate};

const RULES: &str = r#"
types = {
    type[state] = { path = "game/history/states" }
    type[character] = { path = "game/common/characters" }
    type[idea] = { path = "game/common/ideas" }
    type[scripted_effect] = { path = "game/common/scripted_effects" }
}
enums = {
    complex_enum[country_tags] = {
        path = "game/common/country_tags"
        name = { enum_name = scalar }
    }
}
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
alias[effect:set_owner] = scope[country]
alias[effect:set_owner] = enum[country_tags]
alias[effect:transfer_state] = <state>
alias[effect:transfer_state] = scope[state]
alias[effect:transfer_state] = value[variable]
alias[effect:recruit_character] = value[event_target]
alias[effect:recruit_character] = <character>
alias[effect:recruit_character] = value[uncollected]
alias[effect:add_ideas] = <idea>
alias[effect:add_ideas] = value[advisor_token]
alias[effect:add_ideas] = {
    ## cardinality = 0..inf
    <idea>
    ## cardinality = 0..inf
    value[advisor_token]
}
alias[effect:declare_war_on] = {
    target = enum[country_tags]
    target = scope[country]
    ## cardinality = 0..1
    state = <state>
    ## cardinality = 0..1
    state = value[variable]
}
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
"#;

fn index() -> TypeIndex {
    let named = |name: &str| TypeInstance {
        name: name.to_string(),
        location: SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    };
    let names = |set: &str, name: &str| HashMap::from([(set.to_string(), vec![name.to_string()])]);
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://defs.txt",
        HashMap::from([
            ("state".to_string(), vec![named("5")]),
            ("character".to_string(), vec![named("GER_someone")]),
            ("idea".to_string(), vec![named("my_idea")]),
        ]),
    );
    idx.complex_enum_values
        .merge_file("file://tags.txt", names("country_tags", "GER"));
    idx.value_set_values
        .merge_file("file://targets.txt", names("event_target", "my_target"));
    idx.value_set_values
        .merge_file("file://tokens.txt", names("advisor_token", "my_advisor"));
    idx.var_index.add_name("my_state");
    idx.complete = true;
    idx
}

/// `line code` of every finding for `body` inside a scripted effect.
fn findings(body: &str, game: Game, idx: &TypeIndex) -> Vec<String> {
    let opts = Opts {
        path: "common/scripted_effects/a.txt",
        game: Some(game),
        type_index: Some(idx),
        ..Opts::DEFAULT
    };
    let mut found: Vec<_> = validate(RULES, &format!("e = {{\n{body}\n}}\n"), &opts)
        .iter()
        .map(|e| format!("{} {}", e.line - 1, e.code.unwrap_or("-")))
        .collect();
    found.sort();
    found
}

const UNKNOWN: &str = "set_owner = ZZZ
ZZZ = { set_owner = GER }
declare_war_on = { target = ZZZ }
transfer_state = 999
transfer_state = no_such_variable
declare_war_on = { target = GER state = 999 }";

#[test]
fn unknown_tags_and_states_are_reported() {
    assert_eq!(
        findings(UNKNOWN, Game::Hoi4, &index()),
        [
            "1 CW292", "2 CW292", "3 CW292", "4 CW500", "5 CW500", "6 CW500"
        ]
    );
}

#[test]
fn known_names_scopes_and_variables_pass() {
    let known = "set_owner = GER
GER = { set_owner = ROOT }
set_owner = $TAG$
transfer_state = 5
transfer_state = my_state
transfer_state = var:my_state
declare_war_on = { target = GER state = my_state }
recruit_character = GER_someone
recruit_character = my_target";
    assert_eq!(findings(known, Game::Hoi4, &index()), Vec::<String>::new());
}

#[test]
fn ideas_are_looked_up_as_ideas_and_advisors() {
    let body = "add_ideas = my_idea
add_ideas = my_advisor
add_ideas = nobody
add_ideas = { my_idea my_advisor }
add_ideas = { my_idea nobody $IDEA$ }";
    assert_eq!(findings(body, Game::Hoi4, &index()), ["3 CW500", "5 CW500"]);
    assert!(findings(body, Game::Eu4, &index()).is_empty());

    let mut idx = index();
    idx.value_set_values.remove_file("file://tokens.txt");
    assert!(
        findings(body, Game::Hoi4, &idx).is_empty(),
        "no advisors are known"
    );
}

#[test]
fn a_set_the_index_has_no_members_of_keeps_accepting_any_name() {
    assert!(findings("recruit_character = nobody", Game::Hoi4, &index()).is_empty());
}

#[test]
fn nothing_is_reported_without_the_base_game_or_the_tag_list() {
    let mut idx = index();
    idx.complete = false;
    assert!(findings(UNKNOWN, Game::Hoi4, &idx).is_empty());
    let mut idx = index();
    idx.complex_enum_values.remove_file("file://tags.txt");
    assert!(
        findings("set_owner = ZZZ", Game::Hoi4, &idx).is_empty(),
        "no tags are known"
    );
}

#[test]
fn other_games_keep_their_behaviour() {
    let unknown = "set_owner = ZZZ\nZZZ = { set_owner = GER }\ntransfer_state = 999";
    assert!(findings(unknown, Game::Eu4, &index()).is_empty());
}
