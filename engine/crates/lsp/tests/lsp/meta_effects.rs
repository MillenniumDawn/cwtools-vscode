//! The text of a `meta_effect` or `meta_trigger`: it is script like any other, except for its
//! `[NAME]`s, which the fields next to it fill in.

use std::ops::Range;

use serde_json::{Value, json};

use crate::common::{TestServer, feature_builder, feature_start};

const RULES: &str = r#"
types = {
    type[scripted_effect] = { path = "game/common/scripted_effects" }
    type[idea] = { path = "game/common/ideas" }
    type[scripted_loc] = { name_field = "name" path = "game/common/scripted_localisation" }
}
### Gives an idea.
alias[effect:add_ideas] = <idea>
alias[effect:log] = scalar
alias[effect:if] = {
    limit = { alias_name[trigger] = alias_match_left[trigger] }
    alias_name[effect] = alias_match_left[effect]
}
alias[effect:meta_effect] = {
    text = ignore_field
    scalar = scalar
}
alias[trigger:has_idea] = <idea>
alias[trigger:meta_trigger] = {
    text = ignore_field
    scalar = scalar
}
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
idea = { cost = int }
scripted_loc = { name = scalar }
"#;

const EFFECTS: &str = "common/scripted_effects/effects.txt";
const IDEAS: &str = "common/ideas/ideas.txt";
const IDEAS_TEXT: &str = "some_idea = { cost = 1 }\nother_idea = { cost = 2 }\n";
const TEXTS: &str = "common/scripted_localisation/texts.txt";
const TEXTS_TEXT: &str = "defined_text = { name = my_text }\n";

/// Between `«` and `»` stands the field `IDEA` of the first block, and between `‹` and `›` each
/// place that it fills in. Any other `IDEA` is something else.
const TWO_BLOCKS: &str = r#"effects = {
	meta_effect = {
		text = {
			add_ideas = [LEVEL]_[‹IDEA›] # [IDEA]
			if = { limit = { has_idea = "ä#[‹Idea›]" } [‹IDEA›] = { add_ideas = [LATER] } }
			add_ideas = IDEA
		}
		debug = yes
		«IDEA» = some
		LEVEL = 2
		UNUSED = 3
	}
	if = {
		limit = { meta_trigger = { IDEA = [IDEA] text = { has_idea = [IDEA] } } }
		add_ideas = [IDEA]
	}
}
"#;

/// Only what is in the text gets filled in.
const ON_ONE_LINE: &str = r#"effects = {
	if = { limit = { meta_trigger = { «IDEA» = [IDEA] text = { has_idea = [‹IDEA›] } KIND = [IDEA] } } }
}
"#;

/// The game fills in the outer text first, with everything that is in the block inside.
const NESTED: [&str; 2] = [
    r#"effects = {
	meta_effect = {
		text = {
			meta_effect = {
				text = { add_ideas = [‹IDEA›] add_ideas = [INNER] }
				INNER = "[‹IDEA›]"
				IDEA = other
			}
		}
		«IDEA» = some
	}
}
"#,
    r#"effects = {
	meta_effect = {
		text = { meta_effect = { text = { add_ideas = [‹INNER›] } «INNER» = "[IDEA]" } }
		IDEA = some
	}
}
"#,
];

fn plain(marked: &str) -> String {
    marked.replace(['‹', '›', '«', '»'], "")
}

fn start(text: &str) -> TestServer {
    let files = [(EFFECTS, text), (IDEAS, IDEAS_TEXT), (TEXTS, TEXTS_TEXT)];
    let builder = feature_builder(RULES, &files, json!({}));
    feature_start(builder, &files, &[EFFECTS])
}

/// A line and the UTF-16 columns of a name in it, all from 0.
type Place = (u32, Range<u32>);

/// The places that `open` marks in a text.
fn places(marked: &str, open: char) -> Vec<Place> {
    let mut places = Vec::new();
    for (line0, line) in marked.lines().enumerate() {
        for (at, _) in line.match_indices(open) {
            let (name, _) = line[at + open.len_utf8()..]
                .split_once(['›', '»'])
                .expect("a closing mark");
            let start = plain(&line[..at]).encode_utf16().count() as u32;
            places.push((line0 as u32, start..start + name.len() as u32));
        }
    }
    places
}

