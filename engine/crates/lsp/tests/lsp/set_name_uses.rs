//! Find All References and Rename on the names that script sets: flags, variables, arrays and
//! event targets.

use std::collections::BTreeSet;
use std::ops::Range;

use serde_json::{Value, json};

use crate::common::{TestServer, feature_builder, feature_start};

const RULES: &str = r#"
types = {
    type[scripted_effect] = { path = "game/common/scripted_effects" }
    type[script_constant] = { path = "game/common/script_constants" }
    type[idea] = { path = "game/common/ideas" }
    type[decision] = { path = "game/common/decisions" skip_root_key = any }
    type[focus] = { path = "game/common/national_focus" name_field = id }
    type[event] = { path = "game/events" name_field = id }
    type[defined_text] = { path = "game/common/scripted_localisation" name_field = name }
}
enums = {
    complex_enum[country_tags] = {
        path = "game/common/country_tags"
        start_from_root = yes
        name = { enum_name = scalar }
    }
}
values = { value[variable] = { given_by_the_game } }
links = {
    tag = { from_data = yes data_source = enum[country_tags] }
    var = { from_data = yes prefix = var: data_source = value[variable] }
    event_target = { from_data = yes prefix = event_target: data_source = value[event_target] }
    global_event_target = { from_data = yes prefix = event_target: data_source = value[global_event_target] }
}
scopes = { Country = { aliases = { country } } }
alias[effect:set_variable] = { value_set[variable] = scalar }
alias[effect:set_variable] = { var = value_set[variable] value = variable_field }
alias[effect:add_to_array] = { value_set[array] = scalar }
alias[effect:set_country_flag] = value_set[country_flag]
alias[effect:set_state_flag] = value_set[state_flag]
alias[effect:set_global_flag] = value_set[global_flag]
alias[effect:set_cosmetic_tag] = value_set[cosmetic_tag]
alias[effect:save_event_target_as] = value_set[event_target]
alias[effect:save_global_event_target_as] = value_set[global_event_target]
alias[effect:add_political_power] = variable_field
alias[effect:add_manpower] = int
alias[effect:custom_effect_tooltip] = localisation
alias[effect:add_ideas] = <idea>
alias[effect:raw_effect] = { text = ignore_field }
alias[effect:for_loop] = { break = scalar alias_name[effect] = alias_match_left[effect] }
alias[effect:log] = scalar
alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
alias[effect:if] = {
    limit = { alias_name[trigger] = alias_match_left[trigger] }
    alias_name[effect] = alias_match_left[effect]
}
alias[trigger:check_variable] = { scalar = scalar }
alias[trigger:is_in_array] = { array = value[array] value = variable_field }
alias[trigger:has_country_flag] = value[country_flag]
alias[trigger:has_state_flag] = value[state_flag]
alias[trigger:has_global_flag] = value[global_flag]
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
idea = { cost = int }
decision = { cost = int }
focus = { id = localisation }
event = { id = scalar option = { name = localisation alias_name[effect] = alias_match_left[effect] } }
defined_text = { name = scalar text = { localization_key = scalar } }
"#;

const EFFECTS: &str = "common/scripted_effects/effects.txt";
const ENGLISH: &str = "localisation/english/texts_l_english.yml";
const GERMAN: &str = "localisation/german/texts_l_german.yml";

