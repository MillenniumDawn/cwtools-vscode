use crate::commands::{Lang, LocFile};
use crate::loc_index::{LocKey, LocKeySet};
use crate::scope_validation::{LocCommandDiagnostic, LocScopeData, validate_loc_commands};
use crate::service::LocService;
use crate::validation::{LocErrorKind, hardcoded_loc_set, validate_loc_file_with_hardcoded};
use crate::yaml_parser::{LangHeaderDiagnostic, check_loc_file_lang};
use cwtools_error_codes::{ErrorCode, ErrorSeverity};
use cwtools_file_manager::FileEncoding;
use cwtools_game::scope_engine::{SCOPE_ANY, ScopeId};
use cwtools_game::scope_registry::ScopeRegistry;
use cwtools_parser::ast::{SourcePos, SourceRange};
use cwtools_parser::fix::SuggestedFix;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq)]
pub struct LocDiagnostic {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub code: &'static str,
    pub severity: ErrorSeverity,
    pub message: String,
    pub fix: Option<SuggestedFix>,
}

fn loc_error_code_severity(kind: &LocErrorKind) -> (&'static str, ErrorSeverity) {
    match kind {
        LocErrorKind::UndefinedLocReference { .. } => ("CW225", ErrorSeverity::Error),
        LocErrorKind::RecursiveLocRef => ("CW259", ErrorSeverity::Error),
        LocErrorKind::ReplaceMe => ("CW234", ErrorSeverity::Information),
        LocErrorKind::LocMissingQuote => ("CW268", ErrorSeverity::Warning),
        LocErrorKind::LocInvalidChars => ("CW275", ErrorSeverity::Warning),
        LocErrorKind::LocKeyInvalidChars => ("CW276", ErrorSeverity::Warning),
    }
}

fn loc_error_parts(
    kind: &LocErrorKind,
    key: &str,
    lang: Option<Lang>,
) -> (&'static str, ErrorSeverity, String) {
    let (code, severity) = loc_error_code_severity(kind);
    (code, severity, loc_error_message(kind, key, lang))
}

pub fn loc_error_code(kind: &LocErrorKind) -> &'static str {
    loc_error_code_severity(kind).0
}

pub fn loc_error_severity(kind: &LocErrorKind) -> ErrorSeverity {
    loc_error_code_severity(kind).1
}

fn loc_error_message(kind: &LocErrorKind, key: &str, lang: Option<Lang>) -> String {
    let lang_label = lang
        .map(|l| l.to_string())
        .unwrap_or_else(|| "?".to_string());
    match kind {
        LocErrorKind::UndefinedLocReference { other_key } => format!(
            "Localisation key \"{}\" references \"{}\" which doesn't exist in {}",
            key, other_key, lang_label
        ),
        LocErrorKind::RecursiveLocRef => "This localisation string refers to itself".to_string(),
        LocErrorKind::ReplaceMe => {
            format!(
                "Localisation key {} is a placeholder for {}",
                key, lang_label
            )
        }
        LocErrorKind::LocMissingQuote => format!(
            "Localisation key {} doesn't start and end with double quotes",
            key
        ),
        LocErrorKind::LocInvalidChars => format!(
            "Localisation value for {} contains unexpected characters, and may not render correctly",
            key
        ),
        LocErrorKind::LocKeyInvalidChars => format!(
            "Localisation key {} contains invalid characters (spaces or special characters are not allowed)",
            key
        ),
    }
}

fn lang_fsharp_name(lang: Lang) -> &'static str {
    match lang {
        Lang::English => "English",
        Lang::French => "French",
        Lang::German => "German",
        Lang::Spanish => "Spanish",
        Lang::Russian => "Russian",
        Lang::Polish => "Polish",
        Lang::BrazPor => "Braz_Por",
        Lang::SimpChinese => "Chinese",
        Lang::Japanese => "Japanese",
        Lang::Korean => "Korean",
        Lang::Turkish => "Turkish",
        Lang::Default => "Default",
    }
}

