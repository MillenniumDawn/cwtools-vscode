use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn script_hover_does_not_hold_the_async_worker() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::Duration;

    use tower_lsp::lsp_types::{TextDocumentIdentifier, TextDocumentPositionParams, Url};

    let backend = crate::testing::test_backend();
    backend.state.hover_debug.store(true, Ordering::Relaxed);
    let text = "spriteType = { texturefile = \"thing.dds\" }\n";
    let uri =
        Url::from_file_path(cwtools_test_support::abs("mod/gfx/hover.gfx")).expect("document uri");
    let ast = cwtools_parser::parser::parse_string(text, &backend.state.string_table);
    backend
        .state
        .documents
        .lock()
        .open(
            uri.to_string(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from(text),
                ast: Some(Arc::new(ast)),
                ast_version: Some(1),
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();

    let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let state = Arc::clone(&backend.state);
    let holder = std::thread::spawn(move || {
        let _guard = state.loc_text.write();
        locked_tx.send(()).expect("lock-ready receiver");
        // The timeout releases a broken request without relying on its blocked runtime.
        release_rx.recv_timeout(Duration::from_secs(5))
    });
    locked_rx.await.expect("localisation lock held");

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let hover = tokio::spawn(async move {
        started_tx.send(()).expect("request-start receiver");
        backend
            .hover_impl(HoverParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri },
                    position: Position::new(0, 34),
                },
                work_done_progress_params: Default::default(),
            })
            .await
    });
    started_rx.await.expect("hover started");
    let progress = tokio::spawn(async move { release_tx.send(()) });
    let result = hover.await.expect("hover task");
    assert!(
        holder.join().expect("lock holder").is_ok(),
        "the async worker could not release the lock while hover was running"
    );
    progress
        .await
        .expect("progress task")
        .expect("lock release");

    let hover = result
        .expect("hover request")
        .expect("a hover on a script leaf");
    let HoverContents::Markup(content) = hover.contents else {
        panic!("expected Markdown hover");
    };
    assert!(
        content.value.contains("thing.dds"),
        "resolved hover markdown: {}",
        content.value
    );
}

#[test]
fn localisation_hover_text_drops_colour_codes_and_line_escapes() {
    assert_eq!(
        plain_loc_text(r"§GCrimea§! falls.\n\n§YHint:§! hold it"),
        "Crimea falls. Hint: hold it"
    );
    assert_eq!(
        plain_loc_text(r"[669.GetName] \\ path"),
        r"[669.GetName] \\ path"
    );
}

#[test]
fn test_hover_type_ref() {
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "ethos".to_string(),
            value: "my_ethos".to_string(),
        },
        &ReferenceHint::TypeRef {
            type_name: "ethoses".to_string(),
            value: "my_ethos".to_string(),
        },
        None,
        None,
        &[],
        ScopeTable::default(),
        true,
        None,
    );
    assert!(md.contains("Type reference"), "got: {}", md);
    assert!(md.contains("my_ethos"), "got: {}", md);
    assert!(md.contains("ethoses"), "got: {}", md);
}

#[test]
fn test_hover_type_ref_prefers_subtype_display_name() {
    let rs = crate::testing::ruleset_with_subtype("event", "country", Some("Country Event"));
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "add_ideas".to_string(),
            value: "my_event".to_string(),
        },
        &ReferenceHint::TypeRef {
            type_name: "event.country".to_string(),
            value: "my_event".to_string(),
        },
        None,
        None,
        &[],
        ScopeTable::default(),
        true,
        Some(&rs),
    );
    assert!(md.contains("event.Country Event"), "got: {}", md);
    assert!(!md.contains("`event.country`"), "got: {}", md);
}

#[test]
fn test_hover_type_ref_unchanged_without_display_name() {
    let rs = crate::testing::ruleset_with_subtype("event", "country", None);
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "add_ideas".to_string(),
            value: "my_event".to_string(),
        },
        &ReferenceHint::TypeRef {
            type_name: "event.country".to_string(),
            value: "my_event".to_string(),
        },
        None,
        None,
        &[],
        ScopeTable::default(),
        true,
        Some(&rs),
    );
    assert!(md.contains("`event.country`"), "got: {}", md);
}

