//! Tier S/G scope emissions (on by default; `CWTOOLS_NO_SCOPE_CHECKS=1` disables):
//! - CW235 zero-modifier (a known modifier set to 0)
//! - CW247 rule-wrong-scope (reconciled from the Rust-invented CW400)
//! - CW104 trigger-wrong-scope (alias scope check)
//! - root scope seeding via `## replace_scope` (state-history `state` object)

use std::collections::{HashMap, HashSet};

use cwtools_index::{SourceLocation, TypeIndex, TypeInstance};
use cwtools_validation::Game;

use super::common::{Opts, codes, validate};

const HOI4: Opts<'static> = Opts {
    path: "game/common/foo/test.txt",
    game: Some(Game::Hoi4),
    var_checks: false,
    ..Opts::DEFAULT
};

fn instance(name: &str) -> TypeInstance {
    TypeInstance {
        name: name.to_string(),
        location: SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    }
}

/// `foo` validates at the default country scope. A `## scope = state` trigger
/// used directly in it must produce CW104; a `## scope = country` one stays clean.
const SCOPE_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[trigger] = alias_match_left[trigger]
}
## scope = country
alias[trigger:country_only] = bool
## scope = state
alias[trigger:state_only] = bool
"#;

#[test]
fn state_trigger_in_country_scope_is_cw104() {
    let c = codes(SCOPE_RULES, "foo = { state_only = yes }", &HOI4);
    assert!(c.contains(&"CW104".to_string()), "got: {:?}", c);
}

#[test]
fn country_trigger_in_country_scope_is_clean() {
    let c = codes(SCOPE_RULES, "foo = { country_only = yes }", &HOI4);
    assert!(!c.contains(&"CW104".to_string()), "got: {:?}", c);
}

/// `add_resource` acts on the state in scope, so in a country scope it has to name one.
#[test]
fn a_form_for_another_scope_does_not_accept_the_effect() {
    let rules = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:scope_field] = {
    alias_name[effect] = alias_match_left[effect]
}
## scope = state
alias[effect:add_resource] = { amount = int }
## scope = country
alias[effect:add_resource] = { amount = int state = int }
"#;
    for (script, expected) in [
        ("add_resource = { amount = 1 }", &["CW242"][..]),
        ("add_resource = { amount = 1 state = 129 }", &[]),
        ("129 = { add_resource = { amount = 1 } }", &[]),
        (
            "129 = { add_resource = { amount = 1 state = 129 } }",
            &["CW263"],
        ),
    ] {
        let found = codes(rules, &format!("foo = {{ {script} }}"), &HOI4);
        assert_eq!(found, expected, "{script}");
    }
}

/// `capital_scope` is a link as well, and `scope_field` takes a link in any scope.
#[test]
fn a_link_with_a_block_of_its_own_keeps_to_its_scopes() {
    let rules = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
links = { capital_scope = { output_scope = state input_scopes = country } }
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:scope_field] = {
    alias_name[effect] = alias_match_left[effect]
}
## scope = country
## push_scope = state
alias[effect:capital_scope] = {
    alias_name[effect] = alias_match_left[effect]
}
## scope = country
## push_scope = state
alias[effect:ROOT.capital_scope] = {
    alias_name[effect] = alias_match_left[effect]
}
"#;
    assert_eq!(
        codes(rules, "foo = { capital_scope = { } }", &HOI4),
        [""; 0]
    );
    assert_eq!(
        codes(rules, "foo = { 129 = { capital_scope = { } } }", &HOI4),
        ["CW105"]
    );
    // A chain starts from `ROOT`, not from the state around it.
    assert_eq!(
        codes(rules, "foo = { 129 = { ROOT.capital_scope = { } } }", &HOI4),
        [""; 0]
    );
}

const MIXED_CASE_BLOCK_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[trigger] = alias_match_left[trigger]
}
## scope = country
alias[trigger:country_block] = {
    alias_name[trigger] = alias_match_left[trigger]
}
alias[trigger:scope_field] = {
    alias_name[trigger] = alias_match_left[trigger]
}
## scope = state
alias[trigger:state_only] = bool
"#;

#[test]
fn mixed_case_block_keeps_parent_scope() {
    let c = codes(
        MIXED_CASE_BLOCK_RULES,
        "foo = { country_Block = { state_only = yes } }",
        &HOI4,
    );
    assert!(c.contains(&"CW104".to_string()), "got: {:?}", c);
}

#[test]
fn indexed_instance_block_remains_lenient() {
    let mut index = TypeIndex::new();
    index.merge(
        "file://characters.txt",
        HashMap::from([(
            "character".to_string(),
            vec![instance("RUS_known_character")],
        )]),
    );
    let c = codes(
        MIXED_CASE_BLOCK_RULES,
        "foo = { RUS_known_character = { state_only = yes } }",
        &Opts {
            type_index: Some(&index),
            ..HOI4
        },
    );
    assert!(!c.contains(&"CW104".to_string()), "got: {:?}", c);
}

/// A block-form trigger in the wrong scope: the complaint names the trigger
/// key, so the squiggle covers the key token, not the whole block it opens.
const SCOPE_BLOCK_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[trigger] = alias_match_left[trigger]
}
## scope = state
alias[trigger:state_block] = {
    x = bool
}
"#;

#[test]
fn cw104_underlines_only_the_trigger_key() {
    let errs = validate(
        SCOPE_BLOCK_RULES,
        "foo = {\n    state_block = {\n        x = yes\n    }\n}\n",
        &HOI4,
    );
    let err = errs
        .iter()
        .find(|e| e.code == Some("CW104"))
        .expect("CW104 emitted");
    assert_eq!((err.line, err.col), (2, 4));
    assert_eq!(
        err.end,
        Some((2, 4 + "state_block".len() as u16)),
        "CW104 must span only the key"
    );
}

/// A plain leaf rule that carries its own `## scope = state`, no alias involved.
/// It sits at `foo`'s top level (default country scope) and inside a block that
/// pushes state scope.
const RULE_SCOPE_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    ## scope = state
    ## cardinality = 0..1
    state_field = bool
    ## push_scope = state
    ## cardinality = 0..1
    state_block = {
        ## scope = state
        state_field = bool
    }
}
"#;

#[test]
fn rule_used_in_wrong_scope_is_cw247() {
    let errs = validate(
        RULE_SCOPE_RULES,
        "foo = {\n    state_field = yes\n}\n",
        &HOI4,
    );
    let err = errs
        .iter()
        .find(|e| e.code == Some("CW247"))
        .unwrap_or_else(|| panic!("CW247 not emitted, got: {errs:?}"));
    assert_eq!((err.line, err.col), (2, 4));
    assert_eq!(
        err.end,
        Some((2, 4 + "state_field".len() as u16)),
        "CW247 must span only the key"
    );
}

#[test]
fn rule_used_in_required_scope_is_not_cw247() {
    let c = codes(
        RULE_SCOPE_RULES,
        "foo = { state_block = { state_field = yes } }",
        &HOI4,
    );
    assert!(c.is_empty(), "got: {:?}", c);
}

