//! HOI4 names that a rule looks up in a set of definitions (`value[idea_slot]`), such as advisor
//! slots, fonts and division templates, when nothing defines them. Any name used to pass.

use std::collections::HashMap;

use cwtools_index::TypeIndex;
use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, validate};

const RULES: &str = r#"
types = {
    type[scripted_effect] = { path = "game/common/scripted_effects" }
    type[balance_of_power] = { path = "game/common/bop" }
}
values = { value[character_advisor_slot] = { theorist } }
alias[effect:is_character_slot] = value[character_advisor_slot]
alias[effect:has_template] = value[division_template_name]
alias[effect:has_cosmetic_tag] = value[cosmetic_tag]
alias[effect:has_nickname] = value[nickname]
alias[effect:any_parent] = {
    ## cardinality = 0..inf
    value[mio_trait_token]
}
alias[effect:slots] = {
    ## cardinality = 0..inf
    value[idea_slot]
    ## cardinality = 0..inf
    value[character_advisor_slot]
}
alias[effect:slot_costs] = {
    ## cardinality = 0..inf
    value[idea_slot] = int
    ## cardinality = 0..inf
    value[character_advisor_slot] = int
}
alias[effect:set_power_balance] = { left_side = value[bop_side] }
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
balance_of_power = {
    left_side = value[bop_side]
    ## cardinality = 0..inf
    side = {
        id = value_set[bop_side]
        ## cardinality = 0..1
        on_activate = { alias_name[effect] = alias_match_left[effect] }
    }
}
"#;

