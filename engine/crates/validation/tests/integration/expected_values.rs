//! What a message says that a field or a list takes, and the blocks that a field takes.

use std::collections::HashMap;
use std::sync::Arc;

use cwtools_index::{ProvinceTable, TypeIndex};
use cwtools_parser::fix::apply_edits;
use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, validate};

const ENUMS: &str = "
types = { type[thing] = { path = \"game/common/things\" } }
enums = {
    enum[mode] = { historic }
    enum[continent] = { europe asia africa }
    enum[digit] = { 0 1 2 3 4 5 6 7 8 9 }
    enum[letter] = { a b c d e f g h i j k }
    complex_enum[category] = {
        path = \"game/common/categories\"
        name = { enum_name = scalar }
    }
    complex_enum[project] = {
        path = \"game/common/categories\"
        name = { enum_name = scalar }
    }
    complex_enum[provinces] = {
        path = \"game/common/categories\"
        name = { enum_name = scalar }
    }
}
";

/// The findings for `thing = { <script> }` where a thing takes any number of `rule`.
fn errors(rule: &str, script: &str) -> Vec<ValidationError> {
    errors_in(rule, script, true)
}

fn errors_in(rule: &str, script: &str, base_game: bool) -> Vec<ValidationError> {
    let rules = format!("{ENUMS}\nthing = {{ {rule} }}\n");
    let mut index = TypeIndex::new();
    let categories = ["ship_engine", "ship_armor", "plane_engine"].map(String::from);
    let enums = HashMap::from([
        ("category".to_string(), categories.to_vec()),
        (
            "project".to_string(),
            (1..=12).map(|n| format!("project_{n:02}")).collect(),
        ),
        ("provinces".to_string(), vec!["111".to_string()]),
    ]);
    index
        .complex_enum_values
        .merge_file("file://categories.txt", enums);
    index.provinces = ProvinceTable::parse("111;0;0;0;land").map(Arc::new);
    index.complete = base_game;
    let opts = Opts {
        path: "common/things/a.txt",
        game: Some(Game::Hoi4),
        type_index: Some(&index),
        ..Opts::DEFAULT
    };
    validate(&rules, &format!("thing = {{ {script} }}"), &opts)
}

fn message(rule: &str, script: &str) -> String {
    let found = errors(rule, script);
    let [error] = found.as_slice() else {
        panic!("{rule} with {script}: {found:?}");
    };
    error.message.clone()
}

#[test]
fn an_unexpected_value_names_what_the_field_takes() {
    for (rule, value, expected) in [
        ("bool", "maybe", "yes or no"),
        ("int", "abc", "a whole number"),
        ("int", "1.5", "a whole number"),
        ("int", "{ a }", "a whole number"),
        ("int", "3000000000", "a whole number of at most 2147483647"),
        (
            "int",
            "\"-3000000000\"",
            "a whole number of at least -2147483648",
        ),
        ("int[1..5]", "6", "a whole number between 1 and 5"),
        ("int[1..5]", "abc", "a whole number between 1 and 5"),
        ("int[1..inf]", "0", "a whole number of at least 1"),
        ("int[-inf..5]", "6", "a whole number of at most 5"),
        ("float", "abc", "a number"),
        (
            "float",
            "2000000000000",
            "a number of at most 1000000000000",
        ),
        ("float[0..0.5]", "0.6", "a number between 0 and 0.5"),
        ("float[0..inf]", "-1", "a number of at least 0"),
        (
            "variable_field",
            "2000000000000",
            "a number of at most 1000000000000",
        ),
        ("variable_field", "{ a }", "a number or a variable"),
        ("variable_field[0..1]", "2", "a number between 0 and 1"),
        ("value_field", "{ a }", "a number or a variable"),
        ("int_value_field", "{ a }", "a whole number or a variable"),
        ("percentage_field", "abc", "a percentage"),
        ("date_field", "2000", "a date such as 2000.1.1"),
        ("datetime_field", "2000", "a date such as 2000.1.1.12"),
        ("enum[mode]", "fantasy", "'historic'"),
        ("enum[continent]", "atlantis", "one of europe, asia, africa"),
        ("enum[digit]", "z", "one of 0, 1, 2, 3, 4, 5, 6, 7, 8, 9"),
        (
            "enum[letter]",
            "z",
            "one of the 11 names in 'letter', such as a, b, c",
        ),
        (
            "enum[category]",
            "tank_turret",
            "one of plane_engine, ship_armor, ship_engine",
        ),
        (
            "enum[project]",
            "tank_turret",
            "one of the 12 names in 'project', such as project_01, project_02, project_03",
        ),
        (
            "enum[provinces]",
            "{ a }",
            "the ID of a province on the map",
        ),
        ("enum[unknown]", "{ a }", "a name from 'unknown'"),
        ("fixed", "other", "'fixed'"),
        ("fixed", "{ fixed }", "'fixed'"),
        ("scalar", "{ a }", "a single value"),
        ("<thing>", "{ a }", "an instance of type 'thing'"),
        (
            "<thing.small>",
            "{ a }",
            "an instance of type 'thing.small'",
        ),
        ("GFX_<thing>", "{ a }", "a name such as 'GFX_<thing>'"),
        ("value[name]", "{ a }", "a name"),
        ("value_set[name]", "{ a }", "a name"),
        ("localisation", "{ a }", "a localisation key"),
        ("scope_field", "{ a }", "a scope"),
        ("scope[country]", "{ a }", "a scope of type country"),
        ("filepath", "{ a }", "a file path"),
        (
            "icon[gfx/things]",
            "{ a }",
            "the name of an image in gfx/things",
        ),
        (
            "alias_keys_field[modifier]",
            "{ a }",
            "a name from 'modifier'",
        ),
    ] {
        let actual = if value.starts_with('{') {
            "{...}"
        } else {
            value
        };
        assert_eq!(
            message(&format!("key = {rule}"), &format!("key = {value}")),
            format!("Field 'key' has value '{actual}', expected {expected}"),
            "{rule}"
        );
    }
}

#[test]
fn a_bare_value_or_block_names_what_the_list_takes() {
    for (rule, script, expected) in [
        (
            "enum[continent]",
            "atlantis",
            "Unexpected bare value 'atlantis', expected one of europe, asia, africa",
        ),
        (
            "enum[mode]\n## cardinality = 0..1\nint",
            "abc",
            "Unexpected bare value 'abc', expected 'historic' or a whole number",
        ),
        ("key = int", "abc", "Unexpected bare value 'abc'"),
        ("int", "{ a }", "Unexpected bare block"),
        (
            "scalar",
            "a b",
            "Bare value appears 2 time(s), expected at most 1",
        ),
        (
            "enum[continent]",
            "asia europe",
            "Bare value (one of europe, asia, africa) appears 2 time(s), expected at most 1",
        ),
    ] {
        assert_eq!(
            message(&format!("## cardinality = 0..1\n{rule}"), script),
            expected,
            "{rule}"
        );
    }
    assert_eq!(
        message("## cardinality = 2..2\nfloat", "1.5"),
        "Bare value (a number) appears 1 time(s), expected at least 2"
    );
}

#[test]
fn a_similar_name_is_suggested_whether_the_rules_or_the_mod_list_it() {
    for (rule, script, fixed) in [
        ("key = enum[continent]", "key = eurpe", "key = \"europe\""),
        (
            "key = enum[category]",
            "key = ship_armour",
            "key = \"ship_armor\"",
        ),
        ("enum[continent]", "eurpe", "europe"),
        ("enum[category]", "\"ship_armour\"", "\"ship_armor\""),
        (
            "enum[mode]\n## cardinality = 0..1\nenum[continent]",
            "historc",
            "historic",
        ),
    ] {
        let found = errors(&format!("## cardinality = 0..1\n{rule}"), script);
        let [error] = found.as_slice() else {
            panic!("{rule} with {script}: {found:?}");
        };
        let fix = error.fix.as_ref().expect("a similar name");
        assert_eq!(
            apply_edits(&format!("thing = {{ {script} }}"), &fix.edits),
            format!("thing = {{ {fixed} }}")
        );
    }
    for (rule, script) in [
        ("enum[continent]", "atlantis"),
        ("int", "abc"),
        ("key = enum[provinces]", "key = 112"),
    ] {
        let found = errors(&format!("## cardinality = 0..1\n{rule}"), script);
        assert!(
            matches!(found.as_slice(), [error] if error.fix.is_none()),
            "{rule} with {script}: {found:?}"
        );
    }
}

fn codes_and_messages(rule: &str, script: &str, game: Game) -> Vec<String> {
    let mut index = TypeIndex::new();
    index.var_index.add_name("num_units");
    index.complete = true;
    let rules = format!(
        "types = {{ type[thing] = {{ path = \"game/common/things\" }} }}
        thing = {{ {rule} }}
        alias[mathexpr:add] = {{
            value = variable_field
            ## cardinality = 0..inf
            alias_name[mathexpr] = alias_match_left[mathexpr]
        }}
        alias[mathexpr:add] = variable_field
        alias[mathexpr:round] = bool"
    );
    let opts = Opts {
        path: "common/things/a.txt",
        game: Some(game),
        type_index: Some(&index),
        ..Opts::DEFAULT
    };
    validate(&rules, &format!("thing = {{ {script} }}"), &opts)
        .iter()
        .map(|error| format!("{} {}", error.code.unwrap_or("-"), error.message))
        .collect()
}

#[test]
fn a_formula_stands_for_a_number_and_its_mistakes_are_reported() {
    let formula = |script: &str| codes_and_messages("key = variable_field", script, Game::Hoi4);
    for script in [
        "key = { value = num_units }",
        "key = { value = 1 add = num_units round = yes }",
        "key = { value = { value = 1 add = 2 } add = { value = 3 } }",
        "key = { value = global.num_units add = THIS.num_units }",
        // A scope is a number too: the ID of its country or state.
        "key = { value = GER add = ROOT }",
    ] {
        assert_eq!(formula(script), Vec::<String>::new(), "{script}");
    }
    for (script, expected) in [
        ("key = { value = 1 ad = 2 }", "CW263 Unexpected field 'ad'"),
        (
            "key = { value = 1 value = 2 }",
            "CW242 Field 'value' appears 2 time(s), expected at most 1",
        ),
        (
            "key = { value = num_unit }",
            "CW246 The variable num_unit has not been set",
        ),
        (
            "key = { value = 1 add = num_unit }",
            "CW246 The variable num_unit has not been set",
        ),
        (
            "key = { value = 1 add = { value = num_unit } }",
            "CW246 The variable num_unit has not been set",
        ),
        (
            "key = { value = 1 round = 2 }",
            "CW240 Field 'round' has value '2', expected yes or no",
        ),
        (
            "key = { valeu = 1 add = 2 }",
            "CW240 Field 'key' has value '{...}', expected a number or a variable",
        ),
    ] {
        assert_eq!(formula(script), [expected], "{script}");
    }
}

/// Both rules for `min` read a formula, so each level doubles the work unless it is remembered.
#[test]
fn a_deep_formula_is_checked_once_per_level() {
    let rule = "key = variable_field
        }
        alias[mathexpr:clamp] = {
            min = variable_field
            min = {
                value = variable_field
                ## cardinality = 0..inf
                alias_name[mathexpr] = alias_match_left[mathexpr]
            }";
    let depth = 40;
    let nested = |innermost: &str| {
        let open = "{ value = 1 clamp = { min = ".repeat(depth);
        let close = " } }".repeat(depth);
        codes_and_messages(rule, &format!("key = {open}{innermost}{close}"), Game::Hoi4)
    };
    assert_eq!(nested("2"), Vec::<String>::new());
    assert_eq!(
        nested("num_unit"),
        ["CW246 The variable num_unit has not been set"]
    );
}

#[test]
fn another_field_does_not_hide_the_mistakes_in_a_formula() {
    let two = [
        "CW263 Unexpected field 'ad'",
        "CW263 Unexpected field 'rond'",
    ];
    for others in [
        "key = scalar",
        "key = <thing>",
        "key = <thing>\nkey = scalar",
    ] {
        for rule in [
            format!("key = variable_field\n{others}"),
            format!("{others}\nkey = variable_field"),
        ] {
            assert_eq!(
                codes_and_messages(&rule, "key = { value = 1 ad = 2 rond = yes }", Game::Hoi4),
                two,
                "{rule}"
            );
        }
    }
}

#[test]
fn a_key_that_may_be_a_name_of_the_base_game_can_have_a_block() {
    let rule = "enum[category] = variable_field";
    // Such as a terrain, which only the base game defines.
    assert_eq!(errors_in(rule, "urban = { attack = 0.1 }", false).len(), 0);
    for (key, base_game) in [
        ("ship_engine", false),
        ("ship_engine", true),
        ("urban", true),
    ] {
        let found = errors_in(rule, &format!("{key} = {{ attack = 0.1 }}"), base_game);
        assert_eq!(found.len(), 1, "{key}: {found:?}");
    }
}

#[test]
fn a_block_for_any_key_does_not_speak_for_a_named_one() {
    assert_eq!(
        codes_and_messages(
            "enum[mode] = <thing>\nscalar = { a = int }",
            "historic = { b = 1 }",
            Game::Hoi4
        ),
        ["CW240 Field 'historic' has value '{...}', expected an instance of type 'thing'"]
    );
}

#[test]
fn a_text_with_parameters_stands_for_a_text() {
    let bound = "key = { localization_key = some_text NAME = other_text }";
    assert_eq!(
        codes_and_messages("key = localisation", bound, Game::Hoi4),
        Vec::<String>::new()
    );
}

#[test]
fn a_plain_value_is_compared_with_the_plain_form_of_an_effect() {
    let plain = "alias[effect:pick] = int[1..5]";
    let block = "alias[effect:pick] = { key = int }";
    for (first, second) in [(plain, block), (block, plain)] {
        let rule = format!(
            "alias_name[effect] = alias_match_left[effect] }}\n{first}\n{second}\nother = {{"
        );
        for game in [Game::Hoi4, Game::Stellaris] {
            assert_eq!(
                codes_and_messages(&rule, "pick = 6", game),
                ["CW240 Field 'pick' has value '6', expected a whole number between 1 and 5"],
                "{first}"
            );
        }
    }
}

#[test]
fn a_plain_value_in_place_of_a_block_is_reported() {
    for game in [Game::Hoi4, Game::Stellaris] {
        assert_eq!(
            codes_and_messages("key = { a = int }", "key = 5", game),
            ["CW267 Expected a block, got 5"]
        );
    }
}

#[test]
fn a_block_in_another_game_is_left_alone() {
    for rule in [
        "scalar",
        "fixed",
        "<thing>",
        "value[name]",
        "localisation",
        "filepath",
        "variable_field",
    ] {
        assert_eq!(
            codes_and_messages(&format!("key = {rule}"), "key = { a }", Game::Stellaris),
            Vec::<String>::new(),
            "{rule}"
        );
    }
}
