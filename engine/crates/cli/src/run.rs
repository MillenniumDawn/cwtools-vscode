use clap::CommandFactory;
use cwtools_game::constants::Game;
use cwtools_info::vanilla_cache::{self, VanillaCacheData};
use cwtools_validation::ErrorSeverity;
use std::fs::{self, File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;

use crate::cli::Cli;
use crate::config;
use crate::diag::severity_rank;
use crate::report::ReportType;

/// The file walk itself failed (the path doesn't resolve, a dir is unreadable).
pub(crate) const EXIT_DISCOVERY_FAILED: i32 = 3;

/// An input resolved to nothing: a ruleset with no types, or a target directory
/// with no files. Distinct from [`EXIT_DISCOVERY_FAILED`] so CI can tell
/// "nothing to check" from "the walk errored".
pub(crate) const EXIT_EMPTY_INPUT: i32 = 4;

/// An input the run couldn't act on: a `cwtools.toml` that wouldn't read or
/// parse, a `--since` ref git couldn't resolve. Shares clap's usage-error code,
/// since the run never started and so has no validation result to report.
pub(crate) const EXIT_USAGE: i32 = 2;

/// Parse a supported game identifier, failing as a usage error when it is unknown.
pub(crate) fn parse_game(game: &str) -> Game {
    Game::from_str(game).unwrap_or_else(|| {
        eprintln!(
            "Unknown game: {game}. Supported: hoi4, stellaris, eu4, ck2, ck3, vic2, vic3, ir, eu5, custom"
        );
        std::process::exit(EXIT_USAGE);
    })
}

/// Resolve explicit CLI/config parents first, falling back to launcher
/// dependencies from the mod descriptor when neither source provides roots.
pub(crate) fn resolve_parent_roots(
    explicit_parents: &[PathBuf],
    workspace: &Path,
    game: Game,
    vanilla: Option<&Path>,
) -> Vec<PathBuf> {
    let (roots, warnings) =
        resolve_parent_roots_with_warnings(explicit_parents, workspace, game, vanilla);
    for warning in warnings {
        eprintln!("warn: {warning}");
    }
    roots
}

/// [`resolve_parent_roots`], still holding the warnings so a caller that
/// re-resolves on a watch reload can print only the ones it has not printed yet.
pub(crate) fn resolve_parent_roots_with_warnings(
    explicit_parents: &[PathBuf],
    workspace: &Path,
    game: Game,
    vanilla: Option<&Path>,
) -> (Vec<PathBuf>, Vec<String>) {
    let entries = if !explicit_parents.is_empty() {
        let cwd = std::env::current_dir().unwrap_or_default();
        explicit_parents
            .iter()
            .map(|path| {
                if path.is_relative() {
                    cwd.join(path)
                } else {
                    path.clone()
                }
            })
            .collect::<Vec<_>>()
    } else {
        return cwtools_driver::parent_mods::discover_parent_roots(
            workspace,
            &game.to_string(),
            vanilla,
            None,
        );
    };
    cwtools_driver::parent_mods::resolve_parent_roots(&entries, Some(workspace), vanilla)
}

/// Resolve the run's config file, failing loudly on a broken one. `anchor` is
/// the directory the upward search starts from when `--config` wasn't given.
pub(crate) fn load_config(
    explicit: Option<&Path>,
    anchor: Option<&Path>,
) -> Option<config::FileConfig> {
    config::resolve(explicit, anchor).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(EXIT_USAGE);
    })
}

pub(crate) fn load_ignore_hashes(path: Option<&Path>) -> std::collections::HashSet<String> {
    let Some(path) = path else {
        return std::collections::HashSet::new();
    };
    let contents = std::fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!(
            "error: could not read --ignore-hashes {}: {e}",
            path.display()
        );
        std::process::exit(EXIT_USAGE);
    });
    contents
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

// ── Output style (--quiet / --no-color) ──────────────────────────────────────
//
// Both are global flags read once at startup rather than threaded through every
// command: they shape lines emitted from a dozen places across four subcommands,
// and no call site wants a decision about them.

static QUIET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static NO_COLOR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ATOMIC_WRITE_ID: AtomicU64 = AtomicU64::new(0);

