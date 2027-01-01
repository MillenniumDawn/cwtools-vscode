use crate::common::{
    broken_rules_dir, cwtools, fixture_text, fixtures_dir, validate_dir, write_tree,
};
use predicates::prelude::*;

// ── Validate ─────────────────────────────────────────────────────────────────

#[test]
fn cli_respects_explicit_quotes_in_cwt_value_rules() {
    let rules = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { description = "scalar" }
"#;
    let path = "mod/common/foo/quote.txt";
    let tmp = write_tree(&[
        ("rules/quote.cwt", rules),
        (path, "foo = { description = bare }\n"),
    ]);
    let run = || {
        let mut cmd = cwtools();
        cmd.current_dir(tmp.path()).args([
            "validate",
            "--game",
            "hoi4",
            "--directory",
            "mod",
            "--rules",
            "rules",
            "--only-code",
            "CW272",
        ]);
        cmd
    };
    run().assert().failure().stdout(predicate::str::contains(
        "This value is expected to be quoted",
    ));
    std::fs::write(tmp.path().join(path), r#"foo = { description = "bare" }"#).unwrap();
    run().assert().success();
}

#[test]
fn test_validate_with_rules() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    let rules_dir = fixtures_dir().join("rules");
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            discover_dir.to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Validation complete"));
}

#[test]
fn test_validate_reads_malformed_sibling_in_a_script_subfolder() {
    // Both a default-only folder and a ruleset folder can occur as children of
    // a script subtree. Neither should hide the other children.
    for child in ["decisions", "events"] {
        let recognized = format!("mod/events/nested/{child}/ok.txt");
        let tmp = write_tree(&[
            ("rules/folders.cwt", "events\n"),
            ("rules/test.cwt", &fixture_text("rules/test.cwt")),
            (&recognized, "add_namespace = example\n"),
            ("mod/events/nested/misc/broken.txt", "country_event = {\n"),
        ]);
        cwtools()
            .current_dir(tmp.path())
            .args([
                "validate",
                "--game",
                "hoi4",
                "--directory",
                "mod/events/nested",
                "--rules",
                "rules",
                "--inventory",
                "inventory.json",
            ])
            .assert()
            .code(1)
            .stdout(predicate::str::contains("unclosed clause"));

        let inventory: serde_json::Value =
            serde_json::from_slice(&std::fs::read(tmp.path().join("inventory.json")).unwrap())
                .unwrap();
        let mut paths: Vec<_> = inventory["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect();
        paths.sort_unstable();
        assert_eq!(
            paths,
            [format!("{child}/ok.txt").as_str(), "misc/broken.txt"]
        );
    }
}

#[test]
fn test_validate_bad_game_name_fails() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    let rules_dir = fixtures_dir().join("rules");
    // Besides a name that never existed, the six games 4.2 still accepted.
    for game in ["not_a_real_game", "ck2", "ck3", "vic2", "vic3", "ir", "eu5"] {
        cwtools()
            .args([
                "validate",
                "--game",
                game,
                "--directory",
                discover_dir.to_str().unwrap(),
                "--rules",
                rules_dir.to_str().unwrap(),
            ])
            .assert()
            .failure()
            .code(2)
            .stderr(predicate::str::contains(format!("Unknown game: {game}")));
    }
}

/// A broken `.cwt` degrades every check that runs against it, so `validate`
/// carries the ruleset's own problems in its report and fails on them.
#[test]
fn test_validate_reports_rules_problems() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    let rules = broken_rules_dir();
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            discover_dir.to_str().unwrap(),
            "--rules",
            rules.path().to_str().unwrap(),
            "--report-type",
            "csv",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("CW601"))
        .stdout(predicate::str::contains("CW603"));
}

/// Rules problems answer to the same code policy as everything else: suppress
/// the error and the run is clean again.
#[test]
fn test_validate_ignore_code_suppresses_a_rules_problem() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    let rules = broken_rules_dir();
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            discover_dir.to_str().unwrap(),
            "--rules",
            rules.path().to_str().unwrap(),
            "--report-type",
            "csv",
            "--ignore-code",
            "CW601",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("CW601").not())
        .stdout(predicate::str::contains("CW603"));
}

#[test]
fn test_validate_loc_language_valid_accepted() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    let rules_dir = fixtures_dir().join("rules");
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            discover_dir.to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--loc-language",
            "english",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Validation complete"));
}

