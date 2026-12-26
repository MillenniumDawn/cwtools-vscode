//! HOI4 names behind a prefix, such as `sp:my_project`, or behind the `@` of a built-in variable,
//! that nothing defines. A rule that takes a scope or a variable accepts any of them.

use std::collections::HashMap;

use cwtools_index::{SourceLocation, TypeIndex, TypeInstance};
use cwtools_validation::{Game, ValidationError, build_modifier_keys};

use super::common::{Opts, ruleset, validate_with};

const RULES: &str = r#"
types = { type[scripted_effect] = { path = "game/common/scripted_effects" } }
scopes = { Country = { aliases = { country } } }
modifiers = { production_speed_<building>_factor = country }
enums = { enum[general_modifiers_enum] = { stability_factor } }
values = {
    value[variable] = {
        num_days
        building_level@<building>
        party_popularity@<ideology>
        party_popularity@ruling_party
        num_units_in_state@<state>
        num_units_in_state@scope[state]
        modifier@enum[general_modifiers_enum]
        modifier@enum[project_tag]_speed_factor
        modifier@<modifier_definition>
        opinion@enum[country_tags]
    }
}
alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
alias[effect:complete_special_project] = scope[any]
alias[effect:complete_special_project] = value[variable]
alias[effect:design_team] = mio:<military_industrial_organization>
alias[effect:has_event_target] = value[event_target]
alias[effect:has_event_target] = value[global_event_target]
alias[effect:clear_global_event_target] = value[global_event_target]
alias[effect:targets] = {
    ## cardinality = 0..inf
    scope[any]
}
alias[effect:text] = scalar
alias[effect:compare] = { scalar = scalar }
alias[modifier:value[idea_slot]_cost_factor] = float
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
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
        ("special_project", "my_project"),
        ("military_industrial_organization", "my_org"),
        ("collection", "my_collection"),
        ("script_constant", "my_constant"),
        ("building", "dockyard"),
        ("ideology", "communism"),
        ("state", "12"),
        ("modifier_definition", "my_modifier"),
    ];
    idx.merge("file://defs.txt", HashMap::from(types.map(named)));
    let saved = [
        ("event_target", vec!["my_target", "tech_[TYPE]"]),
        ("global_event_target", vec!["my_global_target"]),
    ];
    let saved = saved.map(|(set, names)| {
        let names = names.into_iter().map(String::from).collect();
        (set.to_string(), names)
    });
    idx.value_set_values
        .merge_file("file://targets.txt", HashMap::from(saved));
    let tags = HashMap::from([("country_tags".to_string(), vec!["GER".to_string()])]);
    idx.complex_enum_values.merge_file("file://tags.txt", tags);
    idx.var_index.add_name("my_variable");
    idx.complete = true;
    idx
}

fn errors(body: &str, game: Game, idx: &TypeIndex) -> Vec<ValidationError> {
    let (table, ruleset) = ruleset(RULES);
    let modifiers = build_modifier_keys(&ruleset, idx);
    let opts = Opts {
        path: "common/scripted_effects/a.txt",
        game: Some(game),
        type_index: Some(idx),
        modifier_keys: Some(&modifiers),
        ..Opts::DEFAULT
    };
    validate_with(&table, &ruleset, &format!("e = {{\n{body}\n}}\n"), &opts)
}

/// `line code` of every finding for `body` inside a scripted effect.
fn findings(body: &str, game: Game, idx: &TypeIndex) -> Vec<String> {
    let mut found: Vec<_> = errors(body, game, idx)
        .iter()
        .map(|e| format!("{:02} {}", e.line - 1, e.code.unwrap_or("-")))
        .collect();
    found.sort();
    found
}

const MISSPELLED: &str = r#"complete_special_project = sp:my_projct
SP:my_projct = { text = a }
mio:my_orgg = { text = a }
design_team = mio:my_orgg
text = collection:my_collectoin
text = constant:my_constnat.low
event_target:my_targte = { text = a }
text = event_target:my_targte.owner
text = "my_flag@event_target:my_targte"
targets = { event_target:my_target event_target:my_targte }
has_event_target = my_targte
clear_global_event_target = my_targte"#;

#[test]
fn names_that_nothing_defines_are_reported_once() {
    assert_eq!(
        findings(MISSPELLED, Game::Hoi4, &index()),
        [
            "01 CW500", "02 CW500", "03 CW500", "04 CW500", "05 CW500", "06 CW500", "07 CW299",
            "08 CW299", "09 CW299", "10 CW299", "11 CW299", "12 CW299"
        ]
    );
}

