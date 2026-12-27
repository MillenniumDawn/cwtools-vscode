//! Variable-tracking emissions:
//! - CW271 (int-only) / CW270 (3-decimal precision): local numeric checks on a
//!   `variable_field`, on regardless of any gate.
//! - CW246 (variable has not been set): a non-numeric `variable_field` value
//!   that names no defined variable. Gated behind var_checks and driven
//!   by the project variable index.

use cwtools_index::TypeIndex;
use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, codes, error_codes, validate};

const FOO_FILE: Opts<'static> = Opts {
    path: "game/common/foo/test.txt",
    game: Some(Game::Hoi4),
    ..Opts::DEFAULT
};

/// A project variable index that holds `names`.
fn vars(names: &[&str]) -> TypeIndex {
    let mut idx = TypeIndex::new();
    for name in names {
        idx.var_index.add_name(name);
    }
    idx
}

/// As [`vars`], with `vanilla` as the base game's variables.
fn vanilla_vars(vanilla: &[&str], names: &[&str]) -> TypeIndex {
    let mut idx = TypeIndex::new();
    idx.var_index
        .set_vanilla_names(&vanilla.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    for name in names {
        idx.var_index.add_name(name);
    }
    idx
}

fn with_index(idx: &TypeIndex) -> Opts<'_> {
    Opts {
        type_index: Some(idx),
        ..FOO_FILE
    }
}

const RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
values = {
    value[variable] = {
        faction_leader
        party_popularity@<ideology>
        opinion@enum[country_tags]
    }
}
foo = {
    add = int_variable_field
    prec = variable_field_32
    ref = variable_field
    get = value[variable]
    flag = value[country_flag]
    arr = value[array]
}
"#;

#[test]
fn int_field_with_fraction_is_cw271() {
    let c = codes(RULES, "foo = { add = 5.5 }", &with_index(&vars(&[])));
    assert!(c.contains(&"CW271".to_string()), "got: {:?}", c);
}

#[test]
fn int_field_with_integer_is_clean() {
    let c = codes(RULES, "foo = { add = 5 }", &with_index(&vars(&[])));
    assert!(!c.contains(&"CW271".to_string()), "got: {:?}", c);
}

#[test]
fn precision_field_over_three_decimals_is_cw270() {
    let c = codes(RULES, "foo = { prec = 0.12345 }", &with_index(&vars(&[])));
    assert!(c.contains(&"CW270".to_string()), "got: {:?}", c);
}

#[test]
fn precision_field_three_decimals_is_clean() {
    let c = codes(RULES, "foo = { prec = 0.123 }", &with_index(&vars(&[])));
    assert!(!c.contains(&"CW270".to_string()), "got: {:?}", c);
}

#[test]
fn precision_handles_exponents_without_rounding() {
    for (value, flagged) in [
        ("1e-5", true),
        ("0.00001", true),
        ("100e-5", false),
        ("1.2300e-3", true),
        ("1.2300e-2", true),
        ("1.2300e-1", false),
        ("1.2345e1", false),
        ("1e-3", false),
        ("0e-9999", false),
        ("1e-9999", true),
        ("1e9999", false),
        ("1e-999999999999999999999", true),
        ("-1E-5", true),
        ("1e-5?scope", true),
        ("\"1e-5^scope\"", true),
    ] {
        let c = codes(
            RULES,
            &format!("foo = {{ prec = {value} }}"),
            &with_index(&vars(&[])),
        );
        assert_eq!(
            c.iter().any(|code| code == "CW270"),
            flagged,
            "{value}: {c:?}"
        );
    }
    let c = codes(RULES, "foo = { add = 1e-5 }", &with_index(&vars(&[])));
    assert!(c.iter().any(|code| code == "CW271"), "{c:?}");
}