/// Between `‹` and `›` stands every use of a name that the tests look for, and between `«` and
/// `»` the key of the text that the game shows for it. The same word elsewhere is something else.
const FILES: &[(&str, &str)] = &[
    (
        EFFECTS,
        "set_names = {
	set_country_flag = ‹my_flag› # my_flag
	set_country_flag = ‹My_Flag› # My_Flag
	set_country_flag = my_flag_2
	if = { limit = { has_country_flag = seen.1[TYPE] } }
	set_global_flag = ‹world.1_flag›
	set_state_flag = ‹dug›
	set_variable = { ‹budget› = 1 }
	set_variable = { var = ‹budget› value = GER.‹budget› }
	set_variable = { copy = var:ROOT.‹budget› }
	set_variable = { ‹holder› = GER }
	set_variable = { copy = ‹holder›:‹budget› }
	add_to_array = { ‹members› = GER }
	add_to_array = { ROOT.‹members› = ‹budget› }
	save_event_target_as = ‹guest›
	save_global_event_target_as = ‹guest›
	save_global_event_target_as = ‹host›
	set_variable = { ‹a› = 2 }
}
",
    ),
    (
        "common/scripted_effects/closed.txt",
        "use_names = {
	if = {
		limit = {
			has_country_flag = ‹my_flag›
			has_state_flag = world.1_flag
			has_state_flag = ‹dug›
			has_global_flag = ‹world.1_flag›
			check_variable = { GER.‹budget› > ‹budget› }
			is_in_array = { array = GER.‹members› value = var:‹members›^0 }
			is_in_array = { array = \"[members.GetName]\" value = 1 }
		}
		add_political_power = ‹members›^‹a›
		add_political_power = [TAG].‹members›^[SLOT]
		add_political_power = members[SLOT]
		add_political_power = [TAG]members
		add_manpower = ‹budget›
		add_political_power = ‹pace›.‹a›
		add_political_power = constant:tempo.a.budget
		add_political_power = tempo.a
		custom_effect_tooltip = «my_flag»
		custom_effect_tooltip = game:budget
		event_target:‹guest› = { add_political_power = EVENT_TARGET:‹guest›.‹budget› }
		event_target:‹host› = { set_variable = { ‹pace› = GER } }
		var:ROOT.‹holder› = { add_manpower = 1 }
		var:‹holder›:‹pace› = { add_manpower = 1 }
		add_ideas = budget
		log = \"my_flag and budget are set\"
		for_loop = { break = stops set_variable = { stops = 1 } }
	}
}
",
    ),
    (
        "common/scripted_effects/only_scoped.txt",
        "only_scoped = { add_political_power = GER.‹budget› }\n",
    ),
    ("common/script_constants/tempo.txt", "tempo = { a = 1 }\n"),
    ("common/ideas/budget.txt", "budget = { cost = 1 }\n"),
    (
        "common/decisions/budget.txt",
        "economy = { budget = { cost = 1 } }\n",
    ),
    (
        "events/events.txt",
        "event = { id = my.1 option = { name = my.1.a set_variable = { ‹a› = 3 } } }\n",
    ),
    (
        "common/scripted_localisation/texts.txt",
        "defined_text = { name = members text = { localization_key = «my_flag» } }\n",
    ),
    (
        "common/country_tags/tags.txt",
        "GER = \"countries/Germany.txt\"\n",
    ),
    (
        ENGLISH,
        "\u{FEFF}l_english:
 «my_flag»: \"my_flag is [?‹my_flag›:days_left] days old, budget [?‹budget›|0]\"
 my.1.a: \"$«my_flag»$ [?GER.‹budget›] [?‹members›^0.GetName] [members] $my_flag_2$\"
 # my.2.a: \"$my_flag$ [?budget]\"
 my_flag_2: \"[‹guest›.GetName] [?ROOT.‹dug›:days] [Root.GetName] [?world.1_flag:days]\"
",
    ),
];

/// A language that the server does not load. A rename has to change it as well.
const GERMAN_TEXT: &str = "\u{FEFF}l_german:
 «my_flag»: \"$«my_flag»$ [?‹budget›] budget\"
";

fn all_files() -> impl Iterator<Item = (&'static str, &'static str)> {
    FILES.iter().copied().chain([(GERMAN, GERMAN_TEXT)])
}

fn plain(marked: &str) -> String {
    marked.replace(['‹', '›', '«', '»'], "")
}

