use super::*;
use cwtools_validation::ErrorSeverity;
use std::collections::HashMap;

#[test]
fn loc_keys_of_extracts_lowercased_keys() {
    // Live-overlay key extraction for #36: keys are lowercased to match the
    // case-insensitive union the `$ref$` check resolves against.
    let keys = loc_keys_of(
        "l_english:\n MY_Key: \"hi\"\n other_key: \"x\"\n",
        "a_l_english.yml",
        None,
    );
    assert!(keys.contains("my_key"), "got: {:?}", keys);
    assert!(keys.contains("other_key"), "got: {:?}", keys);
    assert!(!keys.contains("absent"));
}

#[test]
fn loc_cache_scopes_mixed_case_refs_and_falls_back_safely() {
    let text = "l_english:\n malformed line\n KEY:0 \"$MiXeD_Key$\"\n";
    let files = try_parse_loc_buffer(text, "a_l_english.yml", None).unwrap();
    assert!(!files[0].parse_errors.is_empty());
    let cache = loc_cache(7, text.len(), files);
    assert!(cache.references.contains("mixed_key"));

    let matching = HashSet::from(["mixed_key".to_string()]);
    let unrelated = HashSet::from(["other_key".to_string()]);
    assert!(loc_cache_needs_revalidation(Some(&cache), 7, &matching));
    assert!(!loc_cache_needs_revalidation(Some(&cache), 7, &unrelated));
    assert!(loc_cache_needs_revalidation(Some(&cache), 8, &unrelated));
    assert!(loc_cache_needs_revalidation(None, 7, &unrelated));
    assert!(try_parse_loc_buffer("l_english", "a_l_english.yml", None).is_err());
}

#[test]
fn loc_change_candidates_cover_derived_cw100_keys() {
    use cwtools_rules::rules_types::{TypeDefinition, TypeLocalisation};
    let mut rs = RuleSet::new();
    let loc = |prefix: &str, suffix: &str, required: bool, optional: bool| TypeLocalisation {
        name: "x".into(),
        prefix: prefix.into(),
        suffix: suffix.into(),
        required,
        optional,
        explicit_field: None,
        replace_scopes: None,
        primary: false,
    };
    rs.types.push(TypeDefinition {
        name: "thing".to_string(),
        name_field: None,
        path_options: Default::default(),
        subtypes: Vec::new(),
        type_key_filter: None,
        skip_root_key: Vec::new(),
        starts_with: None,
        type_per_file: false,
        key_prefix: None,
        name_prefix: None,
        warning_only: false,
        unique: false,
        should_be_referenced: false,
        localisation: vec![
            loc("", "_desc", true, false),
            loc("mod_", "", true, false),
            loc("", "_opt", true, true),
        ],
        graph_related_types: Vec::new(),
        modifiers: Vec::new(),
    });
    let changed: HashSet<String> = ["my_focus_desc".to_string(), "plainkey".to_string()]
        .into_iter()
        .collect();
    let names = loc_change_candidate_names(Some(&rs), &changed);
    assert!(names.contains("my_focus_desc"));
    assert!(names.contains("plainkey"));
    assert!(names.contains("my_focus"), "got: {:?}", names);
    assert!(
        !names.contains("my_focus_desc_opt") && !names.contains("my_focus_d"),
        "optional affixes must not expand: {:?}",
        names
    );
    assert_eq!(loc_change_candidate_names(None, &changed), changed);
}

#[test]
fn loc_extra_valid_refs_covers_every_bindable_name() {
    use cwtools_info::{SourceLocation, TypeIndex, TypeInstance};
    let instance = |name: &str| TypeInstance {
        name: name.to_string(),
        location: SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    };
    let mut index = TypeIndex::new();
    index.merge(
        "file:///mod/common/ideas/x.txt",
        HashMap::from([
            ("idea".to_string(), vec![instance("my_idea")]),
            (
                "dynamic_modifier".to_string(),
                vec![instance("My_Dynamic_Modifier")],
            ),
        ]),
    );
    index.var_index.add_name("my_variable");
    let modifier_keys = HashSet::from(["stability_factor".to_string()]);

    let refs = loc_extra_valid_refs(&modifier_keys, &index);
    for name in [
        "stability_factor",
        "my_idea",
        "my_dynamic_modifier",
        "my_variable",
    ] {
        assert!(refs.contains(name), "{name} must resolve, got {refs:?}");
    }
}

