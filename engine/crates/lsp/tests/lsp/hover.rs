use std::time::Duration;

use serde_json::{Value, json};

use crate::common::{
    DYNAMIC_RULES, GOTO_RULES, ServerBuilder, TestServer, bom, feature_request,
    feature_request_once, poll_until_attempts, wait_for_scan_release,
};

/// Build the fixtures for a localisation-hover test. Each localisation file
/// includes its language header and needs a BOM; the normal workspace scan
/// builds the index used by hover.
fn hover_builder(
    loc_files: &[(&str, &str)],
    script_rel: &str,
    script_text: &str,
    extra_init: Value,
) -> ServerBuilder {
    let mut builder = TestServer::builder()
        .rules(DYNAMIC_RULES)
        // Named scopes so the registry resolves `country` (HOI4 has no hardcoded
        // scope table); lets the hover surface the current scope context.
        .rules_file("scopes.cwt", "scopes = { country = { } state = { } }\n")
        .file(script_rel, script_text)
        // The workspace scan (which builds the loc index) early-returns when
        // there are no game files. Real mods always have some; drop a tiny one
        // so the scan runs even when the opened document is itself a .yml.
        .file("common/_scan_trigger.txt", "# scan trigger\n")
        .init_opts(extra_init);
    for (name, content) in loc_files {
        builder = builder.file(&format!("localisation/{name}"), bom(content));
    }
    builder
}

fn hover_server(
    loc_files: &[(&str, &str)],
    script_rel: &str,
    script_text: &str,
    extra_init: Value,
) -> TestServer {
    let mut server = hover_builder(loc_files, script_rel, script_text, extra_init).spawn();
    server.initialized();
    server
}

