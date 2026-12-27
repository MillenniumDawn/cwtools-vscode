//! HOI4 branches that never run (CW302), conditions that are never or always true (CW303), and
//! `swap_ideas` that removes the wrong idea (CW304).

use std::collections::HashMap;

use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, indexed, pos_of, ruleset, validate_with};

const RULES: &str = r#"
types = {
    type[idea] = { path = "game/common/ideas" }
    type[ideology] = { path = "game/common/ideologies" }
    type[scripted_trigger] = { path = "game/common/scripted_triggers" }
    type[country_tag_alias] = { path = "game/common/country_tag_aliases" }
}
alias[trigger:NOT] = { alias_name[trigger] = alias_match_left[trigger] }
alias[trigger:AND] = { alias_name[trigger] = alias_match_left[trigger] }
alias[trigger:OR] = { alias_name[trigger] = alias_match_left[trigger] }
alias[trigger:check_variable] = { scalar = scalar }
alias[trigger:has_idea] = <idea>
alias[trigger:has_government] = <ideology>
alias[trigger:has_war] = bool
alias[trigger:tag] = scalar
alias[trigger:date] = scalar
alias[trigger:<scripted_trigger>] = bool
# Nothing collects this one, so any name may be in it.
alias[trigger:enum[other_name]] = bool
"#;

const DEFINED: [(&str, &str, &str); 4] = [
    (
        "file://ideas.txt",
        "common/ideas/a.txt",
        "idea_a = { } idea_b = { } idea_c = { }",
    ),
    (
        "file://ideologies.txt",
        "common/ideologies/a.txt",
        "communism = { } democratic = { }",
    ),
    (
        "file://triggers.txt",
        "common/scripted_triggers/a.txt",
        "my_trigger = { }",
    ),
    (
        "file://aliases.txt",
        "common/country_tag_aliases/a.txt",
        "ALI = { }",
    ),
];

fn errors(script: &str, path: &str, game: Game) -> Vec<ValidationError> {
    let (table, ruleset) = ruleset(RULES);
    let mut index = indexed(&ruleset, &table, &DEFINED);
    // The rules list the aliases among the tags.
    let tags = ["GER", "FRA", "ITA", "ALI"].map(str::to_string).to_vec();
    index.complex_enum_values.merge_file(
        "file://tags.txt",
        HashMap::from([("country_tags".to_string(), tags)]),
    );
    let opts = Opts {
        path,
        game: Some(game),
        type_index: Some(&index),
        ..Opts::DEFAULT
    };
    let mut errors = validate_with(&table, &ruleset, script, &opts);
    errors.retain(|e| matches!(e.code, Some("CW302" | "CW303" | "CW304")));
    errors
}

/// `line message` of every finding in an effect.
fn findings(script: &str) -> Vec<String> {
    errors(script, "common/scripted_effects/a.txt", Game::Hoi4)
        .iter()
        .map(|e| format!("{} {}", e.line, e.message))
        .collect()
}

/// Why the second of two branches with these conditions never runs.
fn second_branch(first: &str, second: &str) -> Option<String> {
    let found = findings(&format!(
        "e = {{\nif = {{ limit = {{ {first} }} a = yes }}\n\
         else_if = {{ limit = {{ {second} }} b = yes }}\n}}"
    ));
    assert!(found.len() < 2, "{found:?}");
    let reason = found.first()?;
    let reason = reason.strip_prefix("3 This branch never runs, because ");
    Some(reason.expect("a finding on the second branch").to_string())
}

const SAME: &str = "an earlier branch has the same condition";
const COVERED: &str = "an earlier branch runs whenever this condition is true";