#[test]
fn test_hover_default_hides_classification() {
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "ethos".to_string(),
            value: "my_ethos".to_string(),
        },
        &ReferenceHint::TypeRef {
            type_name: "ethoses".to_string(),
            value: "my_ethos".to_string(),
        },
        None,
        Some("Pick an ethos"),
        &["country".to_string()],
        ScopeTable::default(),
        false,
        None,
    );
    assert!(!md.contains("Type reference"), "should hide debug: {}", md);
    assert!(md.contains("Pick an ethos"), "got: {}", md);
    assert!(md.contains("Required scopes"), "got: {}", md);
}

#[test]
fn test_hover_enum_ref() {
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "kind".to_string(),
            value: "alpha".to_string(),
        },
        &ReferenceHint::EnumRef {
            enum_name: "my_enum".to_string(),
            value: "alpha".to_string(),
        },
        None,
        None,
        &[],
        ScopeTable::default(),
        true,
        None,
    );
    assert!(md.contains("Enum value"), "got: {}", md);
    assert!(md.contains("alpha"), "got: {}", md);
    assert!(md.contains("my_enum"), "got: {}", md);
}

#[test]
fn test_hover_unknown_falls_back_to_raw() {
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "foo".to_string(),
            value: "bar".to_string(),
        },
        &ReferenceHint::Unknown,
        None,
        None,
        &[],
        ScopeTable::default(),
        true,
        None,
    );
    assert!(md.contains("foo") && md.contains("bar"), "got: {}", md);
}

#[test]
fn test_hover_with_rule_description() {
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "kind".to_string(),
            value: "alpha".to_string(),
        },
        &ReferenceHint::EnumRef {
            enum_name: "my_enum".to_string(),
            value: "alpha".to_string(),
        },
        None,
        Some("The kind of this thing"),
        &["country".to_string()],
        ScopeTable::default(),
        false,
        None,
    );
    assert!(md.contains("The kind of this thing"), "got: {}", md);
    assert!(md.contains("Required scopes"), "got: {}", md);
}

#[test]
fn test_hover_shows_current_scope() {
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "set_country_flag".to_string(),
            value: "my_flag".to_string(),
        },
        &ReferenceHint::Unknown,
        Some("effect"),
        None,
        &[],
        ScopeTable {
            current: Some("country"),
            ..Default::default()
        },
        false,
        None,
    );
    assert!(md.contains("**Scope**: country"), "got: {}", md);
    assert!(!md.contains("**Root**"), "got: {}", md);
    assert!(!md.contains("**Prev**"), "got: {}", md);
    assert!(!md.contains("**From**"), "got: {}", md);
}

#[test]
fn test_hover_shows_related_scopes() {
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "set_country_flag".to_string(),
            value: "my_flag".to_string(),
        },
        &ReferenceHint::Unknown,
        Some("effect"),
        None,
        &[],
        ScopeTable {
            current: Some("state"),
            root: Some("country"),
            prev: Some("unit_leader"),
            from: &["combat".to_string(), "operation".to_string()],
            resolved: None,
        },
        false,
        None,
    );
    assert!(md.contains("**Scope**: state"), "got: {}", md);
    assert!(md.contains("**Root**: country"), "got: {}", md);
    assert!(md.contains("**Prev**: unit_leader"), "got: {}", md);
    assert!(md.contains("**From**: combat"), "got: {}", md);
    assert!(md.contains("**From.From**: operation"), "got: {}", md);
}

