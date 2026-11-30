use crate::common::{cwtools, fixture_text, fixtures_dir, write_tree};

// ── CWTOOLS_PROFILE ──────────────────────────────────────────────────────────

/// `validate` over a fresh copy of `mod_a` with `CWTOOLS_PROFILE=1`, so a warm
/// parse cache cannot skip a span. `rust_log` is the child's `RUST_LOG`, or unset.
/// Returns stdout and stderr.
fn validate_profiled(rust_log: Option<&str>) -> (String, String) {
    let event = fixture_text("discover/mod_a/events/test.txt");
    let mod_dir = write_tree(&[("events/test.txt", &event)]);
    let mut cmd = cwtools();
    // `cwtools()` sets an empty RUST_LOG, which filters out everything below error.
    match rust_log {
        Some(filter) => {
            cmd.env("RUST_LOG", filter);
        }
        None => {
            cmd.env_remove("RUST_LOG");
        }
    }
    let output = cmd
        .env("CWTOOLS_PROFILE", "1")
        .args(["validate", "--game", "stellaris", "--directory"])
        .arg(mod_dir.path())
        .arg("--rules")
        .arg(fixtures_dir().join("rules"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

/// Whether `stderr` has a close line for the span named `span`.
fn has_span_close(stderr: &str, span: &str) -> bool {
    stderr
        .lines()
        .any(|line| line.contains(span) && line.contains("close"))
}

fn assert_report(stdout: &str) {
    assert!(stdout.contains("CW107"), "{stdout:?}");
    assert!(
        stdout.ends_with("\nValidation complete: 0 errors, 0 warnings\n"),
        "{stdout:?}"
    );
    assert!(!stdout.contains("time.busy"), "{stdout:?}");
}

#[test]
fn test_profile_writes_span_timings_to_stderr() {
    let (stdout, stderr) = validate_profiled(None);
    assert!(has_span_close(&stderr, "post_process"), "{stderr}");
    assert!(
        has_span_close(&stderr, "collect_type_instances"),
        "{stderr}"
    );
    // A piped stderr is not a terminal, so it carries no color codes.
    assert!(!stderr.contains('\u{1b}'), "{stderr:?}");
    assert_report(&stdout);
}

/// `RUST_LOG` still picks the filter under `CWTOOLS_PROFILE`, and the output
/// still goes to stderr.
#[test]
fn test_profile_with_rust_log_filters_the_stderr_spans() {
    let (stdout, stderr) = validate_profiled(Some("cwtools_rules=info"));
    assert!(has_span_close(&stderr, "post_process"), "{stderr}");
    assert!(
        !has_span_close(&stderr, "collect_type_instances"),
        "{stderr}"
    );
    assert_report(&stdout);
}
