//! `validate`: run the whole engine over a mod directory and render a report.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use cwtools_driver::{RulesInput, Session, SessionConfig, SessionWithFiles, VanillaCacheAuto};
use cwtools_file_manager::path_identity;
use cwtools_game::Game;
use cwtools_info::vanilla_cache;
use cwtools_localization::Lang;
use cwtools_rules::ruleset_loader::RuleParseError;
use cwtools_validation::ErrorSeverity;

use super::watch;
use crate::cli::ValidateArgs;
use crate::diag::{
    Diag, SourceLines, is_ignored, loc_diagnostic_to_diag, rule_error_to_diag, severity_rank,
    validation_to_diag_with_path,
};
use crate::report::ReportType;
use crate::run::{
    EXIT_USAGE, ModLayers, announce_config, color_enabled, exit_code, exit_if_empty,
    gate_vanilla_cache_for_replacements, load_config, load_ignore_hashes, missing_required, note,
    parse_game, rebuild_vanilla_cache_if_stale, report_owns_stdout, status, vanilla_notice,
    warn_if_cache_has_other_rules,
};
use crate::scope::FileScope;
use crate::{codes, config, report, scope};

pub(super) fn run(args: ValidateArgs) {
    let ValidateArgs {
        config,
        game,
        directory,
        rules,
        vanilla,
        parents: parent_roots,
        vanilla_cache,
        no_vanilla_cache,
        refresh_vanilla_cache,
        report_type,
        output_file,
        ignore_hashes,
        output_hashes,
        refresh_hashes,
        inventory,
        ignore_files,
        ignore_dirs,
        loc_language,
        case_sensitive_files,
        min_severity,
        fail_on,
        ignore_codes,
        only_codes,
        files,
        since,
        allow_empty,
        watch: watching,
    } = args;
    let file_cfg = load_config(config.as_deref(), directory.as_deref());
    let mut applied: Vec<&'static str> = Vec::new();
    let fc = file_cfg.as_ref();
    config::pick_fields!(fc, applied;
        option game => game "game";
        option directory => directory "directory";
        option rules => rules "rules";
        option vanilla => vanilla "vanilla";
        option vanilla_cache => vanilla_cache "vanilla-cache";
        flag no_vanilla_cache => no_vanilla_cache "no-vanilla-cache";
        flag refresh_vanilla_cache => refresh_vanilla_cache "refresh-vanilla-cache";
        default case_sensitive_files => case_sensitive_files "case-sensitive-files";
        option report_type => report_type "report-type";
        option min_severity => min_severity "min-severity";
        option fail_on => fail_on "fail-on";
        list ignore_files => ignore_files "ignore-files";
        list ignore_dirs => ignore_dirs "ignore-dirs";
        list parent_roots => parents "parents";
        list loc_language => loc_languages "loc-languages";
        list ignore_codes => ignore_codes "ignore-codes";
        list only_codes => only_codes "only-codes";
        flag allow_empty => allow_empty "allow-empty";
    );
    let mut report_type = report_type.unwrap_or(ReportType::Cli);
    if watching && report_type != ReportType::Cli {
        // The flag form is a clap conflict; this is a `cwtools.toml` written for CI.
        eprintln!("warn: --watch reports as text; ignoring report-type from the config");
        report_type = ReportType::Cli;
    }
    let fail_on = fail_on.unwrap_or_default();
    announce_config("validate", fc, &applied, config::VALIDATE_KEYS);

    let game = game.unwrap_or_else(|| missing_required("validate", "--game <GAME>", "game", fc));
    let directory = directory.unwrap_or_else(|| {
        missing_required("validate", "--directory <DIRECTORY>", "directory", fc)
    });
    let rules =
        rules.unwrap_or_else(|| missing_required("validate", "--rules <RULES>", "rules", fc));
    let ignored = load_ignore_hashes(ignore_hashes.as_deref());

    // Resolved before the session loads: an unresolvable `--since` should fail
    // in a moment, not after a full index.
    let scope = scope::resolve(&files, since.as_deref(), &directory).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(EXIT_USAGE);
    });
    if let Some(s) = &scope {
        for path in s.missing() {
            eprintln!("warn: --file {} is not on disk", path.display());
        }
        if output_hashes.is_some() {
            eprintln!(
                "warn: --output-hashes with --file/--since writes only the scoped subset's \
                 hashes; a baseline built this way drops everything outside it"
            );
        }
    }

    let game_id = parse_game(&game);
    // Explicit CLI/config parents keep precedence across watch reloads.
    let parents_are_explicit = !parent_roots.is_empty();
    let (parent_roots, parent_warnings) = crate::run::resolve_parent_roots_with_warnings(
        &parent_roots,
        &directory,
        game_id,
        vanilla.as_deref(),
    );
    for warning in &parent_warnings {
        eprintln!("warn: {warning}");
    }

    let rules_label = if rules.is_dir() {
        format!("directory {}", rules.display())
    } else {
        format!("file {}", rules.display())
    };
    note(format!(
        "Validating {} files in {} against rules {}",
        game_id,
        directory.display(),
        rules_label
    ));

    // Snapshotted before the first load, so an edit saved while it runs still
    // counts as a change. Ctrl-C ends a watch with status 0, even mid-load.
    let mut poller = watching.then(|| {
        watch::exit_on_interrupt();
        watch::Poller::new(watch::roots(
            &rules,
            &directory,
            &parent_roots,
            vanilla.as_deref(),
            &ignore_dirs,
            &ignore_files,
        ))
    });

    // One pass is the whole load-and-validate pipeline. `--watch` repeats it
    // in full rather than patching the last result: a changed file can move
    // diagnostics in any other (cross-file references, the CW239 use pass), and
    // the parse cache already keeps the unchanged files cheap.
    let mut job = Job {
        game,
        game_id,
        directory,
        rules,
        vanilla,
        parent_roots,
        vanilla_cache,
        no_vanilla_cache,
        refresh_vanilla_cache,
        ignored,
        refresh_hashes,
        ignore_files,
        ignore_dirs,
        loc_language,
        case_sensitive_files,
        min_severity,
        ignore_codes,
        only_codes,
        scope,
        allow_empty,
        cache_dir: cwtools_driver::default_cache_dir(),
    };
    let Analysis {
        diags,
        baseline_suppressed,
        known_hashes,
        vanilla_notice,
        discovery_failed,
        discovery_incomplete,
        session,
        ..
    } = analyze(&job, true);

    if let Some(poller) = poller.as_mut() {
        poller.retune(session.ruleset());
    }

    let totals = report::ReportTotals::new(&diags, baseline_suppressed);
    let out = report::render(
        report_type,
        &diags,
        &totals,
        "Validation complete",
        color_enabled(output_file.is_none()),
        vanilla_notice.as_deref(),
        report::report_root,
    );

    let mut write_failed = match &output_file {
        Some(p) => {
            if let Err(e) = std::fs::write(p, &out) {
                eprintln!("Error writing report {}: {}", p.display(), e);
                true
            } else {
                status(
                    format!(
                        "Wrote {} report ({} errors, {} warnings) to {}",
                        report_type.as_str(),
                        totals.errors,
                        totals.warnings,
                        p.display()
                    ),
                    false,
                );
                false
            }
        }
        None => {
            print!("{}", out);
            false
        }
    };

    // Write the surviving hashes for use as a future baseline.
    if let Some(p) = &output_hashes {
        write_failed |= crate::run::write_hashes(
            p,
            diags
                .iter()
                .map(|d| d.hash.as_str())
                .chain(known_hashes.iter().map(String::as_str)),
            report_owns_stdout(report_type, output_file.as_ref()),
        );
    }

    if let Some(p) = &inventory {
        write_failed |= write_inventory(
            p,
            &session,
            report_owns_stdout(report_type, output_file.as_ref()),
        );
    }

    // A walk that failed on the first pass has nothing to watch: fall through
    // to the usual exit code. Errors in the report do not end a watch.
    let mut last_parent_warnings = parent_warnings;
    if !discovery_failed
        && !discovery_incomplete
        && let Some(poller) = poller
    {
        drop(session);
        watch::follow(poller, diags, |poller| {
            if !parents_are_explicit {
                let (roots, warnings) = crate::run::resolve_parent_roots_with_warnings(
                    &[],
                    &job.directory,
                    game_id,
                    job.vanilla.as_deref(),
                );
                // Identical warnings were printed by an earlier pass.
                if warnings != last_parent_warnings {
                    for warning in &warnings {
                        eprintln!("warn: {warning}");
                    }
                    last_parent_warnings = warnings;
                }
                if roots != job.parent_roots {
                    job.parent_roots = roots;
                    poller.retune_roots(watch::roots(
                        &job.rules,
                        &job.directory,
                        &job.parent_roots,
                        job.vanilla.as_deref(),
                        &job.ignore_dirs,
                        &job.ignore_files,
                    ));
                }
            }
            let rerun = analyze(&job, false);
            if rerun.discovery_failed || rerun.discovery_incomplete || rerun.rules_unreadable {
                eprintln!("warn: could not read the inputs; keeping the previous results");
                return None;
            }
            poller.retune(rerun.session.ruleset());
            Some(rerun.diags)
        });
    }

    let failing = fail_on.failing(diags.iter().map(|d| d.severity));
    if discovery_incomplete {
        eprintln!("error: validation is incomplete because some inputs could not be scanned");
    }
    let code = exit_code(
        failing,
        discovery_failed || discovery_incomplete,
        write_failed,
    );
    if code != 0 {
        std::process::exit(code);
    }
}