#[test]
fn doc_comment_above_takes_the_block_that_touches_the_definition() {
    let text = "# Unrelated\n\n# my_effect\n#####\n# Effect: my_effect\n# Purpose: does it\n#\tParameters:\nmy_effect = {\n";
    assert_eq!(
        doc_comment_above(text, 8, "my_effect"),
        ["Purpose: does it", "Parameters:"]
    );
    assert!(doc_comment_above("# note\n\nx = {\n", 3, "x").is_empty());
    assert!(doc_comment_above("my_effect = {\n", 1, "my_effect").is_empty());
    let long = "# line\n".repeat(40) + "big = {\n";
    assert_eq!(doc_comment_above(&long, 41, "big").len(), DOC_COMMENT_LINES);
}

#[test]
fn yes_no_and_numbers_are_not_looked_up_as_localisation() {
    for value in ["yes", "no", "YES", "50", "-4", "0.5"] {
        assert!(is_literal_value(value), "{value}");
        let mut md = String::new();
        append_localisation(
            &mut md,
            &PositionElement::Leaf {
                key: "my_effect".to_string(),
                value: value.to_string(),
            },
            &loc_map_with(&[
                ("yes", "Yes"),
                ("no", "No"),
                ("50", "Fifty"),
                ("-4", "x"),
                ("0.5", "y"),
            ]),
            false,
        );
        assert!(md.is_empty(), "{value}: {md}");
    }
    for value in ["yes_please", "my_flag", "1936.1.1.12", "-", ""] {
        assert!(!is_literal_value(value), "{value}");
    }
}

#[test]
fn test_hover_separates_sections() {
    // #38: a horizontal rule divides description, required scope, and the
    // current-scope table so they don't read as one run-on block.
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "set_country_flag".to_string(),
            value: "my_flag".to_string(),
        },
        &ReferenceHint::Unknown,
        Some("effect"),
        Some("Sets a flag"),
        &["country".to_string()],
        ScopeTable {
            current: Some("country"),
            root: None,
            prev: None,
            from: &[],
            resolved: None,
        },
        false,
        None,
    );
    assert!(
        md.contains("---"),
        "expected a section separator, got: {}",
        md
    );
}

#[test]
fn test_hover_resolved_scope_line() {
    // #37: when a resolved/target scope is supplied and differs from the
    // current scope, a `Resolves to` line is shown.
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "owner".to_string(),
            value: String::new(),
        },
        &ReferenceHint::Unknown,
        None,
        None,
        &[],
        ScopeTable {
            current: Some("state"),
            root: None,
            prev: None,
            from: &[],
            resolved: Some("country"),
        },
        false,
        None,
    );
    assert!(md.contains("**Resolves to**: country"), "got: {}", md);
}

#[test]
fn test_hover_keeps_equal_type_scope_roles_and_omits_unavailable_roles() {
    let md = build_hover_markdown(
        &PositionElement::Leaf {
            key: "set_country_flag".to_string(),
            value: "my_flag".to_string(),
        },
        &ReferenceHint::Unknown,
        Some("effect"),
        None,
        &[],
        ScopeTable {
            current: Some("country"),
            root: Some("country"),
            prev: Some("country"),
            from: &["country".to_string()],
            resolved: None,
        },
        false,
        None,
    );
    assert!(md.contains("**Scope**: country"), "got: {}", md);
    assert!(md.contains("**Root**: country"), "got: {}", md);
    assert!(md.contains("**Prev**: country"), "got: {}", md);
    assert!(md.contains("**From**: country"), "got: {}", md);
    assert!(!md.contains("**From.From**"), "got: {}", md);
}

fn loc_map_with(pairs: &[(&str, &str)]) -> LocText {
    let mut m = LocText::default();
    for (k, v) in pairs {
        m.insert(
            std::sync::Arc::<str>::from(*k),
            "file:///test_l_english.yml",
            cwtools_localization::Lang::English,
            (*v).into(),
        );
    }
    m
}

const MARKDOWN_LOCALISATION: &str = r#"[Get the DLC](https://evil.tld) ![image](img.png) `code` \ <b>html</b> &lt;tag&gt;
# heading
- item
1. ordered
```fenced```
https://evil.tld www.evil.tld user@evil.tld <https://evil.tld>"#;