/// A type whose root rule seeds state scope via `## replace_scope` should make a
/// state-only effect inside it clean (mirrors history/states `state` object).
const REPLACE_SCOPE_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
types = { type[st] = { path = "game/common/foo" } }
## replace_scope = { this = state root = state }
st = {
    inner = {
        alias_name[effect] = alias_match_left[effect]
    }
}
## scope = state
alias[effect:state_fx] = bool
"#;

#[test]
fn replace_scope_seeds_root_state_scope() {
    // state_fx (## scope = state) inside a replace_scope=state type: no CW105.
    let c = codes(
        REPLACE_SCOPE_RULES,
        "st = { inner = { state_fx = yes } }",
        &HOI4,
    );
    assert!(!c.contains(&"CW105".to_string()), "got: {:?}", c);
}

const REPLACE_SCOPE_PREV_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
    Province = { aliases = { province } }
}
types = { type[foo] = { path = "game/common/foo" } }
## replace_scope = { this = country root = country prev = province prevprev = state }
foo = {
    prev = {
        alias_name[trigger] = alias_match_left[trigger]
    }
    prevprev = {
        alias_name[trigger] = alias_match_left[trigger]
    }
    alias_name[trigger] = alias_match_left[trigger]
}
## scope = province
alias[trigger:province_only] = bool
## scope = state
alias[trigger:state_only] = bool
"#;

#[test]
fn replace_scope_prev_chain_orders_prev_blocks() {
    for (script, wrong_scope) in [
        ("prev = { province_only = yes }", false),
        ("prev = { state_only = yes }", true),
        ("prevprev = { state_only = yes }", false),
        ("prevprev = { province_only = yes }", true),
    ] {
        let script = format!("foo = {{ {script} }}");
        let c = codes(REPLACE_SCOPE_PREV_RULES, &script, &HOI4);
        assert_eq!(
            c.contains(&"CW104".to_string()),
            wrong_scope,
            "{script} got: {c:?}"
        );
    }
}

/// Like an on_action where FROM is a country and the FROM behind it a state.
const FROM_CHAIN_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
types = { type[foo] = { path = "game/common/foo" } }
## replace_scope = { this = country root = country from = country fromfrom = state }
foo = {
    alias_name[trigger] = alias_match_left[trigger]
}
alias[trigger:scope_field] = {
    alias_name[trigger] = alias_match_left[trigger]
}
alias[trigger:has_state] = scope[state]
## scope = country
alias[trigger:country_only] = bool
## scope = state
alias[trigger:state_only] = bool
"#;

#[test]
fn from_from_is_the_second_from() {
    for (trigger, expected) in [
        ("FROM = { country_only = yes }", None),
        ("FROM = { state_only = yes }", Some("CW104")),
        ("FROM.FROM = { state_only = yes }", None),
        ("FROM.FROM = { country_only = yes }", Some("CW104")),
        ("ROOT.FROM.FROM = { country_only = yes }", Some("CW104")),
        ("has_state = FROM.FROM", None),
        ("has_state = ROOT.FROM", Some("CW243")),
    ] {
        let found = codes(FROM_CHAIN_RULES, &format!("foo = {{ {trigger} }}"), &HOI4);
        assert_eq!(found, Vec::from_iter(expected), "{trigger}");
    }
}

#[test]
fn sparse_replacement_scopes_keep_their_parsed_depth() {
    for depth in [
        "fromfrom",
        "fromfromfromfrom",
        "prevprevprev",
        "prevprevprevprev",
    ] {
        let near = if depth.starts_with("from") {
            "from"
        } else {
            "prev"
        };
        let rules = format!(
            r#"
scopes = {{
    Country = {{ aliases = {{ country }} }}
    State = {{ aliases = {{ state }} }}
}}
types = {{ type[foo] = {{ path = "game/common/foo" }} }}
## replace_scope = {{ this = country root = country {depth} = state }}
foo = {{
    {depth} = {{ alias_name[trigger] = alias_match_left[trigger] }}
    {near} = {{ alias_name[trigger] = alias_match_left[trigger] }}
}}
## scope = state
alias[trigger:state_only] = bool
## scope = country
alias[trigger:country_only] = bool
"#
        );
        let valid = format!("foo = {{ {depth} = {{ state_only = yes }} }}");
        let invalid = format!("foo = {{ {depth} = {{ country_only = yes }} }}");
        let c = codes(&rules, &valid, &HOI4);
        assert!(!c.contains(&"CW104".to_string()), "{depth}: {c:?}");
        let c = codes(&rules, &invalid, &HOI4);
        assert!(c.contains(&"CW104".to_string()), "{depth}: {c:?}");

        // An unset shallower slot is ANY. Before this fix the only configured
        // scope shifted here, causing the country-only trigger to be rejected.
        let hole = format!("foo = {{ {near} = {{ country_only = yes }} }}");
        let c = codes(&rules, &hole, &HOI4);
        assert!(!c.contains(&"CW104".to_string()), "{depth} hole: {c:?}");
    }
}

/// A `scope[country]` target field. Resolving the chain from the default country
/// scope catches a target that lands in the wrong scope (CW243) or uses a link in
/// the wrong scope (CW245).
const TARGET_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
links = {
    capital_scope = { output_scope = state input_scopes = country }
    controller = { output_scope = country input_scopes = state }
    faction_leader = { output_scope = country input_scopes = country }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    tgt = scope[country]
    alias_name[trigger] = alias_match_left[trigger]
}
## scope = country
alias[trigger:country_only] = bool
"#;