#[test]
fn a_branch_never_runs_when_an_earlier_one_asks_for_the_same_or_less() {
    for (first, second, reason) in [
        ("has_idea = idea_a", "has_idea = Idea_A", SAME),
        (
            "has_war = yes tag = GER",
            "tag = GER NOT = { has_war = no }",
            SAME,
        ),
        (
            "OR = { tag = GER tag = FRA }",
            "OR = { tag = FRA tag = GER }",
            SAME,
        ),
        (
            "FRA = { has_war = yes }",
            "FRA = { has_war = yes } # again\n",
            SAME,
        ),
        (
            "hidden_trigger = { has_war = yes }",
            "custom_trigger_tooltip = { tooltip = t has_war = yes }",
            SAME,
        ),
        (
            "check_variable = { x > 5 }",
            "check_variable = { var = X value = 5.0 compare = greater_than }",
            SAME,
        ),
        ("has_war = yes", "has_war = yes tag = GER", COVERED),
        ("OR = { tag = GER tag = FRA }", "tag = FRA", COVERED),
        (
            "check_variable = { x > 5 }",
            "check_variable = { x > 8 }",
            COVERED,
        ),
        (
            "check_variable = { x > 5 }",
            "check_variable = { x = 6 }",
            COVERED,
        ),
        (
            "NOT = { check_variable = { x > 5 } }",
            "check_variable = { x = 5 }",
            COVERED,
        ),
        ("date > 2010.1.1", "date > 2010.1.1.5", COVERED),
        ("NOT = { tag = GER }", "tag = FRA", COVERED),
        (
            "NOT = { has_government = communism }",
            "has_government = democratic",
            COVERED,
        ),
        (
            "has_idea = idea_a",
            "my_trigger = yes has_idea = idea_a",
            COVERED,
        ),
        ("my_trigger = yes", "my_trigger = yes", SAME),
        (
            "add_to_temp_array = { x = 1 } has_idea = idea_a",
            "set_temp_variable = { x = 2 } has_idea = idea_a",
            SAME,
        ),
    ] {
        let found = second_branch(first, second);
        assert_eq!(found.as_deref(), Some(reason), "{first} / {second}");
    }
}

#[test]
fn a_branch_that_can_still_run_passes() {
    for (first, second) in [
        ("has_idea = idea_a", "has_idea = idea_b"),
        ("has_idea = idea_a", "FRA = { has_idea = idea_a }"),
        ("FRA = { has_war = yes }", "FRA = { has_war = no }"),
        ("FRA = { has_war = yes }", "GER = { has_war = yes }"),
        ("has_war = yes tag = GER", "has_war = yes"),
        ("tag = FRA", "OR = { tag = GER tag = FRA }"),
        ("check_variable = { x > 8 }", "check_variable = { x > 5 }"),
        ("check_variable = { x > 5 }", "check_variable = { y > 8 }"),
        ("check_variable = { x > y }", "check_variable = { x > z }"),
        ("date > 2010.1.1", "date < 2010.1.1"),
        ("NOT = { original_tag = GER }", "tag = FRA"),
        // An alias and `ROOT` may be the same country.
        ("NOT = { tag = GER }", "tag = ALI"),
        ("NOT = { tag = GER }", "tag = ROOT"),
        (
            "NOT = { has_government = communism }",
            "has_government = ROOT",
        ),
        // Whether this `NOT` rules out both is unclear.
        (
            "NOT = { has_idea = idea_a }",
            "NOT = { has_idea = idea_a has_idea = idea_b }",
        ),
        // The second time the answer may be another one.
        (
            "check_variable = { random < 0.5 }",
            "check_variable = { random < 0.5 }",
        ),
        (
            "check_variable = { x < random }",
            "check_variable = { x < random }",
        ),
        (
            "check_variable = { x > 5 }",
            "set_temp_variable = { x = y } check_variable = { x > 5 }",
        ),
        (
            "check_variable = { x > 5 }",
            "my_trigger = yes check_variable = { x > 5 }",
        ),
        (
            "is_in_array = { x = 1 }",
            "add_to_temp_array = { x = 1 } is_in_array = { x = 1 }",
        ),
        // A scripted trigger may read what was written for it.
        (
            "my_trigger = yes",
            "set_temp_variable = { x = 2 } my_trigger = yes",
        ),
        (
            "FRA = { my_trigger = yes }",
            "set_temp_variable = { x = 2 } FRA = { my_trigger = yes }",
        ),
        (
            "var:x = { has_war = yes }",
            "set_temp_variable = { x = FRA } var:x = { has_war = yes }",
        ),
        ("tag = var:x", "set_temp_variable = { x = FRA } tag = var:x"),
        (
            "check_expr = { value = x }",
            "set_temp_variable = { x = 2 } check_expr = { value = x }",
        ),
        ("", "has_idea = idea_a"),
        (
            "has_idea = idea_a } limit = { has_war = yes",
            "has_idea = idea_a",
        ),
    ] {
        assert_eq!(second_branch(first, second), None, "{first} / {second}");
    }
}

