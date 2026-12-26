//! Effects that HOI4 takes in two forms: `set_variable = { x = 5 }`, with any name for the `x`,
//! and `set_variable = { var = x value = 5 }`.

use cwtools_index::TypeIndex;
use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, validate};

const RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[effect] = alias_match_left[effect] }
alias[effect:set_variable] = {
    value_set[variable] = variable_field
    ## cardinality = 0..1
    tooltip = scalar
}
alias[effect:set_variable] = {
    var = value_set[variable]
    value = variable_field
    ## cardinality = 0..1
    tooltip = scalar
}
alias[effect:sum_up] = {
    value_set[variable] = {
        value = value[variable]
        ## cardinality = 0..inf
        add = value[variable]
    }
}
alias[effect:sum_up] = {
    var = value_set[variable]
    value = variable_field
}
alias[effect:clear_two] = {
    value[variable] = int
    ## cardinality = 1..2
    value[variable] = yes
}
alias[effect:either] = { value_set[variable] = int }
alias[effect:either] = {
    ## cardinality = 0..1
    limit = yes
    alias_name[effect] = alias_match_left[effect]
}
"#;

/// The findings for `foo = { effect }`, where only the variable `known` is set.
fn findings(effect: &str, game: Game) -> Vec<ValidationError> {
    let mut idx = TypeIndex::new();
    idx.var_index.add_name("known");
    let opts = Opts {
        path: "game/common/foo/test.txt",
        game: Some(game),
        type_index: Some(&idx),
        ..Opts::DEFAULT
    };
    validate(RULES, &format!("foo = {{ {effect} }}"), &opts)
}

fn messages(effect: &str) -> Vec<String> {
    let found = findings(effect, Game::Hoi4).into_iter();
    found.map(|error| error.message).collect()
}

#[test]
fn a_misspelled_field_of_the_long_form_is_reported() {
    let missing = |field| format!("Field '{field}' appears 0 time(s), expected at least 1");
    let cases = [
        ("var = x valu = 5", "valu", Some("value")),
        ("vr = x value = 5", "vr", Some("var")),
        ("var = x value = 5 toltip = y", "toltip", None),
    ];
    for (block, wrong, lacks) in cases {
        let mut expected = vec![format!("Unexpected field '{wrong}'")];
        expected.extend(lacks.map(missing));
        let effect = format!("set_variable = {{ {block} }}");
        assert_eq!(messages(&effect), expected);
        assert!(findings(&effect, Game::Hoi4)[0].fix.is_some(), "{block}");
    }
}

#[test]
fn the_short_form_takes_as_many_names_as_its_rule_says() {
    let found = findings("set_variable = { x = 5 toltip = y }", Game::Hoi4);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].message, "Unexpected field 'toltip'");
    assert!(found[0].fix.is_some(), "tooltip is close");

    assert_eq!(
        messages("set_variable = { x = 5 y = 6 }"),
        ["Unexpected field 'y'"]
    );
    assert_eq!(
        messages("sum_up = { x = { value = known } y = { value = known } }"),
        ["Unexpected block 'y'"]
    );
    assert_eq!(
        messages("set_variable = { x = 5 tooltip = y tooltip = z }"),
        ["Field 'tooltip' appears 2 time(s), expected at most 1"]
    );
    assert!(messages("clear_two = { known = yes known = yes }").is_empty());
    assert_eq!(
        messages("clear_two = { known = yes known = yes known = yes }"),
        ["Unexpected field 'known'"]
    );
}

#[test]
fn both_forms_are_clean_when_they_are_right() {
    for effect in [
        "set_variable = { x = 5 }",
        "set_variable = { x = 5 tooltip = y }",
        "set_variable = { tooltip = y x = 5 }",
        "sum_up = { x = { value = known add = known } }",
        "set_variable = { var = x value = 5 }",
        "set_variable = { VAR = x value = 5 tooltip = y }",
        // Each block counts for itself.
        "set_variable = { x = 5 } set_variable = { y = 5 }",
        // A block that takes effects is neither form.
        "either = { set_variable = { x = 5 } }",
        "either = { limit = yes set_variable = { x = 5 } }",
        "either = { x = 5 }",
    ] {
        assert!(
            messages(effect).is_empty(),
            "{effect}: {:?}",
            messages(effect)
        );
    }
}

#[test]
fn unset_variables_in_the_short_form_are_all_named() {
    let effect = "sum_up = { x = { value = a add = b add = c add = d } }";
    let expected = ["a", "b", "c", "d"].map(|name| format!("The variable {name} has not been set"));
    assert_eq!(messages(effect), expected);
}

#[test]
fn other_games_keep_the_form_with_the_fewest_mistakes() {
    for effect in [
        "set_variable = { var = known valu = 5 }",
        "set_variable = { x = 5 y = 6 }",
    ] {
        let found = findings(effect, Game::Stellaris);
        assert!(found.is_empty(), "{effect}: {found:?}");
    }
}
