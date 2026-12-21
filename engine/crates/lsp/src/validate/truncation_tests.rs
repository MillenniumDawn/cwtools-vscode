use super::*;
use cwtools_validation::ErrorSeverity;

fn error(code: Option<&'static str>) -> ValidationError {
    ValidationError {
        message: "x".into(),
        severity: ErrorSeverity::Error,
        line: 1,
        col: 0,
        file: "f".into(),
        code,
        fix: None,
        end: None,
        related: Vec::new(),
    }
}

fn tail_codes(errs: &[ValidationError]) -> Vec<Option<&'static str>> {
    errs.iter().rev().take(3).rev().map(|e| e.code).collect()
}

fn diag(message: String) -> Diagnostic {
    diagnostic_at(
        0,
        0,
        &DocLines::none(),
        DiagnosticSeverity::ERROR,
        "cwtools",
        None,
        message,
    )
}

#[test]
fn under_the_cap_nothing_is_touched() {
    let mut errs: Vec<_> = (0..MAX_FILE_ERRORS).map(|_| error(Some("CW240"))).collect();
    assert_eq!(truncate_validation_errors(&mut errs, "f"), MAX_FILE_ERRORS);
    assert_eq!(errs.len(), MAX_FILE_ERRORS);
    assert!(errs.iter().all(|e| e.code == Some("CW240")));
}

#[test]
fn over_the_cap_truncates_and_counts_the_remainder() {
    let mut errs: Vec<_> = (0..MAX_FILE_ERRORS + 5)
        .map(|_| error(Some("CW240")))
        .collect();
    assert_eq!(
        truncate_validation_errors(&mut errs, "f"),
        MAX_FILE_ERRORS + 5
    );
    assert_eq!(errs.len(), MAX_FILE_ERRORS + 1);
    let marker = errs.last().expect("summary marker");
    assert_eq!(marker.code, None);
    assert!(
        marker.message.contains("5 additional"),
        "got: {}",
        marker.message
    );
}

#[test]
fn over_the_cap_keeps_errors_over_hints() {
    let hint = |code| ValidationError {
        severity: ErrorSeverity::Hint,
        ..error(code)
    };
    // Hints come first in discovery order, the real errors sit behind them.
    let mut errs: Vec<_> = (0..MAX_FILE_ERRORS + 5)
        .map(|_| hint(Some("CW272")))
        .collect();
    errs.extend((0..3).map(|_| error(Some("CW242"))));
    truncate_validation_errors(&mut errs, "f");
    let kept_errors = errs
        .iter()
        .filter(|e| e.severity == ErrorSeverity::Error)
        .count();
    assert_eq!(kept_errors, 3, "all errors must survive the cap");
    assert!(
        errs.iter()
            .filter(|e| e.code == Some("CW242"))
            .all(|e| e.severity == ErrorSeverity::Error)
    );
    let marker = errs.last().expect("summary marker");
    assert_eq!(marker.code, None);
    assert!(
        marker.message.contains("8 additional"),
        "dropped hints are counted in the marker, got: {}",
        marker.message
    );
}

#[test]
fn the_branch_limit_survives_a_flood() {
    let mut errs: Vec<_> = (0..MAX_FILE_ERRORS + 5)
        .map(|_| error(Some("CW240")))
        .collect();
    errs.push(error(Some("CW277")));
    let total = truncate_validation_errors(&mut errs, "f");
    assert_eq!(total, MAX_FILE_ERRORS + 6);
    assert_eq!(
        errs.last().map(|e| e.code),
        Some(Some("CW277")),
        "the branch-limit diagnostic must still be published: {:?}",
        tail_codes(&errs)
    );
    let marker = &errs[errs.len() - 2];
    assert_eq!(marker.code, None);
    assert!(
        marker.message.contains("5 additional"),
        "the remainder count must exclude the held-back CW277, got: {}",
        marker.message
    );
}

#[test]
fn the_branch_limit_alone_does_not_trip_the_cap() {
    let mut errs: Vec<_> = (0..MAX_FILE_ERRORS).map(|_| error(Some("CW240"))).collect();
    errs.push(error(Some("CW277")));
    truncate_validation_errors(&mut errs, "f");
    assert_eq!(errs.len(), MAX_FILE_ERRORS + 1);
    assert!(
        errs.iter().all(|e| e.code.is_some()),
        "no summary marker expected: {:?}",
        tail_codes(&errs)
    );
    assert_eq!(errs.last().map(|e| e.code), Some(Some("CW277")));
}

#[test]
fn parse_errors_over_the_cap_are_truncated() {
    let errors: Vec<_> = (0..MAX_FILE_ERRORS + 5)
        .map(|i| ParseError::Pos(1, 0, format!("e{i}")))
        .collect();
    let diags = parse_errors_to_diagnostics(&errors, &DocLines::none());
    assert_eq!(diags.len(), MAX_FILE_ERRORS + 1);
    let marker = diags.last().expect("summary marker");
    assert_eq!(marker.severity, Some(DiagnosticSeverity::INFORMATION));
    assert_eq!(marker.code, None);
    assert!(
        marker.message.contains("5 additional"),
        "got: {}",
        marker.message
    );
    assert!(
        diags[..MAX_FILE_ERRORS]
            .iter()
            .all(|d| d.severity == Some(DiagnosticSeverity::ERROR))
    );
}

#[test]
fn truncate_diagnostics_over_the_cap_adds_the_marker() {
    let mut diags: Vec<_> = (0..MAX_FILE_ERRORS + 5)
        .map(|i| diag(format!("e{i}")))
        .collect();
    truncate_diagnostics(&mut diags, &DocLines::none());
    assert_eq!(diags.len(), MAX_FILE_ERRORS + 1);
    let marker = diags.last().expect("summary marker");
    assert_eq!(marker.severity, Some(DiagnosticSeverity::INFORMATION));
    assert_eq!(marker.code, None);
    assert_eq!(marker.source.as_deref(), Some("cwtools"));
    assert!(
        marker.message.contains("5 additional"),
        "got: {}",
        marker.message
    );
    assert!(
        diags[..MAX_FILE_ERRORS]
            .iter()
            .all(|d| d.severity == Some(DiagnosticSeverity::ERROR))
    );
}

#[test]
fn truncate_diagnostics_over_the_cap_keeps_the_most_severe() {
    let ranked = |severity, message: &str| Diagnostic {
        severity: Some(severity),
        ..diag(message.into())
    };
    let mut diags: Vec<_> = (0..MAX_FILE_ERRORS)
        .map(|_| ranked(DiagnosticSeverity::HINT, "hint"))
        .collect();
    diags.push(ranked(DiagnosticSeverity::INFORMATION, "info"));
    diags.push(ranked(DiagnosticSeverity::WARNING, "warning"));
    diags.push(ranked(DiagnosticSeverity::ERROR, "error"));
    truncate_diagnostics(&mut diags, &DocLines::none());
    let first: Vec<_> = diags.iter().take(3).map(|d| d.message.as_str()).collect();
    assert_eq!(first, ["error", "warning", "info"]);
}

#[test]
fn truncate_diagnostics_under_the_cap_is_unchanged() {
    let mut diags: Vec<_> = (0..MAX_FILE_ERRORS)
        .map(|i| diag(format!("e{i}")))
        .collect();
    truncate_diagnostics(&mut diags, &DocLines::none());
    assert_eq!(diags.len(), MAX_FILE_ERRORS);
    assert!(
        diags
            .iter()
            .all(|d| d.severity == Some(DiagnosticSeverity::ERROR) && d.code.is_none())
    );
}
