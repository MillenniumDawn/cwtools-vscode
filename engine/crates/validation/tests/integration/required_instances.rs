//! `## required_instances = { type = prefix$suffix }`: the value is fine on its own, but the
//! game builds a name from it, and that name has to be defined.

use cwtools_index::{SourceLocation, TypeIndex, TypeInstance};
use cwtools_validation::{ErrorSeverity, ValidationError};

use super::common::{Opts, validate};
use super::localisation_field::loc_index;

const RULES: &str = r#"
types = {
    type[sprite] = { path = "game/interface" }
    type[unit] = {
        path = "game/common/units"
        subtype[ship] = { icon = ship }
    }
}
unit = {
    icon = scalar
    sprite = scalar
    subtype[ship] = {
        ## required_instances = { sprite = GFX_$_white sprite = GFX_$_black }
        sprite = scalar
        ## severity = warning
        ## required_instances = { sprite = GFX_$ }
        flag = scalar
    }
    alias_name[effect] = alias_match_left[effect]
}
## required_instances = { sprite = GFX_$ }
alias[effect:show] = scalar
"#;

fn index(sprites: &[&str]) -> TypeIndex {
    let mut index = TypeIndex::new();
    let instances = sprites
        .iter()
        .map(|name| TypeInstance {
            name: name.to_string(),
            location: SourceLocation {
                line: 1,
                col: 0,
                end: (1, 0),
            },
            primary_loc_key: None,
            required_loc_keys: Vec::new(),
        })
        .collect();
    index.merge(
        "game/interface/a.gfx",
        [("sprite".to_string(), instances)].into_iter().collect(),
    );
    index.complete = true;
    index
}

fn run(script: &str, index: &TypeIndex) -> Vec<ValidationError> {
    validate(
        RULES,
        script,
        &Opts {
            path: "game/common/units/a.txt",
            type_index: Some(index),
            ..Opts::DEFAULT
        },
    )
}

#[test]
fn each_missing_name_is_reported_even_beside_a_plain_rule_for_the_key() {
    let index = index(&[
        "GFX_destroyer_white",
        "GFX_destroyer_black",
        "GFX_stealth_white",
    ]);
    let errors = run("a = { icon = ship sprite = stealth }", &index);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].code, Some("CW500"));
    assert_eq!(errors[0].severity, ErrorSeverity::Error);
    assert!(
        errors[0].message.contains("'GFX_stealth_black'"),
        "{errors:?}"
    );

    assert_eq!(run("a = { icon = ship sprite = other }", &index).len(), 2);
    assert!(run("a = { icon = ship sprite = destroyer }", &index).is_empty());
    assert!(run("a = { icon = ship sprite = \"Destroyer\" }", &index).is_empty());
}

#[test]
fn only_the_subtype_with_the_option_needs_the_names() {
    let index = index(&["GFX_other"]);
    assert!(run("a = { icon = tank sprite = stealth }", &index).is_empty());
}

#[test]
fn severity_and_alias_rules_apply() {
    let index = index(&["GFX_known"]);
    let errors = run("a = { icon = ship sprite = $S$ flag = lost }", &index);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].severity, ErrorSeverity::Warning);

    let errors = run(
        "a = { icon = tank sprite = x show = lost show = known }",
        &index,
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].message.contains("'GFX_lost'"), "{errors:?}");
}

const KEY_RULES: &str = r#"
types = {
    type[sprite] = { path = "game/interface" }
    type[tech] = {
        path = "game/common/units"
        skip_root_key = techs
        subtype[equipment] = { show_equipment = yes }
        ## only_if_not = { equipment }
        ## severity = warning
        ## required_instances = { sprite = GFX_$_medium }
        subtype[shown] = { folder = scalar }
    }
}
tech = {
    ## cardinality = 0..1
    folder = scalar
    ## cardinality = 0..1
    show_equipment = bool
}
"#;

#[test]
fn a_subtype_needs_names_built_from_the_definition_key() {
    let index = index(&["GFX_known_medium"]);
    let run = |script: &str| {
        let opts = Opts {
            path: "game/common/units/a.txt",
            type_index: Some(&index),
            ..Opts::DEFAULT
        };
        validate(KEY_RULES, script, &opts)
    };
    let errors = run("techs = {\n\tknown = { folder = a }\n\tlost = { folder = a }\n}");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].code, Some("CW500"));
    assert_eq!(errors[0].severity, ErrorSeverity::Warning);
    assert_eq!(errors[0].line, 3);
    assert!(
        errors[0].message.contains("'GFX_lost_medium'"),
        "{errors:?}"
    );

    // Never drawn in the tree, or drawn with the equipment's own icon.
    assert!(run("techs = { lost = { show_equipment = no } }").is_empty());
    assert!(run("techs = { lost = { folder = a show_equipment = yes } }").is_empty());
}