/// Line view in the LSP default encoding, as VS Code negotiates it.
fn utf16_lines(text: &str) -> DocLines<'_> {
    DocLines::new(text, PositionEncodingKind::UTF16)
}

#[test]
fn diagnostic_end_stops_at_trimmed_line_content() {
    let text = "abc\n  hello world  \n";
    let lines = utf16_lines(text);
    assert_eq!(lines.end_position(0, 0).character, 3, "\"abc\" has 3 chars");
    assert_eq!(
        lines.end_position(1, 0).character,
        13,
        "\"  hello world\" (trailing ws trimmed) has 13 chars"
    );
}

#[test]
fn diagnostic_range_uses_negotiated_encoding() {
    // 2 UTF-16 units, so the whole-line end moves with the encoding.
    let text = "😀 custom_cost_text = a\n";
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Warning,
        line: 1,
        col: 2, // parser char column of `custom_cost_text`
        file: "f".into(),
        code: Some("CW242"),
        fix: None,
        end: None,
        related: Vec::new(),
    };
    let utf16 = validation_error_to_diagnostic(&err, &utf16_lines(text));
    assert_eq!(utf16.range.start.character, 3);
    assert_eq!(utf16.range.end.character, 23, "22 chars, 23 UTF-16 units");
    // A client that negotiated utf-32 gets the parser's columns unchanged.
    let utf32 =
        validation_error_to_diagnostic(&err, &DocLines::new(text, PositionEncodingKind::UTF32));
    assert_eq!(utf32.range.start.character, 2);
    assert_eq!(utf32.range.end.character, 22);
}

#[test]
fn diagnostic_spans_from_field_to_end_of_line() {
    let text = "decision = {\n    custom_cost_text = a\n}\n";
    let ends = utf16_lines(text);
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Warning,
        line: 2, // 1-based: the custom_cost_text line
        col: 4,  // start of the field, after the indentation
        file: "f".into(),
        code: Some("CW242"),
        fix: None,
        end: None,
        related: Vec::new(),
    };
    let diag = validation_error_to_diagnostic(&err, &ends);
    assert_eq!(diag.range.start.line, 1);
    assert_eq!(diag.range.start.character, 4);
    assert_eq!(diag.range.end.line, 1);
    assert_eq!(diag.range.end.character, 24);
}

#[test]
fn diagnostic_uses_precise_range_when_end_present() {
    let text = "decision = {\n    custom_cost_text = a\n}\n";
    let ends = utf16_lines(text);
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Warning,
        line: 2,
        col: 4,
        file: "f".into(),
        code: Some("CW240"),
        fix: None,
        end: Some((2, 24)),
        related: Vec::new(),
    };
    let diag = validation_error_to_diagnostic(&err, &ends);
    assert_eq!(diag.range.start.line, 1);
    assert_eq!(diag.range.start.character, 4);
    assert_eq!(diag.range.end.line, 1);
    assert_eq!(diag.range.end.character, 24);
}

#[test]
fn diagnostic_precise_range_can_span_lines() {
    let text = "root = {\n    foo = {\n        a = 1\n    }\n}\n";
    let ends = utf16_lines(text);
    let err = ValidationError {
        message: "Unexpected block 'foo'".into(),
        severity: ErrorSeverity::Error,
        line: 2, // `foo = {` line
        col: 4,
        file: "f".into(),
        code: Some("CW262"),
        fix: None,
        end: Some((5, 0)), // what the parser actually emits: start of `}`
        related: Vec::new(),
    };
    let diag = validation_error_to_diagnostic(&err, &ends);
    assert_eq!(diag.range.start.line, 1);
    assert_eq!(diag.range.start.character, 4);
    assert_eq!(
        diag.range.end.line, 3,
        "end stays on the closing-brace line"
    );
    assert_eq!(diag.range.end.character, 5);
}