fn prepare_script_source(
    sources: &mut SourceLines,
    session: &SessionWithFiles,
    source: &cwtools_driver::SourceFile,
    key: &str,
) {
    #[cfg(test)]
    probe::PREPARED.with_borrow_mut(|keys| keys.push(key.to_string()));
    match session.read_source_text(source) {
        Ok(text) => sources.set_text(key, Some(&text)),
        Err(error) => {
            eprintln!(
                "warn: could not read report source {}: {}",
                source.path.display(),
                error
            );
            sources.set_text(key, None);
        }
    }
}

/// Everything one pass reads, resolved once from the flags and `cwtools.toml`.
struct Job {
    game: String,
    game_id: Game,
    directory: PathBuf,
    rules: PathBuf,
    vanilla: Option<PathBuf>,
    parent_roots: Vec<PathBuf>,
    vanilla_cache: Option<PathBuf>,
    no_vanilla_cache: bool,
    refresh_vanilla_cache: bool,
    ignored: HashSet<String>,
    refresh_hashes: bool,
    ignore_files: Vec<String>,
    ignore_dirs: Vec<String>,
    loc_language: Vec<Lang>,
    case_sensitive_files: bool,
    min_severity: Option<ErrorSeverity>,
    ignore_codes: Vec<String>,
    only_codes: Vec<String>,
    scope: Option<FileScope>,
    allow_empty: bool,
    /// Where the parse cache lives; tests pass `None` to keep it off the user's disk.
    cache_dir: Option<PathBuf>,
}

