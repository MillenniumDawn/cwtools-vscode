//! CW101: a HOI4 `@name` constant that its file does not define.

use cwtools_game::constants::Game;
use cwtools_parser::fix::apply_edits;

use super::common::{Opts, codes, pos_of, validate};

const HOI4: Opts<'static> = Opts {
    game: Some(Game::Hoi4),
    ..Opts::DEFAULT
};

#[test]
fn a_constant_without_a_definition_is_reported_where_it_is_used() {
    for script in [
        "@focus_cost = 5\nfoo = { cost = @focus_cst }",
        "@focus_cost = 5\nfoo = { sizes = { 1 @focus_cst } }",
        "@focus_cost = 5\n@twice = @focus_cst",
        "foo = { @focus_cost = 5 bar = { cost > @focus_cst } }",
    ] {
        let errors = validate("", script, &HOI4);
        let [error] = errors.as_slice() else {
            panic!("{script}: {errors:?}");
        };
        assert_eq!(error.code, Some("CW101"), "{script}");
        assert_eq!((error.line, error.col), pos_of(script, "@focus_cst"));
        let fix = error.fix.as_ref().expect("a constant with a close name");
        assert_eq!(
            apply_edits(script, &fix.edits),
            script.replace("@focus_cst", "@focus_cost")
        );
    }
}

#[test]
fn a_constant_may_be_defined_anywhere_in_the_file() {
    for script in [
        "@x = 5\nfoo = { cost = @x }",
        "foo = { cost = @x }\n@x = 5",
        "foo = { bar = { @x = 5 } cost = @x }",
        "@X = 5\nfoo = { cost = @x }",
    ] {
        assert_eq!(codes("", script, &HOI4), [""; 0], "{script}");
    }
}

#[test]
fn text_that_may_not_be_a_constant_is_left_alone() {
    for script in [
        // The flag of a country.
        r#"foo = { text = "@GER" }"#,
        "foo = { has_country_flag = friend@ROOT }",
        "foo = { cost = @$COST$ }",
        "foo = { cost = @[?points] }",
    ] {
        assert_eq!(codes("", script, &HOI4), [""; 0], "{script}");
    }
    // The definition is lost in the text that the open quote starts.
    let broken = "bar = \" @x = 5\nfoo = { cost = @x }";
    assert!(!codes("", broken, &HOI4).contains(&"CW101".to_string()));
    // Stellaris reads constants from common/scripted_variables too.
    let other_game = Opts {
        game: Some(Game::Stellaris),
        ..HOI4
    };
    assert_eq!(codes("", "foo = { cost = @x }", &other_game), [""; 0]);
}