fn lang_header_diagnostic(file: &LocFile) -> Option<LocDiagnostic> {
    let (code, severity, message): (&'static str, ErrorSeverity, String) = match check_loc_file_lang(
        &file.path,
        &file.language_prefix,
    )? {
        LangHeaderDiagnostic::MissingLocFileLangHeader { .. } => (
            cwtools_error_codes::CW256_MISSING_LOC_FILE_LANG_HEADER.id,
            ErrorSeverity::Error,
            "Localisation file should start with \"l_language:\" on the first line (or a comment)"
                .to_string(),
        ),
        LangHeaderDiagnostic::MissingLocFileLang { .. } => (
            cwtools_error_codes::CW255_MISSING_LOC_FILE_LANG.id,
            ErrorSeverity::Error,
            "Localisation file name should contain (and ideally end with) \"l_language.yml\""
                .to_string(),
        ),
        LangHeaderDiagnostic::LocFileLangMismatch {
            filename_lang,
            header_lang,
            ..
        } => (
            cwtools_error_codes::CW257_LOC_FILE_LANG_MISMATCH.id,
            ErrorSeverity::Error,
            format!(
                "Localisation file's name has language {} doesn't match the header language {}",
                lang_fsharp_name(filename_lang),
                lang_fsharp_name(header_lang)
            ),
        ),
    };
    Some(LocDiagnostic {
        file: file.path.clone(),
        line: 1,
        col: 1,
        code,
        severity,
        message,
        fix: None,
    })
}

/// What the scope-independent checks find in one parsed file. `union` and
/// `additional_loc_keys` hold the keys a `$reference$` can name.
pub fn validate_parsed_loc_file(
    file: &LocFile,
    union: &LocKeySet,
    additional_loc_keys: &HashSet<String>,
    extra_valid_refs: &HashSet<String>,
) -> Vec<LocDiagnostic> {
    let lang = file.lang;
    let mut out: Vec<LocDiagnostic> = Vec::new();

    if let Some(d) = lang_header_diagnostic(file) {
        out.push(d);
    }

    // CW254: loc files must be UTF-8 with BOM. Only enforced when the on-disk
    // encoding is known.
    if matches!(
        file.encoding,
        Some(FileEncoding::Utf8NoBom | FileEncoding::NonUtf8)
    ) {
        out.push(LocDiagnostic {
            file: file.path.clone(),
            line: 1,
            col: 1,
            code: cwtools_error_codes::CW254_WRONG_ENCODING.id,
            severity: ErrorSeverity::Error,
            message: "Localisation files must be UTF-8 BOM, this file is not".to_string(),
            fix: add_bom_fix(file),
        });
    }

    // CW001: line-level parse errors collected during lenient recovery.
    for pe in &file.parse_errors {
        out.push(LocDiagnostic {
            file: file.path.clone(),
            line: pe.line,
            col: 1,
            code: cwtools_error_codes::CW001_PARSE_ERROR.id,
            severity: ErrorSeverity::Error,
            message: cwtools_error_codes::CW001_PARSE_ERROR.format(&[pe.message.as_str()]),
            fix: None,
        });
    }

    for err in validate_loc_file_with_hardcoded(
        file,
        union,
        additional_loc_keys,
        extra_valid_refs,
        hardcoded_loc_set(),
    ) {
        let (code, severity, message) = loc_error_parts(&err.kind, &err.key, lang);
        out.push(LocDiagnostic {
            file: file.path.clone(),
            line: err.line,
            col: err.col,
            code,
            severity,
            message,
            fix: err.fix,
        });
    }
    out
}

/// Puts the BOM in front of a file that lacks nothing else. A file in another encoding has to
/// be converted.
fn add_bom_fix(file: &LocFile) -> Option<SuggestedFix> {
    let start = SourcePos { line: 1, col: 0 };
    (file.encoding == Some(FileEncoding::Utf8NoBom)).then(|| {
        SuggestedFix::replace(
            "Add the UTF-8 BOM",
            SourceRange { start, end: start },
            "\u{feff}",
        )
    })
}

