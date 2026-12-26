//! Go to Definition on the names that script sets: variables, `@` constants, flags,
//! event targets and texts in `[...]`.

use serde_json::json;

use crate::common::{TestServer, feature_builder, feature_start, locations};

const RULES: &str = r#"
types = {
    type[scripted_effect] = { path = "game/common/scripted_effects" }
    type[game_rule] = { path = "game/common/game_rules" }
    type[defined_text] = { path = "game/common/scripted_localisation" name_field = name }
    type[icon] = { path = "game/gfx/icons" }
}
enums = {
    complex_enum[country_tags] = {
        path = "game/common/country_tags"
        start_from_root = yes
        name = { enum_name = scalar }
    }
}
values = {
    value[variable] = { id v actor }
}
links = {
    tag = { from_data = yes data_source = enum[country_tags] }
    var = { from_data = yes prefix = var: data_source = value[variable] }
    event_target = { from_data = yes prefix = event_target: data_source = value[event_target] }
}
scopes = { Country = { aliases = { country } } }
alias[effect:set_variable] = { value_set[variable] = scalar }
alias[effect:set_variable] = { var = value_set[variable] value = variable_field }
alias[effect:add_to_variable] = { value_set[variable] = variable_field }
alias[effect:set_temp_variable] = { value_set[variable] = variable_field }
alias[effect:for_each_loop] = {
    array = value[variable]
    value = value_set[variable]
    index = value_set[variable]
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:create_entity] = { id = value_set[entity_id] var = value_set[variable] }
alias[effect:set_country_flag] = value_set[country_flag]
alias[effect:set_country_flag] = { flag = value_set[country_flag] days = int }
alias[effect:save_event_target_as] = value_set[event_target]
alias[effect:create_template] = { name = value_set[division_template] }
alias[effect:log] = scalar
alias[effect:add_political_power] = variable_field
alias[effect:annex] = scope[country]
alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
alias[effect:if] = {
    limit = { alias_name[trigger] = alias_match_left[trigger] }
    alias_name[effect] = alias_match_left[effect]
}
alias[trigger:check_variable] = { scalar = scalar }
alias[trigger:has_country_flag] = value[country_flag]
alias[trigger:has_rule] = value[rule_option]
alias[trigger:has_template] = value[division_template]
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
game_rule = { option = { name = value_set[rule_option] } }
defined_text = { name = scalar text = { localization_key = scalar } }
icon = { }
"#;

const DEFINITIONS: &str = "common/scripted_effects/definitions.txt";
const USES: &str = "common/scripted_effects/uses.txt";
const LOCALISATION: &str = "localisation/english/uses_l_english.yml";

const DEFINITIONS_TEXT: &str = r#"@cost = 5
@shared = 1
define_effect = {
	set_variable = { kept = 1 }
	add_to_variable = { kept = 2 }
	add_to_variable = { only_grown = 3 }
	set_variable = { var = long_form value = 4 }
	set_variable = { global.world = 5 }
	set_variable = { list^0 = 6 }
	set_variable = { ROOT.list^1 = 7 }
	set_temp_variable = { passed_in = 8 }
	set_temp_variable = { nearby = 9 }
	set_country_flag = plain_flag
	set_country_flag = { flag = timed_flag days = 10 }
	set_country_flag = per_country_flag@ROOT # per_country_flag
	set_country_flag = one_country_flag@GER
	set_country_flag = dotted.1_flag
	set_country_flag = upper_flag
	save_event_target_as = my_target
	create_entity = { id = 11 }
	set_variable = { actor = 16 }
	set_temp_variable = { v = 17 }
	set_variable = { limit = 15 }
	create_template = { name = "1st Division (Mot.) 44" }
}
"#;

const USES_TEXT: &str = r#"@cost = 12
use_effect = {
	add_political_power = kept
	add_political_power = GER.kept
	add_political_power = only_grown
	add_political_power = long_form
	add_political_power = global.world
	add_political_power = list^0
	add_political_power = list^1
	add_political_power = list^2
	add_political_power = passed_in
	add_political_power = GER.id
	add_political_power = actor
	add_political_power = v
	add_political_power = @cost
	add_political_power = @shared
	add_political_power = GER
	set_variable = { copy = var:kept }
	set_temp_variable = { nearby = 13 }
	if = {
		limit = { check_variable = { nearby > 0 } has_country_flag = plain_flag }
		set_temp_variable = { nearby = 14 }
		add_political_power = nearby
	}
	for_each_loop = { value = in_loop index = i add_political_power = in_loop }
	if = { limit = { has_country_flag = timed_flag has_country_flag = per_country_flag@FROM } }
	if = { limit = { has_country_flag = per_country_flag@GER has_country_flag = one_country_flag@GER } }
	if = { limit = { has_country_flag = plain_flag@FROM } }
	if = { limit = { has_country_flag = dotted.1_flag has_rule = loud } }
	event_target:my_target = { add_political_power = 1 }
	if = { limit = { has_country_flag = Upper_Flag } annex = FROM }
	if = { limit = { has_template = "1st Division (Mot.) 44" } log = "no Division kept" }
	if = { limit = { has_country_flag = "division" has_country_flag = division has_rule = "" } }
}
"#;

