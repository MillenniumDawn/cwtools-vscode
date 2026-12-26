//! The text of a `meta_effect` or `meta_trigger`. The rules ignore it, but it is checked like any
//! other script, except for the `[NAME]`s that the game fills in before it runs the text.

use cwtools_rules::post_process::post_process;
use cwtools_validation::Game;

use super::common::{Opts, ruleset, validate_with};

const RULES: &str = r#"
types = { type[scripted_effect] = { path = "game/common/scripted_effects" } }
enums = { enum[size] = { small large } }
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
alias[effect:add_stability] = float
## scope = state
alias[effect:add_manpower] = int
alias[effect:add_building] = {
    type = enum[size]
    ## cardinality = 0..1
    level = int
}
alias[effect:if] = {
    limit = { alias_name[trigger] = alias_match_left[trigger] }
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:colors] = { rgb = { ## cardinality = 3..3
    int } }
alias[effect:meta_effect] = {
    text = ignore_field
    scalar = scalar
}
alias[effect:note] = { text = ignore_field }
alias[trigger:has_size] = enum[size]
alias[trigger:meta_trigger] = {
    text = ignore_field
    scalar = scalar
}
## replace_scope = { this = country root = country }
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
"#;

/// What CWTools reports for the effects of a scripted effect.
fn reports(effects: &str) -> Vec<String> {
    let opts = Opts {
        path: "common/scripted_effects/effects.txt",
        game: Some(Game::Hoi4),
        ..Opts::DEFAULT
    };
    let (table, mut ruleset) = ruleset(RULES);
    assert!(post_process(&mut ruleset).is_empty());
    let script = format!("my_effect = {{\n{effects}\n}}");
    let errors = validate_with(&table, &ruleset, &script, &opts);
    (errors.iter())
        .map(|error| format!("{}: {}", error.code.unwrap_or_default(), error.message))
        .collect()
}

fn reports_in_text(text: &str) -> Vec<String> {
    reports(&format!(
        "meta_effect = {{ text = {{\n{text}\n}} NAME = 1 }}"
    ))
}

#[test]
fn a_mistake_in_the_text_is_reported_like_any_other() {
    for (text, mistake) in [
        ("add_stabilty = 0.1", "add_stabilty"),
        ("add_stability = high", "high"),
        ("add_manpower = 5", "add_manpower"),
        ("add_building = { type = huge }", "huge"),
        ("add_building = { level = 2 }", "type"),
        ("if = { limit = { has_sise = small } }", "has_sise"),
        ("if = { add_stability = 0.1 }", "limit"),
        ("has_size = small", "has_size"),
    ] {
        let found = reports_in_text(text);
        assert!(found.concat().contains(mistake), "{text}: {found:?}");
        assert_eq!(found, reports(text), "{text}");
    }
    let in_trigger = |trigger: &str| {
        let limit = format!("meta_trigger = {{ text = {{ {trigger} }} NAME = 1 }}");
        reports(&format!(
            "if = {{ limit = {{ {limit} }} add_stability = 0.1 }}"
        ))
    };
    assert_eq!(in_trigger("has_size = small").len(), 0);
    assert_eq!(in_trigger("has_size = [NAME]").len(), 0);
    assert_eq!(in_trigger("has_sise = small").len(), 1);
    assert_eq!(in_trigger("add_stability = 0.1").len(), 1);
}

#[test]
fn what_the_game_fills_in_can_be_anything() {
    for text in [
        "[NAME] = yes",
        "add_[NAME] = { level = none }",
        "add_stability = [NAME]",
        "add_stability = \"[NAME]\"",
        "add_stability = 0.[NAME]",
        "add_building = { type = [NAME] }",
        "add_building = { type = small_[NAME] }",
        "add_building = { [NAME] = small level = 2 }",
        "add_building = { [NAME] }",
        "add_stability [NAME] 0.1",
        "colors = { rgb = { [NAME] } }",
        "if = { limit = { has_size = [NAME] } add_stability = [NAME] }",
        "meta_effect = { text = { add_stability = [LEVEL] } LEVEL = [NAME] }",
    ] {
        assert_eq!(reports_in_text(text), Vec::<String>::new(), "{text}");
    }
}

#[test]
fn a_name_hides_no_mistake_next_to_it() {
    for (text, mistake) in [
        ("add_stabilty = [NAME]", "add_stabilty"),
        ("[NAME] = yes add_stabilty = 0.1", "add_stabilty"),
        ("add_building = { type = small levle = [NAME] }", "levle"),
        ("add_building = { [NAME] = 1 type = huge }", "huge"),
        ("add_building = { level = [NAME] }", "type"),
        ("add_building = { [NAME] } add_stability = high", "high"),
    ] {
        let found = reports_in_text(text);
        assert_eq!(found.len(), 1, "{text}: {found:?}");
        assert!(found[0].contains(mistake), "{text}: {found:?}");
    }
}

/// Only the text of a meta effect is script with names in it.
#[test]
fn everything_around_the_text_stays_as_it_was() {
    let ignored = "note = { text = { add_stabilty = 0.1 } }";
    assert_eq!(reports(ignored).len(), 0);
    let after = "meta_effect = { text = { add_stability = [NAME] } NAME = 1 } add_stability = ";
    assert_eq!(reports(&format!("{after}0.1")).len(), 0);
    assert_eq!(reports(&format!("{after}0.[NAME]")).len(), 1);
    let without = reports("meta_effect = { NAME = 1 }");
    assert_eq!(without.len(), 1);
    assert!(without[0].contains("text"), "{without:?}");
}