const ANY_RULES: &str = r#"
types = {
    type[sprite] = { path = "game/interface" }
    type[model] = { path = "game/gfx" }
    type[module] = {
        path = "game/common/units"
        ## severity = warning
        ## required_any_instance = { sprite = GFX_EMI_$ sprite = GFX_SMI_$ }
        subtype[icon] = { }
    }
}
module = {
    ## cardinality = 0..1
    ## required_instances = { sprite = GFX_$ }
    ## required_any_instance = { sprite = GFX_$_big model = $_big }
    icon = scalar
}
"#;

#[test]
fn one_of_several_names_is_enough() {
    let index = index(&["GFX_EMI_gun", "GFX_SMI_hull", "GFX_a", "GFX_a_big", "GFX_b"]);
    let run = |script: &str| -> Vec<String> {
        let opts = Opts {
            path: "game/common/units/a.txt",
            type_index: Some(&index),
            ..Opts::DEFAULT
        };
        validate(ANY_RULES, script, &opts)
            .into_iter()
            .map(|e| format!("{:?} {}", e.severity, e.message))
            .collect()
    };
    assert_eq!(run("gun = { } hull = { icon = a }"), Vec::<String>::new());
    assert_eq!(
        run("wing = { }"),
        [
            "Warning The module 'wing' needs sprite 'GFX_EMI_wing' or sprite 'GFX_SMI_wing', and none is defined"
        ]
    );
    // No model is known, so one of that name may exist.
    assert_eq!(run("gun = { icon = b }"), Vec::<String>::new());
    assert_eq!(
        run("gun = { icon = c }"),
        [
            "Error Field 'icon' with value 'c' needs 'GFX_c', which is not a known instance of type 'sprite'"
        ]
    );
}

const LIST_RULES: &str = r#"
types = {
    type[sprite] = { path = "game/interface" }
    type[focus] = { path = "game/common/units" }
}
focus = {
    ## cardinality = 0..1
    icon = scalar
    ## cardinality = 0..1
    filters = {
        ## cardinality = 0..inf
        ## severity = warning
        ## required_any_instance = { sprite = GFX_$ localisation = $ }
        value_set[filter]
    }
    ## cardinality = 0..1
    texts = {
        ## cardinality = 0..inf
        ## required_instances = { localisation = $_desc }
        scalar
    }
}
"#;

/// The errors for `script`, with a sprite `GFX_drawn` and the localisation keys `Named` and
/// `a_desc`.
fn run_lists(script: &str, opts: &Opts) -> Vec<String> {
    let index = index(&["GFX_drawn"]);
    let opts = Opts {
        path: "game/common/units/a.txt",
        type_index: Some(&index),
        ..*opts
    };
    let errors = validate(LIST_RULES, script, &opts).into_iter();
    errors
        .map(|e| format!("{}:{} {:?} {}", e.line, e.col, e.severity, e.message))
        .collect()
}

#[test]
fn the_names_in_a_list_can_need_an_instance_or_a_localisation_key() {
    let loc = loc_index(&[(
        "a_l_english.yml",
        "l_english:\n Named: \"Text\"\n a_desc: \"Text\"\n",
    )]);
    let opts = Opts {
        loc_index: Some(&loc),
        ..Opts::DEFAULT
    };
    let script = "a = { icon = lost filters = { drawn NAMED\n lost \"Drawn\" $X$ } }";
    assert_eq!(
        run_lists(script, &opts),
        ["2:1 Warning 'lost' needs sprite 'GFX_lost' or localisation 'lost', and none is defined"]
    );
    assert_eq!(
        run_lists("a = { texts = { a b } }", &opts),
        ["1:18 Error 'b' needs the localisation key 'b_desc', which no file has"]
    );

    // A key that an open file has just added counts too.
    let added = ["lost".to_string(), "b_desc".to_string()].into();
    let edited = Opts {
        extra_loc_keys: Some(&added),
        ..opts
    };
    let script = "a = { filters = { lost } texts = { b } }";
    assert_eq!(run_lists(script, &edited), Vec::<String>::new());
    // The name may have a text that was not loaded.
    assert_eq!(run_lists(script, &Opts::DEFAULT), Vec::<String>::new());
}

#[test]
fn nothing_is_reported_without_a_complete_index() {
    let mut partial = index(&["GFX_other"]);
    partial.complete = false;
    let script = "a = { icon = ship sprite = stealth }";
    assert!(run(script, &partial).is_empty());
    assert!(run(script, &index(&[])).is_empty());
}
