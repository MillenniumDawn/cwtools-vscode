//! What the exported profile says about the validation paths an editor uses
//! (#1391): each stage once, its trigger and outcome, nothing when profiling is off.

use std::time::{Duration, Instant};

use cwtools_test_support::{UNUSED_THINGS, UNUSED_USERS, unused_rules};

use crate::common::{
    TestServer, WATCHED_QUIET, loc, poll_until, storm_base, storm_builder, storm_start,
    watched_changes,
};

const THINGS_REL: &str = "common/things/a.txt";
const USERS_REL: &str = "common/users/b.txt";

/// A server whose `thing` type is `should_be_used`, so every script validation
/// tracks uses. The startup scan has finished and the profile is on.
fn tracking_server() -> TestServer {
    storm_start(
        storm_base()
            .rules_file("r.cwt", &unused_rules(true))
            .file(THINGS_REL, UNUSED_THINGS)
            .file(USERS_REL, UNUSED_USERS),
    )
}

/// The close lines of spans called `name`, with the context of the spans around
/// them, leaving out the close of any span nested inside one. A close line reads
/// `parent{fields}:name{fields}: target: close time.busy=...`.
fn closes<'a>(log: &'a str, name: &str) -> Vec<&'a str> {
    let opener = format!("{name}{{");
    log.lines()
        .filter_map(|line| line.split_once(": close time.busy=").map(|(head, _)| head))
        .filter(|head| {
            let Some((context, _target)) = head.rsplit_once(": ") else {
                return false;
            };
            context.rfind(&opener).is_some_and(|at| {
                context[..at].ends_with([' ', ':']) && !context[at..].contains("}:")
            })
        })
        .collect()
}

/// Poll the exported profile until `ready` accepts it.
fn profile_where(server: &mut TestServer, ready: impl Fn(&str) -> bool) -> String {
    let found = poll_until(
        Instant::now() + Duration::from_secs(15),
        Duration::from_millis(100),
        || {
            let log = server.profiling_log();
            ready(&log).then_some(log)
        },
    );
    found.unwrap_or_else(|| {
        let log = server.profiling_log();
        panic!("the profile never showed the expected spans: {log}")
    })
}

/// What `after` added to `before`: the profile only ever grows.
fn added<'a>(after: &'a str, before: &str) -> &'a str {
    after
        .strip_prefix(before)
        .expect("the exported profile is append-only")
}

#[test]
fn test_debounced_edit_is_profiled_once_per_stage() {
    let mut server = tracking_server();
    server.open_and_wait(USERS_REL, UNUSED_USERS);
    let before = server.profiling_log();

    server.change(USERS_REL, 2, "a_user = { uses = lone_thing }\n");
    let after = profile_where(&mut server, |log| {
        closes(log, "debounced_validate")
            .iter()
            .any(|run| run.contains("version=2"))
    });
    server.stop();

    let edit = added(&after, &before);
    let runs = closes(edit, "parse_and_validate");
    assert_eq!(runs.len(), 1, "one validation per edit: {edit}");
    assert!(runs[0].contains(r#"trigger="didChange""#), "{}", runs[0]);
    assert!(runs[0].contains(r#"outcome="complete""#), "{}", runs[0]);

    // The edit used the tracking variant, which had no span of its own before.
    let validated = closes(edit, "validate_prepared");
    assert_eq!(validated.len(), 1, "one rule pass per edit: {edit}");
    assert!(validated[0].contains("tracked=true"), "{}", validated[0]);
    assert!(
        validated[0].contains(r#"outcome="complete""#),
        "{}",
        validated[0]
    );
    assert!(
        validated[0].contains(r#"trigger="didChange""#),
        "the rule pass must sit under the edit's validation: {}",
        validated[0]
    );
    assert_eq!(
        closes(edit, "index_parsed_file").len(),
        1,
        "one index replacement per edit: {edit}"
    );

    // Per-block and per-leaf spans stay at trace, off in an info profile.
    for inner in [
        "validate_leaf",
        "count_and_validate_children",
        "validate_alias_usage",
    ] {
        assert!(!edit.contains(inner), "{inner} must not reach info: {edit}");
    }
}

#[test]
fn test_watched_localisation_change_is_profiled_once() {
    let rel = "localisation/watched_l_english.yml";
    let mut server = storm_start(storm_builder().file(rel, loc(" W_KEY:0 \"one\"\n")));
    let uri = server.uri(rel);
    let before = server.profiling_log();

    server.write_file(rel, loc(" W_KEY:0 \"two\"\n"));
    server.send(&watched_changes(&[uri]));
    server.drain_after_first(WATCHED_QUIET, Duration::from_secs(10));
    let after = server.profiling_log();
    server.stop();

    let watched = added(&after, &before);
    let runs = closes(watched, "parse_and_validate");
    assert_eq!(runs.len(), 1, "one validation per watched file: {watched}");
    assert!(runs[0].contains(r#"trigger="watched""#), "{}", runs[0]);
    assert!(runs[0].contains(r#"outcome="complete""#), "{}", runs[0]);
    // A localisation file is neither indexed as script nor run through the rule engine.
    assert!(closes(watched, "index_parsed_file").is_empty(), "{watched}");
    assert!(closes(watched, "validate_prepared").is_empty(), "{watched}");
}

#[test]
fn test_edits_leave_the_profile_empty_when_profiling_is_off() {
    let mut server = TestServer::builder()
        .rules_file("r.cwt", &unused_rules(true))
        .vanilla()
        .file(THINGS_REL, UNUSED_THINGS)
        .file(USERS_REL, UNUSED_USERS)
        .env_remove("RUST_LOG")
        .env_remove("CWTOOLS_PROFILE")
        .spawn();
    server.initialized();
    server.wait_for_scan_done();
    server.open_and_wait(USERS_REL, UNUSED_USERS);

    server.change(USERS_REL, 2, "a_user = { not_a_field = 1 }\n");
    // The edit's own diagnostics prove its validation ran.
    server.read_until("diagnostics for the edit", |frame| {
        frame["method"] == "textDocument/publishDiagnostics"
            && frame["params"]["uri"]
                .as_str()
                .is_some_and(|uri| uri.ends_with("b.txt"))
            && frame["params"]["diagnostics"]
                .as_array()
                .is_some_and(|diagnostics| !diagnostics.is_empty())
    });
    let profile = server.profiling_log();
    server.stop();
    let stderr = server.stderr_text();

    assert_eq!(
        profile, "",
        "no subscriber is installed, so nothing is kept"
    );
    assert!(
        !stderr.contains("close time.busy"),
        "no span output may reach stderr: {stderr}"
    );
}