#[test]
fn scope_group_resolves_across_files_and_preserves_explicit_any() {
    use cwtools_rules::ruleset_loader::load_ruleset_from_dir;
    use cwtools_string_table::string_table::StringTable;

    let dir = tempfile::tempdir().unwrap();
    let rules = dir.path().join("00-rules.cwt");
    std::fs::write(
        &rules,
        r#"types = { type[foo] = { path = "game/common/foo" } }
        foo = {
            ## cardinality = 0..1
            target = scope_group[objects]
            ## cardinality = 0..1
            free = scope[any]
            ## cardinality = 0..1
            broken = scope_group[typo]
            ## cardinality = 0..1
            empty = scope_group[nothing]
            ## cardinality = 0..1
            malformed = scope_group[damaged]
            ## cardinality = 0..1
            list = { scope_group[objects] }
            ## cardinality = 0..1
            mixed = { scope_group[objects] scope_group[countries] }
            ## cardinality = 0..1
            group_first = { scope_group[objects] scope[country] }
            ## cardinality = 0..1
            scope_first = { scope[country] scope_group[objects] }
            ## cardinality = 0..1
            counted = {
                ## cardinality = 0..1
                scope_group[objects]
                ## cardinality = 0..1
                scope[country]
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("99-groups.cwt"),
        r#"scopes = {
            country = { aliases = { country } }
            planet = { aliases = { planet world } }
            ship = { aliases = { ship } }
            state = { aliases = { state } }
        }
        links = {
            to_state = { output_scope = state input_scopes = country }
            to_planet = { output_scope = planet input_scopes = country }
            to_ship = { output_scope = ship input_scopes = country }
            to_country = { output_scope = country input_scopes = country }
        }
        scope_groups = {
            "Objects" = { world ship }
            countries = { country }
            nothing = { }
            damaged = { world nonexistent }
        }"#,
    )
    .unwrap();
    let table = StringTable::new();
    let (rs, diagnostics) = load_ruleset_from_dir(dir.path(), &table, Default::default());
    assert_eq!(diagnostics.len(), 3, "{diagnostics:?}");
    for message in [
        "undefined scope_group `typo`",
        "empty scope_group `nothing`",
        "scope_group `damaged` contains undefined scope `nonexistent`",
    ] {
        assert!(
            diagnostics
                .iter()
                .any(|d| { d.file == rules && d.code == "CW601" && d.message.contains(message) }),
            "{diagnostics:?}"
        );
    }
    for (body, wrong_scope) in [
        ("target = to_planet", false),
        ("target = to_ship", false),
        ("target = to_country", true),
        ("free = to_country", false),
        ("broken = to_country", false),
        ("empty = to_country", false),
        ("malformed = to_country", false),
        ("list = { to_country }", true),
        ("mixed = { to_country }", false),
        ("group_first = { to_country }", false),
        ("group_first = { to_state }", true),
        ("scope_first = { to_country }", false),
        ("scope_first = { to_state }", true),
    ] {
        let script = format!("foo = {{ {body} }}");
        let errors = super::common::validate_with(&table, &rs, &script, &HOI4);
        assert_eq!(
            errors.iter().filter(|e| e.code == Some("CW243")).count(),
            usize::from(wrong_scope),
            "{body}: {errors:?}"
        );
        assert!(
            !errors
                .iter()
                .any(|e| matches!(e.code, Some("CW244" | "CW245"))),
            "{body}: {errors:?}"
        );
    }
    for (values, over_limit) in [("to_planet to_country", false), ("to_planet to_ship", true)] {
        let script = format!("foo = {{ counted = {{ {values} }} }}");
        let errors = super::common::validate_with(&table, &rs, &script, &HOI4);
        assert_eq!(
            errors.iter().filter(|e| e.code == Some("CW242")).count(),
            usize::from(over_limit),
            "{values}: {errors:?}"
        );
    }
}

#[test]
fn target_resolves_to_wrong_scope_is_cw243() {
    // capital_scope: country -> state, but the field wants country.
    let c = codes(TARGET_RULES, "foo = { tgt = capital_scope }", &HOI4);
    assert!(c.contains(&"CW243".to_string()), "got: {:?}", c);
}

#[test]
fn link_used_in_wrong_scope_is_cw245() {
    // controller is only valid in state scope; used here from country.
    let c = codes(TARGET_RULES, "foo = { tgt = controller }", &HOI4);
    assert!(c.contains(&"CW245".to_string()), "got: {:?}", c);
}

#[test]
fn target_resolving_to_country_is_clean() {
    // faction_leader: country -> country, matches the field. No target error.
    let c = codes(TARGET_RULES, "foo = { tgt = faction_leader }", &HOI4);
    assert!(!c.contains(&"CW243".to_string()), "got: {:?}", c);
    assert!(!c.contains(&"CW245".to_string()), "got: {:?}", c);
}

#[test]
fn quoted_target_is_checked_without_its_quotes() {
    for script in [
        r#"foo = { tgt = "SER" }"#,
        r#"foo = { tgt = SER }"#,
        r#"foo = { tgt = "faction_leader" }"#,
        r#"foo = { tgt = faction_leader }"#,
    ] {
        let c = codes(TARGET_RULES, script, &HOI4);
        assert!(c.is_empty(), "{script} got: {c:?}");
    }
}

#[test]
fn quoted_unknown_target_is_still_cw244() {
    for script in [
        r#"foo = { tgt = "NOT_A_TAG_OR_SCOPE" }"#,
        r#"foo = { tgt = NOT_A_TAG_OR_SCOPE }"#,
        r#"foo = { tgt = "not_a_link" }"#,
        r#"foo = { tgt = not_a_link }"#,
    ] {
        let c = codes(TARGET_RULES, script, &HOI4);
        assert_eq!(c, ["CW244"], "{script}");
    }
}

#[test]
fn quoted_target_in_the_wrong_scope_is_still_cw243() {
    let c = codes(TARGET_RULES, r#"foo = { tgt = "capital_scope" }"#, &HOI4);
    assert_eq!(c, ["CW243"]);
}

/// HOI4 reads a state or country out of a variable, with or without `var:`.
#[test]
fn variable_holding_a_scope_is_a_target() {
    let mut index = TypeIndex::new();
    index.var_index.add_name("my_country");
    let opts = Opts {
        type_index: Some(&index),
        ..HOI4
    };
    for script in [
        "foo = { tgt = my_country }",
        "foo = { tgt = GER.my_country }",
        "foo = { tgt = PREV.my_country^0 }",
        "foo = { tgt = var:anything }",
    ] {
        let c = codes(TARGET_RULES, script, &opts);
        assert!(c.is_empty(), "{script} got: {c:?}");
    }
    let c = codes(TARGET_RULES, "foo = { tgt = never_set }", &opts);
    assert_eq!(c, ["CW244"]);
}

/// Effects that take a state, a country or either of them, the way the HOI4 rules write it.
const SCOPE_VALUE_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
    Character = { aliases = { character } }
}
links = {
    capital_scope = { output_scope = state input_scopes = country }
    controller = { output_scope = country input_scopes = state }
    country = { output_scope = country from_data = yes data_source = enum[country_tags] }
    character = { output_scope = character from_data = yes data_source = <character> }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:scope_field] = {
    alias_name[effect] = alias_match_left[effect]
}
## push_scope = state
alias[effect:every_state] = {
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:take_state] = <state>
alias[effect:take_state] = scope[state]
alias[effect:take_tag] = scope[country]
alias[effect:take_tag] = enum[country_tags]
alias[effect:take_country] = scope[country]
alias[effect:take_country] = enum[country_tags]
alias[effect:take_country] = value[variable]
alias[effect:take_either] = scope[country]
alias[effect:take_either] = scope[state]
alias[effect:take_block] = {
    state = <state>
    state = scope[state]
}
"#;

fn scope_value_index() -> TypeIndex {
    let mut index = TypeIndex::new();
    index.complex_enum_values.merge_file(
        "file://tags.txt",
        HashMap::from([("country_tags".to_string(), vec!["GER".to_string()])]),
    );
    index.merge(
        "file://names.txt",
        [("character", "GER_leader"), ("state", "25")]
            .map(|(kind, name)| (kind.to_string(), vec![instance(name)]))
            .into(),
    );
    index.var_index.add_name("my_country");
    index.complete = true;
    index
}

/// `25` is a state, `GER` a country and `GER_leader` a character, and `THIS` is what the block
/// is in, in capitals too.
#[test]
fn a_value_that_is_another_scope_is_cw243() {
    let index = scope_value_index();
    let opts = Opts {
        type_index: Some(&index),
        ..HOI4
    };
    for (script, wrong) in [
        ("take_state = 25", false),
        ("take_state = GER", true),
        ("take_state = GER_leader", true),
        ("take_state = THIS", true),
        ("take_state = capital_scope", false),
        ("take_block = { state = 25 }", false),
        ("take_block = { state = THIS }", true),
        ("take_tag = GER", false),
        ("take_tag = 25", true),
        ("take_tag = THIS", false),
        ("take_tag = CAPITAL_SCOPE", true),
        ("take_country = GER", false),
        ("take_country = 25", true),
        ("take_country = GER_leader", true),
        ("take_country = THIS", false),
        ("take_country = CAPITAL_SCOPE", true),
        ("take_country = my_country", false),
        ("take_either = GER", false),
        ("take_either = 25", false),
        ("take_either = GER_leader", true),
        ("every_state = { take_country = THIS }", true),
        ("every_state = { take_country = PREV }", false),
        ("every_state = { take_country = CONTROLLER }", false),
        ("every_state = { take_state = ROOT }", true),
    ] {
        let found = codes(SCOPE_VALUE_RULES, &format!("foo = {{ {script} }}"), &opts);
        assert_eq!(found, vec!["CW243"; usize::from(wrong)], "{script}");
    }
}

/// Without the base game the tags and states are unknown, but a number is no country.
#[test]
fn a_scope_value_that_may_be_in_the_base_game_is_clean() {
    for (script, wrong) in [
        ("take_state = GER", false),
        ("take_tag = GER", false),
        ("take_either = 25", false),
        ("take_tag = 25", true),
        ("every_state = { take_tag = THIS }", true),
        ("every_state = { take_tag = NOR }", false),
    ] {
        let index = TypeIndex::new();
        let opts = Opts {
            type_index: Some(&index),
            ..HOI4
        };
        let found = codes(SCOPE_VALUE_RULES, &format!("foo = {{ {script} }}"), &opts);
        assert_eq!(found, vec!["CW243"; usize::from(wrong)], "{script}");
    }
}

/// `random_country = { PREV = { transfer_state = PREV } }`: the block is a level like any
/// other, so `PREV` in it is the country it stands in.
#[test]
fn prev_in_a_prev_block_is_the_scope_around_it() {
    for (script, wrong) in [
        ("every_state = { PREV = { take_state = PREV } }", false),
        ("every_state = { PREV = { take_country = PREV } }", true),
        (
            "every_state = { GER = { PREV.PREV = { take_country = PREV } } }",
            false,
        ),
        (
            "every_state = { GER = { PREV.PREV = { take_state = PREV } } }",
            true,
        ),
        (
            "every_state = { GER = { take_country = PREV.PREV } }",
            false,
        ),
        ("every_state = { GER = { take_state = PREV.PREV } }", true),
    ] {
        let index = scope_value_index();
        let opts = Opts {
            type_index: Some(&index),
            ..HOI4
        };
        let found = codes(SCOPE_VALUE_RULES, &format!("foo = {{ {script} }}"), &opts);
        assert_eq!(found, vec!["CW243"; usize::from(wrong)], "{script}");
    }
}

const FLOW_KEYWORD_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[trigger] = alias_match_left[trigger] }
alias[trigger:scope_field] = { alias_name[trigger] = alias_match_left[trigger] }
alias[trigger:OR] = { alias_name[trigger] = alias_match_left[trigger] }
alias[trigger:AND] = { alias_name[trigger] = alias_match_left[trigger] }
alias[trigger:NOT] = { alias_name[trigger] = alias_match_left[trigger] }
## scope = country
alias[trigger:country_only] = bool
## scope = state
alias[trigger:state_only] = bool
"#;

