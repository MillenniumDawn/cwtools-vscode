//! One server process per shipped UI locale (#1453). The server's locale is a
//! process-global set at `initialize`, so each case spawns its own child and
//! reads what it says for itself: the scan's phase labels and a command reply
//! with a substituted argument. The expected text comes from the i18n tables.
//! This process never calls `set_locale`, so parallel tests cannot disturb it.

use cwtools_i18n::{Key, Locale, TRANSLATED, format_template, table};
use serde_json::{Value, json};

use crate::common::{EDITOR_RULES, TestServer};

/// The scan's phases in the order the progress bar reports them.
const PHASES: [Key; 6] = [
    Key::ProgressDiscover,
    Key::ProgressParse,
    Key::ProgressVanilla,
    Key::ProgressLocalisation,
    Key::ProgressValidate,
    Key::ProgressPublish,
];

/// `locale`'s text for `key`, or the English text where it has none.
fn text(locale: Locale, key: Key) -> &'static str {
    table(locale)
        .iter()
        .find(|(id, _)| *id == key.id())
        .map_or(key.en(), |(_, translated)| translated)
}

/// What a started server said for itself.
struct Said {
    phases: Vec<String>,
    reload: String,
}

/// A rules reload's reply, built the way the server builds it.
fn reload_text(locale: Locale) -> String {
    format_template(
        text(locale, Key::CommandRulesReloaded),
        &[text(locale, Key::StatusRevalidated)],
    )
}

/// Run the startup scan on `server` and record its phase labels, then reload the
/// rules for a reply that carries a substituted argument.
fn say(mut server: TestServer) -> Said {
    server.initialized();
    let mut phases: Vec<String> = Vec::new();
    server.read_until("the startup scan to finish", |frame| {
        if frame["method"] != "loadingBar" {
            return false;
        }
        if frame["params"]["enable"] == Value::Bool(false) {
            return true;
        }
        if let Some(label) = frame["params"]["value"].as_str()
            && phases.last().map(String::as_str) != Some(label)
        {
            phases.push(label.to_string());
        }
        false
    });
    let reload = server
        .request(
            "workspace/executeCommand",
            json!({ "command": "reloadrulesconfig", "arguments": [] }),
        )
        .as_str()
        .expect("reloadrulesconfig answers with a message")
        .to_string();
    Said { phases, reload }
}

fn builder() -> crate::common::ServerBuilder {
    TestServer::builder().rules_file("editor_rules.cwt", EDITOR_RULES)
}

/// A server whose `initialize` request carries `tag` in the protocol's `locale`
/// field, which is where the VS Code client puts the display language.
fn started_with_protocol_locale(tag: &str) -> TestServer {
    let mut server = builder().spawn_uninitialized();
    server.initialize_merging(json!({ "locale": tag }));
    server
}

fn assert_said_in(locale: Locale, said: &Said) {
    let tag = locale.tag();
    let expected_phases: Vec<&str> = PHASES.iter().map(|key| text(locale, *key)).collect();
    assert_eq!(
        said.phases, expected_phases,
        "{tag}: the scan's phase labels are not that locale's"
    );
    assert_eq!(
        said.reload,
        reload_text(locale),
        "{tag}: the rules reload reply is not that locale's"
    );
    assert!(
        !said.reload.contains("{}"),
        "{tag}: a placeholder was left unfilled in {:?}",
        said.reload
    );
}

#[test]
fn every_shipped_locale_answers_in_its_own_language() {
    for locale in TRANSLATED {
        let said = say(started_with_protocol_locale(locale.tag()));
        assert_said_in(*locale, &said);
        // An entry equal to the English text would pass the check above
        // without showing that a translation arrived.
        let replied = [&Key::CommandRulesReloaded, &Key::StatusRevalidated];
        for key in PHASES.iter().chain(replied) {
            assert_ne!(
                text(*locale, *key),
                key.en(),
                "{}: {} is untranslated, so the check above could not tell",
                locale.tag(),
                key.id()
            );
        }
    }
}

#[test]
fn an_unknown_locale_falls_back_to_english() {
    let said = say(started_with_protocol_locale("xx"));
    assert_said_in(Locale::En, &said);
}

#[test]
fn the_init_option_selects_the_locale_when_the_protocol_field_is_absent() {
    let server = builder().init_opts(json!({ "locale": "de" })).spawn();
    assert_said_in(Locale::De, &say(server));
}
