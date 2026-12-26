//! The value of a HOI4 modifier that only the modifier list names, so that no
//! rule matches it once the base game is loaded (#1822). Without it, a rule that
//! cannot tell takes the modifier (#1842).

use std::collections::{HashMap, HashSet};

use cwtools_index::TypeIndex;
use cwtools_validation::Game;

use super::common::{Opts, validate};

const RULES: &str = r#"
types = {
    type[idea] = { path = "game/common/ideas" }
}
enums = {
    complex_enum[sub_unit_modifiers] = {
        path = "game/common/units"
        name = { enum_name = scalar }
    }
}
values = {
    value[variable] = { faction_leader }
}
idea = {
    ## cardinality = 0..1
    modifier = {
        ## cardinality = 0..inf
        alias_name[modifier] = alias_match_left[modifier]
    }
    ## cardinality = 0..1
    on_add = { alias_name[effect] = alias_match_left[effect] }
}
alias[effect:for_loop_effect] = {
    value = value_set[variable]
    modifier = { alias_name[modifier] = alias_match_left[modifier] }
}
alias[modifier:enum[sub_unit_modifiers]] = float
"#;

const WRONG: &str = "CW240 Field 'stability_factor' has value 'high', expected a number";

/// `code message` of every finding for an idea with `body`. `complete` says
/// whether the base game is loaded.
fn findings(body: &str, game: Game, complete: bool) -> Vec<String> {
    findings_with(RULES, body, game, complete)
}

fn findings_with(rules: &str, body: &str, game: Game, complete: bool) -> Vec<String> {
    let mut idx = TypeIndex::new();
    idx.complex_enum_values.merge_file(
        "file://units.txt",
        HashMap::from([(
            "sub_unit_modifiers".to_string(),
            vec!["soft_attack".to_string()],
        )]),
    );
    idx.var_index.add_name("my_var");
    idx.complete = complete;
    let keys = HashSet::from(["stability_factor".to_string()]);
    let opts = Opts {
        path: "common/ideas/a.txt",
        game: Some(game),
        type_index: Some(&idx),
        modifier_keys: Some(&keys),
        ..Opts::DEFAULT
    };
    let script = format!("@my_const = 1\nsample_idea = {{\n{body}\n}}\n");
    validate(rules, &script, &opts)
        .iter()
        .map(|e| format!("{} {}", e.code.unwrap_or("-"), e.message))
        .collect()
}

fn modifier(body: &str) -> Vec<String> {
    findings(&format!("modifier = {{\n{body}\n}}"), Game::Hoi4, true)
}

fn modifier_without_base_game(body: &str) -> Vec<String> {
    findings(&format!("modifier = {{\n{body}\n}}"), Game::Hoi4, false)
}

#[test]
fn a_wrong_value_is_reported_with_and_without_the_base_game() {
    let body = "modifier = { stability_factor = high }";
    assert_eq!(findings(body, Game::Hoi4, false), [WRONG]);
    assert_eq!(findings(body, Game::Hoi4, true), [WRONG]);
    assert_eq!(modifier("stability_factor = \"high\"").len(), 1);
}

#[test]
fn numbers_pass() {
    let body = "stability_factor = 0.1
stability_factor = -5
stability_factor = \"0.1\"";
    assert_eq!(modifier(body), Vec::<String>::new());
}

#[test]
fn zero_is_only_cw235() {
    let found = modifier("stability_factor = 0");
    assert!(
        matches!(found.as_slice(), [only] if only.starts_with("CW235 ")),
        "{found:?}"
    );
}

#[test]
fn variables_pass() {
    let body = "stability_factor = @my_const
stability_factor = $VALUE$
stability_factor = [?not_set]
stability_factor = \"[?not_set]\"
stability_factor = var:my_var
stability_factor = ROOT.not_set
stability_factor = global.not_set
stability_factor = not_set?5
stability_factor = not_set^0
stability_factor = not_set@GER
stability_factor = constant:category.name
stability_factor = my_var
stability_factor = MY_VAR
stability_factor = faction_leader";
    assert_eq!(modifier(body), Vec::<String>::new());
    assert_eq!(modifier_without_base_game(body), Vec::<String>::new());
}

#[test]
fn a_loop_variable_passes() {
    let body = |value: &str| {
        format!(
            "on_add = {{ for_loop_effect = {{ value = counter \
             modifier = {{ stability_factor = {value} }} }} }}"
        )
    };
    assert_eq!(
        findings(&body("counter"), Game::Hoi4, true),
        Vec::<String>::new()
    );
    assert_eq!(findings(&body("high"), Game::Hoi4, true), [WRONG]);
    assert_eq!(
        findings(&body("counter"), Game::Hoi4, false),
        Vec::<String>::new()
    );
    assert_eq!(findings(&body("high"), Game::Hoi4, false), [WRONG]);
}

/// The word may be a base-game variable.
#[test]
fn an_unmatched_word_passes_without_the_base_game() {
    let rules = RULES.replace("modifier:enum[sub_unit_modifiers]", "modifier:soft_attack");
    let body = "modifier = { stability_factor = high }";
    assert_eq!(
        findings_with(&rules, body, Game::Hoi4, false),
        Vec::<String>::new()
    );
}

/// There the game does not read it.
#[test]
fn a_modifier_outside_of_its_block_is_reported() {
    let unexpected = ["CW263 Unexpected field 'stability_factor'"];
    for value in ["0.1", "0", "high", "my_var"] {
        let modifier = format!("stability_factor = {value}");
        assert_eq!(findings(&modifier, Game::Hoi4, true), unexpected);
        let in_effects = format!("on_add = {{ {modifier} }}");
        assert_eq!(findings(&in_effects, Game::Hoi4, false), unexpected);
    }
    let other_game = findings("stability_factor = 0.1", Game::Stellaris, true);
    assert_eq!(other_game, Vec::<String>::new());
}

/// Some HOI4 modifiers are switches, and the rules do not say which.
#[test]
fn yes_and_no_pass() {
    let body = "stability_factor = yes
stability_factor = no
stability_factor = Yes
stability_factor = \"no\"";
    assert_eq!(modifier(body), Vec::<String>::new());
    assert_eq!(modifier_without_base_game(body), Vec::<String>::new());
}

#[test]
fn a_block_is_reported_with_and_without_the_base_game() {
    let block = ["CW240 Field 'stability_factor' has value '{...}', expected a number"];
    assert_eq!(modifier("stability_factor = { 0.1 }"), block);
    assert_eq!(
        modifier_without_base_game("stability_factor = { 0.1 }"),
        block
    );
}

#[test]
fn other_games_are_left_alone() {
    for game in [Game::Stellaris, Game::Eu4] {
        for value in ["high", "{ 0.1 }"] {
            let body = format!("modifier = {{ stability_factor = {value} }}");
            assert_eq!(findings(&body, game, true), Vec::<String>::new());
        }
    }
}