/// The line and the UTF-16 column of the first `word` in a text.
fn place_of(text: &str, word: &str) -> (u32, u32) {
    let (before, _) = text.split_once(word).expect(word);
    let line = before.rsplit('\n').next().expect("a line");
    let line0 = before.matches('\n').count();
    (line0 as u32, line.encode_utf16().count() as u32)
}

fn as_place(range: &Value) -> Place {
    let number = |end: &str, field: &str| range[end][field].as_u64().expect("a number") as u32;
    assert_eq!(range["start"]["line"], range["end"]["line"]);
    let columns = number("start", "character")..number("end", "character");
    (number("start", "line"), columns)
}

fn ask(server: &mut TestServer, method: &str, place: (u32, u32), extra: Value) -> Value {
    let mut params = json!({
        "textDocument": { "uri": server.uri(EFFECTS) },
        "position": { "line": place.0, "character": place.1 },
    });
    for (key, value) in extra.as_object().expect("an object") {
        params[key] = value.clone();
    }
    server.call(&format!("textDocument/{method}"), params)
}

/// The definition of what is at a place in the open file, where it has to be as well.
fn definition(server: &mut TestServer, place: (u32, u32)) -> Vec<Place> {
    let answer = ask(server, "definition", place, json!({}));
    locations(server, &answer)
}

fn references(server: &mut TestServer, place: (u32, u32), with_definition: bool) -> Vec<Place> {
    let context = json!({ "context": { "includeDeclaration": with_definition } });
    let answer = ask(server, "references", place, context);
    locations(server, &answer)
}

fn locations(server: &TestServer, answer: &Value) -> Vec<Place> {
    let uri = server.uri(EFFECTS);
    let locations = answer["result"].as_array().cloned().unwrap_or_default();
    locations
        .iter()
        .map(|location| {
            assert_eq!(location["uri"], json!(uri), "{answer}");
            as_place(&location["range"])
        })
        .collect()
}

#[test]
fn a_name_in_brackets_belongs_to_the_field_next_to_the_text() {
    for marked in [TWO_BLOCKS, ON_ONE_LINE, NESTED[0], NESTED[1]] {
        let mut server = start(&plain(marked));
        let (field, uses) = (places(marked, '«'), places(marked, '‹'));
        let all = [&field[..], &uses[..]].concat();
        for (line, columns) in &all {
            let is_field = field.contains(&(*line, columns.clone()));
            // On the brackets as well, where the name has some.
            let margin = u32::from(!is_field);
            for column in [columns.start - margin, columns.end + margin] {
                let at = (*line, column);
                let from = format!("from {at:?} in {marked}");
                let server = &mut server;
                assert_eq!(definition(server, at), field, "{from}");
                assert_eq!(references(server, at, true), all, "{from}");
                assert_eq!(references(server, at, false), uses, "{from}");

                let marks = ask(server, "documentHighlight", at, json!({}));
                let marks: Vec<_> = (marks["result"].as_array().expect("highlights").iter())
                    .map(|mark| (as_place(&mark["range"]), mark["kind"].as_u64()))
                    .collect();
                let (read, write) = (Some(2), Some(3));
                let expected: Vec<_> = (field.iter().map(|place| (place.clone(), write)))
                    .chain(uses.iter().map(|place| (place.clone(), read)))
                    .collect();
                assert_eq!(marks, expected, "{from}");

                let range = ask(server, "prepareRename", at, json!({}));
                assert_eq!(as_place(&range["result"]), (*line, columns.clone()));
                let answer = ask(server, "rename", at, json!({ "newName": "NEW_1" }));
                let edits = &answer["result"]["changes"][server.uri(EFFECTS)];
                let edits: Vec<_> = (edits.as_array().unwrap_or_else(|| panic!("{answer}")))
                    .iter()
                    .map(|edit| (as_place(&edit["range"]), edit["newText"].as_str()))
                    .collect();
                let expected: Vec<_> = (all.iter())
                    .map(|place| (place.clone(), Some("NEW_1")))
                    .collect();
                assert_eq!(edits, expected, "{from}");
            }
        }
        server.stop();
    }
}