pub fn validate_loc_project(service: &LocService) -> Vec<LocDiagnostic> {
    validate_loc_project_scoped(service, None, &HashSet::new())
}

pub fn validate_loc_project_scoped(
    service: &LocService,
    langs: Option<&[Lang]>,
    extra_valid_refs: &HashSet<String>,
) -> Vec<LocDiagnostic> {
    use rayon::prelude::*;

    let keys: Vec<LocKey> = service
        .files()
        .par_iter()
        .flat_map_iter(|file| file.entries.iter().map(|e| e.key.to_lowercase().into()))
        .collect();
    let union = LocKeySet::from_iter(keys);
    validate_loc_project_with_union(service, langs, &union, extra_valid_refs)
}

pub fn validate_loc_project_with_union(
    service: &LocService,
    langs: Option<&[Lang]>,
    union: &LocKeySet,
    extra_valid_refs: &HashSet<String>,
) -> Vec<LocDiagnostic> {
    validate_loc_project_where(service, langs, union, extra_valid_refs, |_| true)
}

/// Like [`validate_loc_project_with_union`], but lints only the files whose path the
/// `keep` predicate accepts, for callers that discard the rest of the report anyway.
/// The `union` is still built from every file, so cross-file checks are unchanged.
/// `keep` runs once per file in the selected languages, in `files()` order.
pub fn validate_loc_project_where(
    service: &LocService,
    langs: Option<&[Lang]>,
    union: &LocKeySet,
    extra_valid_refs: &HashSet<String>,
    mut keep: impl FnMut(&str) -> bool,
) -> Vec<LocDiagnostic> {
    use rayon::prelude::*;

    let additional_loc_keys = HashSet::new();
    // `keep` is asked before the parallel pass, so it does not have to be `Sync`.
    let selected: Vec<&LocFile> = service
        .files()
        .iter()
        .filter(|file| lang_selected(file, langs) && keep(&file.path))
        .collect();
    selected
        .into_par_iter()
        .flat_map_iter(|file| {
            validate_parsed_loc_file(file, union, &additional_loc_keys, extra_valid_refs)
        })
        .collect()
}

/// Run the scope-aware loc-command checks (CW226/CW260/CW266) over every loaded entry, for
/// the standalone `cwtools loc` lint. Every chain starts at `any`; `data.registry` turns the
/// checks on, and without one this finds nothing.
pub fn validate_loc_project_commands(
    service: &LocService,
    langs: Option<&[Lang]>,
    data: &LocScopeData,
) -> Vec<LocDiagnostic> {
    use rayon::prelude::*;

    let registry = data.registry.as_deref();
    service
        .files()
        .par_iter()
        .filter(|file| lang_selected(file, langs))
        .flat_map_iter(|file| {
            file.entries.iter().flat_map(move |entry| {
                validate_loc_commands(entry.elements(), SCOPE_ANY, data)
                    .into_iter()
                    .map(move |diag| {
                        let (code, message) = loc_command_parts(&diag, &entry.key, registry);
                        LocDiagnostic {
                            file: file.path.clone(),
                            line: entry.line as usize,
                            col: 1,
                            code: code.id,
                            severity: code.severity,
                            message,
                            fix: None,
                        }
                    })
            })
        })
        .collect()
}