#[test]
fn test_validate_loc_language_unknown_fails() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    let rules_dir = fixtures_dir().join("rules");
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            discover_dir.to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--loc-language",
            "klingon",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid language 'klingon'"))
        .stderr(predicate::str::contains("english"));
}

#[test]
fn test_validate_min_severity_filters_lower_severities() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    let rules_dir = fixtures_dir().join("rules");
    // mod_a's event triggers an Information-severity CW107; --min-severity
    // error should drop it from the report.
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            discover_dir.to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--min-severity",
            "error",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("CW107").not());
}

#[test]
fn test_validate_min_severity_unknown_fails() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    let rules_dir = fixtures_dir().join("rules");
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            discover_dir.to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--min-severity",
            "bogus",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid severity 'bogus'"));
}

// ── Output style (--quiet / --no-color) ──────────────────────────────────────

#[test]
fn test_quiet_drops_the_progress_chatter() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    validate_dir(&discover_dir, &["--quiet"])
        .success()
        .stderr(predicate::str::contains("Validating").not())
        .stderr(predicate::str::contains("Discovered").not())
        .stderr(predicate::str::contains("Loaded").not())
        // The report itself is the output, not chatter.
        .stdout(predicate::str::contains("CW107"))
        .stdout(predicate::str::contains("Validation complete"));
}

#[test]
fn test_quiet_short_flag_is_accepted() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    validate_dir(&discover_dir, &["-q"])
        .success()
        .stderr(predicate::str::contains("Validating").not());
}

/// A quiet run still has to say what it could not do, or a typo'd `--file`
/// reads as a clean one.
#[test]
fn test_quiet_keeps_warnings() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    validate_dir(&discover_dir, &["--quiet", "--file", "nope/missing.txt"])
        .success()
        .stderr(predicate::str::contains("is not on disk"));
}

/// The scan banner is a status line, so `--quiet` reaches it in `loc` too.
#[test]
fn test_quiet_drops_the_loc_scan_banner() {
    let loc_dir = fixtures_dir().join("loc");
    cwtools()
        .args(["loc", loc_dir.to_str().unwrap(), "--quiet"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Scanning localisation").not())
        .stdout(predicate::str::contains("Loc validation complete"));
}

/// Color is off for a piped report either way; `--no-color` must not change
/// the bytes a redirected run produces.
#[test]
fn test_no_color_leaves_a_piped_report_byte_identical() {
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    let plain = validate_dir(&discover_dir, &[]).get_output().stdout.clone();
    let forced = validate_dir(&discover_dir, &["--no-color"])
        .get_output()
        .stdout
        .clone();
    assert_eq!(plain, forced);
    assert!(
        !plain.contains(&0x1b),
        "a piped report must carry no escapes"
    );
}

#[test]
fn test_no_color_is_accepted_on_every_reporting_subcommand() {
    let rules_dir = fixtures_dir().join("rules");
    cwtools()
        .args(["rules", rules_dir.to_str().unwrap(), "--no-color"])
        .assert()
        .success();
    let loc_dir = fixtures_dir().join("loc");
    cwtools()
        .args(["loc", loc_dir.to_str().unwrap(), "--no-color"])
        .assert()
        .success();
}

// ── Empty inputs ─────────────────────────────────────────────────────────────
//
// A run that validated nothing must not look like a clean run: exit 4 names the
// empty input, exit 3 a path that doesn't resolve, and `--allow-empty` opts back
// into the old permissive behavior.

#[test]
fn test_validate_empty_rules_dir_fails() {
    let empty_rules = tempfile::tempdir().unwrap();
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            discover_dir.to_str().unwrap(),
            "--rules",
            empty_rules.path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .code(4)
        .stderr(predicate::str::contains("--rules loaded 0 types"))
        .stderr(predicate::str::contains(
            empty_rules.path().to_str().unwrap(),
        ));
}

#[test]
fn test_validate_empty_rules_dir_allowed_with_flag() {
    let empty_rules = tempfile::tempdir().unwrap();
    let discover_dir = fixtures_dir().join("discover").join("mod_a");
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            discover_dir.to_str().unwrap(),
            "--rules",
            empty_rules.path().to_str().unwrap(),
            "--allow-empty",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Validation complete"));
}

#[test]
fn test_validate_empty_directory_fails() {
    let empty_mod = tempfile::tempdir().unwrap();
    let rules_dir = fixtures_dir().join("rules");
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            empty_mod.path().to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .code(4)
        .stderr(predicate::str::contains("--directory contains no files"))
        .stderr(predicate::str::contains(empty_mod.path().to_str().unwrap()));
}

/// A translation mod has no scripts, and its texts are checked like those of any other mod.
/// The folder with the texts can be given alone, as `common` can.
#[test]
fn test_validate_and_loc_check_a_mod_with_only_localisation() {
    let translation = write_tree(&[(
        "localisation/german/a_l_german.yml",
        "\u{feff}l_german:\n good: \"Gut\"\n bad: \"Schlecht\n",
    )]);
    let rules_dir = fixtures_dir().join("rules");
    let rules = rules_dir.to_str().unwrap();

    for folder in ["", "localisation", "localisation/german"] {
        let directory = translation.path().join(folder);
        let directory = directory.to_str().unwrap();
        let validate = ["validate", "--directory", directory, "--rules", rules];
        for args in [&validate[..], &["loc", directory]] {
            cwtools()
                .args(args)
                .args(["--game", "stellaris"])
                .assert()
                .success()
                .stdout(predicate::str::contains("CW268").count(1));
        }
    }
}

#[test]
fn test_validate_empty_directory_allowed_with_flag() {
    let empty_mod = tempfile::tempdir().unwrap();
    let rules_dir = fixtures_dir().join("rules");
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            empty_mod.path().to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--allow-empty",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Validation complete"));
}