/// Record the run's `--quiet` / `--no-color`. Called once, before dispatch.
pub(crate) fn set_output_style(quiet: bool, no_color: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    QUIET.store(quiet, Relaxed);
    NO_COLOR.store(no_color, Relaxed);
}

/// A progress or summary line, dropped under `--quiet`. Warnings and errors go
/// straight to `eprintln!` instead: a quiet run still has to say what it could
/// not do, or a typo'd path reads as a clean one.
pub(crate) fn note(line: impl AsRef<str>) {
    if !QUIET.load(std::sync::atomic::Ordering::Relaxed) {
        eprintln!("{}", line.as_ref());
    }
}

/// Whether the `cli` report should carry ANSI color. Off unless it is going to
/// a terminal, so a redirected report, an `--output-file` and every CI log stay
/// byte-for-byte what they were before color existed. `--no-color` and a
/// non-empty `NO_COLOR` each force it off.
pub(crate) fn color_enabled(to_stdout: bool) -> bool {
    use std::io::IsTerminal;
    to_stdout
        && !NO_COLOR.load(std::sync::atomic::Ordering::Relaxed)
        && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
        && std::io::stdout().is_terminal()
}

/// Divert status lines to stderr so they don't break machine-readable reports.
/// The original cli, csv and json formats keep every line where it was.
pub(crate) fn report_owns_stdout(report_type: ReportType, output_file: Option<&PathBuf>) -> bool {
    output_file.is_none()
        && matches!(
            report_type,
            ReportType::JsonDetailed | ReportType::Github | ReportType::Sarif
        )
}

/// A progress/status line, diverted to stderr when the report owns stdout.
/// Chatter like [`note`], so `--quiet` drops it wherever it was headed.
pub(crate) fn status(line: String, to_stderr: bool) {
    if QUIET.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if to_stderr {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}

/// Write the distinct diagnostic hashes, sorted and newline-separated with no
/// trailing newline, as a baseline for `--ignore-hashes`. Reports the count
/// with [`status`] (to stderr when `to_stderr`), or the error on stderr.
/// Returns whether the write failed, which the caller folds into its exit code.
pub(crate) fn write_hashes<'a>(
    path: &Path,
    hashes: impl IntoIterator<Item = &'a str>,
    to_stderr: bool,
) -> bool {
    let mut hashes: Vec<&str> = hashes.into_iter().collect();
    hashes.sort_unstable();
    hashes.dedup();
    if let Err(e) = std::fs::write(path, hashes.join("\n")) {
        eprintln!("Error writing hashes {}: {}", path.display(), e);
        return true;
    }
    status(
        format!(
            "Wrote {} diagnostic hashes to {}",
            hashes.len(),
            path.display()
        ),
        to_stderr,
    );
    false
}

/// Report which config file the run used and what it contributed, on stderr so
/// a redirected report stays clean. `reads` is the running subcommand's key set:
/// anything the file sets outside it is named, since a key that quietly does
/// nothing is the failure mode a shared config invites.
pub(crate) fn announce_config(
    subcommand: &str,
    cfg: Option<&config::FileConfig>,
    applied: &[&'static str],
    reads: &[&str],
) {
    let Some(cfg) = cfg else { return };
    let what = if applied.is_empty() {
        "no settings applied".to_string()
    } else {
        format!("applied: {}", applied.join(", "))
    };
    note(format!("Using config {} ({})", cfg.path.display(), what));
    let unread: Vec<&str> = cfg
        .present
        .iter()
        .copied()
        .filter(|k| !reads.contains(k))
        .collect();
    if !unread.is_empty() {
        eprintln!(
            "warn: {} sets {}, which `{subcommand}` does not read",
            cfg.path.display(),
            unread.join(", ")
        );
    }
}

/// The run-level notice for a validate that loaded no base-game index, or
/// `None` when it did. A report is read as "nothing wrong here", so the checks
/// that could not run have to be named rather than left to look clean.
pub(crate) fn vanilla_notice(game: Game, has_vanilla: bool) -> Option<String> {
    let codes = cwtools_driver::vanilla_gated_checks(game, has_vanilla);
    if codes.is_empty() {
        return None;
    }
    Some(format!(
        "no base-game data loaded, so {} report nothing; pass --vanilla or --vanilla-cache to run them",
        codes.join(", ")
    ))
}

// ── Explicit `--vanilla-cache` (validate / fix) ────────────────────────────

#[derive(Clone, Copy)]
pub(crate) struct ModLayers<'a> {
    pub primary: &'a Path,
    pub parents: &'a [PathBuf],
}