pub fn loc_command_parts(
    diag: &LocCommandDiagnostic,
    loc_key: &str,
    registry: Option<&ScopeRegistry>,
) -> (&'static ErrorCode, String) {
    let scope_name = |id: u32| match registry {
        Some(reg) => reg.name_of(ScopeId(id)),
        None => id.to_string(),
    };
    match diag {
        LocCommandDiagnostic::WrongScope {
            command,
            current_scope,
            expected_scopes,
        } => {
            let expected = expected_scopes
                .iter()
                .map(|s| scope_name(*s))
                .collect::<Vec<_>>()
                .join(", ");
            let code = &cwtools_error_codes::CW260_LOC_COMMAND_WRONG_SCOPE;
            let message = code.format(&[command, &scope_name(*current_scope), &expected]);
            (code, message)
        }
        LocCommandDiagnostic::ChainEndsInScope { command } => {
            let code = &cwtools_error_codes::CW266_LOC_COMMAND_NOT_IN_DATA_TYPE;
            (code, code.format(&[loc_key, command.as_str(), "scope"]))
        }
        LocCommandDiagnostic::NotFound { command } => {
            let code = &cwtools_error_codes::CW226_INVALID_LOC_COMMAND;
            (code, code.format(&[loc_key, command.as_str()]))
        }
        LocCommandDiagnostic::ScriptedGuiNotFound { callback } => {
            let code = &cwtools_error_codes::CW283_SCRIPTED_GUI_CALLBACK_NOT_FOUND;
            (code, code.format(&[loc_key, callback.as_str()]))
        }
    }
}