#[test]
fn prev_reaches_the_outer_scope_from_inside_a_flow_keyword() {
    for keyword in ["OR", "AND", "NOT"] {
        for (trigger, wrong_scope) in [("country_only", false), ("state_only", true)] {
            let script =
                format!("foo = {{ 129 = {{ {keyword} = {{ PREV = {{ {trigger} = yes }} }} }} }}");
            let c = codes(FLOW_KEYWORD_RULES, &script, &HOI4);
            assert_eq!(
                c.contains(&"CW104".to_string()),
                wrong_scope,
                "{script} got: {c:?}"
            );
        }
    }
}

#[test]
fn target_scope_probe_does_not_change_following_scope() {
    // The wrong-scope probe temporarily reaches state, but the next trigger is
    // still validated in foo's country scope.
    let c = codes(
        TARGET_RULES,
        "foo = { tgt = capital_scope country_only = yes }",
        &HOI4,
    );
    assert_eq!(c, ["CW243"]);
}

const MATH_SCOPE_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
links = {
    faction_leader = { output_scope = country input_scopes = country }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    tgt = scope[country]
    alias_name[trigger] = alias_match_left[trigger]
}
## scope = country
alias[trigger:country_only] = bool
alias[trigger:check_expr] = math_expr
alias[mathexpr:add] = math_expr
"#;

#[test]
fn math_clause_with_scope_checks_leaves_following_scope_unchanged() {
    let c = codes(
        MATH_SCOPE_RULES,
        "foo = { check_expr = { value = 1 add = 2 } tgt = faction_leader country_only = yes }",
        &HOI4,
    );
    assert_eq!(c, Vec::<String>::new());
}

/// A config with links and triggers but NO `scopes = { … }` block — reachable
/// because scopes.cwt and links.cwt are separate files. The registry then holds
/// no scope knowledge, so every scope name is unresolvable and every link chain
/// is NotFound; the checks must stand down instead of flagging everything (#373).
const NO_SCOPES_RULES: &str = r#"
links = {
    capital_scope = { output_scope = state input_scopes = country }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    ## cardinality = 0..1
    tgt = scope_field
    alias_name[trigger] = alias_match_left[trigger]
}
## scope = state
alias[trigger:state_only] = bool
alias[trigger:scope_field] = {
    alias_name[trigger] = alias_match_left[trigger]
}
"#;

/// The same rules WITH scopes declared: the strict side of each gate below.
const SCOPED_TARGET_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
links = {
    capital_scope = { output_scope = state input_scopes = country }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    ## cardinality = 0..1
    tgt = scope_field
    alias_name[trigger] = alias_match_left[trigger]
}
## scope = state
alias[trigger:state_only] = bool
alias[trigger:scope_field] = {
    alias_name[trigger] = alias_match_left[trigger]
}
"#;

#[test]
fn no_scopes_config_has_no_wrong_scope_codes() {
    let c = codes(NO_SCOPES_RULES, "foo = { state_only = yes }", &HOI4);
    for code in ["CW104", "CW105", "CW106"] {
        assert!(!c.contains(&code.to_string()), "got: {:?}", c);
    }
}

#[test]
fn no_scopes_config_has_no_cw244() {
    let c = codes(NO_SCOPES_RULES, "foo = { tgt = capital_scope }", &HOI4);
    assert!(!c.contains(&"CW244".to_string()), "got: {:?}", c);
}