#[test]
fn test_validate_missing_directory_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("no_such_mod");
    let rules_dir = fixtures_dir().join("rules");
    cwtools()
        .args([
            "validate",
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

#[test]
fn test_validate_missing_directory_not_excused_by_allow_empty() {
    // --allow-empty covers a deliberately empty run, never a path that isn't there.
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("no_such_mod");
    let rules_dir = fixtures_dir().join("rules");
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            missing.to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--allow-empty",
        ])
        .assert()
        .failure()
        .code(3);
}

// ── Defaults are unchanged ───────────────────────────────────────────────────

/// A command line that worked before the config/CI work must still produce the
/// same bytes on stdout, the same exit code, and no extra stderr chatter.
#[test]
fn test_validate_default_report_type_matches_explicit_cli() {
    let mod_dir = fixtures_dir().join("discover").join("mod_a");
    let rules_dir = fixtures_dir().join("rules");
    let args = [
        "validate",
        "--game",
        "stellaris",
        "--directory",
        mod_dir.to_str().unwrap(),
        "--rules",
        rules_dir.to_str().unwrap(),
    ];
    let default_out = cwtools().args(args).output().unwrap();
    let explicit_out = cwtools()
        .args(args)
        .args(["--report-type", "cli"])
        .output()
        .unwrap();
    assert_eq!(default_out.stdout, explicit_out.stdout);
    // Only the known transient cache warnings that race under parallel
    // `cargo test` sharing the scratch home are filtered; any other `warn:`
    // must remain visible so a real persistent cache regression is not hidden.
    fn without_cache_noise(buf: &[u8]) -> String {
        String::from_utf8_lossy(buf)
            .lines()
            .filter(|l| {
                !l.contains("warn: parse cache unavailable")
                    && !l.contains("warn: could not read base-game cache")
                    && !l.contains("  warn: could not write base-game cache")
                    && !l.contains("  Base-game cache")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    assert_eq!(
        without_cache_noise(&default_out.stderr),
        without_cache_noise(&explicit_out.stderr)
    );
    assert_eq!(default_out.status.code(), explicit_out.status.code());

    let stdout = String::from_utf8(default_out.stdout).unwrap();
    assert!(stdout.starts_with("\n  "), "grouped by file: {stdout:?}");
    assert!(stdout.contains("    [Information] [CW107] "), "{stdout:?}");
    assert!(
        stdout.ends_with("\nValidation complete: 0 errors, 0 warnings\n"),
        "{stdout:?}"
    );
    assert_eq!(default_out.status.code(), Some(0));
    // No config file anywhere above the fixtures, so no config chatter.
    let stderr = String::from_utf8(default_out.stderr).unwrap();
    assert!(!stderr.contains("Using config"), "{stderr:?}");
}

#[test]
fn test_validate_default_run_has_no_code_filter() {
    // Empty --ignore-code/--only-code lists must keep every diagnostic.
    let mod_dir = fixtures_dir().join("discover").join("mod_a");
    let rules_dir = fixtures_dir().join("rules");
    cwtools()
        .args([
            "validate",
            "--game",
            "stellaris",
            "--directory",
            mod_dir.to_str().unwrap(),
            "--rules",
            rules_dir.to_str().unwrap(),
            "--report-type",
            "csv",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(",CW107,"));
}

/// A script the size limit leaves out is named, and the run does not pass for a whole one.
#[test]
fn test_validate_names_a_script_over_the_size_limit() {
    let tmp = write_tree(&[("common/ok.txt", "x = 1\n")]);
    let limit = cwtools_file_manager::file_manager::ScanBudget::default().max_file_size;
    std::fs::File::create(tmp.path().join("common/huge.txt"))
        .unwrap()
        .set_len(limit + 1)
        .unwrap();
    validate_dir(tmp.path(), &[])
        .failure()
        .code(3)
        .stderr(predicate::str::contains("huge.txt: file exceeds the"))
        .stderr(predicate::str::contains("validation is incomplete"));
}

// ── Watch ────────────────────────────────────────────────────────────────────

#[test]
fn test_validate_help_lists_watch() {
    cwtools()
        .args(["validate", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--watch"));
}

#[cfg(unix)]
#[test]
fn test_validate_watch_prints_the_delta_for_an_added_file_and_exits_zero_on_interrupt() {
    watch_added_file_prints_its_delta(&[], "events/second.txt");
}

/// `nested` is a file glob here, so it matches nothing. Handed to the poller as
/// an ignore-dirs pattern instead, it would prune `events/nested` and hide the new file.
#[cfg(unix)]
#[test]
fn test_validate_watch_applies_ignore_files_to_files_not_directories() {
    watch_added_file_prints_its_delta(&["--ignore-file", "nested"], "events/nested/second.txt");
}

#[cfg(unix)]
#[test]
fn test_validate_watch_checks_siblings_in_a_script_subfolder() {
    use std::time::{Duration, Instant};

    let tmp = write_tree(&[
        ("rules/folders.cwt", "events\n"),
        ("rules/test.cwt", &fixture_text("rules/test.cwt")),
        (
            "mod/events/nested/events/ok.txt",
            "add_namespace = example\n",
        ),
        ("mod/events/nested/misc/edited.txt", "# initially clean\n"),
    ]);
    let (child, lines) = spawn_hoi4_watch(
        &tmp.path().join("mod/events/nested"),
        &tmp.path().join("rules"),
        |command| {
            command.arg("--no-vanilla-cache");
        },
    );
    let _child = WatcherGuard(child);
    let deadline = Instant::now() + Duration::from_secs(15);
    assert!(wait_for_streamed_line(
        &lines,
        "Watching for changes",
        deadline
    ));

    let edited = tmp.path().join("mod/events/nested/misc/edited.txt");
    std::fs::write(&edited, "country_event = {\n").unwrap();
    assert!(
        wait_for_streamed_line(&lines, "-0 +1 diagnostics", deadline),
        "the malformed sibling was omitted from the watch"
    );
    std::fs::write(edited, "# fixed\n").unwrap();
    assert!(
        wait_for_streamed_line(&lines, "-1 +0 diagnostics", deadline),
        "the correction was omitted from the watch"
    );
}

/// The watch loop end to end: an added file prints its delta, and Ctrl-C exits 0.
/// Each wait is for an output line, bounded by one deadline, never a fixed sleep.
#[cfg(unix)]
fn watch_added_file_prints_its_delta(extra_args: &[&str], added: &str) {
    use crate::common::{INHERITED_GIT_ENV, fixture_text, write_tree};
    use std::io::{BufRead, BufReader, Read};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn wait_for_line(lines: &mpsc::Receiver<String>, needle: &str, deadline: Instant) -> bool {
        while let Ok(line) = lines.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if line.contains(needle) {
                return true;
            }
        }
        false
    }

    let event = fixture_text("discover/mod_a/events/test.txt");
    let mod_dir = write_tree(&[("events/test.txt", &event)]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_cwtools"));
    command
        .env("RUST_LOG", "")
        .envs(cwtools_test_support::scratch_home_env());
    for key in INHERITED_GIT_ENV {
        command.env_remove(key);
    }
    let mut child = command
        .args(["validate", "--game", "stellaris", "--watch", "--directory"])
        .arg(mod_dir.path())
        .arg("--rules")
        .arg(fixtures_dir().join("rules"))
        .args(extra_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let (tx, lines) = mpsc::channel();
    let streams: [Box<dyn Read + Send>; 2] = [
        Box::new(child.stdout.take().unwrap()),
        Box::new(child.stderr.take().unwrap()),
    ];
    for stream in streams {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
    }
    drop(tx);

    let deadline = Instant::now() + Duration::from_secs(60);
    let watching = wait_for_line(&lines, "Watching for changes", deadline);
    if watching {
        let added = mod_dir.path().join(added);
        std::fs::create_dir_all(added.parent().unwrap()).unwrap();
        std::fs::write(added, event.replace("test.1", "test.2")).unwrap();
    }
    let delta = watching && wait_for_line(&lines, "CW107      -0 +1", deadline);
    // SAFETY: sends SIGINT to the child this test spawned.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGINT);
    }
    let status = child.wait().unwrap();

    assert!(watching, "the watch never started");
    assert!(delta, "no CW107 delta after adding an event file");
    assert_eq!(status.code(), Some(0), "unexpected exit status: {status:?}");
}

/// The `--watch` parent fixture: a `.gfx` referencing `parent_icon.dds`, so
/// CW113 fires while that parent is missing, matching rules, and a launcher
/// home whose `parent.mod` names the parent. `initial_descriptor` starts
/// without dependencies; the tests can edit it to add them.
#[cfg(unix)]
fn watch_parent_fixture(
    initial_descriptor: &str,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
) {
    use crate::common::write_tree;

    let mod_dir = write_tree(&[
        ("descriptor.mod", initial_descriptor),
        (
            "gfx/ref.gfx",
            "spriteType = { texturefile = \"gfx/parent_icon.dds\" }\n",
        ),
    ]);
    // Mirrors parents.rs: one spriteType entry and one type reading `gfx`.
    let rules_dir = write_tree(&[(
        "gfx.cwt",
        "spriteType = { texturefile = filepath }\n\
         types = { type[spriteType] = { path = \"gfx\" } }\n",
    )]);
    let parent_dir = write_tree(&[("gfx/parent_icon.dds", "")]);
    let home = tempfile::tempdir().unwrap();
    let documents = if cfg!(target_os = "linux") {
        ".local/share"
    } else {
        "Documents"
    };
    let launcher = home
        .path()
        .join(documents)
        .join("Paradox Interactive/Hearts of Iron IV/mod");
    std::fs::create_dir_all(&launcher).unwrap();
    std::fs::write(
        launcher.join("parent.mod"),
        format!(
            "name = \"Parent\"\npath = \"{}\"\n",
            parent_dir.path().display()
        ),
    )
    .unwrap();
    (mod_dir, rules_dir, parent_dir, home)
}

#[cfg(unix)]
fn spawn_watch_parents(
    mod_dir: &std::path::Path,
    rules_dir: &std::path::Path,
    vanilla_dir: &std::path::Path,
    home: &std::path::Path,
    extra_args: &[&str],
) -> (std::process::Child, std::sync::mpsc::Receiver<String>) {
    spawn_hoi4_watch(mod_dir, rules_dir, |command| {
        // Redirect launcher discovery while leaving the scratch cache in place.
        command
            .env("HOME", home)
            .env("USERPROFILE", home)
            .arg("--vanilla")
            .arg(vanilla_dir)
            .args(extra_args);
    })
}

/// Spawn `validate --watch`, streaming merged stdout and stderr as lines.
#[cfg(unix)]
fn spawn_hoi4_watch(
    mod_dir: &std::path::Path,
    rules_dir: &std::path::Path,
    configure: impl FnOnce(&mut std::process::Command),
) -> (std::process::Child, std::sync::mpsc::Receiver<String>) {
    use crate::common::INHERITED_GIT_ENV;
    use std::io::{BufRead, BufReader, Read};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    let mut command = Command::new(env!("CARGO_BIN_EXE_cwtools"));
    command
        .env("RUST_LOG", "")
        .envs(cwtools_test_support::scratch_home_env());
    for key in INHERITED_GIT_ENV {
        command.env_remove(key);
    }
    command
        .args(["validate", "--game", "hoi4", "--watch", "--directory"])
        .arg(mod_dir)
        .arg("--rules")
        .arg(rules_dir);
    configure(&mut command);
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let (tx, lines) = mpsc::channel();
    let streams: [Box<dyn Read + Send>; 2] = [
        Box::new(child.stdout.take().unwrap()),
        Box::new(child.stderr.take().unwrap()),
    ];
    for stream in streams {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
    }
    drop(tx);
    (child, lines)
}

/// Reads streamed lines until one contains `needle`, or the deadline passes.
#[cfg(unix)]
fn wait_for_streamed_line(
    lines: &std::sync::mpsc::Receiver<String>,
    needle: &str,
    deadline: std::time::Instant,
) -> bool {
    while let Ok(line) =
        lines.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
    {
        if line.contains(needle) {
            return true;
        }
    }
    false
}

/// Kills the watch child when the test ends, pass or fail, so a failed
/// assertion cannot leak a watch process that never exits.
#[cfg(unix)]
struct WatcherGuard(std::process::Child);

#[cfg(unix)]
impl Drop for WatcherGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Editing the workspace `descriptor.mod` to list a dependency wakes the watch,
/// the reload re-resolves the launcher-discovered parents, and the parent's
/// files are watched from then on: dropping the file the mod references brings
/// CW113 back. Each wait is for an output line, bounded by one deadline.
#[cfg(unix)]
#[test]
fn test_validate_watch_picks_up_a_parent_added_by_a_descriptor_edit() {
    let (mod_dir, rules_dir, parent_dir, home) = watch_parent_fixture("name = Submod\n");
    let vanilla_dir = write_tree(&[("common/base.txt", "")]);
    let (child, lines) = spawn_watch_parents(
        mod_dir.path(),
        rules_dir.path(),
        vanilla_dir.path(),
        home.path(),
        &[],
    );
    let mut child = WatcherGuard(child);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);

    let watching = wait_for_streamed_line(&lines, "Watching for changes", deadline);
    assert!(watching, "the watch never started");
    std::fs::write(
        mod_dir.path().join("descriptor.mod"),
        "name = Submod\ndependencies = { \"Parent\" }\n",
    )
    .unwrap();
    let gained = wait_for_streamed_line(&lines, "CW113      -1 +0", deadline);
    assert!(gained, "the gained dependency was not picked up");

    // The discovered parent is now a watched root, so this edit wakes too.
    std::fs::remove_file(parent_dir.path().join("gfx/parent_icon.dds")).unwrap();
    let lost = wait_for_streamed_line(&lines, "CW113      -0 +1", deadline);
    assert!(lost, "the discovered parent root is not watched");

    // SAFETY: sends SIGINT to the child this test spawned.
    unsafe {
        libc::kill(child.0.id() as libc::pid_t, libc::SIGINT);
    }
    let status = child.0.wait().unwrap();
    assert_eq!(status.code(), Some(0), "unexpected exit status: {status:?}");
}

/// Explicit `--parent` roots keep precedence under `--watch`: a descriptor
/// dependency edit still wakes (the descriptor is watched) but the pass keeps
/// the explicit parents, so the diagnostics stay put and the wake reports no
/// change.
#[cfg(unix)]
#[test]
fn test_validate_watch_keeps_explicit_parents_when_a_descriptor_edit_adds_dependencies() {
    let (mod_dir, rules_dir, _parent_dir, home) = watch_parent_fixture("name = Submod\n");
    let vanilla_dir = write_tree(&[("common/base.txt", "")]);
    let other_parent = tempfile::tempdir().unwrap();
    let (child, lines) = spawn_watch_parents(
        mod_dir.path(),
        rules_dir.path(),
        vanilla_dir.path(),
        home.path(),
        &["--parent", other_parent.path().to_str().unwrap()],
    );
    let mut child = WatcherGuard(child);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);

    let watching = wait_for_streamed_line(&lines, "Watching for changes", deadline);
    assert!(watching, "the watch never started");
    std::fs::write(
        mod_dir.path().join("descriptor.mod"),
        "name = Submod\ndependencies = { \"Parent\" }\n",
    )
    .unwrap();
    let unchanged = wait_for_streamed_line(&lines, "no change", deadline);
    assert!(
        unchanged,
        "the descriptor edit did not wake the watch with the explicit parents intact"
    );

    // SAFETY: sends SIGINT to the child this test spawned.
    unsafe {
        libc::kill(child.0.id() as libc::pid_t, libc::SIGINT);
    }
    let status = child.0.wait().unwrap();
    assert_eq!(status.code(), Some(0), "unexpected exit status: {status:?}");
}

/// Permission recovery does not change the fingerprint; retry must run without an edit.
#[cfg(unix)]
#[test]
fn test_watch_retries_unreadable_rules_until_permissions_recover() {
    run_watch_rules_recovery(false);
    run_watch_rules_recovery(true);
}

#[cfg(unix)]
fn run_watch_rules_recovery(single_file: bool) {
    use crate::common::{fixture_text, write_tree};
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct Cleanup {
        child: std::process::Child,
        rule: std::path::PathBuf,
        permissions: std::fs::Permissions,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::set_permissions(&self.rule, self.permissions.clone());
        }
    }

    let event = fixture_text("discover/mod_a/events/test.txt");
    let mod_dir = write_tree(&[("events/test.txt", &event)]);
    let rules = tempfile::tempdir().unwrap();
    let rule = rules.path().join("test.cwt");
    std::fs::copy(fixtures_dir().join("rules/test.cwt"), &rule).unwrap();
    let permissions = std::fs::metadata(&rule).unwrap().permissions();
    std::fs::set_permissions(&rule, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&rule).is_ok() {
        std::fs::set_permissions(&rule, permissions).unwrap();
        return; // Elevated users can read mode-000 files.
    }
    std::fs::set_permissions(&rule, permissions.clone()).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_cwtools"))
        .envs(cwtools_test_support::scratch_home_env())
        .args(["validate", "--game", "stellaris", "--watch", "--directory"])
        .arg(mod_dir.path())
        .arg("--rules")
        .arg(if single_file {
            rule.as_path()
        } else {
            rules.path()
        })
        .args(["--ignore-code", "CW600"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut cleanup = Cleanup {
        child,
        rule: rule.clone(),
        permissions: permissions.clone(),
    };
    let (tx, lines) = mpsc::channel();
    let streams: [Box<dyn Read + Send>; 2] = [
        Box::new(cleanup.child.stdout.take().unwrap()),
        Box::new(cleanup.child.stderr.take().unwrap()),
    ];
    for stream in streams {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
    }
    drop(tx);
    let deadline = Instant::now() + Duration::from_secs(60);
    let wait = |needle: &str| {
        while let Ok(line) = lines.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if line.contains(needle) {
                return true;
            }
        }
        false
    };
    let watching = wait("Watching for changes");
    std::fs::set_permissions(&rule, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::write(
        mod_dir.path().join("events/second.txt"),
        event.replace("test.1", "test.2"),
    )
    .unwrap();
    let failed = watching && wait("keeping the previous results");
    std::fs::set_permissions(&rule, permissions).unwrap();
    let recovered = failed && wait("CW107      -0 +1");
    // SAFETY: sends SIGINT to the child this test spawned.
    unsafe {
        libc::kill(cleanup.child.id() as libc::pid_t, libc::SIGINT);
    }
    let status = cleanup.child.wait().unwrap();
    assert!(
        watching && failed && recovered,
        "watch did not retry and recover"
    );
    assert_eq!(status.code(), Some(0));
}

/// A failed discovery keeps the old report and recovers after inputs return.
/// Recovery changes the fingerprint; retry timing is covered by the watch unit tests.
#[cfg(unix)]
#[test]
fn test_watch_recovers_missing_root_and_unreadable_nested_directory() {
    run_watch_discovery_recovery(false);
    run_watch_discovery_recovery(true);
}

#[cfg(unix)]
fn run_watch_discovery_recovery(nested: bool) {
    use crate::common::{fixture_text, write_tree};
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct Cleanup {
        child: std::process::Child,
        root: std::path::PathBuf,
        moved: std::path::PathBuf,
        blocked: std::path::PathBuf,
        permissions: std::fs::Permissions,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            if self.moved.exists() {
                let _ = std::fs::rename(&self.moved, &self.root);
            }
            let _ = std::fs::set_permissions(&self.blocked, self.permissions.clone());
        }
    }

    let event = fixture_text("discover/mod_a/events/test.txt");
    let mod_dir = write_tree(&[("events/nested/test.txt", &event)]);
    let blocked = mod_dir.path().join("events/nested");
    let permissions = std::fs::metadata(&blocked).unwrap().permissions();
    if nested {
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let accessible = std::fs::read_dir(&blocked).is_ok();
        std::fs::set_permissions(&blocked, permissions.clone()).unwrap();
        if accessible {
            return;
        } // Elevated users bypass the permission fixture.
    }
    let moved = mod_dir.path().with_extension("moved");
    let child = Command::new(env!("CARGO_BIN_EXE_cwtools"))
        .envs(cwtools_test_support::scratch_home_env())
        .args(["validate", "--game", "stellaris", "--watch", "--directory"])
        .arg(mod_dir.path())
        .arg("--rules")
        .arg(fixtures_dir().join("rules"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut cleanup = Cleanup {
        child,
        root: mod_dir.path().to_path_buf(),
        moved: moved.clone(),
        blocked: blocked.clone(),
        permissions: permissions.clone(),
    };
    let (tx, lines) = mpsc::channel();
    let streams: [Box<dyn Read + Send>; 2] = [
        Box::new(cleanup.child.stdout.take().unwrap()),
        Box::new(cleanup.child.stderr.take().unwrap()),
    ];
    for stream in streams {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
    }
    drop(tx);
    let deadline = Instant::now() + Duration::from_secs(60);
    let wait = |needle: &str| {
        while let Ok(line) = lines.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if line.contains(needle) {
                return true;
            }
        }
        false
    };
    let watching = wait("Watching for changes");
    let change_root = if nested {
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).unwrap();
        mod_dir.path()
    } else {
        std::fs::rename(mod_dir.path(), &moved).unwrap();
        moved.as_path()
    };
    std::fs::write(
        change_root.join("events/second.txt"),
        event.replace("test.1", "test.2"),
    )
    .unwrap();
    let failed = watching && wait("keeping the previous results");
    if nested {
        std::fs::set_permissions(&blocked, permissions).unwrap();
    } else {
        std::fs::rename(&moved, mod_dir.path()).unwrap();
    }
    let recovered = failed && wait("CW107      -0 +1");
    // SAFETY: sends SIGINT to the child this test spawned.
    unsafe {
        libc::kill(cleanup.child.id() as libc::pid_t, libc::SIGINT);
    }
    let status = cleanup.child.wait().unwrap();
    assert!(
        watching && failed && recovered,
        "watch did not recover from {} discovery failure",
        if nested { "nested" } else { "root" }
    );
    assert_eq!(status.code(), Some(0));
}

/// `--watch` prints text deltas for the whole mod, so the flags that fix the
/// report's format, destination or scope are refused before anything loads.
/// These runs end at argument parsing; a real watch never returns on its own.
#[test]
fn test_validate_watch_conflicts_with_ci_and_scope_flags() {
    let mod_dir = fixtures_dir().join("discover").join("mod_a");
    for flags in [
        ["--report-type", "csv"],
        ["--output-file", "report.txt"],
        ["--output-hashes", "hashes.txt"],
        ["--since", "HEAD"],
    ] {
        validate_dir(&mod_dir, &["--watch", flags[0], flags[1]])
            .failure()
            .code(2)
            .stderr(predicate::str::contains("--watch"))
            .stderr(predicate::str::contains("cannot be used with"));
    }
}

/// A `path_strict` type compares its whole directory, so matching on the path as typed
/// dropped every one of its diagnostics for a relative `--directory` (#1764).
#[test]
fn a_strict_type_validates_however_the_directory_is_spelled() {
    let tmp = write_tree(&[
        (
            "rules/foo.cwt",
            "types = { type[foo] = { path = \"game/common/foo\" path_strict = yes } }\n\
             foo = { count = int }\n",
        ),
        ("mod/common/foo/a.txt", "x = { count = nope }\n"),
    ]);
    let absolute = tmp.path().join("mod");
    let rules = tmp.path().join("rules");
    for (cwd, directory) in [
        ("", absolute.to_str().unwrap()),
        ("", "mod"),
        ("", "./mod"),
        ("mod", "."),
        ("rules", "../mod"),
    ] {
        cwtools()
            .current_dir(tmp.path().join(cwd))
            .args(["validate", "--game", "hoi4", "--directory", directory])
            .arg("--rules")
            .arg(&rules)
            .args(["--only-code", "CW240"])
            .assert()
            .failure()
            .stdout(predicate::str::contains("CW240"));
    }
}