const LOCALISATION_TEXT: &str = "\u{FEFF}l_english:
 used:0 \"[?kept] [?ROOT.kept|0] [?list^1] [state_text] [GER.GetName] kept\"
 division:0 \"Division\"
";

const FILES: &[(&str, &str)] = &[
    (DEFINITIONS, DEFINITIONS_TEXT),
    (USES, USES_TEXT),
    (LOCALISATION, LOCALISATION_TEXT),
    (
        "common/country_tags/tags.txt",
        "GER = \"countries/Germany.txt\"\n",
    ),
    ("gfx/icons/icons.txt", "GER = { }\n"),
    (
        "common/scripted_effects/language.txt",
        "from = { annex = GER }\n",
    ),
    (
        "common/game_rules/rules.txt",
        "# loud\nfirst = { option = { name = loud } }\nsecond = { option = { name = loud } }\n",
    ),
    (
        "common/scripted_localisation/texts.txt",
        "defined_text = { name = state_text text = { localization_key = used } }\n",
    ),
];

/// A server over the files above that says where a cursor in them leads.
struct Session(TestServer);

impl Session {
    fn start() -> Self {
        let builder = feature_builder(RULES, FILES, json!({}));
        Self(feature_start(builder, FILES, &[USES]))
    }

    /// The lines that Go to Definition opens from the cursor `|` in `place`, a piece of `file`.
    fn opens(&mut self, file: &str, place: &str) -> Vec<String> {
        self.lines("textDocument/definition", file, place)
    }

    /// The lines that `method` lists for the cursor `|` in `place`, a piece of `file`.
    fn lines(&mut self, method: &str, file: &str, place: &str) -> Vec<String> {
        let (_, text) = FILES.iter().find(|(rel, _)| *rel == file).expect(file);
        let start = text.find(&place.replace('|', "")).expect(place);
        let before = &text[..start + place.find('|').expect("a cursor")];
        let line_start = before.rfind('\n').map_or(0, |at| at + 1);
        let answer = self.0.request(
            method,
            json!({
                "textDocument": { "uri": self.0.uri(file) },
                "position": {
                    "line": before.matches('\n').count(),
                    "character": before[line_start..].chars().count(),
                },
                "context": { "includeDeclaration": false },
            }),
        );
        locations(&answer)
            .into_iter()
            .map(|(uri, line)| {
                let (_, text) = FILES
                    .iter()
                    .find(|(rel, _)| uri.ends_with(rel))
                    .expect(&uri);
                text.lines().nth(line as usize).unwrap().trim().to_string()
            })
            .collect()
    }
}

#[test]
fn a_variable_opens_what_sets_it() {
    let mut session = Session::start();
    let mut opens = |place: &str| session.opens(USES, place);
    let set = ["set_variable = { kept = 1 }"];
    assert_eq!(opens("add_political_power = ke|pt"), set, "not the add");
    assert_eq!(opens("GER.|kept"), set);
    assert_eq!(opens("var:kep|t"), set);
    assert_eq!(
        opens("only_|grown"),
        ["add_to_variable = { only_grown = 3 }"]
    );
    assert_eq!(
        opens("long_|form"),
        ["set_variable = { var = long_form value = 4 }"]
    );
    for place in ["global.wor|ld", "glo|bal.world"] {
        assert_eq!(opens(place), ["set_variable = { global.world = 5 }"]);
    }
    // The game provides these three, and script sets one of them as well. `id` in
    // `create_entity = { id = 11 }` names an entity.
    assert!(opens("GER.i|d").is_empty());
    assert!(opens("power = |v\n").is_empty());
    assert_eq!(opens("act|or"), ["set_variable = { actor = 16 }"]);
    assert!(opens("li|mit = {").is_empty(), "the rules give this key");
}

#[test]
fn an_array_entry_opens_what_sets_this_entry() {
    let mut session = Session::start();
    let mut opens = |place: &str| session.opens(USES, place);
    let (first, second) = (
        "set_variable = { list^0 = 6 }",
        "set_variable = { ROOT.list^1 = 7 }",
    );
    assert_eq!(opens("li|st^0"), [first]);
    assert_eq!(opens("list^|1"), [second]);
    assert_eq!(opens("li|st^2"), [first, second], "nothing sets entry 2");
}