#[test]
fn no_scopes_config_has_no_cw248() {
    let c = codes(
        NO_SCOPES_RULES,
        "foo = { capital_scope.capital_scope = { state_only = yes } }",
        &HOI4,
    );
    assert!(!c.contains(&"CW248".to_string()), "got: {:?}", c);
}

#[test]
fn unknown_target_with_scopes_is_still_cw244() {
    let c = codes(SCOPED_TARGET_RULES, "foo = { tgt = not_a_link }", &HOI4);
    assert!(c.contains(&"CW244".to_string()), "got: {:?}", c);
}

#[test]
fn unknown_chain_segment_with_scopes_is_still_cw248() {
    let c = codes(
        SCOPED_TARGET_RULES,
        "foo = { capital_scope.not_a_link = { state_only = yes } }",
        &HOI4,
    );
    assert!(c.contains(&"CW248".to_string()), "got: {:?}", c);
}

const DATED_BLOCK_RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[effect] = alias_match_left[effect]
    ## cardinality = 0..inf
    datetime_field = {
        monarch = { name = scalar adm = int dip = int }
    }
}
alias[effect:add_adm] = int
alias[effect:scope_field] = {
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:enum[scripted_effect_params_dollar]] = {
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:enum[country_tags]] = {
    alias_name[effect] = alias_match_left[effect]
}
"#;

/// The dated rule finds two problems here and the effect rule only one, so a
/// date taken for a scope command would be reported as a bad effect.
#[test]
fn a_date_is_not_a_scope_command() {
    for date in ["1444.11.11", "1936.1.1.12"] {
        let script = format!("foo = {{ {date} = {{ monarch = {{ name = x }} }} }}");
        assert_eq!(
            codes(DATED_BLOCK_RULES, &script, &HOI4),
            ["CW242", "CW242"],
            "{date}"
        );
    }
}

const DOLLAR_PARAMS_RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[effect] = alias_match_left[effect] }
alias[effect:add_adm] = int
alias[effect:enum[scripted_effect_params_dollar]] = {
    alias_name[effect] = alias_match_left[effect]
}
"#;

#[test]
fn only_a_parameter_key_matches_the_dollar_params_enum() {
    for (key, expected) in [
        ("$effect$", &[] as &[&str]),
        ("add_$what$", &[]),
        ("not_an_effect", &["CW262"]),
    ] {
        let script = format!("foo = {{ {key} = {{ add_adm = 1 }} }}");
        assert_eq!(
            codes(DOLLAR_PARAMS_RULES, &script, &HOI4),
            expected,
            "{key}"
        );
    }
}

/// The rules only spell out the block form, but the name may be an effect that takes a value.
#[test]
fn a_parameter_key_takes_a_plain_value() {
    let script = "foo = { $effect$ = 1 add_$what$ = $value$ }";
    assert_eq!(codes(DOLLAR_PARAMS_RULES, script, &HOI4), [""; 0]);
}

/// EU4 on_actions set their scope on the rule body's `subtype[...]` blocks.
#[test]
fn a_matched_subtype_block_sets_the_starting_scope() {
    let rules = r#"
scopes = {
    Country = { aliases = { country } }
    Province = { aliases = { province } }
}
types = {
    type[foo] = {
        path = "game/common/foo"
        ## starts_with = on_harmonized_
        subtype[harmonized] = { }
        ## type_key_filter = on_siege
        subtype[siege] = { }
        ## type_key_filter = on_startup
        subtype[startup] = { }
    }
}
foo = {
    ## replace_scope = { this = country root = country }
    subtype[harmonized] = { alias_name[effect] = alias_match_left[effect] }
    ## replace_scope = { this = province root = province }
    subtype[siege] = { alias_name[effect] = alias_match_left[effect] }
    subtype[startup] = { alias_name[effect] = alias_match_left[effect] }
}
## scope = province
alias[effect:add_tax] = int
"#;
    assert_eq!(codes(rules, "on_siege = { add_tax = 1 }", &HOI4), [""; 0]);
    assert_eq!(
        codes(rules, "on_startup = { add_tax = 1 }", &HOI4),
        ["CW105"]
    );
}

/// The keys of an EU4 `trigger_switch` are values such as `anglican`, so they
/// add no scope level for `PREV` to stop at.
#[test]
fn a_free_text_key_is_not_a_scope() {
    let rules = r#"
scopes = {
    Country = { aliases = { country } }
    Province = { aliases = { province } }
}
links = { owner = { output_scope = country input_scopes = province } }
types = {
    type[foo] = { path = "game/common/foo" }
    type[religion] = { path = "game/common/religions" }
}
## replace_scope = { this = province root = province }
foo = { alias_name[effect] = alias_match_left[effect] }
alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
alias[effect:switch] = {
    ## cardinality = 0..inf
    scalar = { alias_name[effect] = alias_match_left[effect] }
}
## scope = province
alias[effect:add_tax] = int
"#;
    let mut index = TypeIndex::new();
    index.merge(
        "file://religions.txt",
        HashMap::from([("religion".to_string(), vec![instance("anglican")])]),
    );
    let opts = Opts {
        type_index: Some(&index),
        ..HOI4
    };
    let script = "foo = { owner = { switch = { anglican = { PREV = { add_tax = 1 } } } } }";
    assert_eq!(codes(rules, script, &opts), [""; 0]);
}

/// The EU4 rules leave `AND`, `OR` and `NOT` to the `scope_field` alias.
#[test]
fn a_logic_operator_is_a_scope_key_in_any_case() {
    let rules = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[trigger] = alias_match_left[trigger] }
alias[trigger:is_ok] = bool
alias[trigger:scope_field] = { alias_name[trigger] = alias_match_left[trigger] }
"#;
    for key in ["NOT", "not", "Or", "and", "nor", "nand"] {
        let script = format!("foo = {{ {key} = {{ is_ok = yes }} }}");
        let c = codes(rules, &script, &HOI4);
        assert!(!c.contains(&"CW262".to_string()), "{key}: {c:?}");
    }
}

/// `Character is_subscope_of { country }`, so a `## scope = country` trigger is
/// valid inside a character scope and must NOT produce CW104.
const SUBSCOPE_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    Character = { aliases = { character } is_subscope_of = { country } }
}
links = {
    character = { output_scope = character input_scopes = country }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    ## push_scope = character
    char_block = { alias_name[trigger] = alias_match_left[trigger] }
}
## scope = country
alias[trigger:country_only] = bool
"#;

#[test]
fn country_trigger_in_character_subscope_is_clean() {
    let c = codes(
        SUBSCOPE_RULES,
        "foo = { char_block = { country_only = yes } }",
        &HOI4,
    );
    assert!(!c.contains(&"CW104".to_string()), "got: {:?}", c);
}

#[test]
fn zero_known_modifier_is_cw235() {
    let script = r#"
foo = {
    attack_factor = 0
}
"#;
    let codes = codes(
        CONTENT_FREE_RULES,
        script,
        &with_modifiers(&modifier_set(&["attack_factor"])),
    );
    assert!(codes.contains(&"CW235".to_string()), "got: {:?}", codes);
}