/// Whether the cache has this mod's replacement scope.
fn carries_replacement_view(
    fingerprint: &str,
    shadow: &cwtools_file_manager::file_manager::LayerShadow,
) -> bool {
    if shadow.has_replace_paths() {
        fingerprint.ends_with(&format!("|{}", shadow.replacement_fingerprint()))
    } else {
        !fingerprint.contains("|rp:")
    }
}

/// Keep the fingerprint for rebuilding, dropping mismatched cache data.
pub(crate) fn gate_vanilla_cache_for_replacements(
    cache_path: &Path,
    loaded: Option<(String, VanillaCacheData)>,
    mod_layers: ModLayers<'_>,
    vanilla: Option<&Path>,
) -> (Option<String>, Option<VanillaCacheData>) {
    let Some((fingerprint, data)) = loaded else {
        return (None, None);
    };
    let shadow = cwtools_driver::vanilla_replacement_shadow(mod_layers.primary, mod_layers.parents);
    if carries_replacement_view(&fingerprint, &shadow) {
        return (Some(fingerprint), Some(data));
    }
    let reason = if shadow.has_replace_paths() {
        "does not carry this mod's replace_path view"
    } else {
        "is scoped by another mod's replace_path"
    };
    if vanilla.is_some() {
        eprintln!(
            "warn: vanilla cache {} {reason}; using a live base-game index for this run",
            cache_path.display()
        );
        return (Some(fingerprint), None);
    }
    eprintln!(
        "warn: vanilla cache {} {reason} and there is no --vanilla install to rebuild it from; \
         continuing without base-game data",
        cache_path.display()
    );
    (None, None)
}

/// Without the install there is nothing to rebuild from, so a cache built from other
/// rules is used, but not silently: definitions the new rules added are missing from it.
pub(crate) fn warn_if_cache_has_other_rules(
    session: &cwtools_driver::Session,
    cache_path: &Path,
    cached_fingerprint: &str,
) {
    if vanilla_cache::built_with_other_rules(cached_fingerprint, session.ruleset()) {
        eprintln!(
            "warn: vanilla cache {} was built with other rules, so some base-game names may be \
             missing; build it again with these rules",
            cache_path.display()
        );
    }
}

/// Rebuild stale explicit caches with the mod's replacement shadow.
pub(crate) fn rebuild_vanilla_cache_if_stale(
    session: &cwtools_driver::Session,
    cache_path: &Path,
    cached_fingerprint: &str,
    mod_layers: ModLayers<'_>,
    vanilla_dir: &Path,
    game: Game,
    use_parse_cache: bool,
) -> bool {
    let ruleset = session.ruleset();
    let shadow = cwtools_driver::vanilla_replacement_shadow(mod_layers.primary, mod_layers.parents);
    let live_fingerprint =
        cwtools_driver::replacement_aware_vanilla_fingerprint(vanilla_dir, ruleset, &shadow);
    if cached_fingerprint == live_fingerprint {
        return false;
    }
    eprintln!(
        "  warn: vanilla cache is stale (cached: {cached_fingerprint}, live: {live_fingerprint}); rebuilding"
    );
    let rules_table = session.string_table();
    let var_effects = cwtools_info::variable_defining_effects(ruleset);
    let index = if use_parse_cache && let Some(cache_dir) = cwtools_driver::default_cache_dir() {
        cwtools_driver::index_game_dir_with_parse_cache_and_shadow(
            vanilla_dir,
            ruleset,
            rules_table,
            &var_effects,
            &cache_dir,
            &game.to_string(),
            &shadow,
        )
    } else {
        cwtools_driver::index_game_dir_with_shadow(
            vanilla_dir,
            ruleset,
            rules_table,
            &var_effects,
            &shadow,
        )
    };
    match index {
        Ok(index) => {
            let aux = match cwtools_driver::build_vanilla_cache_aux(
                vanilla_dir,
                &index,
                Some(game),
                Some(&shadow),
            ) {
                Ok(aux) => aux,
                Err(error) => {
                    eprintln!("  warn: could not discover base-game auxiliary data: {error}");
                    return true;
                }
            };
            match vanilla_cache::save(
                &index,
                &game.to_string(),
                &live_fingerprint,
                cache_path,
                aux,
            ) {
                Ok(n) => {
                    note(format!("  Rebuilt vanilla cache with {n} instances"));
                    false
                }
                Err(e) => {
                    eprintln!(
                        "  warn: could not write rebuilt cache {}: {}",
                        cache_path.display(),
                        e
                    );
                    true
                }
            }
        }
        Err(e) => {
            eprintln!(
                "  warn: could not rebuild vanilla cache from {}: {}",
                vanilla_dir.display(),
                e
            );
            true
        }
    }
}

