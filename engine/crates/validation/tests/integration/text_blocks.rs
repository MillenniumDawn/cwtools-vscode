//! A field that takes a text or a block, such as an event's `title`. The text rule accepts any
//! block, which used to hide the mistakes in it.

use cwtools_validation::Game;

use super::common::{Opts, validate};

const RULES: &str = r#"
types = { type[thing] = { path = "game/common/things" } }
thing = {
    ## cardinality = 0..inf
    title = localisation
    ## cardinality = 0..inf
    title = {
        ## cardinality = 0..1
        trigger = { has_war = bool }
        text = localisation
    }
    ## cardinality = 0..inf
    tooltip = localisation
    ## cardinality = 0..inf
    tooltip = {
        localization_key = localisation
        ## cardinality = 0..inf
        alias_name[bindable_loc] = alias_match_left[bindable_loc]
    }
    ## cardinality = 0..inf
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:custom_effect_tooltip] = localisation
alias[effect:custom_effect_tooltip] = {
    localization_key = localisation
    ## cardinality = 0..inf
    alias_name[bindable_loc] = alias_match_left[bindable_loc]
}
alias[bindable_loc:DAYS] = int
alias[bindable_loc:scalar] = scalar
alias[bindable_loc:scalar] = {
    localization_key = localisation
    ## cardinality = 0..inf
    alias_name[bindable_loc] = alias_match_left[bindable_loc]
}
"#;

fn findings(body: &str, game: Game) -> Vec<String> {
    let opts = Opts {
        path: "game/common/things/a.txt",
        game: Some(game),
        ..Opts::DEFAULT
    };
    validate(RULES, &format!("thing = {{\n{body}\n}}\n"), &opts)
        .iter()
        .map(|e| format!("{} {}", e.line - 1, e.code.unwrap_or("-")))
        .collect()
}

const MISTAKES: &str = "title = { text = a.t bogus = 1 }
title = { trigger = { has_wr = yes } text = a.t }
title = { txt = a.t }";

#[test]
fn mistakes_in_a_text_block_are_reported() {
    assert_eq!(
        findings(MISTAKES, Game::Hoi4),
        ["1 CW263", "2 CW263", "2 CW242", "3 CW263", "3 CW242"]
    );
}

#[test]
fn correct_text_blocks_and_plain_texts_pass() {
    let body = "title = a.t
title = \"Some text\"
title = { text = a.t }
title = { trigger = { has_war = yes } text = a.t }";
    assert_eq!(findings(body, Game::Hoi4), Vec::<String>::new());
}

#[test]
fn a_text_with_parameters_may_name_any_of_them() {
    let block = "{ localization_key = a.t CHARACTER = someone DAYS = 5
WHERE = { localization_key = b.t STATE = \"a state\" } }";
    let body = format!("tooltip = {block}\ncustom_effect_tooltip = {block}");
    assert_eq!(findings(&body, Game::Hoi4), Vec::<String>::new());
}

#[test]
fn a_parameter_with_a_rule_of_its_own_is_checked_against_it() {
    let body = "tooltip = { localization_key = a.t DAYS = five }";
    assert_eq!(findings(body, Game::Hoi4), ["1 CW240"]);
}

const WITHOUT_KEY: &str = "tooltip = { localisation_key = a.t }
custom_effect_tooltip = { localisation_key = a.t }
tooltip = { localization_key = a.t WHERE = { localisation_key = b.t } }
custom_effect_tooltip = { localization_key = a.t WHERE = { localisation_key = b.t } }";

#[test]
fn a_text_with_parameters_needs_its_key_at_every_depth() {
    assert_eq!(
        findings(WITHOUT_KEY, Game::Hoi4),
        ["1 CW242", "2 CW242", "3 CW242", "4 CW242"]
    );
}

#[test]
fn other_games_keep_their_behaviour() {
    for mistakes in [MISTAKES, WITHOUT_KEY] {
        assert_eq!(findings(mistakes, Game::Stellaris), Vec::<String>::new());
    }
}