#[test]
fn a_new_name_has_to_be_free_and_fit_in_the_brackets() {
    let mut server = start(&plain(TWO_BLOCKS));
    let (line, columns) = places(TWO_BLOCKS, '«').remove(0);
    let mut refusal = |new_name: &str| {
        let extra = json!({ "newName": new_name });
        let answer = ask(&mut server, "rename", (line, columns.start), extra);
        answer["error"]["message"].as_str().map(str::to_string)
    };
    for new_name in ["", "two words", "a.b", "[NEW]"] {
        let message = refusal(new_name).expect(new_name);
        assert!(message.contains("letters, digits and underscores"));
    }
    // Another field, one that is still to come, and what the block reads itself.
    for new_name in ["level", "LATER", "Text", "debug"] {
        let message = refusal(new_name).expect(new_name);
        assert!(message.contains(&format!("already has a '{new_name}'")));
    }
    for new_name in ["idea", "IDEA_2"] {
        assert_eq!(refusal(new_name), None);
    }
    server.stop();
}

/// Outside of a text, and in it without the brackets, `IDEA` is a word like any other. So is a
/// field that the text does not use.
#[test]
fn a_name_means_nothing_outside_of_the_brackets() {
    let text = plain(TWO_BLOCKS);
    let mut server = start(&text);
    let places = [places(TWO_BLOCKS, '«'), places(TWO_BLOCKS, '‹')].concat();
    for (line0, line) in (0u32..).zip(text.lines()) {
        for (column, _) in line.match_indices("IDEA") {
            let start = line[..column].encode_utf16().count() as u32;
            if places.contains(&(line0, start..start + 4)) {
                continue;
            }
            let at = (line0, start);
            let found = [
                definition(&mut server, at),
                references(&mut server, at, true),
            ];
            for place in found.concat() {
                assert!(!places.contains(&place), "{place:?} from {at:?}");
            }
        }
    }
    for word in ["debug", "UNUSED", "some"] {
        let at = place_of(&text, word);
        let answer = ask(&mut server, "prepareRename", at, json!({}));
        assert_eq!(answer["result"], Value::Null, "{word}");
    }
    server.stop();
}

/// `[my_text]` in a message is a text that script defines. No field fills it in.
#[test]
fn a_name_without_a_field_is_a_word_like_any_other() {
    let text = "effects = {\n\tmeta_effect = {\n\t\ttext = { log = \"[my_text]\" }\n\t}\n}\n";
    let mut server = start(text);
    let at = place_of(text, "my_text");
    let answer = ask(&mut server, "definition", at, json!({}));
    let uri = json!(server.uri(TEXTS));
    assert_eq!(answer["result"][0]["uri"], uri, "{answer}");
    server.stop();
}

#[test]
fn hovering_shows_the_rule_and_what_the_game_fills_in() {
    let mut server = start(&plain(TWO_BLOCKS));
    let mut hover = |(line, columns): &Place, back: u32| {
        let at = (*line, columns.start - back);
        let answer = ask(&mut server, "hover", at, json!({}));
        let text = answer["result"]["contents"]["value"].as_str();
        text.unwrap_or_default().to_string()
    };
    let value = "`IDEA` = `some`";
    for place in places(TWO_BLOCKS, '‹') {
        let text = hover(&place, 0).to_uppercase();
        assert!(text.contains(&value.to_uppercase()), "{place:?}: {text}");
    }
    let field = &places(TWO_BLOCKS, '«')[0];
    assert!(!hover(field, 0).contains(value), "the field says so itself");
    let first = &places(TWO_BLOCKS, '‹')[0];
    let effect = hover(first, "add_ideas = [LEVEL]_[".len() as u32);
    assert!(effect.contains("Gives an idea."), "{effect}");
    server.stop();
}