/// Bail on a setting that neither a flag nor the config file supplied, through
/// clap so the message, the usage line and the exit code match every other
/// usage error.
pub(crate) fn missing_required(
    subcommand: &str,
    arg: &str,
    key: &str,
    cfg: Option<&config::FileConfig>,
) -> ! {
    let hint = match cfg {
        Some(c) => format!("{} does not set `{key}`", c.path.display()),
        None => format!(
            "no {} was found; `{key}` could come from one",
            config::FILE_NAME
        ),
    };
    let kind = clap::error::ErrorKind::MissingRequiredArgument;
    let message = format!("the following required argument was not provided: {arg}\n\n  {hint}");
    let mut root = Cli::command();
    if let Some(sub) = root.find_subcommand_mut(subcommand) {
        sub.error(kind, message).exit()
    }
    root.error(kind, message).exit()
}

/// How severe a surviving diagnostic has to be for the run to fail. `Never` is
/// the report-only case: publish the findings and leave the build green.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FailOn {
    Never,
    AtLeast(ErrorSeverity),
}

impl Default for FailOn {
    /// Errors fail the run, which is what every release before `--fail-on` did.
    fn default() -> Self {
        FailOn::AtLeast(ErrorSeverity::Error)
    }
}

impl FailOn {
    /// How many of `severities` trip the gate.
    pub(crate) fn failing(self, severities: impl Iterator<Item = ErrorSeverity>) -> usize {
        match self {
            FailOn::Never => 0,
            FailOn::AtLeast(min) => severities
                .filter(|s| severity_rank(*s) >= severity_rank(min))
                .count(),
        }
    }
}

/// Parse a `--fail-on` value, for clap's `value_parser`. `none` is spelled out
/// rather than left to `--fail-on` with no value: a flag that silently disarms
/// the exit code is worth reading in a CI log.
pub(crate) fn parse_fail_on(s: &str) -> Result<FailOn, String> {
    if s.eq_ignore_ascii_case("none") {
        return Ok(FailOn::Never);
    }
    crate::cli::parse_min_severity(s)
        .map(FailOn::AtLeast)
        .map_err(|_| {
            format!("invalid severity '{s}': valid values are error, warning, info, hint, none")
        })
}

/// Map a run's outcome to a process exit code. Operational failures (couldn't
/// discover the files, couldn't write the report) are distinct from validation
/// finding errors, so CI can tell "the tool couldn't run" apart from "validation
/// found problems". `failing` is the count `--fail-on` selected, which defaults
/// to the errors. 0 = clean run, nothing reached the gate.
pub(crate) fn exit_code(failing: usize, discovery_failed: bool, write_failed: bool) -> i32 {
    if discovery_failed {
        EXIT_DISCOVERY_FAILED
    } else if write_failed {
        EXIT_USAGE
    } else if failing > 0 {
        1
    } else {
        0
    }
}