fn lang_selected(file: &LocFile, langs: Option<&[Lang]>) -> bool {
    match langs {
        Some(set) => file.lang.is_none_or(|l| set.contains(&l)),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml_parser::parse_loc_text;

    fn service_from(files: &[(&str, &str)]) -> LocService {
        LocService::from_files(
            files
                .iter()
                .map(|(p, t)| (p.to_string(), t.to_string()))
                .collect(),
        )
    }

    /// `cwtools loc` without `--rules` has no registry, so an unknown command must stay
    /// lenient. The scripted-loc registry is the second gate (#348), hence the empty one here.
    #[test]
    fn the_project_command_pass_needs_a_registry() {
        let svc = service_from(&[(
            "a_l_english.yml",
            "l_english:\n key1: \"Ruled by [totally_unknown()]\"\n",
        )]);
        assert!(
            validate_loc_project_commands(&svc, None, &LocScopeData::default()).is_empty(),
            "no registry means no command checks"
        );

        let data = LocScopeData {
            game: Some(cwtools_game::constants::Game::Hoi4),
            registry: Some(std::sync::Arc::new(ScopeRegistry::default())),
            scripted_locs: Some(&|_: &str| false),
            ..Default::default()
        };
        let diags = validate_loc_project_commands(&svc, None, &data);
        assert_eq!(diags.len(), 1, "got: {diags:?}");
        assert_eq!(diags[0].code, "CW226");
        assert_eq!(diags[0].line, 2);
        assert!(
            diags[0].message.contains("totally_unknown"),
            "message: {}",
            diags[0].message
        );
    }

    #[test]
    fn scripted_gui_not_found_maps_to_cw283() {
        let (code, message) = loc_command_parts(
            &LocCommandDiagnostic::ScriptedGuiNotFound {
                callback: "missing_click".into(),
            },
            "my_key",
            None,
        );
        assert_eq!(code.id, "CW283");
        assert_eq!(
            message,
            "Localisation key \"my_key\" calls scripted GUI callback \"missing_click\" which does not exist"
        );
    }

    #[test]
    fn parenthesised_jomini_expression_does_not_emit_an_empty_command() {
        let svc = service_from(&[(
            "a_l_english.yml",
            "l_english:\n key1: \"Keep [(Character?.GetName:'CAP_SCIENTIST')]\"\n",
        )]);
        let data = LocScopeData {
            game: Some(cwtools_game::constants::Game::Hoi4),
            registry: Some(std::sync::Arc::new(ScopeRegistry::default())),
            ..Default::default()
        };

        assert!(validate_loc_project_commands(&svc, None, &data).is_empty());
    }

    #[test]
    fn undefined_ref_maps_to_cw225() {
        let svc = service_from(&[(
            "a_l_english.yml",
            "l_english:\n key1: \"Hello $undefined_key$\"\n",
        )]);
        let diags = validate_loc_project(&svc);
        let cw225: Vec<_> = diags.iter().filter(|d| d.code == "CW225").collect();
        assert_eq!(cw225.len(), 1, "got: {:?}", diags);
        assert_eq!(cw225[0].severity, ErrorSeverity::Error);
        assert!(cw225[0].message.contains("english"));
    }

    #[test]
    fn hyphenated_references_resolve_or_report_missing_with_formatting() {
        let svc = service_from(&[(
            "a_l_english.yml",
            "l_english:\n defined-key: \"value\"\n source: \"$defined-key|Y$ $missing-key|Y$\"\n",
        )]);
        let diags = validate_loc_project(&svc);
        let refs: Vec<_> = diags.iter().filter(|d| d.code == "CW225").collect();
        assert_eq!(refs.len(), 1, "{diags:?}");
        assert!(refs[0].message.contains("missing-key"));
    }

    #[test]
    fn filename_without_lang_maps_to_cw255() {
        let svc = service_from(&[("events.yml", "l_english:\n key1: \"hi\"\n")]);
        let diags = validate_loc_project(&svc);
        let cw255: Vec<_> = diags.iter().filter(|d| d.code == "CW255").collect();
        assert_eq!(cw255.len(), 1, "got: {:?}", diags);
        assert_eq!(cw255[0].severity, ErrorSeverity::Error);
    }

    #[test]
    fn unrecognised_header_maps_to_cw256() {
        let svc = service_from(&[("events_l_english.yml", "l_klingon:\n key1: \"hi\"\n")]);
        let diags = validate_loc_project(&svc);
        let cw256: Vec<_> = diags.iter().filter(|d| d.code == "CW256").collect();
        assert_eq!(cw256.len(), 1, "got: {:?}", diags);
        assert_eq!(cw256[0].severity, ErrorSeverity::Error);
    }

    #[test]
    fn name_header_mismatch_maps_to_cw257() {
        let svc = service_from(&[("events_l_english.yml", "l_french:\n key1: \"hi\"\n")]);
        let diags = validate_loc_project(&svc);
        let cw257: Vec<_> = diags.iter().filter(|d| d.code == "CW257").collect();
        assert_eq!(cw257.len(), 1, "got: {:?}", diags);
        assert!(
            cw257[0].message.contains("English") && cw257[0].message.contains("French"),
            "message: {}",
            cw257[0].message
        );
    }

    #[test]
    fn matching_name_and_header_no_lang_diag() {
        let svc = service_from(&[("events_l_english.yml", "l_english:\n key1: \"hi\"\n")]);
        let diags = validate_loc_project(&svc);
        assert!(
            diags
                .iter()
                .all(|d| !matches!(d.code, "CW255" | "CW256" | "CW257")),
            "got: {:?}",
            diags
        );
    }

    #[test]
    fn replace_me_maps_to_cw234_info() {
        let svc = service_from(&[("a_l_english.yml", "l_english:\n key1: \"REPLACE_ME\"\n")]);
        let diags = validate_loc_project(&svc);
        let cw234: Vec<_> = diags.iter().filter(|d| d.code == "CW234").collect();
        assert_eq!(cw234.len(), 1, "got: {:?}", diags);
        assert_eq!(cw234[0].severity, ErrorSeverity::Information);
    }

    #[test]
    fn invalid_chars_message_attributes_problem_to_value() {
        let svc = service_from(&[(
            "a_l_english.yml",
            "l_english:\n bad_loc_entry: \"hello\u{200b}world\"\n",
        )]);
        let diags = validate_loc_project(&svc);
        let cw275: Vec<_> = diags.iter().filter(|d| d.code == "CW275").collect();
        assert_eq!(cw275.len(), 1, "got: {:?}", diags);
        let msg = &cw275[0].message;
        assert!(
            msg.contains("value") && msg.contains("bad_loc_entry"),
            "CW275 should attribute the bad characters to the value of the entry, got: {msg}"
        );
    }

    fn service_with_encoding(files: &[(&str, &str, Option<FileEncoding>)]) -> LocService {
        LocService::from_files_with_encoding(
            files
                .iter()
                .map(|(p, t, e)| (p.to_string(), t.to_string(), *e))
                .collect(),
        )
    }

    #[test]
    fn no_bom_maps_to_cw254_error() {
        let text = "l_english:\n key1: \"hi\"\n";
        let svc =
            service_with_encoding(&[("a_l_english.yml", text, Some(FileEncoding::Utf8NoBom))]);
        let cw254: Vec<_> = validate_loc_project(&svc)
            .into_iter()
            .filter(|d| d.code == "CW254")
            .collect();
        assert_eq!(cw254.len(), 1, "missing-BOM file should warn CW254");
        assert_eq!(cw254[0].severity, ErrorSeverity::Error);
        let fix = cw254[0].fix.as_ref().expect("only the BOM is missing");
        assert_eq!(
            cwtools_parser::fix::apply_edits(text, &fix.edits),
            format!("\u{feff}{text}")
        );
    }

    /// A file parsed on its own reports its encoding like the whole project does (#2004).
    #[test]
    fn a_parsed_file_reports_cw254_when_its_encoding_is_known() {
        let mut file = parse_loc_text("l_english:\n key1: \"hi\"\n", "a_l_english.yml").unwrap();
        for (encoding, expected) in [
            (None, 0),
            (Some(FileEncoding::Utf8Bom), 0),
            (Some(FileEncoding::Utf8NoBom), 1),
            (Some(FileEncoding::NonUtf8), 1),
        ] {
            file.encoding = encoding;
            let none = HashSet::new();
            let reported = validate_parsed_loc_file(&file, &LocKeySet::default(), &none, &none);
            let cw254 = reported.iter().filter(|d| d.code == "CW254").count();
            assert_eq!(cw254, expected, "{encoding:?}");
        }
    }

    #[test]
    fn non_utf8_maps_to_cw254_error() {
        let svc = service_with_encoding(&[(
            "a_l_english.yml",
            "l_english:\n key1: \"hi\"\n",
            Some(FileEncoding::NonUtf8),
        )]);
        let cw254: Vec<_> = validate_loc_project(&svc)
            .into_iter()
            .filter(|d| d.code == "CW254")
            .collect();
        assert_eq!(cw254.len(), 1);
        assert!(cw254[0].fix.is_none(), "a BOM alone makes no UTF-8 of it");
    }

    #[test]
    fn bom_present_no_cw254() {
        let svc = service_with_encoding(&[(
            "a_l_english.yml",
            "l_english:\n key1: \"hi\"\n",
            Some(FileEncoding::Utf8Bom),
        )]);
        assert!(
            validate_loc_project(&svc).iter().all(|d| d.code != "CW254"),
            "UTF-8 BOM file should not warn CW254"
        );
    }

    #[test]
    fn trailing_comment_reference_does_not_emit_cw225() {
        let svc = service_from(&[(
            "a_l_english.yml",
            "l_english:\n outside:0 \"Okay\" # $not_a_reference$ [GetName]\n inside:0 \"# $missing_key$\"\n",
        )]);
        let refs: Vec<_> = validate_loc_project(&svc)
            .into_iter()
            .filter(|d| d.code == "CW225")
            .collect();
        assert_eq!(refs.len(), 1, "{refs:?}");
        assert!(refs[0].message.contains("missing_key"));
    }

    #[test]
    fn unknown_encoding_no_cw254() {
        let svc =
            service_with_encoding(&[("a_l_english.yml", "l_english:\n key1: \"hi\"\n", None)]);
        assert!(validate_loc_project(&svc).iter().all(|d| d.code != "CW254"));
    }

    #[test]
    fn a_real_bom_on_disk_decides_cw254() {
        let tmp = tempfile::tempdir().unwrap();
        let loc = tmp.path().join("localisation");
        std::fs::create_dir_all(&loc).unwrap();
        let body = "l_english:\n key1: \"hi\"\n";

        let mut bommed = vec![0xEF, 0xBB, 0xBF];
        bommed.extend_from_slice(body.as_bytes());
        std::fs::write(loc.join("bom_l_english.yml"), &bommed).unwrap();
        std::fs::write(loc.join("nobom_l_english.yml"), body).unwrap();

        let svc = LocService::from_paths(
            vec![
                loc.join("bom_l_english.yml"),
                loc.join("nobom_l_english.yml"),
            ],
            cwtools_file_manager::ScanBudget::default(),
            None,
        );
        assert_eq!(svc.files().len(), 2, "errors: {:?}", svc.errors());
        let flagged: Vec<String> = validate_loc_project(&svc)
            .into_iter()
            .filter(|d| d.code == "CW254")
            .map(|d| d.file.replace('\\', "/"))
            .collect();
        assert_eq!(flagged.len(), 1, "got: {flagged:?}");
        assert!(
            flagged[0].ends_with("nobom_l_english.yml"),
            "only the BOM-less file may be flagged, got: {flagged:?}"
        );
    }

    /// The BOM has to survive the read as a BOM, not as three characters of the language
    /// header, or a file with `l_english:` on line 1 would collect CW255/CW256.
    #[test]
    fn a_real_bom_does_not_leak_into_the_language_header() {
        let tmp = tempfile::tempdir().unwrap();
        let loc = tmp.path().join("localisation");
        std::fs::create_dir_all(&loc).unwrap();
        let mut bommed = vec![0xEF, 0xBB, 0xBF];
        bommed.extend_from_slice(b"l_english:\n key1: \"hi\"\n");
        std::fs::write(loc.join("bom_l_english.yml"), &bommed).unwrap();

        let svc = LocService::from_paths(
            vec![loc.join("bom_l_english.yml")],
            cwtools_file_manager::ScanBudget::default(),
            None,
        );
        let codes: Vec<&str> = validate_loc_project(&svc).iter().map(|d| d.code).collect();
        assert!(codes.is_empty(), "a well-formed loc file: {codes:?}");
    }

    #[test]
    fn malformed_line_emits_cw001_and_rest_parses() {
        // The surrounding valid entries must still parse (parser remains lenient).
        let text = "l_english:\n good_key: \"valid\"\nthis line has no colon at all\n another_key: \"also valid\"\n";
        let svc = service_from(&[("a_l_english.yml", text)]);
        let diags = validate_loc_project(&svc);

        let cw001: Vec<_> = diags.iter().filter(|d| d.code == "CW001").collect();
        assert_eq!(
            cw001.len(),
            1,
            "exactly one CW001 for one bad line: {:?}",
            diags
        );
        assert_eq!(cw001[0].severity, ErrorSeverity::Error);
        assert_eq!(cw001[0].line, 3, "bad line is line 3");

        assert!(
            diags.iter().all(|d| d.code != "CW225"),
            "no CW225 from recovered parse: {:?}",
            diags
        );
    }

    #[test]
    fn unterminated_string_maps_to_cw268() {
        let svc = service_from(&[(
            "a_l_english.yml",
            "l_english:\n missing_quote:0 \"unclosed\n",
        )]);
        let diags = validate_loc_project(&svc);
        let cw268: Vec<_> = diags.iter().filter(|d| d.code == "CW268").collect();
        assert_eq!(
            cw268.len(),
            1,
            "unterminated string should emit CW268: {:?}",
            diags
        );
        assert_eq!(cw268[0].severity, ErrorSeverity::Warning);
    }

    #[test]
    fn key_with_space_maps_to_cw276() {
        let svc = service_from(&[("a_l_english.yml", "l_english:\n \"bad key\": \"value\"\n")]);
        let diags = validate_loc_project(&svc);
        let cw276: Vec<_> = diags.iter().filter(|d| d.code == "CW276").collect();
        assert_eq!(
            cw276.len(),
            1,
            "key with space should emit CW276: {:?}",
            diags
        );
        assert_eq!(cw276[0].severity, ErrorSeverity::Warning);
        assert!(
            cw276[0].message.contains("bad key") || cw276[0].message.contains("\"bad key\""),
            "message should reference the key: {}",
            cw276[0].message
        );
    }

    #[test]
    fn well_formed_file_no_cw001() {
        let svc = service_from(&[("a_l_english.yml", "l_english:\n key1: \"hi\"\n")]);
        assert!(
            validate_loc_project(&svc).iter().all(|d| d.code != "CW001"),
            "well-formed file must not emit CW001"
        );
    }

    #[test]
    fn parallel_command_validation_with_scripted_variables_is_sync() {
        // Regression for the rayon Sync gate: `validate_loc_project_commands`
        // `scripted_variables: Option<&dyn Fn(&str) -> bool>`. Without `Sync`
        // satisfy `Sync + Send` on every platform (Windows/macOS/Linux).
        use crate::scope_validation::LocScopeData;
        use cwtools_game::constants::Game;
        use cwtools_game::scope_engine::ScopeId;
        use cwtools_game::scope_engine::ScopeLink;
        use cwtools_game::scope_registry::{ScopeDefOwned, ScopeRegistry};
        use std::borrow::Cow;
        use std::sync::Arc;

        let mut reg = ScopeRegistry::default();
        for (name, id) in [("country", 100u32), ("state", 101u32)] {
            reg.by_name.insert(name.to_string(), ScopeId(id));
            reg.by_id.insert(
                ScopeId(id),
                ScopeDefOwned {
                    name: name.to_string(),
                    aliases: vec![name.to_string()],
                    subscope_of: vec![],
                },
            );
        }
        reg.links.insert(
            "owner".to_string(),
            ScopeLink {
                valid_scopes: vec![ScopeId(101)],
                target: Some(ScopeId(100)),
                ignore_keys: vec![],
            },
        );
        // Scripted variable registry must be `Sync` so the parallel pipeline
        // can share it across threads.
        fn is_known_var(name: &str) -> bool {
            name.eq_ignore_ascii_case("war_support")
        }
        let data = LocScopeData {
            game: Some(Game::Hoi4),
            registry: Some(Arc::new(reg)),
            terminal_commands: Cow::Owned(["getname"].into_iter().map(String::from).collect()),
            question_mark_variable: true,
            parameter_variables: true,
            scripted_variables: Some(&is_known_var),
            scripted_locs: Some(&|_: &str| false),
            scripted_guis: None,
        };
        let mut files = Vec::new();
        for i in 0..50 {
            files.push((
                format!("a_{i}_l_english.yml"),
                format!(
                    "l_english:\n key{i}: \"[?Root.war_support] and [owner.GetName] and [totally_unknown]\"\n"
                ),
            ));
        }
        let svc = service_from(
            &files
                .iter()
                .map(|(p, t)| (p.as_str(), t.as_str()))
                .collect::<Vec<_>>(),
        );
        // This is the exact call that previously failed to compile when
        // `ScriptedVariables` lacked `Sync`.
        let diags = validate_loc_project_commands(&svc, None, &data);
        // `totally_unknown` is an unknown terminal command, so with a registry and a
        // non-empty terminal list it is flagged (CW226 Jomini, CW266 legacy). `war_support`
        // and `owner.GetName` are accepted. The count proves the rayon `Sync` gate held.
        let flagged = diags
            .iter()
            .filter(|d| d.code == "CW226" || d.code == "CW266")
            .count();
        assert_eq!(flagged, 50, "each file has one unknown command: {diags:?}");
        // Ensure `LocScopeData` itself is `Sync` (compile-time assertion).
        fn assert_sync<T: Sync>() {}
        assert_sync::<LocScopeData>();
    }
}