/// The bytes of the marked places of `name` in `marked`, without the marks. `opens` has the
/// marks to look for.
fn marked(text: &str, name: &str, opens: &[char]) -> Vec<Range<usize>> {
    let marks = text.match_indices(opens);
    let places = marks.map(|(at, mark)| {
        let start = at + mark.len();
        start..start + text[start..].find(['›', '»']).expect("a closing mark")
    });
    places
        .filter(|place| text[place.clone()].eq_ignore_ascii_case(name))
        .collect()
}

/// A place in a file: its line and the UTF-16 column, both from 0.
type Place = (String, u32, u32);

fn places(name: &str, opens: &[char]) -> Vec<Place> {
    let mut places = Vec::new();
    for (rel, text) in FILES {
        for (line0, line) in text.trim_start_matches('\u{FEFF}').lines().enumerate() {
            for place in marked(line, name, opens) {
                let col = plain(&line[..place.start]).encode_utf16().count();
                places.push((rel.to_string(), line0 as u32, col as u32));
            }
        }
    }
    places
}

struct Session(TestServer);

impl Session {
    fn start(rules: &str) -> Self {
        let written: Vec<(&str, String)> =
            (all_files().map(|(rel, text)| (rel, plain(text)))).collect();
        let files: Vec<(&str, &str)> = (written.iter())
            .map(|(rel, text)| (*rel, text.as_str()))
            .collect();
        let builder = feature_builder(rules, &files, json!({}))
            .init_opts(json!({ "localisationLanguages": ["English"] }));
        Self(feature_start(builder, &files, &[EFFECTS]))
    }

    fn ask(&mut self, method: &str, (rel, line, character): &Place, extra: Value) -> Value {
        let mut params = json!({
            "textDocument": { "uri": self.0.uri(rel) },
            "position": { "line": line, "character": character },
            "context": { "includeDeclaration": true },
        });
        for (key, value) in extra.as_object().expect("an object") {
            params[key] = value.clone();
        }
        self.0.call(method, params)
    }

    fn open(&mut self, rel: &str) {
        let (_, text) = all_files().find(|(file, _)| *file == rel).expect(rel);
        self.0.open_and_wait(rel, &plain(text));
    }

    fn place(&self, uri: &str, range: &Value) -> Place {
        let (rel, _) = all_files()
            .find(|(rel, _)| uri == self.0.uri(rel))
            .expect(uri);
        let start = &range["start"];
        let number = |field: &str| start[field].as_u64().expect("a number") as u32;
        (rel.to_string(), number("line"), number("character"))
    }

    fn references(&mut self, from: &Place) -> BTreeSet<Place> {
        let answer = self.ask("textDocument/references", from, json!({}));
        let found = answer["result"].as_array().cloned().unwrap_or_default();
        let places: BTreeSet<_> = (found.iter())
            .map(|location| self.place(location["uri"].as_str().unwrap(), &location["range"]))
            .collect();
        assert_eq!(places.len(), found.len(), "a place comes twice: {answer}");
        places
    }

    /// The files as a rename to `new_name` leaves them, or its refusal.
    fn rename(&mut self, from: &Place, new_name: &str) -> Result<Vec<(String, String)>, String> {
        let answer = self.ask("textDocument/rename", from, json!({ "newName": new_name }));
        if let Some(message) = answer["error"]["message"].as_str() {
            return Err(message.to_string());
        }
        let changes = answer["result"]["changes"].as_object();
        let changes = changes.unwrap_or_else(|| panic!("no changes: {answer}"));
        let mut files: Vec<(String, String)> = all_files()
            .map(|(rel, text)| (rel.to_string(), plain(text)))
            .collect();
        for (uri, edits) in changes {
            let mut edits: Vec<_> = (edits.as_array().unwrap().iter())
                .map(|edit| (self.place(uri, &edit["range"]), edit))
                .collect();
            edits.sort_by(|a, b| b.0.cmp(&a.0));
            for ((rel, line0, start), edit) in edits {
                let end = edit["range"]["end"]["character"].as_u64().unwrap() as usize;
                let (_, text) = files.iter_mut().find(|(file, _)| *file == rel).unwrap();
                let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
                let line = &mut lines[line0 as usize];
                let bom = if line.starts_with('\u{FEFF}') { 3 } else { 0 };
                line.replace_range(bom + start as usize..bom + end, new_name);
                *text = lines.join("\n");
            }
        }
        Ok(files)
    }
}