pub(crate) fn write_atomically(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let target = fs::canonicalize(path)?;
    let source = OpenOptions::new().write(true).open(&target)?;
    let permissions = source.metadata()?.permissions();
    drop(source);
    let (temp, mut file) = loop {
        let id = ATOMIC_WRITE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut name = target.as_os_str().to_os_string();
        name.push(format!(".tmp-{}-{id}", std::process::id()));
        let temp = PathBuf::from(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        match options.open(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };

    let write_result = (|| {
        write(&mut file)?;
        file.sync_all()?;
        file.set_permissions(permissions)
    })();
    drop(file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }

    if let Err(error) = fs::rename(&temp, &target) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

/// A path as the run resolved it: absolute where that can be computed, so an
/// error names the location a relative CI path actually pointed at.
pub(crate) fn resolved_path(path: &std::path::Path) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

/// Message for an input that resolved to nothing. `what` names the input and
/// what came back empty; the path is what the run resolved it to.
fn empty_input_error(what: &str, path: &std::path::Path) -> String {
    format!(
        "error: {what}: {} (nothing to check; pass --allow-empty if this is intended)",
        resolved_path(path)
    )
}

/// Fail loudly when an input resolved to nothing. Validating against an empty
/// ruleset, or over an empty file set, reports "0 errors" and exits 0, which
/// leaves a CI job with a typo'd path permanently green.
pub(crate) fn exit_if_empty(count: usize, allow_empty: bool, what: &str, path: &std::path::Path) {
    if count == 0 && !allow_empty {
        eprintln!("{}", empty_input_error(what, path));
        std::process::exit(EXIT_EMPTY_INPUT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_hashes_sorts_and_deduplicates_without_a_trailing_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hashes.txt");
        let failed = write_hashes(&path, ["c", "a", "b", "a", "c"], true);
        assert!(!failed);
        assert_eq!(std::fs::read(&path).unwrap(), b"a\nb\nc");
    }

    #[test]
    fn write_hashes_writes_an_empty_file_for_no_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hashes.txt");
        std::fs::write(&path, "stale").unwrap();
        assert!(!write_hashes(&path, std::iter::empty(), false));
        assert_eq!(std::fs::read(&path).unwrap(), b"");
    }

    #[test]
    fn write_hashes_reports_a_failed_write() {
        let dir = tempfile::tempdir().unwrap();
        assert!(write_hashes(dir.path(), ["a"], false));
    }

    #[test]
    fn exit_code_separates_operational_from_validation() {
        assert_eq!(exit_code(0, false, false), 0); // clean
        assert_eq!(exit_code(5, false, false), 1); // validation errors
        assert_eq!(exit_code(0, false, true), 2); // report write failed
        assert_eq!(exit_code(0, true, false), 3); // discovery failed
        // Operational failures take precedence over validation errors.
        assert_eq!(exit_code(5, false, true), 2);
        assert_eq!(exit_code(5, true, true), 3);
    }

    #[test]
    fn a_failed_atomic_write_keeps_the_previous_file() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.txt");
        std::fs::write(&path, b"original").unwrap();
        let error = write_atomically(&path, |file| {
            file.write_all(b"partial")?;
            Err(std::io::Error::other("disk full"))
        })
        .unwrap_err();

        assert_eq!(error.to_string(), "disk full");
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_atomic_commit_after_writing_keeps_the_previous_bytes() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.txt");
        let backup = dir.path().join("source.backup");
        let original = b"original";
        std::fs::write(&path, original).unwrap();
        let mut writer_ran = false;
        let error = write_atomically(&path, |file| {
            file.write_all(b"new")?;
            writer_ran = true;
            // The destination becomes a directory only after the temporary
            // file has been written, so the final rename is the failing step.
            // Move the original aside so the test can restore the path after
            // exercising that failure without losing the bytes it protects.
            std::fs::rename(&path, &backup)?;
            std::fs::create_dir(&path)
        })
        .unwrap_err();

        assert!(writer_ran, "the writer must run before commit fails");
        assert!(path.is_dir(), "the destination must block the final rename");
        assert_ne!(error.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        // The temporary file was cleaned up even though the destination was
        // made unreplaceable after the writer ran.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);

        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_atomic_write_preserves_permissions_and_file_symlinks() {
        use std::io::Write;
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("source.txt");
        let link = dir.path().join("link.txt");
        std::fs::write(&target, b"original").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&target, &link).unwrap();

        write_atomically(&link, |file| {
            assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
            file.write_all(b"updated")
        })
        .unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"updated");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_atomic_write_checks_source_write_access_before_replacement() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.txt");
        std::fs::write(&path, b"original").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();

        let mut closure_called = false;
        let result = write_atomically(&path, |file| {
            closure_called = true;
            file.write_all(b"updated")
        });
        let running_as_root = unsafe { libc::geteuid() == 0 };

        if running_as_root {
            assert!(result.is_ok(), "root can bypass read-only mode bits");
            assert!(closure_called);
            assert_eq!(std::fs::read(&path).unwrap(), b"updated");
        } else {
            assert_eq!(
                result.unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
            assert!(!closure_called);
            assert_eq!(std::fs::read(&path).unwrap(), b"original");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// Every severity, so a gate test reads as the whole range rather than a
    /// pair that happens to straddle it.
    const ALL: [ErrorSeverity; 4] = [
        ErrorSeverity::Error,
        ErrorSeverity::Warning,
        ErrorSeverity::Information,
        ErrorSeverity::Hint,
    ];

    /// A report bound for a file is never colored, whatever the terminal is
    /// doing — the escapes would land in the artifact. The terminal path is
    /// only reachable interactively, so this is the half a test can hold.
    #[test]
    fn a_report_written_to_a_file_is_never_colored() {
        assert!(!color_enabled(false));
    }

    #[test]
    fn fail_on_defaults_to_counting_errors() {
        assert_eq!(FailOn::default(), FailOn::AtLeast(ErrorSeverity::Error));
        assert_eq!(FailOn::default().failing(ALL.into_iter()), 1);
    }

    #[test]
    fn fail_on_counts_everything_at_or_above_the_level() {
        let count = |f: FailOn| f.failing(ALL.into_iter());
        assert_eq!(count(FailOn::AtLeast(ErrorSeverity::Warning)), 2);
        assert_eq!(count(FailOn::AtLeast(ErrorSeverity::Information)), 3);
        assert_eq!(count(FailOn::AtLeast(ErrorSeverity::Hint)), 4);
    }

    #[test]
    fn fail_on_none_never_trips() {
        assert_eq!(FailOn::Never.failing(ALL.into_iter()), 0);
        assert_eq!(
            exit_code(FailOn::Never.failing(ALL.into_iter()), false, false),
            0
        );
    }

    #[test]
    fn parse_fail_on_takes_the_severities_and_none() {
        assert_eq!(parse_fail_on("none").unwrap(), FailOn::Never);
        assert_eq!(parse_fail_on("NONE").unwrap(), FailOn::Never);
        assert_eq!(
            parse_fail_on("warning").unwrap(),
            FailOn::AtLeast(ErrorSeverity::Warning)
        );
        let e = parse_fail_on("critical").unwrap_err();
        assert!(e.contains("critical") && e.contains("none"), "got: {e}");
    }

    #[test]
    fn vanilla_notice_is_silent_with_a_base_game_index() {
        assert_eq!(vanilla_notice(Game::Hoi4, true), None);
        assert_eq!(vanilla_notice(Game::Stellaris, true), None);
    }

    #[test]
    fn vanilla_notice_names_the_disabled_checks_and_the_flags() {
        let msg = vanilla_notice(Game::Hoi4, false).expect("notice without vanilla data");
        assert!(
            msg.contains("CW113, CW222, CW292, CW296, CW297, CW298, CW299, CW500, CW503, CW504"),
            "got: {msg}"
        );
        assert!(msg.contains("--vanilla-cache"), "got: {msg}");
        // Stellaris adds the ship-design and planet-killer families.
        let stl = vanilla_notice(Game::Stellaris, false).expect("notice without vanilla data");
        assert!(stl.contains("CW227, CW229"), "got: {stl}");
    }

    #[test]
    fn empty_input_error_names_the_input_and_resolved_path() {
        let msg = empty_input_error("--rules loaded 0 types", std::path::Path::new("."));
        assert!(msg.contains("--rules loaded 0 types"), "got: {msg}");
        assert!(msg.contains("--allow-empty"), "got: {msg}");
        // The path is absolutized, so a relative CI path is identifiable.
        let here = std::path::absolute(".")
            .expect("resolve current directory")
            .display()
            .to_string();
        assert!(msg.contains(&here), "got: {msg}");
    }
}