fn hover_at(server: &mut TestServer, rel_path: &str, line: u32, character: u32) -> String {
    let uri = server.uri(rel_path);
    let hover = server.request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character },
        }),
    );
    hover["contents"]["value"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

/// Hover at (line, character) in `rel_path` until the markdown contains `expect`,
/// or the attempts run out, and return the last markdown. A `null` hover means
/// the loc index is not built yet, so it reads as empty and the poll goes on.
fn hover_until(
    server: &mut TestServer,
    rel_path: &str,
    line: u32,
    character: u32,
    expect: &str,
) -> String {
    let mut last = String::new();
    let _ = poll_until_attempts(120, Duration::from_millis(500), || {
        last = hover_at(server, rel_path, line, character);
        last.contains(expect).then_some(())
    });
    last
}

fn hover_markdown(
    loc_files: &[(&str, &str)],
    script_rel: &str,
    script_text: &str,
    line: u32,
    character: u32,
    extra_init: Value,
) -> String {
    let mut server = hover_server(loc_files, script_rel, script_text, extra_init);
    server.open(script_rel, script_text);
    let hover = hover_until(&mut server, script_rel, line, character, "Localisation");
    server.stop();
    hover
}

/// Consume the scan started by this fixture or setting. The loading bar
/// goes off before the guard releases; consume the release marker too so
/// the following setting cannot race this scan into deferred revalidation.
fn wait_for_hover_settings_scan(server: &mut TestServer, setting: &str) {
    server.wait_for_scan_started(Duration::from_secs(30), setting);
    server.wait_for_scan_done();
    wait_for_scan_release(&server.scan_release_path());
}

#[test]
fn test_hover_shows_current_scope() {
    // Anything hovered inside a scoped block shows the current scope context,
    // independent of whether the rule declares a required scope. The decisions
    // file is country-scoped, so a trigger value there reads as `country`.
    let hover = hover_markdown(
        &[("test_l_english.yml", "l_english:\n my_focus:0 \"Focus\"\n")],
        "common/decisions/d.txt",
        "my_dec = {\n    allowed = {\n        has_completed_focus = my_focus\n    }\n}\n",
        2,
        32,
        serde_json::json!({}),
    );
    assert!(
        hover.contains("**Scope**: country"),
        "hover should surface the current scope, got: {hover}"
    );
}

#[test]
fn test_hover_nested_loc_key_in_yml() {
    // Hovering a `$MY_KEY$` reference inside a .yml loc value resolves to the
    // referenced loc entry's text (nested loc keys / dynamic bindings).
    let hover = hover_markdown(
        &[("test_l_english.yml", "l_english:\n MY_KEY:0 \"My Value\"\n")],
        "localisation/english/ref_l_english.yml",
        "\u{FEFF}l_english:\n OTHER:0 \"see $MY_KEY$\"\n",
        1,
        17,
        serde_json::json!({}),
    );
    assert!(
        hover.contains("My Value"),
        "hover on $MY_KEY$ should resolve to the loc entry text, got: {hover}"
    );
}

#[test]
fn test_hover_shows_localisation() {
    // A reference: the loc key appears as a leaf value (`name = my_idea`).
    let hover = hover_markdown(
        &[(
            "test_l_english.yml",
            "l_english:\n my_idea:0 \"My Awesome Idea\"\n",
        )],
        "common/countries/test.txt",
        "my_country = {\n    name = my_idea\n}\n",
        1,
        14,
        serde_json::json!({}),
    );
    assert!(
        hover.contains("Localisation"),
        "hover should include localisation section, got: {hover}"
    );
    assert!(
        hover.contains("My Awesome Idea"),
        "hover should include loc text, got: {hover}"
    );
    assert!(
        hover.contains("English"),
        "hover should include language label, got: {hover}"
    );
}

#[test]
fn test_loc_edit_updates_hover_without_a_rescan() {
    // #53 / #292: loc_text is patched on a loc didChange. A revert that only
    // rebuilt it on the workspace scan would keep serving the old hover.
    let loc_rel = "localisation/test_l_english.yml";
    let loc_old = "l_english:\n my_idea:0 \"Old Name\"\n other_idea:0 \"Other Text\"\n";
    let loc_new = "l_english:\n my_idea:0 \"New Name\"\n other_idea:0 \"Other Text\"\n";
    let script_rel = "common/countries/test.txt";
    let script_text = "my_country = {\n    name = my_idea\n    title = other_idea\n}\n";

    let mut server = hover_server(
        &[("test_l_english.yml", loc_old)],
        script_rel,
        script_text,
        json!({}),
    );
    server.wait_for_scan_done();
    server.open_and_wait(script_rel, script_text);

    let before = hover_until(&mut server, script_rel, 1, 14, "Old Name");
    assert!(
        before.contains("Old Name"),
        "scan-built loc_text must show the on-disk loc, got: {before}"
    );

    server.open_and_wait(loc_rel, loc_old);
    server.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": server.uri(loc_rel), "version": 2 },
            "contentChanges": [{ "text": loc_new }],
        }),
    );
    server.wait_for_diagnostics(loc_rel);

    let after = hover_until(&mut server, script_rel, 1, 14, "New Name");
    assert!(
        after.contains("New Name"),
        "a loc didChange must patch hover without a rescan, got: {after}"
    );
    assert!(
        !after.contains("Old Name"),
        "the pre-edit loc text must not linger after the patch, got: {after}"
    );

    let neighbour = hover_until(&mut server, script_rel, 2, 16, "Other Text");
    server.stop();
    assert!(
        neighbour.contains("Other Text"),
        "editing one key must leave an untouched key's hover alone, got: {neighbour}"
    );
}