#[test]
fn references_are_the_same_from_every_use() {
    const NAMES: [&str; 10] = [
        "my_flag",
        "world.1_flag",
        "dug",
        "budget",
        "holder",
        "members",
        "guest",
        "host",
        "a",
        "pace",
    ];
    let mut session = Session::start(RULES);
    // The first round has only the file with the effects open.
    for (rel, _) in FILES {
        session.open(rel);
        for name in NAMES {
            let expected: BTreeSet<Place> = places(name, &['‹', '«']).into_iter().collect();
            for from in places(name, &['‹']).iter().filter(|from| from.0 == *rel) {
                assert_eq!(session.references(from), expected, "{name} from {from:?}");
            }
        }
    }
}

/// The rules take any text for `break`, but it names the variable that ends the loop.
#[test]
fn a_variable_in_a_field_for_any_text_has_a_definition() {
    let mut session = Session::start(RULES);
    let (rel, text) = FILES[1];
    session.open(rel);
    let text = plain(text);
    let mut lines = text.lines().enumerate();
    let (line0, line) = lines.find(|(_, line)| line.contains("break")).unwrap();
    let (read, set) = (line.find("stops").unwrap(), line.rfind("stops").unwrap());
    let from = (rel.to_string(), line0 as u32, read as u32);
    let answer = session.ask("textDocument/definition", &from, json!({}));
    let found = &answer["result"][0];
    let place = session.place(found["uri"].as_str().expect("a file"), &found["range"]);
    assert_eq!(place, (rel.to_string(), line0 as u32, set as u32));
}

/// The rules of Stellaris and EU4 describe no prefixes. Event targets have theirs all the same,
/// and any other, such as the one in `trigger:budget`, comes before no variable.
#[test]
fn event_targets_have_a_prefix_without_any_links() {
    let (before, links) = RULES.split_once("links = {").expect("the links");
    let (_, after) = links.split_once("\n}").expect("their end");
    let mut session = Session::start(&format!("{before}{after}"));
    for name in ["guest", "host", "budget"] {
        let mut expected: BTreeSet<Place> = places(name, &['‹']).into_iter().collect();
        if name == "budget" {
            let (rel, line, col) = places("holder", &['‹']).swap_remove(1);
            assert!(expected.remove(&(rel, line, col + "holder:".len() as u32)));
        }
        let from = &places(name, &['‹'])[0];
        assert_eq!(session.references(from), expected, "{name}");
    }
}

#[test]
fn a_rename_changes_every_use_in_every_language() {
    let mut session = Session::start(RULES);
    for (name, new_name) in [
        ("my_flag", "renamed"),
        ("my_flag", "MY_flag"),
        ("world.1_flag", "renamed.2_flag"),
        ("budget", "renamed"),
        ("holder", "renamed"),
        ("guest", "renamed"),
        ("a", "renamed"),
    ] {
        let expected: Vec<(String, String)> = all_files()
            .map(|(rel, text)| {
                let mut renamed = text.to_string();
                for place in marked(text, name, &['‹', '«']).into_iter().rev() {
                    renamed.replace_range(place, new_name);
                }
                (rel.to_string(), plain(&renamed))
            })
            .collect();
        let from = &places(name, &['‹'])[0];
        assert_eq!(session.rename(from, new_name), Ok(expected), "{name}");
    }
}

