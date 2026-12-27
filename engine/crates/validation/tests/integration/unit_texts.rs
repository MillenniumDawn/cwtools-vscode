//! The division of HOI4's `create_unit`, which is script inside a text.

use std::collections::HashMap;

use cwtools_index::TypeIndex;
use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, validate};

const RULES: &str = r#"
types = { type[scripted_effect] = { path = "game/common/scripted_effects" } }
single_alias[create_unit_division] = {
    ## cardinality = 0..1
    name = "scalar"
    division_template = "value[division_template_name]"
    ## cardinality = 0..1
    start_experience_factor = float[0..1]
}
alias[effect:create_unit] = {
    division = scalar
    ## cardinality = 0..1
    owner = scalar
}
alias[effect:division] = scalar
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
"#;

fn errors(rules: &str, script: &str) -> Vec<ValidationError> {
    let mut idx = TypeIndex::new();
    let names = ["Armored Brigade", "Marines"].map(String::from);
    let templates = HashMap::from([("division_template_name".to_string(), names.into())]);
    idx.value_set_values
        .merge_file("file://templates.txt", templates);
    idx.complete = true;
    let opts = Opts {
        path: "common/scripted_effects/a.txt",
        game: Some(Game::Hoi4),
        type_index: Some(&idx),
        ..Opts::DEFAULT
    };
    validate(rules, script, &opts)
}

fn in_create_unit(text: &str) -> String {
    format!("e = {{ create_unit = {{ division = \"{text}\" }} }}\n")
}

/// The code of each finding, and the part of the script it is on.
fn findings(script: &str) -> Vec<(&str, String)> {
    let found = errors(RULES, script);
    let describe = |error: &ValidationError| {
        let (end_line, end) = error.end.unwrap_or((error.line, error.col));
        assert_eq!(error.line, end_line);
        let line = script.lines().nth(error.line as usize - 1).unwrap();
        let (start, len) = (error.col.into(), end - error.col);
        let part = line.chars().skip(start).take(len.into()).collect();
        (error.code.unwrap(), part)
    };
    found.iter().map(describe).collect()
}

#[test]
fn a_mistake_in_the_text_is_reported_where_it_is() {
    for (text, code, part) in [
        (
            r#"name = \"1st\" division_template = \"Armored Brigad\""#,
            "CW504",
            r#"division_template = \"Armored Brigad\""#,
        ),
        (
            r#"division_template = \"Marines\" start_experience_factor = 1.5"#,
            "CW240",
            "1.5",
        ),
        (
            r#"division_template = \"Marines\" start_experience = 0.5"#,
            "CW263",
            "start_experience = 0.5",
        ),
        (r#"name = \"1st\""#, "CW242", ""),
        ("division_template = Marines", "CW272", "Marines"),
    ] {
        let expected = [(code, part.to_string())];
        assert_eq!(findings(&in_create_unit(text)), expected, "{text}");
    }
}

#[test]
fn a_text_that_does_not_parse_is_reported_once() {
    let text = r#"division_template = \"Marine"#;
    let found = errors(RULES, &format!("\n\n{}", in_create_unit(text)));
    let found: Vec<_> = found
        .iter()
        .map(|e| (e.line, e.col, e.message.as_str()))
        .collect();
    let message = "unclosed quoted string starting at line 3";
    assert_eq!(found, [(3, 54, message)]);
}

#[test]
fn a_text_may_have_several_lines() {
    let script = in_create_unit("name =\n  \\\"1st\\\" division_templat = 1");
    let found = findings(&script);
    let expected = ("CW263", "division_templat = 1".to_string());
    assert!(found.contains(&expected), "{found:?}");
}

#[test]
fn a_right_text_passes() {
    for text in [
        r#"name = \"1st\" division_template = \"marines\" start_experience_factor = 0.5"#,
        r#"division_template = \"[TEMPLATE]\""#,
        // The parameters of a `meta_effect` can bring their own quotes.
        "name = [NAME] division_template = [TEMPLATE] start_experience_factor = 0.5",
    ] {
        assert_eq!(findings(&in_create_unit(text)), [], "{text}");
    }
    // Other fields with a text, and rules that do not describe the text.
    let other = r#"e = { division = "name = 1" create_unit = { division = x owner = "GER" } }"#;
    assert_eq!(findings(other), []);
    let old = RULES.replace("single_alias[create_unit_division]", "single_alias[other]");
    assert_eq!(errors(&old, &in_create_unit("name = 1")), []);
}

#[test]
fn a_text_with_a_backslash_gets_no_fix() {
    let text = r#"name = \"1st \\ 2nd\" division_template = \"Armored Brigad\""#;
    let found = errors(RULES, &in_create_unit(text));
    assert!(
        matches!(found.as_slice(), [error] if error.code == Some("CW504") && error.fix.is_none()),
        "{found:?}"
    );
}

#[test]
fn the_fix_fits_into_the_text() {
    let script = in_create_unit(r#"name = \"1st\" division_template = \"Armored Brigad\""#);
    let found = errors(RULES, &script);
    let edit = &found[0].fix.as_ref().unwrap().edits[0];
    let mut fixed: Vec<char> = script.chars().collect();
    fixed.splice(
        usize::from(edit.range.start.col)..usize::from(edit.range.end.col),
        edit.replacement.chars(),
    );
    assert_eq!(
        fixed.into_iter().collect::<String>(),
        in_create_unit(r#"name = \"1st\" division_template = \"Armored Brigade\""#)
    );
}