#[test]
fn earlier_branches_can_rule_out_a_later_one_together() {
    let found = findings(
        "e = {
	if = { limit = { has_idea = idea_a } }
	else_if = { limit = { NOT = { has_idea = idea_a } } }
	else_if = { limit = { has_idea = idea_b } }

	if = { limit = { check_variable = { x > 5 } } }
	else_if = { limit = { set_temp_variable = { x = 9 } has_idea = idea_a } }
	else_if = { limit = { check_variable = { x > 8 } } }

	if = { limit = { has_idea = idea_a } }
	else_if = { limit = { NOT = { has_idea = idea_a } NOT = { has_idea = idea_b } } }
	else_if = { limit = { NOT = { has_idea = idea_b } } }
	else = { a = yes }

	if = {
		limit = { date < 2015.11.29 }
		if = { limit = { date < 2017.11.1 } }
		else = { a = yes }
	}
}",
    );
    assert_eq!(
        found,
        [
            "4 This branch never runs, because an earlier branch always runs",
            &format!("12 This branch never runs, because {COVERED}"),
            "18 This branch never runs, because an earlier branch always runs",
        ]
    );
}

#[test]
fn a_branch_never_runs_when_it_contradicts_the_one_around_it() {
    let found = findings(
        "e = {
	if = {
		limit = { has_idea = idea_a date > 2010.1.1 }
		log = text
		hidden_effect = { if = { limit = { NOT = { has_idea = idea_a } } } }
		if = { limit = { NOT = { has_idea = idea_a } } }
		if = { limit = { date < 2009.1.1 } }
	}
	if = {
		limit = { has_idea = idea_a }
		remove_ideas = { idea_a }
		hidden_effect = { if = { limit = { NOT = { has_idea = idea_a } } } }
	}
	every_country = {
		limit = { has_idea = idea_a }
		if = { limit = { NOT = { has_idea = idea_a } } }
	}
	if = {
		limit = { has_idea = idea_a }
		FRA = { if = { limit = { NOT = { has_idea = idea_a } } } }
	}
	if = {
		limit = { has_idea = idea_a }
		if = { limit = { has_war = yes } remove_ideas = idea_a }
		if = { limit = { NOT = { has_idea = idea_a } } }
	}
	if = {
		limit = { tag = event_target:winner }
		random_country = { save_event_target_as = winner }
		if = { limit = { NOT = { tag = event_target:winner } } }
	}
}",
    );
    let message = "This branch never runs, because its condition contradicts the one around it";
    assert_eq!(
        found,
        [5, 7, 16].map(|line| format!("{line} {message}")),
        "an effect may have changed the ideas in lines 6, 12 and 25 and the target in line 30, \
         and line 20 is about France"
    );
}

#[test]
fn deeply_nested_conditions_do_not_take_forever() {
    let nested = |depth: usize, line: &str| {
        let (open, close) = ("AND = { ".repeat(depth), " }".repeat(depth));
        format!("{open}{line}{close}")
    };
    let conditions = |depth| {
        let other = nested(depth, "NOT = { has_idea = idea_a }");
        condition(&format!("{}\n{other}", nested(depth, "has_idea = idea_a")))
    };
    let never = "3 Together with the condition on line 2, this is never true";
    assert_eq!(conditions(4).as_deref(), Some(never));
    // Without a limit, this many levels would take about 10^17 steps.
    conditions(30);
}