#[test]
fn a_rename_starts_from_the_name_alone() {
    let mut session = Session::start(RULES);
    let mut range = |place: &str| {
        let (rel, text) = FILES[0];
        let (before, after) = place.split_once('|').expect("a cursor");
        let line0 = (text.lines())
            .position(|line| plain(line).contains(&format!("{before}{after}")))
            .expect(place);
        let line = plain(text.lines().nth(line0).unwrap());
        let col = line.find(&format!("{before}{after}")).unwrap() + before.len();
        let from = (rel.to_string(), line0 as u32, col as u32);
        let answer = session.ask("textDocument/prepareRename", &from, json!({}));
        let end = |field: &str| Some(answer["result"][field]["character"].as_u64()? as usize);
        Some(line[end("start")?..end("end")?].to_string())
    };
    for (place, name) in [
        ("GER.bud|get", "budget"),
        ("holder:|budget", "budget"),
        ("hol|der:budget", "holder"),
        ("ROOT.|members", "members"),
        ("world.1|_flag", "world.1_flag"),
        ("My_Flag| #", "My_Flag"),
    ] {
        assert_eq!(range(place).as_deref(), Some(name), "{place}");
    }
    for place in [
        "set_|country_flag = my_flag",
        "# My|_Flag",
        "= GE|R }",
        "se|en.1[TYPE]",
        "seen.|1[TYPE]",
    ] {
        assert_eq!(range(place), None, "{place}");
    }
}

/// Files whose names Rename has to leave alone. The base game sets the variable `vanilla_var`
/// and the flag `vanilla_flag`, and has the text `vanilla_text`.
const REFUSED: &str = "common/scripted_effects/refused.txt";
const REFUSED_FILES: &[(&str, &str)] = &[
    (
        REFUSED,
        "refused = {
	set_variable = { given_by_the_game = 1 }
	set_variable = { vanilla_var = 1 }
	set_country_flag = vanilla_flag
	set_country_flag = vanilla_text
	set_country_flag = met_@ROOT
	set_country_flag = met_GER
	set_country_flag = [TYPE]_talks
	set_country_flag = first_talks
	set_variable = { [TYPE]_cost = 1 }
	set_variable = { first_cost = 1 }
	set_country_flag = shared_text
	add_ideas = shared_text
	set_country_flag = a_focus
	set_variable = { in_raw = 1 }
	raw_effect = { text = { set_variable = { in_raw = 2 } } }
	set_variable = { in_unknown = 1 }
	some_new_effect = { in_unknown = 2 }
	set_variable = { filled_in = 1 }
	raw_effect = { text = { set_variable = { filled_in^[SLOT] = 2 } } }
	set_country_flag = met_by@[TAG]
	set_variable = { free = 1 }
	set_country_flag = free_flag
	set_country_flag = with_text
	set_cosmetic_tag = my_look
	set_variable = { stops = 1 }
	for_loop = { break = stops }
	set_country_flag = seen_GER
	if = { limit = { has_country_flag = seen_@ROOT } }
	set_variable = { untyped = 1 }
}
",
    ),
    ("common/untyped/file.txt", "thing = { value = untyped }\n"),
    ("common/ideas/shared.txt", "shared_text = { cost = 1 }\n"),
    (
        "common/national_focus/focus.txt",
        "focus = { id = a_focus }\n",
    ),
    (
        "common/country_tags/tags.txt",
        "GER = \"countries/Germany.txt\"\n",
    ),
    (
        "localisation/english/refused_l_english.yml",
        "\u{FEFF}l_english:\n shared_text: \"Shared\"\n a_focus: \"Focus\"\n with_text: \"Text\"\n taken: \"Taken\"\n",
    ),
];