#[test]
fn nonzero_known_modifier_is_clean() {
    let script = r#"
foo = {
    attack_factor = 0.05
}
"#;
    let codes = codes(
        CONTENT_FREE_RULES,
        script,
        &with_modifiers(&modifier_set(&["attack_factor"])),
    );
    assert!(!codes.contains(&"CW235".to_string()), "got: {:?}", codes);
}

/// A `foo` type that takes modifiers, but none that a rule names, so a modifier key
/// falls through to the dynamic-modifier accept path.
const CONTENT_FREE_RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    dummy = scalar
    alias_name[modifier] = alias_match_left[modifier]
}
"#;

/// The dynamic-modifier set in the lowercase canonical form the loader builds.
fn modifier_set(modifiers: &[&str]) -> HashSet<String> {
    modifiers.iter().map(|m| m.to_string()).collect()
}

fn with_modifiers(modifiers: &HashSet<String>) -> Opts<'_> {
    Opts {
        modifier_keys: Some(modifiers),
        ..HOI4
    }
}

#[test]
fn mixed_case_modifier_key_accepted_silently() {
    // The modifier set is lowercase; a mixed-case leaf key with no candidate rule
    // must be lowercased before the membership test. After `key_lower` went lazy
    // (computed only in the no-candidate branch), a mixed-case key would flag
    // CW262/CW263 if the lowercasing were dropped — so this pins it.
    let c = codes(
        CONTENT_FREE_RULES,
        "foo = { Attack_Factor = 0.05 }",
        &with_modifiers(&modifier_set(&["attack_factor"])),
    );
    assert!(
        !c.contains(&"CW263".to_string()) && !c.contains(&"CW262".to_string()),
        "a mixed-case known modifier must be accepted silently (lazy key_lower must \
         still lowercase), got: {:?}",
        c
    );
}

#[test]
fn mixed_case_zero_modifier_still_fires_cw235() {
    // CW235 fires on a confirmed modifier set to 0. With a mixed-case key this only
    // works if the lazy lowercase form is matched against the (lowercase) modifier
    // set — proving the lowercase path survived the lazy refactor.
    let c = codes(
        CONTENT_FREE_RULES,
        "foo = { Attack_Factor = 0 }",
        &with_modifiers(&modifier_set(&["attack_factor"])),
    );
    assert!(
        c.contains(&"CW235".to_string()),
        "a mixed-case zero modifier must still fire CW235, got: {:?}",
        c
    );
}

#[test]
fn non_ascii_mixed_case_modifier_still_fires_cw235() {
    let c = codes(
        CONTENT_FREE_RULES,
        "foo = { MÖDIFIER = 0 }",
        &with_modifiers(&modifier_set(&["mödifier"])),
    );
    assert!(
        c.contains(&"CW235".to_string()),
        "a non-ASCII mixed-case zero modifier must still fire CW235, got: {:?}",
        c
    );
}

/// A `foo` body with a block rule keyed by a type that has no instances, which
/// matches any key leniently, the way `<unit> = { ... }` does in a doctrine
/// before the base game is indexed.
const LENIENT_BLOCK_RULES: &str = r#"
types = {
    type[foo] = { path = "game/common/foo" }
    type[unit] = { path = "game/common/units" }
}
foo = {
    <unit> = {
        dummy = scalar
    }
    alias_name[modifier] = alias_match_left[modifier]
}
alias[modifier:defense_factor] = float
"#;

#[test]
fn known_modifier_scalar_is_not_taken_for_a_lenient_block_rule() {
    let modifiers = modifier_set(&["attack_factor"]);
    let c = codes(
        LENIENT_BLOCK_RULES,
        "foo = { attack_factor = 0.05 }",
        &with_modifiers(&modifiers),
    );
    assert!(c.is_empty(), "got: {:?}", c);
    let c = codes(
        LENIENT_BLOCK_RULES,
        "foo = { attack_factor = 0 }",
        &with_modifiers(&modifiers),
    );
    assert_eq!(c, vec!["CW235".to_string()]);
    let c = codes(
        LENIENT_BLOCK_RULES,
        "foo = { other_key = 0.05 }",
        &with_modifiers(&modifiers),
    );
    assert_eq!(c, vec!["CW267".to_string()]);
}

#[test]
fn modifier_filter_keeps_the_scalar_alias_beside_a_lenient_block() {
    let rules = r#"
types = {
    type[foo] = { path = "game/common/foo" }
    type[unit] = { path = "game/common/units" }
}
foo = {
    <unit> = { dummy = scalar }
    alias_name[modifier] = alias_match_left[modifier]
}
alias[modifier:attack_factor] = float
"#;
    let modifiers = modifier_set(&["attack_factor", "mödifier"]);
    for (script, expected) in [
        ("foo = { attack_factor = invalid }", "CW240"),
        ("foo = { Attack_Factor = 0 }", "CW235"),
        // No ASCII uppercase byte, and no alias left after removing <unit>.
        ("foo = { mÖdifier = 0 }", "CW235"),
        ("foo = { other_key = 0 }", "CW267"),
    ] {
        let c = codes(rules, script, &with_modifiers(&modifiers));
        assert_eq!(c, [expected], "{script}");
    }
}

#[test]
fn known_modifier_scalar_is_still_wrong_for_a_block_rule_of_that_name() {
    let c = codes(
        r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    attack_factor = {
        dummy = scalar
    }
}
"#,
        "foo = { attack_factor = 0.05 }",
        &with_modifiers(&modifier_set(&["attack_factor"])),
    );
    assert_eq!(c, vec!["CW267".to_string()]);
}

/// A trigger alias keyed by a complex enum, as HOI4's `equipment_category` is,
/// beside a trigger the rules spell out.
const COMPLEX_ENUM_ALIAS_RULES: &str = r#"
enums = {
    complex_enum[equipment_category] = {
        path = "game/common"
        path_file = "script_enums.txt"
        name = { categories = { enum_name } }
    }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[trigger] = alias_match_left[trigger] }
alias[trigger:enum[equipment_category]] = variable_field
alias[trigger:has_war] = bool
"#;

#[test]
fn complex_enum_alias_does_not_excuse_a_known_trigger() {
    let mut index = TypeIndex::new();
    index.complex_enum_values.merge_file(
        "file://script_enums.txt",
        HashMap::from([(
            "equipment_category".to_string(),
            vec!["infantry".to_string()],
        )]),
    );
    for (complete, script, expected) in [
        (false, "foo = { infantry = 5 }", &[][..]),
        (false, "foo = { has_war = maybe }", &["CW240"][..]),
        // The base game may define it, and it is not loaded.
        (false, "foo = { vanilla_scripted_trigger = yes }", &[][..]),
        (true, "foo = { infantry = 5 }", &[][..]),
        (true, "foo = { has_war = maybe }", &["CW240"][..]),
        (true, "foo = { not_a_trigger = yes }", &["CW263"][..]),
    ] {
        index.complete = complete;
        let c = codes(
            COMPLEX_ENUM_ALIAS_RULES,
            script,
            &Opts {
                type_index: Some(&index),
                ..HOI4
            },
        );
        assert_eq!(c, expected, "complete = {complete}: {script}");
    }
}

