//! HOI4 events that show a text of another event, or one text twice (CW123).

use cwtools_localization::{LocIndex, LocService};
use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, indexed, pos_of, ruleset, validate_with};

const RULES: &str = r#"
types = { type[event] = { path = "game/events" name_field = "id" } }
event = { id = scalar }
"#;

/// Other events of the mod, whose texts an event may show by mistake.
const EVENTS: (&str, &str, &str) = (
    "file://events.txt",
    "events/events.txt",
    "country_event = { id = my_event.1 } country_event = { id = my_event.21 }
    country_event = { id = older_event.12 } country_event = { id = other.7 }
    news_event = { id = my.news.storm } news_event = { id = news.1.my }",
);

/// The CW123 of a file at `path`, when the texts `names` exist.
fn errors(script: &str, names: &[&str], path: &str, game: Game) -> Vec<ValidationError> {
    let mut yml = "l_english:\n".to_string();
    for name in names {
        yml += &format!(" {name}: \"text\"\n");
    }
    let service = LocService::from_files(vec![("a_l_english.yml".to_string(), yml)]);
    let texts = LocIndex::build(&service);
    let (table, ruleset) = ruleset(RULES);
    let index = indexed(&ruleset, &table, &[EVENTS]);
    let opts = Opts {
        path,
        game: Some(game),
        type_index: Some(&index),
        loc_index: Some(&texts),
        ..Opts::DEFAULT
    };
    let mut errors = validate_with(&table, &ruleset, script, &opts);
    errors.retain(|e| e.code == Some("CW123"));
    errors
}

/// The names that a file in `events` should show instead, in the order of its lines.
fn meant(script: &str, names: &[&str]) -> Vec<String> {
    errors(script, names, "events/a.txt", Game::Hoi4)
        .iter()
        .map(|e| e.fix.as_ref().expect("a fix").edits[0].replacement.clone())
        .collect()
}

const NONE: [&str; 0] = [];

#[test]
fn a_text_of_another_event_is_reported() {
    let script = "country_event = {\n\tid = my_event.2\n\toption = { name = my_event.1.a }\n}\n";
    let found = errors(script, &["my_event.2.a"], "events/a.txt", Game::Hoi4);
    let [error] = &found[..] else {
        panic!("{found:?}");
    };
    assert_eq!(
        error.message,
        "This is a text of another event, and no event in this file uses 'my_event.2.a'"
    );
    assert_eq!((error.line, error.col), pos_of(script, "my_event.1.a"));
    assert_eq!(error.end, Some(pos_of(script, " }\n}")));
    assert!(error.related.is_empty());
}

#[test]
fn titles_descriptions_and_options_are_checked() {
    let script = r#"
country_event = {
	id = my_event.2
	title = my_event.1.t
	desc = { text = my_event.1.d trigger = { tag = GER } }
	desc = { text = my_event.1.d_other trigger = { NOT = { tag = GER } } }
	option = { name = "my_event.1.a" }
	option = { name = { text = older_event.12.b trigger = { tag = GER } } }
}
"#;
    let names = [
        "my_event.2.t",
        "my_event.2.d",
        "my_event.2.d_other",
        "my_event.2.a",
        "my_event.2.b",
    ];
    assert_eq!(
        meant(script, &names),
        [
            "my_event.2.t",
            "my_event.2.d",
            "my_event.2.d_other",
            "\"my_event.2.a\"",
            "my_event.2.b"
        ]
    );
}

#[test]
fn a_text_without_a_better_one_passes() {
    let event = |text: &str| {
        format!(
            "country_event = {{ id = my_event.2 title = my_event.2.t option = {{ name = {text} }} }}"
        )
    };
    let names = ["my_event.2.t", "my_event.2.a"];
    // No event is called `my_mod_event.2`: a mod may name the texts of its own copy like this.
    for text in [
        "my_event.1.b",
        "my_event.2.a",
        "my_mod_event.2.a",
        "fine",
        "generic.ok",
        "a.1",
    ] {
        assert_eq!(meant(&event(text), &names), NONE, "{text}");
    }
    let used = "\ncountry_event = { id = my_event.3 immediate = { custom_effect_tooltip = \"My_event.2.a\" } }";
    assert_eq!(meant(&(event("my_event.1.a") + used), &names), NONE);
}

#[test]
fn only_events_of_hoi4_are_checked() {
    let script = "country_event = { id = my_event.2 title = my_event.1.t }";
    let count = |path, game| errors(script, &["my_event.2.t"], path, game).len();
    assert_eq!(count("events/a.txt", Game::Hoi4), 1);
    assert_eq!(count("common/ideas/a.txt", Game::Hoi4), 0);
    assert_eq!(count("events/a.txt", Game::Stellaris), 0);
}