#[test]
fn test_hover_idea_definition_shows_name_and_desc() {
    // A definition key: the idea token IS the loc key, with `<key>_desc` for the
    // description. Hover the key itself (not a value reference).
    let hover = hover_markdown(
        &[(
            "test_l_english.yml",
            "l_english:\n my_great_idea:0 \"Great Idea\"\n my_great_idea_desc:0 \"It is great.\"\n",
        )],
        "common/ideas/test.txt",
        "my_great_idea = {\n    cost = 5\n}\n",
        0,
        3,
        serde_json::json!({}),
    );
    assert!(
        hover.contains("Great Idea"),
        "hover on an idea key should show its name loc, got: {hover}"
    );
    assert!(
        hover.contains(r#"It is great\."#),
        "hover on an idea key should show its _desc loc, got: {hover}"
    );
}

#[test]
fn test_hover_value_field_previews_localisation() {
    // #317: a leaf whose right-hand is `value[...]` (e.g. a script variable
    // reference like `has_country_flag = "my_war_flag"`) must preview the
    // localisation the value resolves to, the same way a `name = my_idea`
    // (LocalisationField) reference does. The right-hand classification is
    // `VariableGetField("country_flag")` here, not the scalar/localisation path.
    let hover = hover_markdown(
        &[(
            "test_l_english.yml",
            "l_english:\n my_war_flag:0 \"War Flag\"\n",
        )],
        "common/decisions/test.txt",
        "my_dec = {\n    allowed = { has_country_flag = \"my_war_flag\" }\n    cost = 1\n}\n",
        1,
        36,
        serde_json::json!({}),
    );
    assert!(
        hover.contains("War Flag"),
        "hover on a value[...] flag must preview the loc key, got: {hover}"
    );
}

#[test]
fn test_hover_default_hides_other_languages() {
    // Default (hoverShowAllLanguages off): only the primary language is shown.
    let hover = hover_markdown(
        &[
            (
                "test_l_english.yml",
                "l_english:\n my_idea:0 \"English Name\"\n",
            ),
            (
                "test_l_french.yml",
                "l_french:\n my_idea:0 \"Nom Francais\"\n",
            ),
        ],
        "common/countries/test.txt",
        "my_country = {\n    name = my_idea\n}\n",
        1,
        14,
        serde_json::json!({}),
    );
    assert!(
        hover.contains("English Name"),
        "hover should show the primary (English) loc, got: {hover}"
    );
    assert!(
        !hover.contains("Nom Francais"),
        "hover should not show other languages by default, got: {hover}"
    );
}

#[test]
fn test_hover_show_all_languages_flag() {
    // With hoverShowAllLanguages on, every collected language is shown.
    let hover = hover_markdown(
        &[
            (
                "test_l_english.yml",
                "l_english:\n my_idea:0 \"English Name\"\n",
            ),
            (
                "test_l_french.yml",
                "l_french:\n my_idea:0 \"Nom Francais\"\n",
            ),
        ],
        "common/countries/test.txt",
        "my_country = {\n    name = my_idea\n}\n",
        1,
        14,
        serde_json::json!({ "hoverShowAllLanguages": true }),
    );
    assert!(
        hover.contains("English Name"),
        "hover should show English loc, got: {hover}"
    );
    assert!(
        hover.contains("Nom Francais"),
        "hover with the flag on should show French loc too, got: {hover}"
    );
}

#[test]
fn test_live_configuration_rebuilds_localisation_hover() {
    let script_rel = "common/countries/test.txt";
    let script = "my_country = {\n    name = my_idea\n}\n";
    let mut server = hover_builder(
        &[
            (
                "test_l_english.yml",
                "l_english:\n my_idea:0 \"English Name\"\n",
            ),
            (
                "test_l_french.yml",
                "l_french:\n my_idea:0 \"Nom Francais\"\n",
            ),
        ],
        script_rel,
        script,
        json!({ "localisationLanguages": ["English"] }),
    )
    .scan_release_marker()
    .spawn();
    server.initialized();
    wait_for_hover_settings_scan(&mut server, "the initial English index to start");
    server.open(script_rel, script);

    let initial = hover_at(&mut server, script_rel, 1, 14);
    assert!(
        initial.contains("English Name") && !initial.contains("Nom Francais"),
        "initial localisationLanguages should select English only, got: {initial}"
    );

    server.notify(
        "workspace/didChangeConfiguration",
        json!({ "settings": { "localisationLanguages": ["French"] } }),
    );
    wait_for_hover_settings_scan(&mut server, "the localisationLanguages rebuild to start");
    let french = hover_at(&mut server, script_rel, 1, 14);
    assert!(
        french.contains("Nom Francais") && !french.contains("English Name"),
        "changing localisationLanguages alone should select French only, got: {french}"
    );

    server.notify(
        "workspace/didChangeConfiguration",
        json!({ "settings": { "hoverShowAllLanguages": true } }),
    );
    wait_for_hover_settings_scan(&mut server, "the hoverShowAllLanguages rebuild to start");
    let all = hover_at(&mut server, script_rel, 1, 14);
    assert!(
        all.contains("English Name") && all.contains("Nom Francais"),
        "changing hoverShowAllLanguages alone should show both translations, got: {all}"
    );
    server.stop();
}

#[test]
fn test_cwt_hover_type_reference_describes_type() {
    let files = &[("extra/my.cwt", "my_block = {\n    slot = <focus>\n}\n")];
    let result = feature_request(
        GOTO_RULES,
        files,
        &["extra/my.cwt"],
        serde_json::json!({}),
        "extra/my.cwt",
        "textDocument/hover",
        serde_json::json!({ "position": { "line": 1, "character": 14 } }),
    );
    let md = result["contents"]["value"].as_str().unwrap_or("");
    assert!(
        md.contains("focus") && md.contains("type"),
        "hover must describe the type, got: {}",
        result
    );
    assert!(
        md.contains("common/national_focus"),
        "hover must list the type's path, got: {}",
        result
    );
}

fn cwt_reference_hover(rules: &str, reference: &str) -> String {
    let files = &[("extra/refs.cwt", reference)];
    let character = reference.find('[').expect("fixture bracket") + 1;
    let result = feature_request(
        rules,
        files,
        &["extra/refs.cwt"],
        json!({}),
        "extra/refs.cwt",
        "textDocument/hover",
        json!({ "position": { "line": 0, "character": character } }),
    );
    result["contents"]["value"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

#[test]
fn test_cwt_hover_enum_reports_empty_short_and_long_samples() {
    for (values, expected) in [
        ("", "No values."),
        ("plains forest", "Showing 2 of 2 values: plains, forest"),
        (
            "one two three four five six",
            "Showing 5 of 6 values: one, two, three, four, five",
        ),
    ] {
        let rules = format!("enums = {{ enum[terrain] = {{ {values} }} }}\n");
        let hover = cwt_reference_hover(&rules, "test = enum[terrain]\n");
        assert!(hover.contains(expected), "values {values:?}, got: {hover}");
        assert!(
            !hover.contains(", six"),
            "sixth value escaped the cap: {hover}"
        );
    }
}

#[test]
fn test_cwt_hover_single_alias_source_requires_a_definition() {
    let reference = "test = single_alias_right[example]\n";
    let known = cwt_reference_hover("single_alias[example] = { level = int }\n", reference);
    assert!(known.contains("**single_alias** `example`"), "got: {known}");
    assert!(known.contains("Reusable CWT rule"), "got: {known}");
    assert!(known.contains("r.cwt`:1"), "got: {known}");

    let unknown = cwt_reference_hover("types = { }\n", reference);
    assert!(
        unknown.contains("**single_alias** `example`") && !unknown.contains("defined in"),
        "unknown alias should not claim to have a source: {unknown}"
    );
}

#[test]
fn test_hover_on_a_scripted_effect_call_shows_its_comment_not_yes() {
    let files = [
        (
            "localisation/test_l_english.yml",
            "l_english:\n YES:0 \"Yes\"\n",
        ),
        (
            "common/scripted_effects/effects.txt",
            "# documented_effect\n# Purpose: Adds the change to the treasury\n# - change: the amount\ndocumented_effect = {\n}\n\n# Unrelated note\n\nplain_effect = {\n}\n",
        ),
        (
            "common/decisions/d.txt",
            "my_dec = {\n\tcomplete_effect = {\n\t\tdocumented_effect = yes\n\t\tplain_effect = yes\n\t}\n}\n",
        ),
    ];
    let hover = |line: u32, character: u32| {
        let result = feature_request_once(
            GOTO_RULES,
            &files,
            &[files[2].0],
            json!({}),
            files[2].0,
            "textDocument/hover",
            json!({ "position": { "line": line, "character": character } }),
        );
        result["contents"]["value"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };
    for character in [4, 24] {
        let md = hover(2, character);
        assert!(
            md.contains("Purpose\\: Adds the change to the treasury  \n\\- change\\: the amount"),
            "{character}: {md}"
        );
        assert!(!md.contains("Yes"), "{character}: {md}");
        assert!(
            !md.contains("documented\\_effect  \n"),
            "the name line is left out: {md}"
        );
    }
    let plain = hover(3, 4);
    assert!(
        !plain.contains("Unrelated"),
        "a comment past a blank line is not the doc: {plain}"
    );
    assert!(!plain.contains("Yes"), "{plain}");
}

#[test]
fn hover_on_a_constant_shows_its_value() {
    let rules = "types = { type[decision] = { path = \"game/common/decisions\" } }\n\
        decision = {\n\tcost = int\n\tpicks = { int }\n}\n";
    let script = "@cap = 5\nmy_dec = {\n\tcost = @cap\n\tpicks = { @cap }\n}\n@late = 9\n";
    let files = [
        ("common/decisions/a.txt", script),
        ("folder_without_rules/b.txt", script),
    ];
    for (file, _) in files {
        for (line, text) in script.lines().enumerate().skip(2).take(2) {
            let result = feature_request_once(
                rules,
                &files,
                &[file],
                json!({}),
                file,
                "textDocument/hover",
                json!({ "position": { "line": line, "character": text.find('@').unwrap() + 1 } }),
            );
            let md = result["contents"]["value"].as_str().unwrap_or_default();
            assert!(md.ends_with("`@cap` = `5`"), "{file}: {text}: {md}");
        }
    }
}