fn index() -> TypeIndex {
    let mut idx = TypeIndex::new();
    let sets = [
        ("character_advisor_slot", vec!["political_advisor"]),
        (
            "division_template_name",
            vec!["Armored Brigade", "[KIND] Division"],
        ),
        ("cosmetic_tag", vec!["GER_empire", "SOV_[KIND]_union"]),
        ("mio_trait_token", vec!["better_engines"]),
        ("idea_slot", vec!["trade_laws"]),
        ("bop_side", vec!["left_side", "right_side"]),
        ("nickname", vec!["Desert Fox"]),
    ];
    let sets = sets.map(|(set, names)| {
        let names = names.into_iter().map(String::from).collect();
        (set.to_string(), names)
    });
    idx.value_set_values
        .merge_file("file://definitions.txt", HashMap::from(sets));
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

/// `line message` of every finding for `body` inside a scripted effect.
fn messages(body: &str, game: Game, idx: &TypeIndex) -> Vec<String> {
    let mut found: Vec<_> = errors(body, game, idx)
        .iter()
        .map(|e| format!("{} {}", e.line - 1, e.message))
        .collect();
    found.sort();
    found
}

const MISSPELLED: &str = r#"is_character_slot = polticial_advisor
has_template = "Armored Divison"
any_parent = { better_engines better_engnes }
slots = { trade_laws political_advisr }
slot_costs = { trade_law = 1 }
has_cosmetic_tag = GER_empyre"#;

#[test]
fn a_name_that_nothing_defines_is_reported() {
    assert_eq!(
        messages(MISSPELLED, Game::Hoi4, &index()),
        [
            "1 Nothing defines the advisor slot 'polticial_advisor'",
            "2 Nothing defines the division template 'Armored Divison'",
            "3 Nothing defines the MIO trait 'better_engnes'",
            "4 Nothing defines the advisor slot 'political_advisr'",
            "5 Nothing defines the idea slot 'trade_law'",
            "6 Nothing defines the cosmetic tag 'GER_empyre'",
        ]
    );
}

#[test]
fn the_fix_names_the_closest_definition() {
    let fixes = |body: &str| {
        let found = errors(body, Game::Hoi4, &index());
        let edits = found.iter().map(|e| {
            let edit = &e.fix.as_ref()?.edits[0];
            let (start, end) = (edit.range.start, edit.range.end);
            assert_eq!(start.line, 2);
            Some((edit.replacement.clone(), start.col, end.col))
        });
        edits.collect::<Vec<_>>()
    };
    let fix = |text: &str, start, end| vec![Some((text.to_string(), start, end))];

    let quoted = fix("\"Armored Brigade\"", 15, 31);
    assert_eq!(fixes(r#"has_template = "Armored Brigde""#), quoted);
    assert_eq!(fixes("has_template = Armoured_Brigade"), quoted);
    assert_eq!(
        fixes("any_parent = { better_engnes }"),
        fix("better_engines", 15, 28)
    );
    // Either set may hold the name. The one with a similar name is the one meant.
    assert_eq!(
        fixes("slot_costs = { polticial_advisor = 1 }"),
        fix("political_advisor", 15, 32)
    );
    assert_eq!(
        fixes("slots = { polticial_advisor }"),
        fix("political_advisor", 10, 27)
    );
    // The rules may list a name as well.
    assert_eq!(
        fixes("is_character_slot = teorist"),
        fix("theorist", 20, 27)
    );

    assert_eq!(fixes("is_character_slot = army_chief"), [None]);
    assert_eq!(fixes(r#"has_template = "KIND Divison""#), [None]);
    // Cosmetic tags often differ by a letter on purpose.
    assert_eq!(fixes("has_cosmetic_tag = GER_empyre"), [None]);
}

#[test]
fn a_name_that_something_may_define_passes() {
    let body = r#"is_character_slot = Political_Advisor
is_character_slot = "political_advisor"
is_character_slot = theorist
is_character_slot = var:my_slot
is_character_slot = [SLOT]
is_character_slot = $SLOT$
@SLOT = political_advisor
is_character_slot = @SLOT
has_template = "Armored brigade"
has_cosmetic_tag = SOV_soviet_union
has_cosmetic_tag = sov__union
slots = { political_advisor trade_laws }
slots = { Political_Advisor Trade_Laws }
slot_costs = { political_advisor = 1 trade_laws = 2 }
has_nickname = nobody"#;
    assert_eq!(messages(body, Game::Hoi4, &index()), Vec::<String>::new());
    assert_eq!(
        messages("has_cosmetic_tag = SOV_union", Game::Hoi4, &index()),
        ["1 Nothing defines the cosmetic tag 'SOV_union'"],
        "too short for SOV_[KIND]_union"
    );
}

#[test]
fn a_tag_that_the_game_fills_in_is_a_country_tag() {
    let sets = [
        "[?original_tag.GetTag]",
        "[ROOT.GetTag]_REB",
        "EFS_[GetTag]",
        "[FROM.GetTag]_[ROOT.GetTag]_union",
        "[MyGetTag]_guard",
    ];
    let mut idx = index();
    let names = |names: &[&str]| names.iter().map(|name| (*name).to_string()).collect();
    let sets = HashMap::from([("cosmetic_tag".to_string(), names(&sets))]);
    idx.value_set_values.merge_file("file://tags.txt", sets);
    let known = "has_cosmetic_tag = GER
has_cosmetic_tag = ger
has_cosmetic_tag = GER_REB
has_cosmetic_tag = EFS_GER
has_cosmetic_tag = GER_FRA_union
has_cosmetic_tag = old_guard";
    let unknown = "has_cosmetic_tag = SOV_USSR
has_cosmetic_tag = GRE_REB
has_cosmetic_tag = _REB
has_cosmetic_tag = EFS_GRE";
    // Without the list of tags, any text may be one.
    let body = format!("{known}\n{unknown}");
    assert_eq!(messages(&body, Game::Hoi4, &idx), Vec::<String>::new());
    let tags = HashMap::from([("country_tags".to_string(), names(&["GER", "FRA"]))]);
    idx.complex_enum_values
        .merge_file("file://countries.txt", tags);
    assert_eq!(messages(known, Game::Hoi4, &idx), Vec::<String>::new());
    assert_eq!(
        messages(unknown, Game::Hoi4, &idx),
        [
            "1 Nothing defines the cosmetic tag 'SOV_USSR'",
            "2 Nothing defines the cosmetic tag 'GRE_REB'",
            "3 Nothing defines the cosmetic tag '_REB'",
            "4 Nothing defines the cosmetic tag 'EFS_GRE'",
        ]
    );
}

#[test]
fn nothing_is_reported_when_the_definitions_are_not_known() {
    let mut idx = index();
    idx.complete = false;
    assert_eq!(messages(MISSPELLED, Game::Hoi4, &idx), Vec::<String>::new());

    let mut idx = TypeIndex::new();
    idx.complete = true;
    assert_eq!(messages(MISSPELLED, Game::Hoi4, &idx), Vec::<String>::new());

    let other_game = messages(MISSPELLED, Game::Eu4, &index());
    assert_eq!(other_game, Vec::<String>::new());
}

#[test]
fn a_balance_of_power_reports_its_own_side_once() {
    let idx = index();
    let opts = Opts {
        path: "common/bop/a.txt",
        game: Some(Game::Hoi4),
        type_index: Some(&idx),
        ..Opts::DEFAULT
    };
    let source = r#"my_balance = {
    left_side = letf_side
    side = {
        id = left_side
        on_activate = { set_power_balance = { left_side = letf_side } }
    }
}
"#;
    let found = validate(RULES, source, &opts);
    let found: Vec<_> = found.iter().map(|e| (e.line, e.code)).collect();
    assert_eq!(found, [(5, Some("CW504")), (2, Some("CW285"))]);
}