#[test]
fn undefined_variable_is_cw246() {
    // Index has a different variable, so it is non-empty but lacks `mystery`.
    let c = codes(
        RULES,
        "foo = { ref = mystery }",
        &with_index(&vars(&["something_else"])),
    );
    assert!(c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn defined_variable_is_clean() {
    let c = codes(
        RULES,
        "foo = { ref = my_var }",
        &with_index(&vars(&["my_var"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn builtin_variable_field_is_clean() {
    // `faction_leader` is a config-declared built-in variable (a `value[variable]`
    // member). It's valid in a variable_field even without the `var:` prefix and
    // is never "set", so it must not flag CW246.
    let c = codes(
        RULES,
        "foo = { ref = faction_leader }",
        &with_index(&vars(&["something_else"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn builtin_with_scope_suffix_is_clean() {
    // variables.cwt declares the whole family as `party_popularity@<ideology>`,
    // and a read carries its own suffix (`party_popularity@social_democrat`), so
    // the match has to compare the base name on both sides of the `@`.
    let idx = vars(&["something_else"]);
    let c = codes(
        RULES,
        "foo = { ref = party_popularity@social_democrat }",
        &with_index(&idx),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
    let c = codes(RULES, "foo = { get = opinion@RUS }", &with_index(&idx));
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn builtin_variable_get_is_clean() {
    let c = codes(
        RULES,
        "foo = { get = faction_leader }",
        &with_index(&vars(&["something_else"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn var_prefixed_reference_is_clean() {
    // The explicit `var:` form is already accepted; keep it that way.
    let c = codes(
        RULES,
        "foo = { ref = var:faction_leader }",
        &with_index(&vars(&["something_else"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

/// Whether `foo = { ref = value }` reads a variable that nothing sets. Only `treasury` is set.
fn reads_unset(value: &str, game: Game) -> bool {
    let scopes = r#"
scopes = { Country = { aliases = { country } } State = { aliases = { state } } }
links = { controller = { output_scope = country input_scopes = state } }
"#;
    let rules = format!("{scopes}{RULES}");
    let idx = vars(&["treasury"]);
    let opts = Opts {
        game: Some(game),
        ..with_index(&idx)
    };
    codes(&rules, &format!("foo = {{ ref = {value} }}"), &opts).contains(&"CW246".to_string())
}

#[test]
fn an_unset_variable_in_another_scope_is_cw246() {
    for value in [
        "ROOT.tresury",
        "global.tresury",
        "GER.tresury",
        "42.tresury",
        "FROM.controller.tresury",
        "event_target:buyer.tresury",
        "event_target:buyer.controller.tresury",
        "var:tresury",
        "var:buyer.tresury",
        "ROOT.var:tresury",
        "ROOT.tresury@GER",
        "tresury@var:buyer",
        "ROOT.tresury^0",
        "\"ROOT.tresury\"",
    ] {
        assert!(reads_unset(value, Game::Hoi4), "{value}");
        assert!(!reads_unset(value, Game::Stellaris), "{value}");
    }
}

#[test]
fn a_value_with_a_scope_that_may_be_set_is_clean() {
    for value in [
        "ROOT.treasury",
        "ROOT.Treasury@GER",
        "var:treasury",
        "event_target:buyer.treasury",
        "GER.faction_leader",
        "GER.party_popularity@democratic",
        // A scope is a number too: the ID of its country or state.
        "FROM.FROM",
        "ROOT.controller",
        "event_target:buyer",
        // Only the game can resolve these.
        "constant:costs.tresury",
        "token:tresury",
        "$TAG$.tresury",
        "[ROOT.GetTag].tresury",
        "ROOT.tresury_[THIS.GetTag]",
        "{ value = treasury multiply = 2 }",
    ] {
        assert!(!reads_unset(value, Game::Hoi4), "{value}");
    }
}

/// What is reported for `foo = { effect }`.
fn target_errors(effect: &str, opts: &Opts) -> Vec<String> {
    let rules = r#"
types = { type[foo] = { path = "game/common/foo" } }
values = {
    value[variable] = { faction_leader opinion@enum[country_tags] }
    value[array] = { players }
}
scopes = { Country = { aliases = { country } } State = { aliases = { state } } }
links = {
    controller = { output_scope = country input_scopes = state }
    global = { output_scope = any input_scopes = any }
}
foo = { alias_name[effect] = alias_match_left[effect] }
alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
alias[effect:transfer_state] = scope[any]
alias[effect:add] = variable_field
alias[effect:targets] = {
    ## cardinality = 0..inf
    scope[any]
}
"#;
    let errors = validate(rules, &format!("foo = {{ {effect} }}"), opts).into_iter();
    errors.map(|error| error.message).collect()
}

#[test]
fn an_unset_variable_that_stands_for_a_scope_is_cw246() {
    let mut idx = vars(&["treasury", "buyer"]);
    idx.complete = true;
    for (effect, unset) in [
        ("var:byuer = { add = 1 }", "var:byuer"),
        ("var:byuer^0 = { add = 1 }", "var:byuer"),
        ("var:ROOT.byuer = { add = 1 }", "var:ROOT.byuer"),
        ("var:byuer.controller = { add = 1 }", "var:byuer"),
        ("var:buyer.byuer = { add = 1 }", "var:buyer.byuer"),
        ("ROOT.var:byuer = { add = 1 }", "ROOT.var:byuer"),
        ("transfer_state = var:byuer", "var:byuer"),
        ("transfer_state = \"var:byuer\"", "var:byuer"),
        ("targets = { var:buyer var:byuer }", "var:byuer"),
        ("transfer_state = var:byuer@GER^0", "var:byuer@GER"),
        ("transfer_state = var:buyer^0.byuer", "var:buyer^0.byuer"),
        // A number field reads it too, and reports it once.
        ("add = var:byuer", "var:byuer"),
        ("add = var:byuer@GER", "var:byuer@GER"),
        ("add = var:byuer.treasury", "var:byuer"),
        ("add = opinion@var:byuer", "var:byuer"),
    ] {
        let expected = [format!("The variable {unset} has not been set")];
        let found = target_errors(effect, &with_index(&idx));
        assert_eq!(found, expected, "{effect}");
    }
}

#[test]
fn a_variable_that_may_stand_for_a_scope_is_clean() {
    let mut idx = vars(&["treasury", "buyer"]);
    idx.complete = true;
    for effect in [
        "var:buyer = { add = 1 }",
        "VAR:Buyer^0 = { add = 1 }",
        "var:ROOT.buyer.controller = { add = 1 }",
        "var:GER.buyer = { add = 1 }",
        "transfer_state = var:faction_leader",
        "transfer_state = var:buyer@GER",
        "transfer_state = var:buyer^i",
        "add = opinion@var:buyer",
        // The game fills this array itself.
        "var:global.players^0 = { add = 1 }",
        "add = global.players^num",
        // Only the game can resolve these.
        "transfer_state = var:buyer_[THIS.GetTag]",
        "transfer_state = var:$TARGET$",
    ] {
        let found = target_errors(effect, &with_index(&idx));
        assert!(found.is_empty(), "{effect}: {found:?}");
    }

    let unset = "var:byuer = { add = 1 }";
    let switched_off = Opts {
        var_checks: false,
        ..with_index(&idx)
    };
    assert!(target_errors(unset, &switched_off).is_empty());
    let other_game = Opts {
        game: Some(Game::Stellaris),
        ..with_index(&idx)
    };
    assert!(target_errors(unset, &other_game).is_empty());
    idx.complete = false;
    assert!(target_errors(unset, &with_index(&idx)).is_empty());
}

#[test]
fn numeric_value_is_never_cw246() {
    let c = codes(
        RULES,
        "foo = { ref = 3 }",
        &with_index(&vars(&["something_else"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn at_variable_is_never_cw246() {
    let c = codes(
        RULES,
        "foo = { ref = @my_const }",
        &with_index(&vars(&["something_else"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn macro_parameter_name_is_never_cw246() {
    // A scripted effect builds the name from its `$ARG$` parameters, so the
    // written token is not the runtime name and can never be looked up.
    let idx = vars(&["something_else"]);
    let c = codes(RULES, "foo = { ref = $TAG$_stability }", &with_index(&idx));
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
    let c = codes(RULES, "foo = { get = prefix_$ARG$ }", &with_index(&idx));
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn variable_get_field_defined_is_clean() {
    let c = codes(
        RULES,
        "foo = { get = my_var }",
        &with_index(&vars(&["my_var"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn variable_get_field_undefined_is_cw246() {
    let c = codes(
        RULES,
        "foo = { get = mystery }",
        &with_index(&vars(&["something_else"])),
    );
    assert!(c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn other_value_namespace_is_never_cw246() {
    // `value[country_flag]` reads a country flag, not a variable. The variable
    // index only ever holds `value_set[variable]` names, so checking any other
    // namespace against it flags every flag/array/token read in the corpus.
    let c = codes(
        RULES,
        "foo = { flag = my_flag }",
        &with_index(&vars(&["something_else"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn array_namespace_is_never_cw246() {
    let c = codes(
        RULES,
        "foo = { arr = my_array }",
        &with_index(&vars(&["something_else"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

// ── Issue #31: `?<default>` selector on a variable-defining key ────────────────
// `subtract_from_variable = { my_var?150 = { ... } }` (and the pre-TAOG `= 100`
// form) must validate clean. The `?150` null-coalescing default used to split
// the key at the `?` in the parser, so `my_var?150` became an orphan bare value
// (CW264) and the `{...}` an orphan value clause (CW265). The bare `my_var` form
// was always clean. This pins the selector form to the bare form's behavior.

const VARSET_RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    subtract_from_variable = {
        ## cardinality = 0..inf
        value_set[variable] = variable_field
    }
}
"#;

#[test]
fn varset_bare_key_is_clean() {
    // Baseline: the un-suffixed key must not flag (it never did).
    let c = codes(
        VARSET_RULES,
        "foo = { subtract_from_variable = { war_propaganda_decision_cost = { value = 150 } } }",
        &with_index(&vars(&[])),
    );
    assert!(!c.contains(&"CW264".to_string()), "got: {:?}", c);
    assert!(!c.contains(&"CW265".to_string()), "got: {:?}", c);
}

#[test]
fn varset_question_selector_clause_form_is_clean() {
    let c = codes(
        VARSET_RULES,
        "foo = { subtract_from_variable = { war_propaganda_decision_cost?150 = { value = 150 } } }",
        &with_index(&vars(&[])),
    );
    assert!(
        !c.contains(&"CW264".to_string()) && !c.contains(&"CW265".to_string()),
        "the `?150` selector form must validate like the bare form, got: {:?}",
        c
    );
}

#[test]
fn varset_question_selector_pretaog_leaf_form_is_clean() {
    // Pre-TAOG shorthand: `my_var?150 = 100`.
    let c = codes(
        VARSET_RULES,
        "foo = { subtract_from_variable = { war_propaganda_decision_cost?150 = 100 } }",
        &with_index(&vars(&[])),
    );
    assert!(
        !c.contains(&"CW264".to_string()) && !c.contains(&"CW265".to_string()),
        "the pre-TAOG `?150 = 100` form must validate clean, got: {:?}",
        c
    );
}

// ── Issue #30: loop effects expose implicit element/index/break variables ──────
// `for_each_loop = { array = ... value = v ... }` exposes a `value_set[variable]`
// the loop body can read bare (default `v`, or whatever `value = NAME` declares).
// Without seeding those names into the per-block known-variable set, a bare read
// in the body flags CW246. The explicit `var:NAME` form already resolves; this
// pins the bare form to it. Scoped to the loop body only.

// Run with a non-empty variable index that holds `my_existing_var` (so CW246
// *can* fire) but none of the loop locals.
const LOOP_RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    alias_name[effect] = alias_match_left[effect]
}
## scope = any
alias[effect:for_each_loop] = {
    array = scalar
    ## cardinality = 0..1
    value = value_set[variable]
    ## cardinality = 0..1
    index = value_set[variable]
    ## cardinality = 0..1
    break = value_set[variable]
    alias_name[effect] = alias_match_left[effect]
}
## scope = any
alias[effect:while_loop] = {
    ## cardinality = 0..1
    value = value_set[variable]
    ## cardinality = 0..1
    index = value_set[variable]
    alias_name[effect] = alias_match_left[effect]
}
## scope = any
alias[effect:use_var] = variable_field
## scope = any
alias[effect:check_variable] = {
    ## cardinality = 1..inf
    value[variable] = scalar
}
"#;

#[test]
fn loop_default_value_var_is_clean() {
    // Bare `v` (the default element variable) inside the loop body must not flag.
    let c = codes(
        LOOP_RULES,
        "foo = { for_each_loop = { array = my_arr use_var = v } }",
        &with_index(&vars(&["my_existing_var"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn loop_default_index_var_is_clean() {
    // Bare `i` (the default index variable) inside the loop body must not flag.
    let c = codes(
        LOOP_RULES,
        "foo = { for_each_loop = { array = my_arr use_var = i } }",
        &with_index(&vars(&["my_existing_var"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn loop_explicit_value_name_is_clean() {
    // `value = my_elem` rebinds the element var; reading `my_elem` must be clean.
    let c = codes(
        LOOP_RULES,
        "foo = { for_each_loop = { array = my_arr value = my_elem use_var = my_elem } }",
        &with_index(&vars(&["my_existing_var"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn loop_undefined_var_still_flags_inside_body() {
    // A genuinely undefined variable inside the loop still flags — seeding the
    // loop locals must not blanket-accept everything in the body.
    let c = codes(
        LOOP_RULES,
        "foo = { for_each_loop = { array = my_arr use_var = nope_xyz } }",
        &with_index(&vars(&["my_existing_var"])),
    );
    assert!(c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn loop_var_outside_loop_still_flags() {
    // The implicit `v` must NOT be globally whitelisted: used outside any loop it
    // is an undefined variable and must still flag CW246.
    let c = codes(
        LOOP_RULES,
        "foo = { use_var = v }",
        &with_index(&vars(&["my_existing_var"])),
    );
    assert!(c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn loop_explicit_name_does_not_leak_to_sibling() {
    // `value = my_elem` is scoped to the loop body; a sibling `use_var = my_elem`
    // outside the loop must still flag.
    let c = codes(
        LOOP_RULES,
        "foo = { for_each_loop = { array = my_arr value = my_elem } use_var = my_elem }",
        &with_index(&vars(&["my_existing_var"])),
    );
    assert!(c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn other_loop_variant_seeds_implicit_vars() {
    // A different loop effect with the same `value_set[variable]` shape (here
    // `while_loop`) must seed its implicit `v`/`i` the same way.
    let c = codes(
        LOOP_RULES,
        "foo = { while_loop = { use_var = v } }",
        &with_index(&vars(&["my_existing_var"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn loop_var_as_a_key_is_clean() {
    let mut idx = vars(&["my_existing_var"]);
    idx.complete = true;
    let c = codes(
        LOOP_RULES,
        "foo = { for_each_loop = { array = my_arr value = my_elem check_variable = { my_elem > 1 } } }",
        &with_index(&idx),
    );
    assert_eq!(c, Vec::<String>::new());
}

// ── Variables named by a key: `check_variable = { my_var > 1 }` ─────────────

const KEY_RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
values = { value[variable] = { num_days party_popularity@<ideology> sabotaged_<resource> } }
foo = {
    ## cardinality = 0..1
    check_variable = {
        ## cardinality = 1..inf
        value[variable] = scalar
    }
    ## cardinality = 0..1
    random_list = {
        ## cardinality = 0..inf
        int = { x = int }
        ## cardinality = 0..inf
        value[variable] = { x = int }
    }
}
"#;

/// The findings for `foo = { body }`, where only `my_var`, `area_@FROM` and `picked_[OPTION]`
/// are set.
fn key_findings(body: &str, base_game: bool) -> Vec<ValidationError> {
    let mut idx = vars(&["my_var", "area_@FROM", "PREV.picked_[OPTION]"]);
    idx.complete = base_game;
    let script = format!("foo = {{ {body} }}");
    validate(KEY_RULES, &script, &with_index(&idx))
}

#[test]
fn a_key_that_names_an_unset_variable_is_cw246() {
    for body in [
        "check_variable = { my_vra > 1 }",
        "check_variable = { my_var > 1 my_vra < 5 }",
        "check_variable = { \"my_vra\" > 1 }",
        "check_variable = { ROOT.my_vra > 1 }",
        "check_variable = { var:my_vra > 1 }",
        "check_variable = { my_vra@FROM > 1 }",
        "check_variable = { my_vra^0 > 1 }",
        "random_list = { 5 = { x = 1 } my_vra = { x = 1 } }",
    ] {
        assert_eq!(error_codes(&key_findings(body, true)), ["CW246"], "{body}");
        assert!(
            key_findings(body, false).is_empty(),
            "{body}, base game not loaded"
        );
    }
}

#[test]
fn a_key_that_may_name_a_variable_is_clean() {
    for name in [
        "my_var",
        "MY_VAR",
        "\"my_var\"",
        "ROOT.my_var",
        "var:my_var",
        "my_var@FROM",
        "my_var^ROOT.my_vra",
        "my_var?0",
        "area_GER",
        "PREV.picked_1",
        "num_days",
        "global.num_days",
        "GER.party_popularity@democratic",
        "sabotaged_oil",
        "0.5",
        "$VAR$",
        "my_vra_$TAG$",
        "[Root.GetTag]_vra",
        "event_target:my_target.my_vra",
    ] {
        for body in [
            format!("check_variable = {{ {name} > 1 }}"),
            format!("random_list = {{ {name} = {{ x = 1 }} }}"),
        ] {
            let found = key_findings(&body, true);
            assert!(found.is_empty(), "{body}: {:?}", error_codes(&found));
        }
    }
}

#[test]
fn an_unset_key_is_underlined_without_its_block() {
    let found = key_findings("random_list = { my_vra = { x = 1 } }", true);
    let start = "foo = { random_list = { ".len() as u16;
    let ranges: Vec<_> = found.iter().map(|e| (e.col, e.end)).collect();
    assert_eq!(ranges, [(start, Some((1, start + 6)))]);
}

// ── Issue #306: base-game variables must resolve in the LSP (#306) ───────────
// The vanilla cache carries `var_names` and the LSP stages them into
// `var_index.vanilla_names`. A read of a vanilla-only variable must not flag
// CW246, even though no mod file defines it.

#[test]
fn vanilla_only_variable_is_clean_for_cw246() {
    let c = codes(
        RULES,
        "foo = { ref = vanilla_var }",
        &with_index(&vanilla_vars(&["vanilla_var"], &[])),
    );
    assert!(
        !c.contains(&"CW246".to_string()),
        "vanilla var must resolve, got: {:?}",
        c
    );
}

#[test]
fn vanilla_var_case_insensitive_is_clean() {
    let c = codes(
        RULES,
        "foo = { ref = VANILLA_VAR }",
        &with_index(&vanilla_vars(&["vanilla_var"], &[])),
    );
    assert!(
        !c.contains(&"CW246".to_string()),
        "vanilla lookup is case-insensitive, got: {:?}",
        c
    );
}

#[test]
fn undefined_still_flags_when_only_other_vanilla_var_exists() {
    let c = codes(
        RULES,
        "foo = { ref = mystery }",
        &with_index(&vanilla_vars(&["other_vanilla"], &[])),
    );
    assert!(c.contains(&"CW246".to_string()), "got: {:?}", c);
}

#[test]
fn mod_and_vanilla_both_resolve_and_dedup() {
    let c = codes(
        RULES,
        "foo = { ref = shared_var }",
        &with_index(&vanilla_vars(&["shared_var"], &["shared_var"])),
    );
    assert!(!c.contains(&"CW246".to_string()), "got: {:?}", c);
}

// ── Issue #1241: min/max bounds on variable_field values ───────────────────
// A keyed `key = value` leaf under `variable_field[0..10]` must reject numeric
// values outside the configured range with CW240, the same bounds bare values
// are matched against (where an out-of-range value matches no leafvalue rule
// and gets CW264). Boundaries and dynamic values stay accepted.

const BOUNDS_RULES: &str = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = {
    key = variable_field[0..10]
    ## cardinality = 0..inf
    variable_field[0..10]
}
"#;

#[test]
fn keyed_variable_field_above_max_is_cw240() {
    for value in ["100", "10.5", "100.25", "\"100\""] {
        let c = codes(
            BOUNDS_RULES,
            &format!("foo = {{ key = {value} }}"),
            &with_index(&vars(&["my_var"])),
        );
        assert!(
            c.iter().any(|code| code == "CW240"),
            "above max {value}: {c:?}"
        );
    }
}

#[test]
fn keyed_variable_field_below_min_is_cw240() {
    for value in ["-5", "-0.5", "\"-5\""] {
        let c = codes(
            BOUNDS_RULES,
            &format!("foo = {{ key = {value} }}"),
            &with_index(&vars(&["my_var"])),
        );
        assert!(
            c.iter().any(|code| code == "CW240"),
            "below min {value}: {c:?}"
        );
    }
}

#[test]
fn keyed_variable_field_boundaries_are_clean() {
    for value in ["0", "10", "0.0", "10.0", "\"0\"", "\"10\""] {
        let c = codes(
            BOUNDS_RULES,
            &format!("foo = {{ key = {value} }}"),
            &with_index(&vars(&["my_var"])),
        );
        assert!(
            !c.iter().any(|code| code == "CW240"),
            "boundary {value}: {c:?}"
        );
    }
}

#[test]
fn keyed_variable_field_accepts_references_and_dynamic_values() {
    for value in [
        "my_var",
        "@my_const",
        "[expr]",
        "$TAG$_x",
        "yes",
        "no",
        "\"\"",
    ] {
        let c = codes(
            BOUNDS_RULES,
            &format!("@my_const = 1 foo = {{ key = {value} }}"),
            &with_index(&vars(&["my_var"])),
        );
        assert!(c.is_empty(), "dynamic {value}: {c:?}");
    }
}

#[test]
fn keyed_and_bare_variable_values_enforce_the_same_bounds() {
    let idx = vars(&["my_var"]);
    for (value, out_of_bounds) in [
        ("0", false),
        ("10", false),
        ("5.5", false),
        ("my_var", false),
        ("-5", true),
        ("100", true),
        ("10.5", true),
    ] {
        let c = codes(
            BOUNDS_RULES,
            &format!("foo = {{ {value} }}"),
            &with_index(&idx),
        );
        assert_eq!(
            c.iter().any(|code| code == "CW264"),
            out_of_bounds,
            "bare {value}: {c:?}"
        );
        let keyed = codes(
            BOUNDS_RULES,
            &format!("foo = {{ key = {value} }}"),
            &with_index(&idx),
        );
        assert_eq!(
            keyed.iter().any(|code| code == "CW240"),
            out_of_bounds,
            "keyed {value}: {keyed:?}"
        );
    }
}