#[test]
fn an_else_inside_of_its_if_runs_when_that_condition_is_not_true() {
    let found = findings(
        "e = {
	if = {
		limit = { has_idea = idea_a }
		a = yes
		else = { if = { limit = { has_idea = idea_a } } }
	}
	if = {
		limit = { has_idea = idea_a }
		else_if = { limit = { has_idea = idea_a } }
	}
	if = {
		limit = { has_idea = idea_a }
		if = { limit = { has_idea = idea_b } }
		a = yes
		else = { if = { limit = { has_idea = idea_a } } }
	}
}",
    );
    let message = format!("This branch never runs, because {SAME}");
    assert_eq!(found, [5, 9].map(|line| format!("{line} {message}")));
}

#[test]
fn a_branch_that_never_runs_is_reported_once_and_names_the_earlier_one() {
    let script = "e = {
	if = { limit = { has_idea = idea_a } }
	else_if = {
		limit = { has_idea = idea_a }
		if = { limit = { has_idea = idea_a } }
	}
}";
    let found = errors(script, "common/scripted_effects/a.txt", Game::Hoi4);
    let [error] = &found[..] else {
        panic!("{found:?}");
    };
    assert_eq!((error.line, error.col, error.end), (3, 1, Some((3, 8))));
    let related: Vec<_> = error
        .related
        .iter()
        .map(|r| (r.line, &*r.message))
        .collect();
    assert_eq!(related, [(2, "this branch")]);
}

/// The message for a condition with these lines.
fn condition(lines: &str) -> Option<String> {
    let found = findings(&format!(
        "e = {{ every_country = {{ limit = {{\n{lines}\n}} }} }}"
    ));
    assert!(found.len() < 2, "{found:?}");
    found.into_iter().next()
}

#[test]
fn conditions_that_contradict_each_other_are_never_true() {
    for lines in [
        "has_idea = idea_a\nNOT = { has_idea = idea_a }",
        "NOT = { has_idea = idea_a }\nAND = { has_war = yes has_idea = idea_a }",
        "has_war = yes\nhas_war = no",
        "tag = GER\ntag = FRA",
        "OR = { tag = GER tag = FRA }\ntag = ITA",
        "has_government = communism\nhas_government = democratic",
        "date > 2010.1.1\ndate < 2009.1.1",
        "check_variable = { x > 5 }\ncheck_variable = { x < 3 }",
    ] {
        let message = "3 Together with the condition on line 2, this is never true";
        assert_eq!(condition(lines).as_deref(), Some(message), "{lines}");
    }
}

#[test]
fn an_or_can_always_be_true() {
    for lines in [
        "OR = { has_idea = idea_a\nNOT = { has_idea = idea_a } }",
        "OR = { NOT = { tag = GER }\nNOT = { tag = FRA } }",
        "OR = { check_variable = { x > 3 }\ncheck_variable = { x < 5 } }",
    ] {
        let message = "3 Together with the condition on line 2, this is always true";
        assert_eq!(condition(lines).as_deref(), Some(message), "{lines}");
    }
}

#[test]
fn conditions_that_can_be_true_together_pass() {
    for lines in [
        "OR = { tag = GER tag = FRA }",
        "NOT = { tag = GER } NOT = { tag = FRA }",
        "NOT = { tag = GER tag = FRA }",
        "count_triggers = { amount = 1 tag = GER tag = FRA }",
        "tag = GER original_tag = FRA",
        "tag = GER tag = ALI",
        "tag = GER NOT = { tag = GER tag = FRA }",
        "OR = { check_variable = { x > 5 } check_variable = { x < 5 } }",
        "has_government = communism has_government = ROOT",
        "has_idea = idea_a FRA = { NOT = { has_idea = idea_a } }",
        "check_variable = { x > 5 } check_variable = { x < 8 }",
        "check_variable = { x > 5 } set_temp_variable = { x = 1 } check_variable = { x < 3 }",
        "check_variable = { x > 5 } my_trigger = yes check_variable = { x < 3 }",
        // The game leaves such a line out of its `OR`, as version 1.20.2 shows.
        "OR = { tag = GER set_temp_variable = { x = 5 } has_war = yes }",
        "set_temp_variable = { x = 5 } NOT = { OR = { set_temp_variable = { x = 5 } tag = GER } }",
        "set_temp_variable = { x = 1 } my_trigger = yes set_temp_variable = { x = 2 } my_trigger = no",
        // No trigger has this name.
        "my_modifier = yes my_modifier = no",
    ] {
        assert_eq!(condition(lines), None, "{lines}");
    }
}