#[test]
fn a_rename_that_would_miss_a_use_or_change_something_else_is_refused() {
    let builder = feature_builder(RULES, REFUSED_FILES, json!({}))
        .vanilla_file(
            "common/scripted_effects/vanilla.txt",
            "vanilla = { set_variable = { vanilla_var = 1 } set_country_flag = vanilla_flag }\n",
        )
        .vanilla_file(
            "localisation/english/vanilla_l_english.yml",
            "\u{FEFF}l_english:\n vanilla_text: \"Text\"\n",
        );
    let mut session = Session(feature_start(builder, REFUSED_FILES, &[REFUSED]));
    let (_, text) = REFUSED_FILES[0];
    let mut refusal = |name: &str, new_name: &str| {
        let start = text.find(name).expect(name);
        let (line0, line_start) = (
            text[..start].matches('\n').count(),
            text[..start].rfind('\n').map_or(0, |at| at + 1),
        );
        let from = (
            REFUSED.to_string(),
            line0 as u32,
            (start - line_start) as u32,
        );
        let answer = session.ask("textDocument/rename", &from, json!({ "newName": new_name }));
        let message = answer["error"]["message"].as_str();
        let message = message.unwrap_or_else(|| panic!("{name} to {new_name}: {answer}"));
        message.trim_start_matches("Rename cancelled: ").to_string()
    };
    for (name, expected) in [
        (
            "given_by_the_game",
            "the game uses 'given_by_the_game' as well",
        ),
        ("vanilla_var", "the game uses 'vanilla_var' as well"),
        ("vanilla_flag", "the game uses 'vanilla_flag' as well"),
        ("vanilla_text", "the game uses 'vanilla_text' as well"),
        (
            "met_@ROOT",
            "the game completes 'met_' with what follows its '@', and that name may be used \
             elsewhere",
        ),
        ("met_GER", "script also makes 'met_GER' from 'met_'"),
        (
            "first_talks",
            "script also makes 'first_talks' from '[TYPE]_talks'",
        ),
        (
            "first_cost",
            "script also makes 'first_cost' from '[type]_cost'",
        ),
        (
            "shared_text",
            "something else is called 'shared_text' too, and both show the same text",
        ),
        (
            "a_focus",
            "something else is called 'a_focus' too, and both show the same text",
        ),
        (
            "in_raw",
            "'in_raw' is in line 16 of common/scripted_effects/refused.txt too, and no rule \
             says what it is there",
        ),
        (
            "in_unknown",
            "'in_unknown' is in line 18 of common/scripted_effects/refused.txt too, and no rule \
             says what it is there",
        ),
        (
            "filled_in",
            "'filled_in' is in line 20 of common/scripted_effects/refused.txt too, and no rule \
             says what it is there",
        ),
        (
            "met_by",
            "the game completes 'met_by' with what follows its '@', and that name may be used \
             elsewhere",
        ),
        (
            "stops",
            "'stops' is in line 27 of common/scripted_effects/refused.txt too, and no rule \
             says what it is there",
        ),
        ("seen_GER", "script also reads 'seen_GER' as 'seen_@...'"),
        (
            "untyped",
            "'untyped' is in line 1 of common/untyped/file.txt too, and no rule says what it \
             is there",
        ),
    ] {
        assert_eq!(refusal(name, "renamed"), expected);
    }
    let letters = "replacement name must be letters, digits and underscores";
    for (name, new_name, expected) in [
        ("free ", "two words", letters),
        ("free ", "GER.free", letters),
        ("free ", "12", letters),
        ("free ", "in_raw", "'in_raw' already exists"),
        ("free ", "vanilla_var", "'vanilla_var' already exists"),
        (
            "free ",
            "given_by_the_game",
            "'given_by_the_game' already exists",
        ),
        ("free_flag", "met_GER", "'met_GER' already exists"),
        ("free ", "Root", "'Root' means something else in script"),
        ("free ", "GER", "'GER' means something else in script"),
        ("free ", "global", "'global' means something else in script"),
        ("free_flag", "yes", "'yes' means something else in script"),
        (
            "with_text",
            "taken",
            "localisation key 'taken' already exists",
        ),
    ] {
        assert_eq!(refusal(name, new_name), expected, "{name} to {new_name}");
    }
}