// Issue #107. Each `end` below is what the parser actually emits.

#[test]
fn diagnostic_end_does_not_bleed_onto_the_next_line() {
    let text = "decision = {\n    custom_cost_text = a\n}\n";
    let ends = utf16_lines(text);
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Warning,
        line: 2,
        col: 4,
        file: "f".into(),
        code: Some("CW240"),
        fix: None,
        end: Some((3, 0)), // start of the `}` line
        related: Vec::new(),
    };
    let diag = validation_error_to_diagnostic(&err, &ends);
    assert_eq!(diag.range.end.line, 1, "must stay on the statement's line");
    assert_eq!(diag.range.end.character, 24);
}

#[test]
fn diagnostic_end_does_not_bleed_onto_the_next_indent() {
    let text = "c = {\n    picture = generic_economy\n    allowed = {\n    }\n}\n";
    let ends = utf16_lines(text);
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Error,
        line: 2,
        col: 4,
        file: "f".into(),
        code: Some("CW500"),
        fix: None,
        end: Some((3, 4)), // start of `allowed` on the next line
        related: Vec::new(),
    };
    let diag = validation_error_to_diagnostic(&err, &ends);
    assert_eq!(diag.range.end.line, 1);
    assert_eq!(diag.range.end.character, 29);
}

#[test]
fn diagnostic_end_never_precedes_its_start() {
    let text = "a = {\n    \n}\n";
    let ends = utf16_lines(text);
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Error,
        line: 2,
        col: 4,
        file: "f".into(),
        code: Some("CW262"),
        fix: None,
        end: Some((3, 0)),
        related: Vec::new(),
    };
    let diag = validation_error_to_diagnostic(&err, &ends);
    assert!(
        (diag.range.end.line, diag.range.end.character)
            >= (diag.range.start.line, diag.range.start.character),
        "range must not invert: {:?}",
        diag.range
    );
}

#[test]
fn diagnostic_end_clamps_before_utf16_conversion() {
    let text = "a = {\n    x = \"\u{1F600}\"\n}\n";
    let ends = utf16_lines(text);
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Error,
        line: 2,
        col: 4,
        file: "f".into(),
        code: Some("CW500"),
        fix: None,
        end: Some((3, 0)),
        related: Vec::new(),
    };
    let diag = validation_error_to_diagnostic(&err, &ends);
    assert_eq!(diag.range.end.line, 1);
    // 11 source chars, 12 UTF-16 units — the emoji counts twice.
    assert_eq!(diag.range.end.character, 12);
}

#[test]
fn diagnostic_falls_back_to_one_char_without_line_info() {
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Warning,
        line: 5,
        col: 2,
        file: "f".into(),
        code: None,
        fix: None,
        end: None,
        related: Vec::new(),
    };
    let diag = validation_error_to_diagnostic(&err, &DocLines::none());
    assert_eq!(diag.range.start.character, 2);
    assert_eq!(diag.range.end.character, 3);
}

#[test]
fn diagnostic_without_line_info_ignores_a_carried_end() {
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Warning,
        line: 5,
        col: 2,
        file: "f".into(),
        code: Some("CW500"),
        fix: None,
        end: Some((6, 0)),
        related: Vec::new(),
    };
    let diag = validation_error_to_diagnostic(&err, &DocLines::none());
    assert_eq!(diag.range.start.line, 4);
    assert_eq!(
        diag.range.end.line, 4,
        "must not spill onto a later line without text to clamp against"
    );
    assert_eq!(diag.range.end.character, 3);
}