#[test]
fn a_temporary_variable_opens_the_closest_set() {
    let mut session = Session::start();
    let mut opens = |place: &str| session.opens(USES, place);
    assert_eq!(
        opens("check_variable = { near|by"),
        ["set_temp_variable = { nearby = 13 }"]
    );
    assert_eq!(
        opens("add_political_power = near|by"),
        ["set_temp_variable = { nearby = 14 }"]
    );
    assert_eq!(
        opens("power = in_|loop"),
        ["for_each_loop = { value = in_loop index = i add_political_power = in_loop }"]
    );
    // Only a caller in another file sets it.
    assert_eq!(
        opens("passed|_in"),
        ["set_temp_variable = { passed_in = 8 }"]
    );
}

#[test]
fn a_constant_opens_the_definition_that_holds_in_the_file() {
    let mut session = Session::start();
    for place in ["power = @co|st", "power = |@cost"] {
        assert_eq!(session.opens(USES, place), ["@cost = 12"]);
    }
    assert_eq!(session.opens(USES, "@sha|red"), ["@shared = 1"]);
}

#[test]
fn flags_and_event_targets_open_the_effect_that_sets_them() {
    let mut session = Session::start();
    let mut opens = |place: &str| session.opens(USES, place);
    assert_eq!(
        opens("has_country_flag = plain|_flag"),
        ["set_country_flag = plain_flag"]
    );
    assert_eq!(
        opens("timed|_flag"),
        ["set_country_flag = { flag = timed_flag days = 10 }"]
    );
    assert_eq!(
        opens("per_country|_flag@FROM"),
        ["set_country_flag = per_country_flag@ROOT # per_country_flag"]
    );
    assert_eq!(
        opens("one_country|_flag@GER"),
        ["set_country_flag = one_country_flag@GER"]
    );
    // Nothing sets these two, but the other flag may be the one that is meant.
    assert_eq!(
        opens("per_country|_flag@GER"),
        ["set_country_flag = per_country_flag@ROOT # per_country_flag"]
    );
    assert_eq!(opens("plain|_flag@FROM"), ["set_country_flag = plain_flag"]);
    assert_eq!(
        opens("dotted.1|_flag"),
        ["set_country_flag = dotted.1_flag"]
    );
    assert_eq!(opens("Upper|_Flag"), ["set_country_flag = upper_flag"]);
    assert_eq!(
        opens("event_target:my_|target"),
        ["save_event_target_as = my_target"]
    );
    // Every rule with this option, not the comment above them.
    assert_eq!(
        opens("has_rule = lo|ud"),
        [
            "first = { option = { name = loud } }",
            "second = { option = { name = loud } }"
        ]
    );
}

#[test]
fn a_name_in_quotes_counts_as_a_whole() {
    let mut session = Session::start();
    let set = r#"create_template = { name = "1st Division (Mot.) 44" }"#;
    for place in [
        r#"has_template = "|1st Division (Mot.) 44""#,
        r#"has_template = "1st Div|ision (Mot.) 44""#,
        r#"has_template = "1st Division (Mot.|) 44""#,
        r#"has_template = "1st Division (Mot.) 4|4""#,
    ] {
        assert_eq!(session.opens(USES, place), [set], "{place}");
    }
    assert!(session.opens(USES, "no Division ke|pt").is_empty(), "text");

    // `division` is a localisation key as well, which a flag or a text can mention.
    let mut uses = |place: &str| session.lines("textDocument/references", USES, place);
    let whole = |line: &String| line.contains("1st Division (Mot.) 44");
    assert!(uses(r#"has_template = "1st Div|ision"#).iter().all(whole));
    for place in ["= \"divi|sion\"", "= divi|sion", "no Div|ision kept"] {
        let found = uses(place);
        let flags = found
            .iter()
            .filter(|line| line.contains("has_country_flag"));
        assert_eq!(flags.count(), 2, "{place}");
    }
}

#[test]
fn a_scope_opens_the_country_but_not_a_scope_word() {
    let mut session = Session::start();
    let mut opens = |place: &str| session.opens(USES, place);
    let tag = ["GER = \"countries/Germany.txt\""];
    assert_eq!(opens("GE|R.kept"), tag);
    assert_eq!(opens("power = GE|R\n"), tag, "not the icon");
    assert!(opens("annex = FR|OM").is_empty(), "not the scripted effect");
}

#[test]
fn a_bracketed_command_opens_its_variable_or_text() {
    let mut session = Session::start();
    let mut opens = |place: &str| session.opens(LOCALISATION, place);
    let set = ["set_variable = { kept = 1 }"];
    assert_eq!(opens("[?ke|pt]"), set);
    assert_eq!(opens("ROOT.ke|pt"), set);
    assert_eq!(opens("[?li|st^1]"), ["set_variable = { ROOT.list^1 = 7 }"]);
    assert_eq!(
        opens("[state|_text]"),
        ["defined_text = { name = state_text text = { localization_key = used } }"]
    );
    assert_eq!(opens("[GE|R"), ["GER = \"countries/Germany.txt\""]);
    assert!(opens(" ke|pt\"").is_empty(), "plain text names nothing");
}