/// A `modifier = { ... }` block whose contents are matched through the
/// `modifier` alias, plus a rule field of the type's own that shares a modifier
/// name. The shape every real modifier block in the configs has.
const MODIFIER_BLOCK_RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    modifier = {
        alias_name[modifier] = alias_match_left[modifier]
    }
    factor = float
}
alias[modifier:attack_factor] = float
alias[modifier:factor] = float
"#;

#[test]
fn rule_matched_zero_modifier_is_cw235() {
    // The key matches the `alias_name[modifier]` rule, so it never reached the
    // no-candidate branch the check used to live in.
    let c = codes(
        MODIFIER_BLOCK_RULES,
        "foo = { modifier = { attack_factor = 0 } }",
        &with_modifiers(&modifier_set(&["attack_factor", "factor"])),
    );
    assert!(
        c.contains(&"CW235".to_string()),
        "a rule-matched zero modifier must fire CW235, got: {:?}",
        c
    );
}

#[test]
fn rule_matched_nonzero_modifier_is_clean() {
    let c = codes(
        MODIFIER_BLOCK_RULES,
        "foo = { modifier = { attack_factor = 0.05 } }",
        &with_modifiers(&modifier_set(&["attack_factor", "factor"])),
    );
    assert!(!c.contains(&"CW235".to_string()), "got: {:?}", c);
}

#[test]
fn zero_rule_field_sharing_a_modifier_name_is_clean() {
    // `factor` is a field of `foo`'s own rules AND a registered modifier. It
    // matched a SpecificField rule, not the modifier alias, so a zero is a
    // legitimate value here and must not read as a no-op modifier.
    let c = codes(
        MODIFIER_BLOCK_RULES,
        "foo = { factor = 0 }",
        &with_modifiers(&modifier_set(&["attack_factor", "factor"])),
    );
    assert!(
        !c.contains(&"CW235".to_string()),
        "a zero rule field must not fire CW235, got: {:?}",
        c
    );
}

/// A trigger that matches a key ONLY via an unpopulated game-derived enum must
/// not inherit that alias's `## scope`. Regression for the resource-in-state
/// false positive: `oil` matched an empty `enum[equipment_category]` (scope
/// unit_leader/combat) when resources weren't indexed, flagging a bogus CW104.
const EMPTY_ENUM_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
    "Unit Leader" = { aliases = { unit_leader } }
}
enums = { enum[empty_e] = { } }
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[trigger] = alias_match_left[trigger]
}
## scope = { unit_leader }
alias[trigger:enum[empty_e]] = int
## scope = { unit_leader }
alias[trigger:skill] = int
"#;

#[test]
fn empty_enum_only_match_does_not_cw104() {
    // `oil` matches only the empty enum (permissively) -> no confident overload
    // -> no scope check -> no false CW104 in country scope.
    let c = codes(EMPTY_ENUM_RULES, "foo = { oil = 1 }", &HOI4);
    assert!(!c.contains(&"CW104".to_string()), "got: {:?}", c);
}

#[test]
fn confident_literal_trigger_still_cw104() {
    // `skill` is an exact (confident) unit_leader trigger; in country scope it
    // must still fire CW104 — the fix only suppresses uncertain matches.
    let c = codes(EMPTY_ENUM_RULES, "foo = { skill = 1 }", &HOI4);
    assert!(c.contains(&"CW104".to_string()), "got: {:?}", c);
}

/// A modifier's `## scope` is its CATEGORY (where it takes effect), not a
/// write-location constraint: a country idea/national-spirit `modifier = {}`
/// block legitimately carries state-category modifiers that cascade to the
/// country's owned states. So a `## scope = state` modifier used in a country
/// scope must NOT fire CW106 — unlike a same-scoped trigger, which still does.
const MODIFIER_SCOPE_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[modifier] = alias_match_left[modifier]
    alias_name[trigger] = alias_match_left[trigger]
}
## scope = state
alias[modifier:state_only_mod] = int
## scope = state
alias[trigger:state_only_trig] = bool
"#;

#[test]
fn state_modifier_in_country_scope_is_not_cw106() {
    let c = codes(MODIFIER_SCOPE_RULES, "foo = { state_only_mod = 5 }", &HOI4);
    assert!(!c.contains(&"CW106".to_string()), "got: {:?}", c);
}

#[test]
fn state_trigger_in_country_scope_still_cw104() {
    // The modifier exemption must not leak into trigger scope checking.
    let c = codes(
        MODIFIER_SCOPE_RULES,
        "foo = { state_only_trig = yes }",
        &HOI4,
    );
    assert!(c.contains(&"CW104".to_string()), "got: {:?}", c);
}

/// A bare integer scope block (`129 = { ... }`) is a HOI4 state scope, so a
/// state-only trigger inside it is clean and a country-only one is CW104. A
/// numeric key matched as an explicit `int` field (random_list weight) keeps the
/// current scope instead.
const NUMERIC_STATE_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:scope_field] = {
    alias_name[trigger] = alias_match_left[trigger]
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:random_list] = {
    int = {
        alias_name[trigger] = alias_match_left[trigger]
        alias_name[effect] = alias_match_left[effect]
    }
}
## scope = state
alias[trigger:state_only] = bool
## scope = country
alias[trigger:country_only] = bool
"#;

#[test]
fn numeric_block_is_state_scope() {
    // 129 -> state, so a state-only trigger inside is clean.
    let c = codes(
        NUMERIC_STATE_RULES,
        "foo = { 129 = { state_only = yes } }",
        &HOI4,
    );
    assert!(
        !c.contains(&"CW104".to_string()),
        "state_only in 129 should be clean: {:?}",
        c
    );
}

#[test]
fn country_trigger_in_numeric_state_block_is_cw104() {
    // 129 -> state, so a country-only trigger inside is wrong-scope.
    let c = codes(
        NUMERIC_STATE_RULES,
        "foo = { 129 = { country_only = yes } }",
        &HOI4,
    );
    assert!(
        c.contains(&"CW104".to_string()),
        "country_only in state 129 should be CW104: {:?}",
        c
    );
}

#[test]
fn random_list_weight_keeps_current_scope() {
    // The int weight bucket is NOT a state scope; a country-only trigger inside
    // stays valid at the country root.
    let c = codes(
        NUMERIC_STATE_RULES,
        "foo = { random_list = { 10 = { country_only = yes } } }",
        &HOI4,
    );
    assert!(
        !c.contains(&"CW104".to_string()),
        "country_only in random_list weight should be clean: {:?}",
        c
    );
}