#[test]
fn the_message_says_where_the_name_is() {
    let body = "mio:my_orgg = { text = a }
complete_special_project = sp:my_projct
targets = { mio:my_orgg }
event_target:my_targte = { text = a }";
    let found = errors(body, Game::Hoi4, &index());
    let org = "references 'my_orgg' which is not a known instance of type \
        'military_industrial_organization'";
    let project = "references 'my_projct' which is not a known instance of type 'special_project'";
    let messages: Vec<_> = found.iter().map(|e| e.message.as_str()).collect();
    assert_eq!(
        messages,
        [
            &format!("Key 'mio:my_orgg' {org}"),
            &format!("Field 'complete_special_project' {project}"),
            "Event target my_targte is never saved",
            &format!("Bare value {org}"),
        ]
    );
    let key = (found[0].line, found[0].col, found[0].end);
    assert_eq!(key, (2, 0, Some((2, 11))), "only the key is underlined");
}

#[test]
fn known_names_and_names_only_the_game_can_complete_pass() {
    let body = r#"complete_special_project = sp:MY_PROJECT
mio:my_org = { design_team = mio:my_org }
text = mio:my_org.my_variable
text = collection:my_collection
text = constant:my_constant.no_such_level
event_target:my_target.owner = { text = event_target:my_global_target }
text = event_target:tech_armor
text = event_target:[TARGET]
text = event_target:$TARGET$
mio:[ORG] = { text = sp:$PROJECT$ }
text = "sp:my_projct is done"
text = sp:
text = var:my_variable
text = token:nothing
has_event_target = my_target
has_event_target = my_global_target
clear_global_event_target = my_global_target"#;
    assert_eq!(findings(body, Game::Hoi4, &index()), Vec::<String>::new());
}

const MISSPELLED_TARGETS: &str = r#"text = building_level@dockyrd
compare = { ROOT.building_level@dockyrd > 0 }
targets = { var:BUILDING_LEVEL@dockyrd^0 building_level@dockyard }
text = "party_popularity@comunism?0"
text = modifier@stability_facto
text = modifier@production_speed_dockyrd_factor
text = num_units_in_state@13
text = opinion@GRE"#;

#[test]
fn a_target_the_built_in_variable_does_not_have_is_reported() {
    assert_eq!(
        findings(MISSPELLED_TARGETS, Game::Hoi4, &index()),
        [
            "01 CW500", "02 CW500", "03 CW500", "04 CW500", "05 CW500", "06 CW500", "07 CW500",
            "08 CW292"
        ]
    );
    let found = errors(MISSPELLED_TARGETS, Game::Hoi4, &index());
    let messages: Vec<_> = found.iter().map(|e| e.message.as_str()).collect();
    for message in [
        "Field 'text' references 'dockyrd' which is not a known instance of type 'building'",
        "Key 'ROOT.building_level@dockyrd' references 'dockyrd' which is not a known instance of \
            type 'building'",
        "Bare value references 'dockyrd' which is not a known instance of type 'building'",
        "Field 'text' references 'comunism' which is not a known instance of type 'ideology'",
        "Field 'text' references 'stability_facto' which is not a known instance of type \
            'modifier_definition'",
    ] {
        assert!(
            messages.contains(&message),
            "{message} not in {messages:#?}"
        );
    }
}

#[test]
fn a_target_the_game_can_read_passes() {
    let body = r#"text = building_level@dockyard
text = Building_Level@Dockyard?0
text = party_popularity@communism
text = party_popularity@ruling_party
text = modifier@stability_factor
text = modifier@Production_Speed_Dockyard_Factor
text = modifier@my_modifier
text = modifier@my_idea_slot_cost_factor
text = modifier@no_project_tag_is_known_speed_factor
text = num_units_in_state@12
text = num_units_in_state@PREV
text = opinion@GER
text = opinion@other_country
text = building_level@my_variable
text = building_level@var:my_variable
text = building_level@FROM.my_target
text = building_level@[BUILDING]
text = building_level@$BUILDING$
text = building_level@
text = "building_level@dockyrd is a name"
text = "[?ROOT.building_level@dockyard]"
text = "Docks: [?building_level@dockyard|0]"
text = num_days@nothing
text = my_flag@GRE
@dockyrd = 1
text = @dockyrd"#;
    assert_eq!(findings(body, Game::Hoi4, &index()), Vec::<String>::new());
}

#[test]
fn nothing_is_reported_when_the_definitions_are_not_known() {
    let mut no_base_game = index();
    no_base_game.complete = false;
    let mut nothing_defined = TypeIndex::new();
    nothing_defined.complete = true;
    for idx in [no_base_game, nothing_defined] {
        for body in [MISSPELLED, MISSPELLED_TARGETS] {
            assert_eq!(findings(body, Game::Hoi4, &idx), Vec::<String>::new());
        }
    }

    let found = findings(MISSPELLED, Game::Eu4, &index());
    assert_eq!(found, ["04 CW500"], "the field's own check");
    let found = findings(MISSPELLED_TARGETS, Game::Eu4, &index());
    assert_eq!(found, Vec::<String>::new());
}