#[test]
fn conditions_stand_in_many_blocks_but_only_in_hoi4() {
    let script = "e = { modifier = { factor = 0 date > 2010.1.1 date < 2009.1.1 } }";
    let path = "common/scripted_effects/a.txt";
    let found = errors(script, path, Game::Hoi4);
    let [error] = &found[..] else {
        panic!("{found:?}");
    };
    let message = "Together with the condition on line 1, this is never true";
    assert_eq!(error.message, message);
    assert_eq!((error.line, error.col), pos_of(script, "date <"));
    let first = &error.related[0];
    assert_eq!((first.line, first.col), pos_of(script, "date >"));
    assert!(errors(script, path, Game::Stellaris).is_empty());
}

#[test]
fn the_targets_of_an_ai_strategy_are_no_conditions() {
    let findings = |trigger: &str| {
        let script = format!(
            "s = {{ ai_strategy = {{ type = front_control tag = GER tag = FRA\n\
             country_trigger = {{ {trigger} }} }} }}"
        );
        let found = errors(&script, "common/ai_strategy/a.txt", Game::Hoi4);
        found.iter().map(|e| e.line).collect::<Vec<_>>()
    };
    assert!(findings("tag = GER").is_empty());
    assert_eq!(findings("tag = GER tag = FRA"), [2]);
}

#[test]
fn a_swap_removes_the_idea_that_its_condition_asks_for() {
    let found = findings(
        "e = {
	if = {
		limit = { has_idea = Idea_A }
		swap_ideas = { remove_idea = idea_b add_idea = idea_c }
	}
	else_if = {
		limit = { NOT = { has_idea = idea_b } }
		swap_ideas = { add_idea = idea_c remove_idea = Idea_B }
	}
	swap_ideas = { remove_idea = idea_a add_idea = idea_A }
}",
    );
    assert_eq!(
        found,
        [
            "4 This removes 'idea_b', but the condition asks for 'Idea_A'",
            "8 This removes 'Idea_B', but the condition says that the country lacks it",
            "10 'idea_a' is swapped for itself",
        ]
    );
}

#[test]
fn a_swap_that_can_be_meant_passes() {
    let found = findings(
        "e = {
	if = {
		limit = { has_idea = idea_a }
		swap_ideas = { remove_idea = IDEA_A add_idea = idea_c }
	}
	else = { swap_ideas = { remove_idea = idea_a add_idea = idea_b } }
	swap_ideas = { remove_idea = idea_a add_idea = idea_a days = 30 }
	if = {
		limit = { has_idea = idea_a has_war = yes }
		swap_ideas = { remove_idea = idea_b add_idea = idea_c }
	}
	if = {
		limit = { has_idea = idea_a }
		swap_ideas = { remove_idea = idea_b add_idea = idea_c }
		remove_ideas = idea_a
	}
	if = {
		limit = { has_idea = idea_b }
		if = {
			limit = { has_idea = idea_a }
			swap_ideas = { remove_idea = idea_b add_idea = idea_c }
		}
	}
	if = {
		limit = { has_idea = idea_a }
		swap_ideas = { remove_idea = unknown add_idea = idea_c }
	}
	if = {
		limit = { NOT = { has_idea = idea_a } }
		add_ideas = idea_a
		swap_ideas = { remove_idea = idea_a add_idea = idea_c }
	}
	if = {
		limit = { has_idea = idea_a }
		hidden_effect = { swap_ideas = { remove_idea = idea_b add_idea = idea_c } }
		remove_ideas = idea_a
	}
	# Shows a swap that is already done.
	effect_tooltip = {
		if = {
			limit = { has_idea = idea_c }
			swap_ideas = { remove_idea = idea_b add_idea = idea_c }
		}
	}
}",
    );
    assert_eq!(found, [""; 0]);
}