/// What a pass found.
struct Analysis {
    diags: Vec<Diag>,
    baseline_suppressed: usize,
    known_hashes: Vec<String>,
    vanilla_notice: Option<String>,
    discovery_failed: bool,
    discovery_incomplete: bool,
    rules_unreadable: bool,
    /// Held so a failing plain run exits before paying for the teardown.
    session: SessionWithFiles,
}

/// Load the session and collect every diagnostic the report keeps. A reload
/// (`first_run` false) skips what only the first pass should do: exiting on an
/// empty input, which a half-saved file can cause for a moment; rebuilding the
/// base-game cache; and honouring `--refresh-vanilla-cache`.
fn analyze(job: &Job, first_run: bool) -> Analysis {
    let Job {
        game,
        game_id,
        directory,
        rules,
        vanilla,
        parent_roots,
        vanilla_cache,
        no_vanilla_cache,
        refresh_vanilla_cache,
        ignored,
        refresh_hashes,
        ignore_files,
        ignore_dirs,
        loc_language,
        case_sensitive_files,
        min_severity,
        ignore_codes,
        only_codes,
        scope,
        allow_empty,
        cache_dir,
    } = job;
    let game_id = *game_id;

    // Per-phase timings on stderr when CWTOOLS_TIMINGS is set.
    let _timings = std::env::var_os("CWTOOLS_TIMINGS").is_some();
    let mut _tprev = std::time::Instant::now();
    macro_rules! tlog {
        ($label:expr) => {{
            if _timings {
                eprintln!("  [t] {} {:?}", $label, _tprev.elapsed());
            }
            _tprev = std::time::Instant::now();
        }};
    }

    // Load a pre-generated vanilla index, if given (faster than --vanilla;
    // resolves base-game references without re-parsing the install).
    // Fingerprint comparison happens after the session is loaded (needs
    // the ruleset); stale caches are detected there and re-generated.
    let (cached_fingerprint, vanilla_cache_index) = vanilla_cache
        .as_ref()
        .map_or((None, None), |cache_path| {
            let loaded = match vanilla_cache::load(cache_path) {
                Ok((cache_game, cached_fp, data)) => {
                    if Game::from_str(&cache_game) != Some(game_id) {
                        eprintln!(
                            "  warn: vanilla cache was built for game '{}', validating '{}'",
                            cache_game, game
                        );
                    }
                    let total: usize = data.per_type.values().map(|v| v.len()).sum();
                    note(format!(
                        "  Loaded {} base-game instances, {} loc languages, {} files from cache {} (fp: {})",
                        total,
                        data.aux.loc_keys.len(),
                        data.aux.file_paths.len(),
                        cache_path.display(),
                        cached_fp,
                    ));
                    Some((cached_fp, data))
                }
                Err(e) => {
                    eprintln!(
                        "  warn: could not load vanilla cache {}: {}",
                        cache_path.display(),
                        e
                    );
                    None
                }
            };
            gate_vanilla_cache_for_replacements(
                cache_path,
                loaded,
                ModLayers {
                    primary: directory,
                    parents: parent_roots,
                },
                vanilla.as_deref(),
            )
        });

    // Without an explicit --vanilla-cache, keep one under the OS cache dir
    // so repeat runs don't re-parse the whole install. The driver keys it
    // on game version + ruleset shape and rebuilds it when either moves.
    let vanilla_cache_auto = if *no_vanilla_cache || vanilla_cache.is_some() {
        None
    } else {
        cwtools_driver::default_cache_dir().map(|dir| VanillaCacheAuto {
            dir,
            refresh: *refresh_vanilla_cache && first_run,
        })
    };

    // Build the whole engine pipeline through the shared driver: parse
    // rules, discover/parse mod files, build the type/var/vanilla indexes,
    // expand modifier keys, build the loc index, prebuild the scope
    // registry. The CLI and LSP share this one implementation.
    //
    // A broken `.cwt` silently degrades every check below it, so the
    // ruleset's own problems are collected here and reported as ordinary
    // diagnostics rather than left on stderr for nobody to read.
    let mut rule_errors: Vec<RuleParseError> = Vec::new();
    let session = Session::load_with_parse_cache(
        SessionConfig {
            game: game_id,
            rules: RulesInput::from_path(rules.clone()),
            directory: directory.clone(),
            parent_roots: parent_roots.clone(),
            vanilla: vanilla.clone(),
            vanilla_cache: vanilla_cache_index,
            vanilla_cache_auto,
            ignore_files,
            ignore_dirs,
            loc_languages: if loc_language.is_empty() {
                None
            } else {
                Some(loc_language.clone())
            },
            case_sensitive_files: *case_sensitive_files,
            on_rules_diagnostic: Some(&mut |e: RuleParseError| rule_errors.push(e)),
        },
        cache_dir.clone(),
    );
    let ruleset = session.ruleset();
    note(format!(
        "  Loaded {} types, {} enums, {} aliases",
        ruleset.types.len(),
        ruleset.enums.len(),
        ruleset.aliases.len()
    ));
    let checked_count = session.checked_files().count();
    note(format!("  Discovered {checked_count} files"));

    // Whole-run notice, not a diagnostic: nothing in the mod is wrong, the run
    // just could not answer for these families. `complete` is the gate the
    // checks themselves read, so the two cannot drift apart. Kept on stderr for
    // every format, and carried in the report body for the two CI formats that
    // have a run-level slot for it.
    let vanilla_notice = vanilla_notice(game_id, session.type_index().complete);
    if let Some(notice) = &vanilla_notice {
        note(format!("  note: {notice}"));
    }

    // The discovered files the scope covers. Everything is still indexed, so
    // the cross-file checks are unaffected; the driver skips validating the
    // rest where it can, and the report filter below is what makes the run
    // correct either way.
    let selected = scope.as_ref().map(|s| s.select(session.checked_files()));
    if let (Some(scope), Some(selected)) = (scope, &selected) {
        note(format!("  Reporting on {} of them", selected.len()));
        for path in scope.unchecked(selected).filter(|_| first_run) {
            eprintln!("warn: --file {} is not checked by this run", path.display());
        }
    }

    // Nothing to validate is a failure, not a clean run. A failed walk
    // already exits 3 below, so don't relabel it as an empty input.
    if first_run && !session.discovery_failed && !session.discovery_incomplete {
        exit_if_empty(
            ruleset.types.len(),
            *allow_empty,
            "--rules loaded 0 types",
            rules,
        );
        exit_if_empty(
            checked_count,
            *allow_empty,
            "--directory contains no files to validate",
            directory,
        );
    }

    // Vanilla-cache freshness check. If both --vanilla-cache and --vanilla
    // are given we can compute the install, ruleset and replacement-view
    // fingerprint and detect staleness. THIS run already used the
    // cached data (the cache short-circuits the vanilla walk); the
    // rebuild makes the next run correct.
    let mut rebuild_incomplete = false;
    if first_run && let (Some(cache_path), Some(fp_loaded)) = (vanilla_cache, &cached_fingerprint) {
        if let Some(vanilla_dir) = vanilla {
            rebuild_incomplete = rebuild_vanilla_cache_if_stale(
                &session,
                cache_path,
                fp_loaded,
                ModLayers {
                    primary: directory,
                    parents: parent_roots,
                },
                vanilla_dir,
                game_id,
                !*no_vanilla_cache,
            );
        } else {
            warn_if_cache_has_other_rules(&session, cache_path, fp_loaded);
        }
    }

    tlog!("load");

    // The driver validates files in parallel, in input order, so the
    // report is byte-for-byte identical to the sequential version.
    let want_legacy_hash = !ignored.is_empty();
    let mut sources = SourceLines::default();
    let mut diags: Vec<Diag> = Vec::new();
    let mut baseline_suppressed = 0;
    let mut known_hashes: Vec<String> = Vec::new();
    let mut place_row = |d: Diag| {
        if let Some(min_sev) = min_severity
            && severity_rank(d.severity) < severity_rank(*min_sev)
        {
            return;
        }
        if is_ignored(ignored, &d) {
            baseline_suppressed += 1;
            if *refresh_hashes {
                known_hashes.push(d.hash);
            }
        } else {
            diags.push(d);
        }
    };

    let rules_unreadable = rule_errors.iter().any(|e| e.retryable_io);

    // The ruleset's own problems lead the report: they explain whatever the
    // checks below then failed to catch. Hashed against the rules root so a
    // baseline survives the ruleset being checked out elsewhere, and filtered
    // by the same code and hash policy as everything else.
    for err in rule_errors {
        if !codes::wanted(err.code, only_codes, ignore_codes)
            || !scope::wanted(scope.as_ref(), &err.file.to_string_lossy())
            || sources.inline_suppressed(&err.file.to_string_lossy(), err.line, err.code)
        {
            continue;
        }
        let line_text = sources
            .trimmed(&err.file.to_string_lossy(), err.line)
            .to_string();
        let d = rule_error_to_diag(rules, err, &line_text, want_legacy_hash);
        place_row(d);
    }

    let indexed_sources: HashMap<_, _> = session
        .parsed_files()
        .iter()
        .map(|file| (file.path.as_path(), file))
        .collect();
    for (path, errors) in session.validate_selected(selected.as_ref()) {
        let file_key = path_identity(&path);
        let display_file = path.display().to_string();
        if !scope::wanted(scope.as_ref(), &display_file) {
            continue;
        }
        let mut prepared = false;
        for err in errors {
            // Same placement as the hash baseline: a suppressed code
            // never reaches the counts, the report or --output-hashes.
            let code = err.code.unwrap_or_default();
            if !codes::wanted(code, only_codes, ignore_codes) {
                continue;
            }
            // Read the indexed source on the first wanted diagnostic only. An
            // unseeded slot would be read natively, unbound to the snapshot.
            if !prepared {
                let source = indexed_sources
                    .get(path.as_path())
                    .expect("validation only returns indexed sources");
                prepare_script_source(&mut sources, &session, source, &file_key);
                prepared = true;
            }
            // The inline `# cwtools-ignore` directive suppresses the same
            // way, scoped to the diagnostic's own line and its neighbours.
            if sources.inline_suppressed_path(&file_key, &path, err.line, code) {
                continue;
            }
            let line_text = sources.trimmed_path(&file_key, &path, err.line);
            let d = validation_to_diag_with_path(
                directory,
                err,
                &path,
                display_file.clone(),
                line_text,
                want_legacy_hash,
            );
            place_row(d);
        }
    }
    tlog!("validate-config");

    // Provinces no region or state takes, reported on the map itself.
    if let Some((path, errors)) = session.province_diagnostics() {
        let display_file = path.display().to_string();
        if scope::wanted(scope.as_ref(), &display_file) {
            for err in errors {
                let code = err.code.unwrap_or_default();
                if !codes::wanted(code, only_codes, ignore_codes)
                    || sources.inline_suppressed(&display_file, err.line, code)
                {
                    continue;
                }
                let line_text = sources.trimmed(&display_file, err.line).to_string();
                let d = validation_to_diag_with_path(
                    directory,
                    err,
                    &path,
                    display_file.clone(),
                    &line_text,
                    want_legacy_hash,
                );
                place_row(d);
            }
        }
    }

    // Loc-file checks (CW225/CW234/CW259/CW268/CW275). Resolve refs
    // against the full mod+vanilla union but only report mod-path files.
    // Ensure the prefix has a trailing separator so `/mods/MD` doesn't
    // accidentally match `/mods/MD-assets`.
    let dir_prefix = {
        let s = directory.to_string_lossy();
        if s.ends_with(std::path::MAIN_SEPARATOR) {
            s.into_owned()
        } else {
            format!("{}{}", s, std::path::MAIN_SEPARATOR)
        }
    };
    // The directory and scope filters run before linting, so excluded files are never
    // linted. Every diagnostic's `file` is the path of the file it came from.
    let loc_diagnostics = session.loc_project_diagnostics_where(|file| {
        file.starts_with(&dir_prefix) && scope::wanted(scope.as_ref(), file)
    });
    for d in loc_diagnostics {
        if !codes::wanted(d.code, only_codes, ignore_codes)
            || sources.inline_suppressed(&d.file, d.line as u32, d.code)
        {
            continue;
        }
        let line_text = sources.trimmed(&d.file, d.line as u32).to_string();
        let d = loc_diagnostic_to_diag(directory, d, &line_text, want_legacy_hash);
        place_row(d);
    }
    tlog!("validate-loc");

    // Memory report (CWTOOLS_PROFILE=1): RSS at the end of a single
    // validate pass (a good proxy for peak) plus a per-component
    // breakdown, to track the 1.5 GB target and see where bytes go.
    if cwtools_profiling::profile_enabled() {
        let mib = |b: usize| cwtools_profiling::format_mib(b as u64);
        let parsed = session.parsed_files();
        let type_index = session.type_index();
        let loc_index = session.loc_index();
        let rules_table = session.string_table();
        if let Some(rss) = cwtools_profiling::current_rss_bytes() {
            eprintln!(
                "  [profile] RSS {} after validating {} files",
                cwtools_profiling::format_mib(rss),
                parsed.len()
            );
        }
        let st = rules_table.stats();
        eprintln!(
            "  [profile]   string_table: {} ({} entries, strings {}, keys {}, {} overlay entries in {} regions)",
            mib(st.total_bytes()),
            st.entries,
            mib(st.id_to_string_bytes),
            mib(st.map_key_bytes),
            st.overlay_entries,
            st.overlay_regions,
        );
        let type_instances: usize = type_index.map().values().map(|v| v.len()).sum();
        eprintln!(
            "  [profile]   parsed ASTs released after indexing ({} files)",
            parsed.len()
        );
        eprintln!(
            "  [profile]   type_index: {} instances in {} types; loc union: {} keys",
            type_instances,
            type_index.map().len(),
            loc_index.union().len()
        );
    }

    Analysis {
        diags,
        baseline_suppressed,
        known_hashes,
        vanilla_notice,
        discovery_failed: session.discovery_failed,
        discovery_incomplete: session.is_incomplete() || rebuild_incomplete,
        rules_unreadable,
        session,
    }
}