#[test]
fn an_event_may_have_a_name_instead_of_a_number() {
    let script = "news_event = { id = my.news.panda title = my.News.storm.t desc = news.1.my.d }";
    assert_eq!(meant(script, &["my.news.panda.t"]), ["my.News.panda.t"]);
}

#[test]
fn another_namespace_is_replaced_by_the_one_of_the_event() {
    let script = "country_event = { id = GER_event.2 desc = other.7.d }";
    assert_eq!(meant(script, &["ger_event.2.d"]), ["GER_event.2.d"]);
}

#[test]
fn the_namespace_keeps_the_spelling_of_the_text() {
    let script = |id: &str| {
        format!("country_event = {{ id = {id} title = My_event.2.t desc = My_event.1.d }}")
    };
    let names = ["my_event.2.t", "my_event.2.d", "my_event.21.d"];
    assert_eq!(meant(&script("my_event.2"), &names), ["My_event.2.d"]);
    // `my_event.2` is another event than `my_event.21`.
    assert_eq!(meant(&script("my_event.21"), &names), ["My_event.21.d"]);
    let other = "country_event = { id = my_event.2 desc = my_event.21.d }";
    assert_eq!(meant(other, &names), ["my_event.2.d"]);
    let twice = "country_event = { id = my_event.2 title = my_event.2.t desc = My_event.2.t }";
    assert_eq!(meant(twice, &names), ["My_event.2.d"]);
}

fn options(texts: &[&str]) -> String {
    let options: String = texts
        .iter()
        .map(|text| format!("\toption = {{ name = my_event.1.{text} }}\n"))
        .collect();
    format!("country_event = {{\n\tid = my_event.1\n{options}}}\n")
}

#[test]
fn a_repeated_option_text_is_reported() {
    let script = options(&["a", "c", "a"]);
    let found = errors(&script, &["my_event.1.b"], "events/a.txt", Game::Hoi4);
    let [error] = &found[..] else {
        panic!("{found:?}");
    };
    assert_eq!(
        error.message,
        "This event has the same text above, and no event in this file uses 'my_event.1.b'"
    );
    assert_eq!(error.line, 5);
    let [same] = &error.related[..] else {
        panic!("{:?}", error.related);
    };
    assert_eq!(same.message, "the same text");
    assert_eq!((same.line, same.col), pos_of(&script, "my_event.1.a"));
}

#[test]
fn the_next_free_text_of_a_series_is_meant() {
    let names = [
        "my_event.1.b",
        "my_event.1.c",
        "my_event.1.o2",
        "my_event.1.oB",
    ];
    let meant = |texts: &[&str]| meant(&options(texts), &names);
    assert_eq!(meant(&["a", "a", "a"]), ["my_event.1.b", "my_event.1.c"]);
    assert_eq!(meant(&["a", "b", "b"]), ["my_event.1.c"]);
    assert_eq!(meant(&["o1", "o1"]), ["my_event.1.o2"]);
    assert_eq!(meant(&["oA", "oA"]), ["my_event.1.oB"]);
    // The next one is used, or doesn't exist.
    assert_eq!(meant(&["a", "a", "b"]), NONE);
    assert_eq!(meant(&["c", "c"]), NONE);
    assert_eq!(meant(&["z", "z"]), NONE);
    assert_eq!(meant(&["9", "9"]), NONE);
    assert_eq!(meant(&["é", "é"]), NONE);
}

#[test]
fn a_repeated_description_is_reported() {
    let event = |title: &str, texts: [&str; 2]| {
        let [first, second] = texts
            .map(|text| format!("desc = {{ text = my_event.1.{text} trigger = {{ tag = GER }} }}"));
        format!("country_event = {{ id = my_event.1 title = {title} {first} {second} }}")
    };
    let names = ["my_event.1.d2", "my_event.1.e"];
    let title = "my_event.1.t";
    assert_eq!(
        meant(&event(title, ["d1", "d1"]), &names),
        ["my_event.1.d2"]
    );
    // `e` is the text of an option.
    assert_eq!(meant(&event(title, ["d", "d"]), &names), NONE);
}

#[test]
fn a_description_with_the_text_of_the_title_is_reported() {
    let script = "country_event = { id = my_event.1 title = my_event.1.t desc = my_event.1.t }";
    let both = ["my_event.1.d", "my_event.1.desc"];
    assert_eq!(meant(script, &both), ["my_event.1.d"]);
    assert_eq!(meant(script, &both[1..]), ["my_event.1.desc"]);
    assert_eq!(meant(script, &["my_event.1.u"]), NONE);
    let script = script.replace("1.t", "1.name");
    assert_eq!(meant(&script, &both), ["my_event.1.desc"]);
    assert_eq!(meant(&script, &both[..1]), ["my_event.1.d"]);
    let option =
        "country_event = { id = my_event.1 title = my_event.1.t option = { name = my_event.1.t } }";
    assert_eq!(meant(option, &["my_event.1.d", "my_event.1.u"]), NONE);
}