/// Effects that take one scope each, in the kinds of block whose key is not a link of links.cwt.
const BLOCK_KEY_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
    Character = { aliases = { character } }
}
links = {
    country = { output_scope = country from_data = yes data_source = enum[country_tags] }
    character = { output_scope = character from_data = yes data_source = <character> }
    var = { from_data = yes prefix = var: data_source = value[variable] }
}
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:scope_field] = {
    alias_name[effect] = alias_match_left[effect]
}
## push_scope = state
alias[effect:every_state] = {
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:random_list] = {
    variable_field = {
        alias_name[effect] = alias_match_left[effect]
    }
}
alias[effect:upgrades] = {
    <upgrade> = {
        alias_name[effect] = alias_match_left[effect]
    }
}
## scope = country
alias[effect:country_only] = bool
## scope = state
alias[effect:state_only] = bool
## scope = character
alias[effect:character_only] = bool
"#;

#[test]
fn wrong_scopes_are_reported_in_every_kind_of_block() {
    let mut index = TypeIndex::new();
    index.complex_enum_values.merge_file(
        "file://tags.txt",
        HashMap::from([(
            "country_tags".to_string(),
            vec!["GER".to_string(), "NOR".to_string()],
        )]),
    );
    index.merge(
        "file://names.txt",
        [("character", "GER_leader"), ("upgrade", "radar")]
            .map(|(kind, name)| (kind.to_string(), vec![instance(name)]))
            .into(),
    );
    let opts = Opts {
        type_index: Some(&index),
        ..HOI4
    };
    for (blocks, scope) in [
        ("OR = {", "country"),
        ("NOT = {", "country"),
        ("every_state = { AND = {", "state"),
        ("every_state = { NOT = { PREV = {", "country"),
        ("every_state = { GER = {", "country"),
        ("every_state = { NOR = {", "country"),
        ("every_state = { GER = { PREV = {", "state"),
        ("GER_leader = {", "character"),
        ("random_list = { 25 = {", "country"),
        ("random_list = { var:chance = {", "country"),
        ("every_state = { random_list = { 25 = { PREV = {", "country"),
        ("upgrades = { radar = {", "country"),
    ] {
        let end = "}".repeat(blocks.matches('{').count());
        for effect in ["country", "state", "character"] {
            let script = format!("foo = {{ {blocks} {effect}_only = yes {end} }}");
            let found = codes(BLOCK_KEY_RULES, &script, &opts);
            let reported = found.iter().any(|code| code == "CW105");
            assert_eq!(reported, effect != scope, "{script}: {found:?}");
        }
    }
}

/// Without the base game its tags are unknown, and no link says which scope an upgrade is.
#[test]
fn a_block_whose_scope_is_unknown_takes_any_effect() {
    let mut index = TypeIndex::new();
    index.merge(
        "file://names.txt",
        HashMap::from([("upgrade".to_string(), vec![instance("radar")])]),
    );
    let opts = Opts {
        type_index: Some(&index),
        ..HOI4
    };
    for key in ["GER", "NOR", "radar", "var:target"] {
        let script = format!("foo = {{ {key} = {{ state_only = yes character_only = yes }} }}");
        assert_eq!(codes(BLOCK_KEY_RULES, &script, &opts), [""; 0], "{script}");
    }
}

/// An event's `## push_scope` must seed ROOT, not just the current scope: a
/// `ROOT = { … }` block inside a `unit_leader_event` (push_scope = any, for
/// HOI4's hybrid country/leader event scope) must not be scope-checked against
/// the country default. Regression for the CW105 false positive on
/// `ROOT = { add_max_trait = 1 }` (issue #152); `state_event` shares the hybrid
/// and the bug.
const EVENT_ROOT_SCOPE_RULES: &str = r#"
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
    Character = { aliases = { character } }
    "Unit Leader" = { aliases = { unit_leader } }
}
types = {
    type[event] = {
        path = "game/events"
        name_field = "id"
        ## type_key_filter = country_event
        ## push_scope = country
        subtype[country_event] = {
        }
        ## type_key_filter = unit_leader_event
        ## push_scope = any
        subtype[unit_leader_event] = {
        }
        ## type_key_filter = state_event
        ## push_scope = any
        subtype[state_event] = {
        }
        subtype[hidden] = {
            hidden = yes
        }
        ## only_if_not = hidden
        subtype[visible] = {
        }
    }
}
event = {
    id = scalar
    subtype[hidden] = {
        title = scalar
        desc = scalar
    }
    subtype[visible] = {
        title = localisation
        desc = localisation
    }
    ## cardinality = 0..1
    is_triggered_only = yes
    ## cardinality = 0..inf
    option = {
        alias_name[effect] = alias_match_left[effect]
    }
}
## scope = { character unit_leader }
alias[effect:add_max_trait] = int
## scope = country
alias[effect:country_effect] = bool
## scope = state
alias[effect:state_effect] = bool
alias[effect:scope_field] = {
    alias_name[effect] = alias_match_left[effect]
}
"#;

const EVENT_FILE: Opts<'static> = Opts {
    path: "game/events/test.txt",
    ..HOI4
};

#[test]
fn unit_leader_event_root_is_lenient() {
    // unit_leader_event: push_scope = any -> ROOT is the wildcard, so a
    // unit_leader-only effect inside ROOT must stay clean (was "In country").
    let c = codes(
        EVENT_ROOT_SCOPE_RULES,
        "unit_leader_event = {\n\tid = evt.1\n\tis_triggered_only = yes\n\toption = {\n\t\tROOT = {\n\t\t\tadd_max_trait = 1\n\t\t}\n\t}\n}\n",
        &EVENT_FILE,
    );
    assert!(!c.contains(&"CW105".to_string()), "got: {:?}", c);
}

#[test]
fn state_event_root_is_lenient() {
    // state_event shares the hybrid: ROOT must be the wildcard, not country.
    let c = codes(
        EVENT_ROOT_SCOPE_RULES,
        "state_event = {\n\tid = evt.2\n\tis_triggered_only = yes\n\toption = {\n\t\tROOT = {\n\t\t\tstate_effect = yes\n\t\t}\n\t}\n}\n",
        &EVENT_FILE,
    );
    assert!(!c.contains(&"CW105".to_string()), "got: {:?}", c);
}

#[test]
fn country_event_root_still_checked() {
    // country_event: push_scope = country -> ROOT = country, so a
    // unit_leader-only effect inside ROOT must still fire CW105.
    let c = codes(
        EVENT_ROOT_SCOPE_RULES,
        "country_event = {\n\tid = evt.3\n\tis_triggered_only = yes\n\toption = {\n\t\tROOT = {\n\t\t\tadd_max_trait = 1\n\t\t}\n\t}\n}\n",
        &EVENT_FILE,
    );
    assert!(c.contains(&"CW105".to_string()), "got: {:?}", c);
}

#[test]
fn hybrid_event_accepts_country_effects_at_root() {
    // The hybrid event scope is lenient both ways: a country-only effect inside
    // ROOT of a unit_leader_event is valid too.
    let c = codes(
        EVENT_ROOT_SCOPE_RULES,
        "unit_leader_event = {\n\tid = evt.4\n\tis_triggered_only = yes\n\toption = {\n\t\tcountry_effect = yes\n\t\tROOT = {\n\t\t\tcountry_effect = yes\n\t\t}\n\t}\n}\n",
        &EVENT_FILE,
    );
    assert!(!c.contains(&"CW105".to_string()), "got: {:?}", c);
}