#[test]
fn suppression_matches_codes_case_insensitively() {
    let ignored = vec!["cw100".to_string()];
    assert!(code_is_suppressed(
        Some(&NumberOrString::String("CW100".into())),
        &ignored
    ));
    assert!(code_is_suppressed(
        Some(&NumberOrString::String("cw100".into())),
        &ignored
    ));
    assert!(!code_is_suppressed(
        Some(&NumberOrString::String("CW246".into())),
        &ignored
    ));
    assert!(!code_is_suppressed(None, &ignored));
    assert!(!code_is_suppressed(
        Some(&NumberOrString::Number(100)),
        &ignored
    ));
    assert!(!code_is_suppressed(
        Some(&NumberOrString::String("CW100".into())),
        &[]
    ));
}

#[test]
fn coded_diagnostics_link_to_their_documentation_row() {
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Warning,
        line: 1,
        col: 0,
        file: "f".into(),
        code: Some("CW113"),
        fix: None,
        end: None,
        related: Vec::new(),
    };
    let diag = validation_error_to_diagnostic(&err, &DocLines::none());
    let href = diag
        .code_description
        .expect("a CW code carries a doc link")
        .href;
    assert_eq!(href.fragment(), Some("cw113"));
    assert!(href.as_str().ends_with("ERROR_CODES.md#cw113"));
}

#[test]
fn uncoded_diagnostics_have_no_doc_link_or_tag() {
    let diag = parse_error_to_diagnostic(
        &cwtools_parser::ast::ParseError::Pos(1, 0, "bad".into()),
        &DocLines::none(),
    );
    assert!(diag.code_description.is_none());
    assert!(diag.tags.is_none());
}

#[test]
fn deprecated_and_unnecessary_codes_are_tagged() {
    let tags = |id: &str| code_tags(&NumberOrString::String(id.into()));
    assert_eq!(tags("CW236"), Some(vec![DiagnosticTag::DEPRECATED]));
    assert_eq!(tags("cw121"), Some(vec![DiagnosticTag::UNNECESSARY]));
    assert_eq!(tags("CW239"), Some(vec![DiagnosticTag::UNNECESSARY]));
    assert_eq!(tags("CW231"), Some(vec![DiagnosticTag::UNNECESSARY]));
    assert_eq!(tags("CW240"), None);
    assert_eq!(code_tags(&NumberOrString::Number(121)), None);
}

#[test]
fn related_spans_publish_against_the_same_document() {
    let text = "foo = {\n    else_if = { a = 1 }\n}\n";
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Error,
        line: 1,
        col: 0,
        file: "file:///ws/events/test.txt".into(),
        code: Some("CW238"),
        fix: None,
        end: None,
        related: vec![cwtools_validation::RelatedSpan {
            message: "this else_if has no preceding if".into(),
            line: 2,
            col: 4,
            end: (2, 11),
        }],
    };
    let diag = validation_error_to_diagnostic(&err, &utf16_lines(text));
    let related = diag.related_information.expect("related span published");
    assert_eq!(related.len(), 1);
    assert_eq!(
        related[0].location.uri.as_str(),
        "file:///ws/events/test.txt"
    );
    assert_eq!(related[0].location.range.start.line, 1);
    assert_eq!(related[0].location.range.start.character, 4);
    assert_eq!(related[0].location.range.end.character, 11);
    assert_eq!(related[0].message, "this else_if has no preceding if");
}

#[test]
fn related_spans_are_dropped_when_the_file_is_not_a_uri() {
    let err = ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Error,
        line: 1,
        col: 0,
        file: "config/rules.cwt".into(),
        code: Some("CW238"),
        fix: None,
        end: None,
        related: vec![cwtools_validation::RelatedSpan {
            message: "elsewhere".into(),
            line: 1,
            col: 0,
            end: (1, 4),
        }],
    };
    let diag = validation_error_to_diagnostic(&err, &DocLines::none());
    assert!(diag.related_information.is_none());
}