/// What completion offers at the `|` in the block of a meta effect: each label with the text
/// that it puts there.
fn offered(block: &str) -> Vec<(String, String)> {
    let (before, after) = block.split_once('|').expect("a cursor");
    let start_of_block = "effects = {\n\tmeta_effect = {\n";
    let mut server = start(&format!("{start_of_block}{before}{after}\n\t}}\n}}\n"));
    let line = start_of_block.lines().count() + before.matches('\n').count();
    let column = before.rsplit('\n').next().expect("a line").len();
    let answer = ask(
        &mut server,
        "completion",
        (line as u32, column as u32),
        json!({}),
    );
    server.stop();
    let items = answer["result"]["items"].as_array().cloned();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    (items.unwrap_or_default().iter())
        .map(|item| (text(&item["label"]), text(&item["textEdit"]["newText"])))
        .collect()
}

fn labels(items: &[(String, String)]) -> Vec<&str> {
    items.iter().map(|(label, _)| &**label).collect()
}

#[test]
fn completion_offers_the_names_in_brackets() {
    let item = |label: &str, text: &str| (label.to_string(), text.to_string());
    for (value, expected) in [
        ("[|", vec![item("IDEA", "IDEA]"), item("LEVEL", "LEVEL]")]),
        ("[|]", vec![item("IDEA", "IDEA"), item("LEVEL", "LEVEL")]),
        ("[IDEA]_[l|", vec![item("LEVEL", "LEVEL]")]),
        ("\"[i|DEA]\"", vec![item("IDEA", "IDEA")]),
    ] {
        let block = format!("text = {{ add_ideas = {value} }}\nIDEA = a\nLEVEL = 2\ndebug = yes");
        assert_eq!(offered(&block), expected, "{value}");
    }
    for block in [
        "text = { add_ideas = [ROOT.| }\nIDEA = some",
        "text = { add_ideas = | }\nIDEA = some",
        "text = { add_ideas = [IDEA] }\nIDEA = [|",
        "text = { add_ideas = [IDEA] }\nLEVEL = |",
    ] {
        let items = offered(block);
        assert!(!labels(&items).contains(&"IDEA"), "{block}: {items:?}");
    }
    // Outside of a meta effect a `[` changes nothing.
    let items = offered("text = { }\n}\nadd_ideas = [|\nmeta_effect = {\ntext = { }");
    assert!(labels(&items).contains(&"some_idea"), "{items:?}");
}

#[test]
fn completion_offers_the_fields_that_the_text_needs() {
    // A name in quotes is mostly a command, as in a text of the localisation.
    let text =
        "text = { add_ideas = [IDEA]_[LEVEL] add_ideas = [idea]_[KIND] log = \"[GetYear]\" }";
    for block in [
        format!("{text}\n|\nLEVEL = 2"),
        format!("{text}\nLEVEL = 2\nK|"),
        format!("|\n{text}\nlevel = 2"),
    ] {
        let items = offered(&block);
        let fields: Vec<_> = (items.iter())
            .filter(|(label, _)| !["text", "alias_name[effect]"].contains(&&**label))
            .map(|(label, text)| (&**label, &**text))
            .collect();
        assert_eq!(
            fields,
            [("IDEA", "IDEA = "), ("KIND", "KIND = ")],
            "{block}"
        );
    }
    assert_eq!(labels(&offered("|")), ["text"]);
    let items = offered("text = {\nadd_ideas = [IDEA]\n|\n}");
    let labels = labels(&items);
    assert!(labels.contains(&"add_ideas"), "{labels:?}");
    assert!(!labels.contains(&"IDEA"), "{labels:?}");
}

/// A rename that left the uses in a text behind would break them.
#[test]
fn the_text_counts_for_the_names_in_it() {
    let text = "effects = {\n\tmeta_effect = {\n\t\ttext = { add_ideas = some_idea }\n\t}\n}\n";
    let mut server = start(text);
    let column = "\t\ttext = { add_ideas = ".len() as u32;
    let answer = ask(&mut server, "definition", (2, column), json!({}));
    assert_eq!(answer["result"][0]["uri"], json!(server.uri(IDEAS)));

    server.open_and_wait(IDEAS, IDEAS_TEXT);
    let answer = server.call(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": server.uri(IDEAS) },
            "position": { "line": 0, "character": 0 },
            "newName": "new_idea",
        }),
    );
    let edits = &answer["result"]["changes"][server.uri(EFFECTS)];
    let place = (2, column..column + "some_idea".len() as u32);
    assert_eq!(as_place(&edits[0]["range"]), place, "{answer}");
    server.stop();
}
