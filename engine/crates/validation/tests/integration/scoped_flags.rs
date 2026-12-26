//! HOI4 flags with an `@`. `my_flag@ROOT` stands for `my_flagGER` or another tag or ID, but
//! `my_flag@GER` is a flag of its own.

use std::collections::HashMap;

use cwtools_index::{TypeIndex, collect_variables_and_value_sets};
use cwtools_parser::fix::apply_edits;
use cwtools_parser::parser::parse_string;
use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, ruleset, validate_with};

const RULES: &str = r#"
types = { type[scripted_effect] = { path = "game/common/scripted_effects" } }
enums = {
    complex_enum[country_tags] = {
        path = "game/common/country_tags"
        name = { enum_name = scalar }
    }
}
alias[effect:set_country_flag] = value_set[country_flag]
alias[effect:clr_country_flag] = value[country_flag]
alias[effect:add_to_array] = { value_set[array] = scalar }
alias[effect:clear_array] = value[array]
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
"#;

fn reads(flag: &str) -> String {
    format!("e = {{ clr_country_flag = {flag} }}")
}

/// The findings for a script that reads the flag `read`, where another script sets only `set`.
fn errors(set: &str, read: &str) -> Vec<ValidationError> {
    errors_of(&format!("e = {{ set_country_flag = {set} }}"), &reads(read))
}

/// The findings for the script `reader`, where only `setter` sets anything.
fn errors_of(setter: &str, reader: &str) -> Vec<ValidationError> {
    let (table, mut rules) = ruleset(RULES);
    rules.reindex();
    let setter = parse_string(setter, &table);
    let flags = collect_variables_and_value_sets(&setter, &rules, &table, None).value_sets;
    let tags = HashMap::from([("country_tags".to_string(), vec!["GER".to_string()])]);
    let mut index = TypeIndex::new();
    index.value_set_values.merge_file("file://a.txt", flags);
    index
        .complex_enum_values
        .merge_file("file://tags.txt", tags);
    index.complete = true;
    let opts = Opts {
        path: "common/scripted_effects/b.txt",
        game: Some(Game::Hoi4),
        type_index: Some(&index),
        ..Opts::DEFAULT
    };
    validate_with(&table, &rules, reader, &opts)
}

/// An array does not keep the `@` of its name, so a number behind it makes another array.
#[test]
fn an_array_with_a_number_is_another_one() {
    let errors = |set: &str, read: &str| {
        errors_of(
            &format!("e = {{ add_to_array = {{ {set} = THIS }} }}"),
            &format!("e = {{ clear_array = {read} }}"),
        )
    };
    for (set, read) in [
        ("members", "members"),
        ("members@ROOT", "membersGER"),
        ("members_@ROOT", "members_GER"),
        ("members_@THIS", "members_12"),
        ("members_GER", "members_@ROOT"),
    ] {
        let found = errors(set, read);
        assert!(found.is_empty(), "{set} fills {read}: {found:?}");
    }
    for (set, read) in [("members", "members2"), ("members2", "members")] {
        let found = errors(set, read);
        let [error] = found.as_slice() else {
            panic!("{set} does not fill {read}: {found:?}");
        };
        assert_eq!(error.code, Some("CW298"));
    }
}

#[test]
fn a_flag_with_a_scope_may_have_any_tag_or_id() {
    for (set, read) in [
        ("my_flag@ROOT", "my_flag@FROM"),
        ("my_flag@ROOT", "my_flag@event_target:my_target"),
        ("my_flag@ROOT", "my_flagGER"),
        ("my_flag_@root", "My_Flag_ger"),
        ("my_flag_@THIS", "my_flag_12"),
        ("my_flagGER", "my_flag@PREV"),
        ("my_flag_12", "my_flag_@PREV"),
        ("my_flag_[TYPE]", "my_flag_@ROOT"),
    ] {
        let found = errors(set, read);
        assert!(found.is_empty(), "{set} sets {read}: {found:?}");
    }
}

#[test]
fn a_flag_that_only_looks_alike_is_never_set() {
    for (set, read) in [
        ("my_flag", "my_flag@ROOT"),
        ("my_flag@ROOT", "my_flag"),
        ("my_flag@ROOT", "my_flag_GER"),
        ("my_flag_@ROOT", "my_flag_GRE"),
        ("my_flag_@ROOT", "my_flag_done"),
        ("my_flag_done", "my_flag_@ROOT"),
        ("my_flagROOT", "my_flag@ROOT"),
        ("my_flag_@ROOT", "other_flag_@GER"),
    ] {
        let found = errors(set, read);
        let [error] = found.as_slice() else {
            panic!("{set} does not set {read}: {found:?}");
        };
        assert_eq!(error.code, Some("CW296"));
        assert_eq!(error.message, format!("Flag {read} is never set"));
        assert!(error.fix.is_none(), "{read}: {:?}", error.fix);
    }
}

#[test]
fn the_game_keeps_a_tag_and_a_scope_in_the_middle_as_written() {
    for flag in ["my_flag@GER", "my_flag_@ROOT_done"] {
        let found = errors(flag, flag);
        assert!(found.is_empty(), "{flag}: {found:?}");
    }
    for (set, read) in [
        ("my_flag@GER", "my_flagGER"),
        ("my_flag@GER", "my_flag@ROOT"),
        ("my_flag@D01", "my_flag@ROOT"),
        ("my_flag_@ROOT_done", "my_flag_GER_done"),
        ("my_flag_@ROOT_done", "my_flag_@ROOT"),
        ("my_flag_@this_done", "my_flag_@ROOT"),
        ("my_flag_@FROM_done", "my_flag_@ROOT"),
        ("my_flag_@PREV_done", "my_flag_@ROOT"),
    ] {
        assert_eq!(errors(set, read).len(), 1, "{set} does not set {read}");
    }
}

#[test]
fn a_tag_after_the_at_gets_the_name_that_a_scope_would_give() {
    for (set, read, fixed) in [
        ("my_flag_@ROOT", "my_flag_@GER", "my_flag_GER"),
        ("my_flagGER", "\"my_flag@GER\"", "\"my_flagGER\""),
    ] {
        let found = errors(set, read);
        let [error] = found.as_slice() else {
            panic!("{set} does not set {read}: {found:?}");
        };
        let name = fixed.trim_matches('"');
        let hint = format!("The game does not replace a tag after the @: write {name}");
        assert!(error.message.ends_with(&hint), "{}", error.message);
        let fix = error.fix.as_ref().expect("a name that something sets");
        assert_eq!(apply_edits(&reads(read), &fix.edits), reads(fixed));
        assert!(errors(set, fixed).is_empty());
    }
}