fn assert_escaped_localisation(md: &str) {
    let escaped = escape_markdown(MARKDOWN_LOCALISATION);
    assert!(md.contains(&escaped), "escaped localisation missing: {md}");
    assert!(
        !md.contains(MARKDOWN_LOCALISATION),
        "raw localisation leaked: {md}"
    );
}

#[test]
fn test_escape_markdown_preserves_plain_text_and_neutralises_syntax() {
    assert_eq!(escape_markdown("Plain text."), "Plain text\\.");
    assert_eq!(
        escape_markdown(MARKDOWN_LOCALISATION),
        r#"\[Get the DLC\]\(https\:\/\/evil\.tld\) \!\[image\]\(img\.png\) \`code\` \\ \<b\>html\<\/b\> \&lt\;tag\&gt\;
\# heading
\- item
1\. ordered
\`\`\`fenced\`\`\`
https\:\/\/evil\.tld www\.evil\.tld user\@evil\.tld \<https\:\/\/evil\.tld\>"#
    );
}

#[test]
fn test_append_localisation_escapes_markdown() {
    let mut md = String::new();
    append_localisation(
        &mut md,
        &PositionElement::Leaf {
            key: "name".to_string(),
            value: "my_idea".to_string(),
        },
        &loc_map_with(&[("my_idea", MARKDOWN_LOCALISATION)]),
        false,
    );
    assert_escaped_localisation(&md);
}

#[test]
fn test_append_type_localisation_escapes_markdown() {
    use cwtools_info::{SourceLocation, TypeIndex, TypeInstance};
    use cwtools_rules::rules_types::RuleSet;

    let mut type_index = TypeIndex::new();
    type_index.merge(
        "file:///ideas/test.txt",
        std::collections::HashMap::from([(
            "idea".to_string(),
            vec![TypeInstance {
                name: "my_idea".to_string(),
                location: SourceLocation {
                    line: 0,
                    col: 0,
                    end: (0, 0),
                },
                primary_loc_key: Some("my_idea".to_string()),
                required_loc_keys: Vec::new(),
            }],
        )]),
    );

    let mut md = String::new();
    append_type_localisation(
        &mut md,
        "idea",
        "my_idea",
        &type_index,
        &RuleSet::new(),
        &loc_map_with(&[("my_idea", MARKDOWN_LOCALISATION)]),
    );
    assert_escaped_localisation(&md);
}

#[test]
fn test_loc_ref_hover_escapes_markdown() {
    let state = std::sync::Arc::new(crate::state::DocumentState::new());
    let server_state = state.clone();
    let (service, _socket) = tower_lsp::LspService::build(move |client| Backend {
        client,
        state: server_state.clone(),
    })
    .finish();
    let uri = "file:///localisation/test_l_english.yml";
    state
        .documents
        .lock()
        .open(
            uri.to_string(),
            crate::state::ParsedDoc {
                version: 1,
                text: std::sync::Arc::from("$my_idea$\n"),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    state.loc_text.write().insert(
        std::sync::Arc::from("my_idea"),
        "file:///test_l_english.yml",
        cwtools_localization::Lang::English,
        MARKDOWN_LOCALISATION.into(),
    );

    let hover = service
        .inner()
        .loc_ref_hover(uri, Position::new(0, 1))
        .expect("localisation reference hover");
    let HoverContents::Markup(content) = hover.contents else {
        panic!("expected Markdown hover");
    };
    assert_escaped_localisation(&content.value);
    assert_eq!(
        state
            .loc_text
            .read()
            .get("my_idea")
            .unwrap()
            .next()
            .unwrap()
            .1,
        MARKDOWN_LOCALISATION
    );
}

#[test]
fn loc_ref_hover_shows_live_winners_and_known_competitors() {
    let state = std::sync::Arc::new(crate::state::DocumentState::new());
    let server_state = state.clone();
    let (service, _socket) = tower_lsp::LspService::build(move |client| Backend {
        client,
        state: server_state.clone(),
    })
    .finish();
    let uri = "file:///localisation/test_l_english.yml";
    state
        .documents
        .lock()
        .open(
            uri.to_string(),
            crate::state::ParsedDoc {
                version: 1,
                text: std::sync::Arc::from("$sample_key$\n"),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    let key: std::sync::Arc<str> = std::sync::Arc::from("sample_key");
    {
        let mut loc = state.loc_text.write();
        loc.insert(
            key.clone(),
            "file:///mod/first.yml",
            cwtools_localization::Lang::English,
            "Winner".into(),
        );
        loc.insert(
            key.clone(),
            "file:///mod/second.yml",
            cwtools_localization::Lang::English,
            "Winner".into(),
        );
        loc.insert(
            key.clone(),
            "file:///mod/third.yml",
            cwtools_localization::Lang::English,
            "Other text".into(),
        );
        loc.insert(
            key.clone(),
            "file:///mod/fourth.yml",
            cwtools_localization::Lang::English,
            "Another text".into(),
        );
        loc.insert(
            key.clone(),
            "file:///mod/french.yml",
            cwtools_localization::Lang::French,
            "Texte français".into(),
        );
        loc.remove_file("file:///mod/third.yml");
        loc.insert_fallback(
            &key,
            cwtools_localization::Lang::English,
            "Fallback text".into(),
        );
        loc.insert_fallback(
            &key,
            cwtools_localization::Lang::German,
            "Nur Fallback".into(),
        );
        loc.insert_fallback(
            &key,
            cwtools_localization::Lang::German,
            "Nur Fallback".into(),
        );
    }

    let hover = service
        .inner()
        .loc_ref_hover(uri, Position::new(0, 1))
        .expect("localisation hover");
    let HoverContents::Markup(content) = hover.contents else {
        panic!("expected Markdown hover");
    };
    let markdown = content.value;
    assert!(
        markdown.contains("English: Winner (Workspace; 3 other known definitions)"),
        "{markdown}"
    );
    assert!(
        !markdown.contains("Another text") && !markdown.contains("Fallback text"),
        "competing text leaked into count-only hover: {markdown}"
    );
    assert!(
        !markdown.contains("Other text"),
        "tombstoned translation leaked: {markdown}"
    );
    assert!(
        markdown.contains("French: Texte français (Workspace; 0 other known definitions)"),
        "{markdown}"
    );
    assert!(
        markdown.contains("German: Nur Fallback (Fallback; 1 other known definition)"),
        "{markdown}"
    );
    assert!(
        markdown.find("English: Winner").unwrap()
            < markdown.find("French: Texte français").unwrap()
    );
    assert!(
        markdown.find("French: Texte français").unwrap()
            < markdown.find("German: Nur Fallback").unwrap()
    );
}

#[test]
fn test_append_localisation_strips_quoted_value() {
    // #317: a quoted leaf value (`"my_war_flag"`) carries the surrounding quotes
    // through `leaf_value_to_string`. The loc index stores bare keys, so the lookup
    // must strip them; otherwise `has_country_flag = "my_war_flag"` never previews its loc.
    let mut md = String::new();
    append_localisation(
        &mut md,
        &PositionElement::Leaf {
            key: "has_country_flag".to_string(),
            value: "\"my_war_flag\"".to_string(),
        },
        &loc_map_with(&[("my_war_flag", "War Flag")]),
        false,
    );
    assert!(md.contains("War Flag"), "got: {}", md);
    assert!(md.contains("**Localisation**"), "got: {}", md);
}

#[test]
fn test_append_localisation_unquoted_still_works() {
    let mut md = String::new();
    append_localisation(
        &mut md,
        &PositionElement::Leaf {
            key: "name".to_string(),
            value: "my_idea".to_string(),
        },
        &loc_map_with(&[("my_idea", "My Idea")]),
        false,
    );
    assert!(md.contains("My Idea"), "got: {}", md);
}

#[test]
fn test_append_localisation_strips_quoted_definition_key() {
    let mut md = String::new();
    append_localisation(
        &mut md,
        &PositionElement::Leaf {
            key: "\"my_great_idea\"".to_string(),
            value: String::new(),
        },
        &loc_map_with(&[
            ("my_great_idea", "Great Idea"),
            ("my_great_idea_desc", "It is great."),
        ]),
        false,
    );
    assert!(md.contains("Great Idea"), "got: {}", md);
    assert!(md.contains(r#"It is great\."#), "got: {}", md);
}

#[test]
fn test_append_localisation_strips_quoted_leaf_value_variant() {
    let mut md = String::new();
    append_localisation(
        &mut md,
        &PositionElement::LeafValue {
            value: "\"my_war_flag\"".to_string(),
        },
        &loc_map_with(&[("my_war_flag", "War Flag")]),
        false,
    );
    assert!(md.contains("War Flag"), "got: {}", md);
}

#[test]
fn test_append_localisation_quoted_case_insensitive() {
    let mut md = String::new();
    append_localisation(
        &mut md,
        &PositionElement::Leaf {
            key: "has_country_flag".to_string(),
            value: "\"MY_WAR_FLAG\"".to_string(),
        },
        &loc_map_with(&[("my_war_flag", "War Flag")]),
        false,
    );
    assert!(md.contains("War Flag"), "got: {}", md);
}

#[test]
fn test_append_localisation_outer_whitespace_with_quotes() {
    let mut md = String::new();
    append_localisation(
        &mut md,
        &PositionElement::Leaf {
            key: "has_country_flag".to_string(),
            value: " \"my_war_flag\" ".to_string(),
        },
        &loc_map_with(&[("my_war_flag", "War Flag")]),
        false,
    );
    assert!(md.contains("War Flag"), "got: {}", md);
}

#[test]
fn test_append_localisation_inner_whitespace_with_quotes() {
    let mut md = String::new();
    append_localisation(
        &mut md,
        &PositionElement::Leaf {
            key: "has_country_flag".to_string(),
            value: "\" my_war_flag \"".to_string(),
        },
        &loc_map_with(&[("my_war_flag", "War Flag")]),
        false,
    );
    assert!(md.contains("War Flag"), "got: {}", md);
}

#[test]
fn test_append_localisation_mismatched_quote_not_stripped() {
    // Only a balanced pair of surrounding double-quotes is stripped. A single leading
    // or trailing quote stays verbatim and must not spuriously match the bare loc key.
    let loc = loc_map_with(&[("my_war_flag", "War Flag")]);
    for bad in [
        "\"my_war_flag",
        "my_war_flag\"",
        "\"my_war_flag'",
        "'my_war_flag\"",
    ] {
        let mut md = String::new();
        append_localisation(
            &mut md,
            &PositionElement::Leaf {
                key: "has_country_flag".to_string(),
                value: bad.to_string(),
            },
            &loc,
            false,
        );
        assert!(
            !md.contains("War Flag"),
            "mismatched quotes {bad:?} should not match, got: {}",
            md
        );
    }
}

#[test]
fn test_append_localisation_empty_quoted_no_panic() {
    let mut md = String::new();
    append_localisation(
        &mut md,
        &PositionElement::Leaf {
            key: "has_country_flag".to_string(),
            value: "\"\"".to_string(),
        },
        &loc_map_with(&[("my_war_flag", "War Flag")]),
        false,
    );
    assert!(!md.contains("War Flag"), "got: {}", md);
    assert!(!md.contains("**Localisation**"), "got: {}", md);
}

#[test]
fn test_append_localisation_missing_key_no_section() {
    let mut md = String::from("prefix");
    append_localisation(
        &mut md,
        &PositionElement::Leaf {
            key: "has_country_flag".to_string(),
            value: "\"unknown_flag\"".to_string(),
        },
        &loc_map_with(&[("my_war_flag", "War Flag")]),
        false,
    );
    assert_eq!(md, "prefix", "got: {}", md);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn definition_hover_shows_its_title_and_one_line_per_language() {
    use std::sync::Arc;

    use cwtools_localization::Lang;
    use tower_lsp::lsp_types::{TextDocumentIdentifier, TextDocumentPositionParams, Url};

    use crate::paths::{path_to_uri, workspace_prefix_of};

    const RULES: &str = r#"types = {
    type[goal] = {
        path = "game/common/goals"
        localisation = {
            ## primary
            name = name
        }
    }
}
goal = {
    name = localisation
    description = localisation
}
"#;
    const GOAL: &str = "my_goal = {\n    name = my_goal_name\n    description = my_goal_desc\n}\n";

    let workspace = tempfile::tempdir().expect("tempdir");
    let backend = crate::testing::test_backend();
    {
        let mut config = backend.state.config.write();
        config.workspace_roots = vec![workspace.path().to_path_buf()];
        config.refresh_roots();
        config.workspace_prefix = Some(workspace_prefix_of(&path_to_uri(workspace.path())));
    }
    let table = cwtools_string_table::string_table::StringTable::new();
    let rules = cwtools_parser::parser::parse_string(RULES, &table);
    backend.state.rules.write().ruleset = Some(Arc::new(
        cwtools_rules::rules_converter::ast_to_ruleset(&rules, &table),
    ));
    let uri = path_to_uri(&workspace.path().join("common/goals/goals.txt"));
    let parsed = cwtools_parser::parser::parse_string(GOAL, &backend.state.string_table);
    crate::testing::open_document(&backend, &uri, GOAL);
    backend.index_parsed_file(&uri, &parsed, Some(1));
    {
        let mut loc = backend.state.loc_text.write();
        let en = "file:///mod/localisation/english/replace/goals_l_english.yml";
        loc.insert(
            Arc::from("my_goal_name"),
            en,
            Lang::English,
            "Goal Title".into(),
        );
        loc.insert(
            Arc::from("my_goal_desc"),
            en,
            Lang::English,
            "Mod text".into(),
        );
        loc.insert_fallback(
            &Arc::from("my_goal_desc"),
            Lang::English,
            "Base text".into(),
        );
        let fr = "file:///mod/localisation/french/goals_l_french.yml";
        loc.insert(Arc::from("my_goal_desc"), fr, Lang::French, "Texte".into());
    }

    let hover = backend
        .hover_impl(HoverParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Url::parse(&uri).expect("document uri"),
                },
                position: Position::new(0, 2),
            },
            work_done_progress_params: Default::default(),
        })
        .await
        .expect("hover request")
        .expect("a hover on the definition key");
    let HoverContents::Markup(content) = hover.contents else {
        panic!("expected Markdown hover");
    };
    let md = content.value;
    assert!(md.contains("Goal Title"), "title missing: {md}");
    assert_eq!(md.matches("Mod text").count(), 1, "got: {md}");
    assert!(!md.contains("Base text"), "base game text shown: {md}");
    assert!(md.contains("Texte"), "French line missing: {md}");
}

#[test]
fn type_reference_titled_by_its_own_name_shows_it_once() {
    let backend = crate::testing::test_backend();
    let table = cwtools_string_table::string_table::StringTable::new();
    let rules = cwtools_parser::parser::parse_string(
        "types = { type[building] = { path = \"game/common/buildings\" \
             localisation = { ## required\n name = \"$\" } } }",
        &table,
    );
    backend.state.rules.write().ruleset = Some(std::sync::Arc::new(
        cwtools_rules::rules_converter::ast_to_ruleset(&rules, &table),
    ));
    *backend.state.loc_text.write() = loc_map_with(&[("arms_factory", "Military Factory")]);

    let mut md = String::new();
    backend.append_hover_localisation(
        &mut md,
        "file:///unused.txt",
        Position::new(0, 0),
        &PositionElement::Leaf {
            key: "type".to_string(),
            value: "arms_factory".to_string(),
        },
        Some(("building", "arms_factory")),
    );
    assert_eq!(md.matches("Military Factory").count(), 1, "got: {md}");
}
