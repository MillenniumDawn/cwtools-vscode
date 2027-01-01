use crate::common::{cwtools, fix_mod, fixtures_dir, write_tree};
use predicates::prelude::*;

// ── Fix ──────────────────────────────────────────────────────────────────────

#[test]
fn test_fix_dry_run_previews_without_writing() {
    let tmp = fix_mod();
    let rules_dir = fixtures_dir().join("rules");
    let file = tmp.path().join("common").join("hint.txt");
    cwtools()
        .args([
            "fix",
            "--game",
            "stellaris",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Dry run"))
        .stdout(predicate::str::contains("@@"));
    // Dry run must not touch the file.
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "x = { if = { } }\n"
    );
}

#[test]
fn test_fix_apply_writes_and_is_idempotent() {
    let tmp = fix_mod();
    let rules_dir = fixtures_dir().join("rules");
    let file = tmp.path().join("common").join("hint.txt");
    cwtools()
        .args([
            "fix",
            "--game",
            "stellaris",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--apply",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Applied"));
    // The empty if is gone.
    let after = std::fs::read_to_string(&file).unwrap();
    assert_eq!(after, "x = { }\n", "empty if should be removed");
    // A second run finds nothing left to fix.
    cwtools()
        .args([
            "fix",
            "--game",
            "stellaris",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("0 fix(es)"));
}

#[test]
fn test_fix_apply_preserves_a_leading_bom_and_surrounding_text() {
    let tmp = write_tree(&[("common/hint.txt", "\u{FEFF}x = { if = { } }\n")]);
    let rules_dir = fixtures_dir().join("rules");
    let file = tmp.path().join("common").join("hint.txt");

    cwtools()
        .args([
            "fix",
            "--game",
            "stellaris",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--apply",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Applied 1 fix(es) across 1 file(s)",
        ));

    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "\u{FEFF}x = { }\n",
        "fixing line 1 must retain the BOM and surrounding text"
    );
}

#[test]
fn test_fix_keeps_comments_inside_deletions() {
    let annotated = "x = { if = { # TODO\n } limit = # keep\n { } }\n\
                     y = { if = { limit = { # nested\n tag = GER } } }\n\
                     w = { if = { limit = { name = \"one\ntwo\" # note\n } } }\n";
    let plain = "z = { if = { limit = { name = \"#1\" } } } # outside\n";
    let tmp = write_tree(&[("common/hint.txt", &format!("{annotated}{plain}"))]);
    cwtools()
        .args(["fix", "--game", "stellaris", "--directory"])
        .arg(tmp.path())
        .arg("--rules")
        .arg(fixtures_dir().join("rules"))
        .args(["--apply", "--suggestions"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Applied 1 fix(es) across 1 file(s)",
        ));
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("common/hint.txt")).expect("fixed script"),
        format!("{annotated}z = {{ }} # outside\n")
    );
}

#[test]
fn test_fix_apply_read_failure_exits_two() {
    let tmp = fix_mod();
    let rules_dir = fixtures_dir().join("rules");
    let file = tmp.path().join("common").join("hint.txt");
    std::fs::write(&file, b"x = { if = { } } # \xff\n").unwrap();

    cwtools()
        .args([
            "fix",
            "--game",
            "stellaris",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--apply",
        ])
        .assert()
        .failure()
        .code(2)
        .stderr(predicate::str::contains("could not read"));
    assert_eq!(std::fs::read(&file).unwrap(), b"x = { if = { } } # \xff\n");
}

