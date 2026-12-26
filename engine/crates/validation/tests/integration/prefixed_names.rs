//! HOI4 names behind a prefix, such as `sp:my_project`, that nothing defines. A rule that takes a
//! scope or a variable accepts any of them.

use std::collections::HashMap;

use cwtools_index::{SourceLocation, TypeIndex, TypeInstance};
use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, validate};

const RULES: &str = r#"
types = { type[scripted_effect] = { path = "game/common/scripted_effects" } }
scopes = { Country = { aliases = { country } } }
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
    idx.complete = true;
    idx
}

fn errors(body: &str, game: Game, idx: &TypeIndex) -> Vec<ValidationError> {
    let opts = Opts {
        path: "common/scripted_effects/a.txt",
        game: Some(game),
        type_index: Some(idx),
        ..Opts::DEFAULT
    };
    validate(RULES, &format!("e = {{\n{body}\n}}\n"), &opts)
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
text = var:nothing
text = token:nothing
has_event_target = my_target
has_event_target = my_global_target
clear_global_event_target = my_global_target"#;
    assert_eq!(findings(body, Game::Hoi4, &index()), Vec::<String>::new());
}

#[test]
fn nothing_is_reported_when_the_definitions_are_not_known() {
    let mut idx = index();
    idx.complete = false;
    assert_eq!(findings(MISSPELLED, Game::Hoi4, &idx), Vec::<String>::new());

    let mut idx = TypeIndex::new();
    idx.complete = true;
    assert_eq!(findings(MISSPELLED, Game::Hoi4, &idx), Vec::<String>::new());

    let found = findings(MISSPELLED, Game::Eu4, &index());
    assert_eq!(found, ["04 CW500"], "the field's own check");
}