/// Per-thread record of the sources `prepare_script_source` read. The report loop
/// runs on the calling thread, so parallel tests do not mix.
#[cfg(test)]
mod probe {
    use std::cell::RefCell;

    thread_local! {
        pub(super) static PREPARED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{ChangeAt, changed_source};
    use super::{Job, analyze, prepare_script_source, probe};
    use crate::diag::SourceLines;
    use cwtools_file_manager::path_identity;
    use cwtools_game::Game;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    #[test]
    fn inventory_lists_effective_files_and_definitions_by_layer() {
        let tmp = tempfile::tempdir().unwrap();
        let write = |rel: &str, text: &str| {
            let path = tmp.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "rules.cwt",
            "types = {\n\ttype[scripted_trigger] = { path = \"game/common/scripted_triggers\" }\n\ttype[scripted_effect] = { path = \"game/common/scripted_effects\" }\n}\n",
        );
        write(
            "vanilla/common/scripted_triggers/00_base.txt",
            "shared = { always = yes }\nbase_only = { always = yes }\n",
        );
        write(
            "vanilla/common/scripted_effects/replaced/hidden.txt",
            "hidden_effect = { }\n",
        );
        write(
            "parent/common/scripted_effects/parent.txt",
            "parent_effect = { }\n",
        );
        write(
            "parent/common/scripted_triggers/override.txt",
            "overridden = { always = yes }\n",
        );
        write(
            "mod/descriptor.mod",
            "name = \"test\"\nreplace_path = \"common/scripted_effects/replaced\"\n",
        );
        write(
            "mod/common/scripted_triggers/override.txt",
            "shared = { always = yes }\n",
        );
        write("mod/common/scripted_effects/mod.txt", "shared = { }\n");

        let session = cwtools_driver::Session::load(cwtools_driver::SessionConfig {
            game: Game::Hoi4,
            rules: cwtools_driver::RulesInput::File(tmp.path().join("rules.cwt")),
            directory: tmp.path().join("mod"),
            parent_roots: vec![tmp.path().join("parent")],
            vanilla: Some(tmp.path().join("vanilla")),
            vanilla_cache: None,
            vanilla_cache_auto: None,
            ignore_files: &[],
            ignore_dirs: &[],
            loc_languages: None,
            case_sensitive_files: false,
            on_rules_diagnostic: None,
        });
        let doc = super::inventory_json(&session);
        let rows = |key: &str, field: &str| -> Vec<(String, String)> {
            doc[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row[field].as_str().unwrap().to_string(),
                        row["layer"].as_str().unwrap().to_string(),
                    )
                })
                .collect()
        };
        let pairs = |items: &[(&str, &str)]| -> Vec<(String, String)> {
            items
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect()
        };
        // The parent's override.txt is shadowed by the mod's copy.
        assert_eq!(
            rows("files", "path"),
            pairs(&[
                ("common/scripted_effects/mod.txt", "mod"),
                ("common/scripted_effects/parent.txt", "parent"),
                ("common/scripted_triggers/override.txt", "mod"),
            ])
        );
        assert_eq!(
            rows("scripted_triggers", "name"),
            pairs(&[
                ("base_only", "base_game"),
                ("shared", "mod"),
                ("shared", "base_game"),
            ])
        );
        // `replace_path` hides the base game's effect; a trigger and an effect
        // may share a name.
        assert_eq!(
            rows("scripted_effects", "name"),
            pairs(&[("parent_effect", "parent"), ("shared", "mod")])
        );
        assert_eq!(
            rows("scripted_triggers", "path")[0].0,
            "common/scripted_triggers/00_base.txt"
        );
    }

    /// A mod's event files: CW107 only, CW107 and CW121, both with an inline
    /// directive, and nothing to report.
    const FILES: [(&str, &str); 4] = [
        (
            "excluded.txt",
            "namespace = test_events\n\ncountry_event = {\n\tid = test.1\n}\n",
        ),
        (
            "mixed.txt",
            "namespace = test_events\n\ncountry_event = {\n\tid = test.2\n\timmediate = { if = { } }\n}\n",
        ),
        (
            "suppressed.txt",
            "namespace = test_events\n\ncountry_event = { # cwtools-ignore CW107\n\tid = test.3\n\timmediate = { if = { } } # cwtools-ignore CW121\n}\n",
        ),
        ("clean.txt", "namespace = test_events\n"),
    ];

    /// File, code, line, hash and legacy hash: what tells two report rows apart.
    type Row = (String, &'static str, u32, String, String);

    /// Run a pass over `FILES` with `only` and `ignore` as the code policy. Returns
    /// the report rows in report order and the sorted names of the files read.
    fn report(only: &[&str], ignore: &[&str]) -> (Vec<Row>, Vec<String>) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("mod");
        let events = root.join("events");
        std::fs::create_dir_all(&events).unwrap();
        for (name, text) in FILES {
            std::fs::write(events.join(name), text).unwrap();
        }
        let strings = |codes: &[&str]| codes.iter().map(ToString::to_string).collect();
        let job = Job {
            game: "stellaris".to_string(),
            game_id: Game::Stellaris,
            directory: root,
            rules: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rules"),
            vanilla: None,
            parent_roots: vec![],
            vanilla_cache: None,
            no_vanilla_cache: true,
            refresh_vanilla_cache: false,
            // Never matches a row, but turns the legacy hash on.
            ignored: HashSet::from(["unused".to_string()]),
            refresh_hashes: false,
            ignore_files: vec![],
            ignore_dirs: vec![],
            loc_language: vec![],
            case_sensitive_files: false,
            min_severity: None,
            ignore_codes: strings(ignore),
            only_codes: strings(only),
            scope: None,
            allow_empty: false,
            cache_dir: None,
        };
        probe::PREPARED.with_borrow_mut(Vec::clear);
        let analysis = analyze(&job, false);
        let mut reads: Vec<_> =
            probe::PREPARED.with_borrow(|keys| keys.iter().map(|key| file_name(key)).collect());
        reads.sort();
        let rows = analysis
            .diags
            .iter()
            .map(|d| {
                let (hash, legacy_hash) = (d.hash.clone(), d.legacy_hash.clone());
                (file_name(&d.file), d.code, d.line, hash, legacy_hash)
            })
            .collect();
        (rows, reads)
    }

    fn file_name(path: &str) -> String {
        Path::new(path)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn an_unfiltered_run_reads_each_file_with_diagnostics_once() {
        let (rows, reads) = report(&[], &[]);
        assert_eq!(reads, ["excluded.txt", "mixed.txt", "suppressed.txt"]);
        let codes: Vec<_> = rows.iter().map(|row| (row.0.as_str(), row.1)).collect();
        assert_eq!(codes.len(), 3, "{codes:?}");
        for expected in [
            ("excluded.txt", "CW107"),
            ("mixed.txt", "CW107"),
            ("mixed.txt", "CW121"),
        ] {
            assert!(codes.contains(&expected), "{codes:?}");
        }
    }

    #[test]
    fn a_file_reported_only_through_excluded_codes_is_not_read() {
        let (_, reads) = report(&["CW121"], &[]);
        assert_eq!(reads, ["mixed.txt", "suppressed.txt"]);

        let (rows, reads) = report(&[], &["CW107", "CW121"]);
        assert!(rows.is_empty() && reads.is_empty());
    }

    #[test]
    fn a_filtered_run_keeps_the_rows_hashes_and_order_of_an_unfiltered_one() {
        let (all, _) = report(&[], &[]);
        let (only, _) = report(&["CW121"], &[]);
        let (rest, _) = report(&[], &["CW121"]);
        let keep = |wanted: bool| -> Vec<Row> {
            all.iter()
                .filter(|row| (row.1 == "CW121") == wanted)
                .cloned()
                .collect()
        };
        assert!(!only.is_empty() && !rest.is_empty());
        assert!(all.iter().all(|row| !row.3.is_empty() && !row.4.is_empty()));
        assert_eq!(only, keep(true));
        assert_eq!(rest, keep(false));
        assert!(
            all.iter().all(|row| row.0 != "suppressed.txt"),
            "inline directives still suppress both codes"
        );
    }

    // Validation flags an edit made before it ran, so skipping the report read
    // for an excluded file keeps the exit code.
    #[test]
    fn a_source_changed_before_validation_is_flagged_without_a_report_read() {
        let (_tmp, session, _path) =
            changed_source(ChangeAt::BeforeValidation, &"changed = ".repeat(1024));
        assert!(session.is_incomplete());
    }

    // Only the report read notices an edit made after validation, so a file
    // whose diagnostics are all excluded no longer marks the run incomplete.
    #[test]
    fn a_source_changed_after_validation_is_flagged_only_by_a_report_read() {
        let (_tmp, session, _path) =
            changed_source(ChangeAt::AfterValidation, &"changed = ".repeat(1024));
        assert!(!session.is_incomplete());
    }

    #[test]
    fn reporting_never_rereads_a_grown_script_without_its_snapshot_bound() {
        for timing in [ChangeAt::BeforeValidation, ChangeAt::AfterValidation] {
            let (_tmp, session, path) = changed_source(timing, &"changed = ".repeat(1024));
            let source = session
                .parsed_files()
                .iter()
                .find(|f| f.path == path)
                .unwrap();
            let key = path_identity(&path);
            let mut sources = SourceLines::default();
            prepare_script_source(&mut sources, &session, source, &key);
            assert_eq!(sources.trimmed_path(&key, &path, 1), "");
            assert!(session.is_incomplete());
            assert_ne!(
                crate::run::exit_code(0, session.is_incomplete(), false),
                0,
                "an incomplete validation must not exit successfully"
            );
        }
    }
}