#[test]
fn test_fix_apply_write_failure_preserves_file_and_counts_only_successes() {
    let tmp = fix_mod();
    let rules_dir = fixtures_dir().join("rules");
    let common = tmp.path().join("common");
    // The target fits a filename component; its appended temporary suffix does not.
    let filename = format!("{}.txt", "a".repeat(251));
    let file = common.join(&filename);
    let original = b"x = { if = { } }\n";
    std::fs::write(&file, original).unwrap();
    std::fs::OpenOptions::new().write(true).open(&file).unwrap();

    cwtools()
        .args([
            "fix",
            "--game",
            "stellaris",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--apply",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("Error writing"))
        .stderr(predicate::str::contains(&filename))
        .stdout(predicate::str::contains(
            "Applied 1 fix(es) across 1 file(s)",
        ));

    assert_eq!(std::fs::read(&file).unwrap(), original);
    assert_eq!(
        std::fs::read_to_string(common.join("hint.txt")).unwrap(),
        "x = { }\n"
    );
    assert_eq!(std::fs::read_dir(common).unwrap().count(), 2);
}

#[test]
fn test_fix_code_filter_excludes_unmatched() {
    let tmp = fix_mod();
    let rules_dir = fixtures_dir().join("rules");
    // Filtering to a code that isn't present leaves nothing to fix.
    cwtools()
        .args([
            "fix",
            "--game",
            "stellaris",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--code",
            "CW999",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("0 fix(es)"));
}

/// `fix` changes what `validate` reports, so not what an ignore comment suppresses (#2005).
#[test]
fn test_fix_leaves_ignored_reports_alone() {
    let ignored = [
        (
            "common/hint.txt",
            "# cwtools-ignore CW121\nx = { if = { } }\n",
        ),
        (
            "localisation/quote_l_english.yml",
            "\u{feff}l_english:\n # cwtools-ignore CW268\n key: \"unclosed\n",
        ),
        (
            "localisation/bom_l_english.yml",
            "l_english: # cwtools-ignore CW254\n other: \"text\"\n",
        ),
    ];
    let reported = ignored.map(|(path, text)| (path, text.replace("cwtools-ignore", "ignored")));
    let reported = reported
        .each_ref()
        .map(|(path, text)| (*path, text.as_str()));
    let rules_dir = fixtures_dir().join("rules");
    for (files, planned) in [(reported, "3 fix(es) across 3"), (ignored, "0 fix(es)")] {
        let tmp = write_tree(&files);
        cwtools()
            .args([
                "fix",
                "--game",
                "stellaris",
                "--directory",
                tmp.path().to_str().unwrap(),
                "--rules",
                rules_dir.to_str().unwrap(),
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains(planned));
    }
}

/// CW254: a file that only lacks the BOM gets one, a Windows-1252 file has to be converted
/// (#2004). The mod has no scripts, like a translation (#2054).
#[test]
fn test_fix_adds_a_missing_bom() {
    let text = "l_english:\n key: \"text\"\n";
    let tmp = write_tree(&[("localisation/utf8_l_english.yml", text)]);
    let utf8 = tmp.path().join("localisation/utf8_l_english.yml");
    let windows = tmp.path().join("localisation/windows_l_english.yml");
    let windows_text = b"l_english:\n other: \"caf\xe9\"\n";
    std::fs::write(&windows, windows_text).unwrap();
    let rules_dir = fixtures_dir().join("rules");
    let fix = |extra: &[&str]| {
        cwtools()
            .args([
                "fix",
                "--game",
                "stellaris",
                "--directory",
                tmp.path().to_str().unwrap(),
                "--rules",
                rules_dir.to_str().unwrap(),
            ])
            .args(extra)
            .assert()
            .success()
    };

    fix(&[])
        .stdout(predicate::str::contains(
            "-l_english:\n+<U+FEFF>l_english:\n",
        ))
        .stdout(predicate::str::contains("1 fix(es) across 1 file(s)"));
    fix(&["--apply"]).stdout(predicate::str::contains("Applied 1 fix(es)"));
    assert_eq!(
        std::fs::read_to_string(&utf8).unwrap(),
        format!("\u{feff}{text}")
    );
    assert_eq!(std::fs::read(&windows).unwrap(), windows_text);
    fix(&[]).stdout(predicate::str::contains("0 fix(es)"));
}

/// "Did you mean" can name the wrong thing, so `fix` writes it only when asked (#2048).
#[test]
fn test_fix_writes_a_suggestion_only_when_asked() {
    let rules = "types = { type[thing] = { path = \"game/common/things\" } }\n\
                 thing = {\n\tname = scalar\n}\n";
    let text = "x = {\n\tnaem = y\n}\nz = { limit = { } }\n";
    let tmp = write_tree(&[("rules/r.cwt", rules), ("mod/common/things/a.txt", text)]);
    let file = tmp.path().join("mod/common/things/a.txt");
    let fix = |extra: &[&str]| {
        cwtools()
            .args(["fix", "--game", "hoi4", "--directory"])
            .arg(tmp.path().join("mod"))
            .arg("--rules")
            .arg(tmp.path().join("rules"))
            .args(extra)
            .assert()
            .success()
    };

    fix(&[])
        .stdout(predicate::str::contains("1 fix(es) across 1 file(s)"))
        .stdout(predicate::str::contains("naem").not())
        .stderr(predicate::str::contains("left out 1 suggestion(s)"));
    fix(&["--suggestions"])
        .stdout(predicate::str::contains("-\tnaem = y\n+\tname = y\n"))
        .stdout(predicate::str::contains("2 fix(es) across 1 file(s)"))
        .stderr(predicate::str::contains("left out").not());
    fix(&["--apply"]);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "x = {\n\tnaem = y\n}\nz = { }\n"
    );
    fix(&["--apply", "--suggestions"]);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "x = {\n\tname = y\n}\nz = { }\n"
    );
}

#[test]
fn test_fix_empty_rules_dir_fails() {
    let empty_rules = tempfile::tempdir().unwrap();
    let tmp = fix_mod();
    cwtools()
        .args([
            "fix",
            "--game",
            "stellaris",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--rules",
            empty_rules.path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .code(4)
        .stderr(predicate::str::contains("--rules loaded 0 types"));
}

#[test]
fn test_fix_missing_directory_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("no_such_mod");
    let rules_dir = fixtures_dir().join("rules");
    cwtools()
        .args([
            "fix",
            "--game",
            "stellaris",
            "--directory",
            missing.to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .code(3)
        .stderr(predicate::str::contains(missing.to_str().unwrap()));
}

// ── Format ───────────────────────────────────────────────────────────────────

fn format_mod_dir() -> tempfile::TempDir {
    write_tree(&[("common/a.txt", "root={\n a=1\n}\n")])
}

#[test]
fn test_format_dry_run_exits_nonzero_when_files_would_change() {
    let tmp = format_mod_dir();
    cwtools()
        .args(["format", "--directory", tmp.path().to_str().unwrap()])
        .assert()
        .failure()
        .code(1)
        .stdout(predicate::str::contains("would be formatted"));
}

#[test]
fn test_format_apply_rewrites_and_second_dry_run_is_clean() {
    let tmp = format_mod_dir();
    let path = tmp.path().join("common").join("a.txt");
    cwtools()
        .args([
            "format",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--apply",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Formatted 1 file"));
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text, "root = {\n\ta = 1\n}\n");
    cwtools()
        .args(["format", "--directory", tmp.path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("0 file(s) would be formatted"));
}

#[test]
fn test_format_keeps_the_indentation_of_each_file() {
    let tmp = write_tree(&[
        ("common/tabs.txt", "root={\n\ta={\n\t\tb=1\n\t}\n}\n"),
        ("common/spaces.txt", "root={\n  a={\n    b=1\n  }\n}\n"),
    ]);
    let format = |options: &[&str]| {
        cwtools()
            .args(["format", "--apply", "--directory"])
            .arg(tmp.path())
            .args(options)
            .assert()
            .success();
        ["tabs", "spaces"].map(|name| {
            std::fs::read_to_string(tmp.path().join(format!("common/{name}.txt"))).unwrap()
        })
    };
    let expected =
        |unit: &str| format!("root = {{\n{unit}a = {{\n{unit}{unit}b = 1\n{unit}}}\n}}\n");
    assert_eq!(format(&[]), [expected("\t"), expected("  ")]);
    let three = [expected("   "), expected("   ")];
    assert_eq!(
        format(&["--indent-style", "space", "--indent-size", "3"]),
        three
    );
    assert_eq!(
        format(&["--indent-style", "tab"]),
        [expected("\t"), expected("\t")]
    );
}

#[test]
fn test_format_max_line_width_is_passed_to_formatter() {
    let tmp = write_tree(&[("common/a.txt", "root={\n    values={1 22 333}\n}\n")]);
    cwtools()
        .args([
            "format",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--max-line-width",
            "20",
            "--apply",
        ])
        .assert()
        .success();
    let text = std::fs::read_to_string(tmp.path().join("common").join("a.txt")).unwrap();
    assert!(text.contains("values = {\n"), "{text}");
}

#[test]
fn test_format_skips_a_parse_error() {
    let tmp = write_tree(&[("common/bad.txt", "root = {\n")]);
    cwtools()
        .args(["format", "--directory", tmp.path().to_str().unwrap()])
        .assert()
        .success()
        .stderr(predicate::str::contains("failed to parse"));
}

#[test]
fn test_format_names_the_unclosed_quote_it_will_not_format() {
    let original = "names = {\n\t\"Falke\n\tAdler\n}\n";
    let tmp = write_tree(&[("common/names.txt", original)]);
    let file = tmp.path().join("common").join("names.txt");
    cwtools()
        .args([
            "format",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--apply",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "names.txt: unclosed quote on line 2; skipping",
        ))
        .stderr(predicate::str::contains("skipped 1 file(s)"))
        .stderr(predicate::str::contains("failed to parse").not());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
}

#[test]
fn test_format_apply_read_failure_exits_two() {
    let tmp = tempfile::tempdir().unwrap();
    let common = tmp.path().join("common");
    std::fs::create_dir_all(&common).unwrap();
    let file = common.join("bad.txt");
    let original = b"root={\n \xff\n}\n";
    std::fs::write(&file, original).unwrap();

    cwtools()
        .args([
            "format",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--apply",
        ])
        .assert()
        .failure()
        .code(2)
        .stderr(predicate::str::contains("could not read"));
    assert_eq!(std::fs::read(&file).unwrap(), original);
}

// Windows MAX_PATH rejects this fixture during setup before the temp-name failure.
#[cfg(unix)]
#[test]
fn test_format_apply_write_failure_preserves_file() {
    let tmp = tempfile::tempdir().unwrap();
    let common = tmp.path().join("common");
    std::fs::create_dir_all(&common).unwrap();
    // The target fits a filename component; its appended temporary suffix does not.
    let filename = format!("{}.txt", "a".repeat(251));
    let file = common.join(&filename);
    let original = b"root={\n a=1\n}\n";
    std::fs::write(&file, original).unwrap();

    cwtools()
        .args([
            "format",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--apply",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("Error writing"))
        .stderr(predicate::str::contains(&filename))
        .stdout(predicate::str::contains("Formatted 0 file(s)"));

    assert_eq!(std::fs::read(&file).unwrap(), original);
    assert_eq!(std::fs::read_dir(common).unwrap().count(), 1);
}

#[test]
fn test_format_rejects_an_unknown_indent_style() {
    let tmp = format_mod_dir();
    cwtools()
        .args([
            "format",
            "--directory",
            tmp.path().to_str().unwrap(),
            "--indent-style",
            "banana",
        ])
        .assert()
        .failure()
        .code(2)
        .stderr(predicate::str::contains("indent-style"));
}

/// `--ignore-dir` keeps both writing commands out of a top-level folder too (#2044).
#[test]
fn test_ignore_dir_covers_a_top_level_folder() {
    let original = "x={ if={ } }\n";
    let tmp = write_tree(&[
        ("common/a.txt", original),
        ("events/b.txt", original),
        ("events/deep/c.txt", original),
    ]);
    let directory = tmp.path().to_str().unwrap();
    let rules = fixtures_dir().join("rules");
    let ignored = [
        "--directory",
        directory,
        "--ignore-dir",
        "events",
        "--apply",
    ];
    cwtools()
        .args(["fix", "--game", "stellaris", "--rules"])
        .arg(&rules)
        .args(ignored)
        .assert()
        .success()
        .stdout(predicate::str::contains("Applied 1 fix(es) across 1 file"));
    cwtools()
        .arg("format")
        .args(ignored)
        .assert()
        .success()
        .stdout(predicate::str::contains("Formatted 1 file"));
    let text = |file: &str| std::fs::read_to_string(tmp.path().join(file)).unwrap();
    assert_ne!(text("common/a.txt"), original);
    assert_eq!(text("events/b.txt"), original);
    assert_eq!(text("events/deep/c.txt"), original);
}