/// The scripted symbol types the inventory lists, by the type names the rules use.
const INVENTORY_TYPES: [(&str, &str); 2] = [
    ("scripted_triggers", "scripted_trigger"),
    ("scripted_effects", "scripted_effect"),
];

/// The `--inventory` document. Built from the loaded session, so it costs no
/// second scan.
fn inventory_json(session: &SessionWithFiles) -> serde_json::Value {
    let files: Vec<serde_json::Value> = session
        .effective_files()
        .into_iter()
        .map(|file| {
            serde_json::json!({
                "path": file.logical_path,
                "layer": file.layer.as_str(),
                "source": path_identity(&file.path),
            })
        })
        .collect();
    let mut doc = serde_json::Map::new();
    doc.insert("version".into(), 1.into());
    doc.insert("files".into(), files.into());
    for (key, type_name) in INVENTORY_TYPES {
        let definitions: Vec<serde_json::Value> = session
            .type_definitions(type_name)
            .into_iter()
            .map(|definition| {
                serde_json::json!({
                    "name": definition.name,
                    "layer": definition.layer.as_str(),
                    "path": definition.logical_path,
                    "line": definition.line,
                })
            })
            .collect();
        doc.insert(key.into(), definitions.into());
    }
    doc.into()
}

/// Write the inventory, returning whether the write failed.
fn write_inventory(path: &std::path::Path, session: &SessionWithFiles, divert: bool) -> bool {
    let doc = inventory_json(session);
    let mut text = serde_json::to_string_pretty(&doc).expect("inventory serializes");
    text.push('\n');
    match std::fs::write(path, text) {
        Ok(()) => {
            status(
                format!(
                    "Wrote inventory ({} files) to {}",
                    doc["files"].as_array().map_or(0, Vec::len),
                    path.display()
                ),
                divert,
            );
            false
        }
        Err(e) => {
            eprintln!("Error writing inventory {}: {}", path.display(), e);
            true
        }
    }
}
