//! `fix`: apply (or preview) the fixes the validators emit, and on request their suggestions.

use cwtools_driver::{RulesInput, Session, SessionConfig, VanillaCacheAuto};
use cwtools_game::Game;
use cwtools_info::vanilla_cache;
use cwtools_parser::fix::{PlannedEdit, line_start_bytes};
use cwtools_rules::ruleset_loader::RuleParseError;
use cwtools_validation::inline_ignore::{
    extract_inline_ignored_codes, inline_suppressed, preserves_comments,
};
use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;

use crate::cli::FixArgs;
use crate::run::{
    EXIT_DISCOVERY_FAILED, EXIT_USAGE, ModLayers, announce_config, exit_if_empty,
    gate_vanilla_cache_for_replacements, load_config, missing_required, note, parse_game,
    rebuild_vanilla_cache_if_stale, vanilla_notice,
};
use crate::{codes, config};

/// A fix to apply to one file: the diagnostic code (for the skip warning) paired
/// with the underlying edit. Grouped per file by the `fix` subcommand and handed
/// to `cwtools_parser::fix::plan_resolved_edits`, which owns the overlap resolution
/// the LSP `source.fixAll` action shares.
type PlannedFix = (String, cwtools_parser::fix::SpanEdit);

pub(super) fn run(args: FixArgs) {
    let FixArgs {
        config,
        game,
        directory,
        rules,
        parents: parent_roots,
        vanilla,
        vanilla_cache,
        no_vanilla_cache,
        refresh_vanilla_cache,
        ignore_files,
        ignore_dirs,
        loc_language,
        case_sensitive_files,
        codes: only_flag,
        suggestions,
        apply,
        allow_empty,
    } = args;
    let file_cfg = load_config(config.as_deref(), directory.as_deref());
    let mut applied: Vec<&'static str> = Vec::new();
    let fc = file_cfg.as_ref();
    // `--code` is `fix`'s own spelling of the config's `only-codes`. It
    // predates the validated code flags and stays lenient: an unknown
    // code warns rather than failing the run.
    let only_codes: Vec<String> = only_flag
        .iter()
        .map(|c| c.to_ascii_uppercase())
        .inspect(|c| {
            if codes::entry(c).is_none() {
                eprintln!("warn: --code {c} is not a code the validator emits");
            }
        })
        .collect();
    let ignore_codes = Vec::new();
    config::pick_fields!(fc, applied;
        option game => game "game";
        option directory => directory "directory";
        option rules => rules "rules";
        option vanilla => vanilla "vanilla";
        option vanilla_cache => vanilla_cache "vanilla-cache";
        flag no_vanilla_cache => no_vanilla_cache "no-vanilla-cache";
        flag refresh_vanilla_cache => refresh_vanilla_cache "refresh-vanilla-cache";
        default case_sensitive_files => case_sensitive_files "case-sensitive-files";
        list ignore_files => ignore_files "ignore-files";
        list ignore_dirs => ignore_dirs "ignore-dirs";
        list parent_roots => parents "parents";
        list loc_language => loc_languages "loc-languages";
        list only_codes => only_codes "only-codes";
        list ignore_codes => ignore_codes "ignore-codes";
        flag allow_empty => allow_empty "allow-empty";
    );
    announce_config("fix", fc, &applied, config::FIX_KEYS);

    let game = game.unwrap_or_else(|| missing_required("fix", "--game <GAME>", "game", fc));
    let directory = directory
        .unwrap_or_else(|| missing_required("fix", "--directory <DIRECTORY>", "directory", fc));
    let rules = rules.unwrap_or_else(|| missing_required("fix", "--rules <RULES>", "rules", fc));

    let game_id = parse_game(&game);
    let parent_roots =
        crate::run::resolve_parent_roots(&parent_roots, &directory, game_id, vanilla.as_deref());

    let want = |code: &str| codes::wanted(code, &only_codes, &ignore_codes);

    let (cached_fingerprint, vanilla_cache_index) =
        vanilla_cache.as_ref().map_or((None, None), |p| {
            let loaded = match vanilla_cache::load(p) {
                Ok((cache_game, fp, data)) => {
                    if Game::from_str(&cache_game) != Some(game_id) {
                        eprintln!(
                            "  warn: vanilla cache was built for game '{}', fixing '{}'",
                            cache_game, game
                        );
                    }
                    Some((fp, data))
                }
                Err(e) => {
                    eprintln!(
                        "  warn: could not load vanilla cache {}: {}",
                        p.display(),
                        e
                    );
                    None
                }
            };
            gate_vanilla_cache_for_replacements(
                p,
                loaded,
                ModLayers {
                    primary: &directory,
                    parents: &parent_roots,
                },
                vanilla.as_deref(),
            )
        });

    // Same automatic base-game cache as `validate`, so both commands see
    // the same base-game data (and share the warm cache).
    let vanilla_cache_auto = if no_vanilla_cache || vanilla_cache.is_some() {
        None
    } else {
        cwtools_driver::default_cache_dir().map(|dir| VanillaCacheAuto {
            dir,
            refresh: refresh_vanilla_cache,
        })
    };

    let session = Session::load_with_parse_cache(
        SessionConfig {
            game: game_id,
            rules: RulesInput::from_path(rules.clone()),
            directory: directory.clone(),
            parent_roots: parent_roots.clone(),
            vanilla: vanilla.clone(),
            vanilla_cache: vanilla_cache_index,
            vanilla_cache_auto,
            ignore_files: &ignore_files,
            ignore_dirs: &ignore_dirs,
            loc_languages: if loc_language.is_empty() {
                None
            } else {
                Some(loc_language)
            },
            case_sensitive_files,
            on_rules_diagnostic: Some(&mut |e: RuleParseError| eprintln!("warn: {}", e)),
        },
        cwtools_driver::default_cache_dir(),
    );

    let rebuild_incomplete = if let (Some(cache_path), Some(cached_fp), Some(vanilla_dir)) =
        (&vanilla_cache, &cached_fingerprint, &vanilla)
    {
        // Same stale-cache warn-and-rebuild as `validate`, so both commands
        // leave the file serving this view.
        rebuild_vanilla_cache_if_stale(
            &session,
            cache_path,
            cached_fp,
            ModLayers {
                primary: &directory,
                parents: &parent_roots,
            },
            vanilla_dir,
            game_id,
            !no_vanilla_cache,
        )
    } else {
        false
    };

    if let Some(notice) = vanilla_notice(game_id, session.type_index().complete) {
        note(format!("  note: {notice}"));
    }

    // Same guards as `validate`: a failed walk, an empty ruleset, or an
    // empty file set must not read as "nothing needed fixing".
    if session.discovery_failed || session.is_incomplete() || rebuild_incomplete {
        eprintln!("error: cannot plan fixes from incomplete inputs");
        std::process::exit(EXIT_DISCOVERY_FAILED);
    }
    exit_if_empty(
        session.ruleset().types.len(),
        allow_empty,
        "--rules loaded 0 types",
        &rules,
    );
    exit_if_empty(
        session.checked_files().count(),
        allow_empty,
        "--directory contains no files to fix",
        &directory,
    );

    // Gather fixable diagnostics with their lines, grouped per file in deterministic order. The
    // flag is for the ones that a person has to choose.
    let mut by_file: BTreeMap<std::path::PathBuf, Vec<(u32, bool, PlannedFix)>> = BTreeMap::new();
    for (path, errors) in session.validate_all() {
        for err in errors {
            let code = err.code.unwrap_or_default();
            if !want(code) {
                continue;
            }
            if let Some(fix) = err.fix {
                for edit in fix.edits {
                    by_file.entry(path.clone()).or_default().push((
                        err.line,
                        fix.by_hand,
                        (code.to_string(), edit),
                    ));
                }
            }
        }
    }
    if session.discovery_failed || session.is_incomplete() || rebuild_incomplete {
        eprintln!("error: cannot apply or preview fixes after incomplete validation");
        std::process::exit(EXIT_DISCOVERY_FAILED);
    }

    // Loc diagnostics: only mod-path files (mirror `validate`'s filter).
    let dir_prefix = {
        let s = directory.to_string_lossy();
        if s.ends_with(std::path::MAIN_SEPARATOR) {
            s.into_owned()
        } else {
            format!("{}{}", s, std::path::MAIN_SEPARATOR)
        }
    };
    for d in session.loc_project_diagnostics() {
        if !d.file.starts_with(&dir_prefix) || !want(d.code) {
            continue;
        }
        if let Some(fix) = d.fix {
            for edit in fix.edits {
                by_file
                    .entry(std::path::PathBuf::from(d.file.as_str()))
                    .or_default()
                    .push((d.line as u32, fix.by_hand, (d.code.to_string(), edit)));
            }
        }
    }

    let indexed_sources: HashMap<_, _> = session
        .parsed_files()
        .iter()
        .map(|source| (source.path.as_path(), source))
        .collect();
    let mut files_changed = 0usize;
    let mut edits_applied = 0usize;
    let mut left_out = 0usize;
    let mut write_failed = false;
    for (file, planned) in by_file {
        let file_display = file.display().to_string();
        let text = match indexed_sources.get(file.as_path()) {
            Some(source) => session.read_source_utf8(source),
            None => session.read_loc_source_utf8(&file),
        };
        let text = match text {
            Ok(text) => text,
            Err(error) => {
                eprintln!("warn: could not read {file_display}; skipping its fixes: {error}");
                if session.is_incomplete() {
                    eprintln!("error: cannot apply or preview fixes after a source changed");
                    std::process::exit(EXIT_DISCOVERY_FAILED);
                }
                if apply {
                    write_failed = true;
                }
                continue;
            }
        };
        let ignored = extract_inline_ignored_codes(&text);
        let safe = preserves_comments(&text);
        let planned = planned
            .into_iter()
            .filter(|(line, _, (code, _))| !inline_suppressed(&ignored, *line, code))
            .filter(|(_, by_hand, _)| {
                let leave_out = *by_hand && !suggestions;
                left_out += usize::from(leave_out);
                !leave_out
            })
            .map(|(_, _, fix)| fix)
            .filter(|(_, edit)| safe(edit))
            .collect();
        let (kept, skipped) = cwtools_parser::fix::plan_resolved_edits(&text, planned);
        for code in &skipped {
            eprintln!("warn: {file_display}: skipped a {code} fix (overlaps another edit)");
        }
        if kept.is_empty() {
            continue;
        }
        if apply {
            let fixed = cwtools_parser::fix::apply_planned_edits(&text, &kept);
            if let Err(e) =
                crate::run::write_atomically(&file, |file| file.write_all(fixed.as_bytes()))
            {
                eprintln!("Error writing {file_display}: {e}");
                write_failed = true;
            } else {
                files_changed += 1;
                edits_applied += kept.len();
                println!("fixed {file_display} ({} edit(s))", kept.len());
            }
        } else {
            print!("{}", fix_preview(&file_display, &text, &kept));
            files_changed += 1;
            edits_applied += kept.len();
        }
    }

    if apply {
        println!(
            "\nApplied {} fix(es) across {} file(s)",
            edits_applied, files_changed
        );
    } else {
        println!(
            "\nDry run: {} fix(es) across {} file(s) would be applied (pass --apply to write)",
            edits_applied, files_changed
        );
    }
    if left_out > 0 {
        note(format!(
            "  note: left out {left_out} suggestion(s) that may be wrong; pass --suggestions to include them"
        ));
    }

    if write_failed {
        std::process::exit(EXIT_USAGE);
    }
}

/// A unified-diff-style preview of applying `edits` to `old` under `path`. One
/// hunk per edit (edits are already non-overlapping), showing the touched old
/// lines (`-`) and the resulting new lines (`+`).
fn fix_preview(path: &str, old: &str, edits: &[PlannedEdit]) -> String {
    let starts = line_start_bytes(old);
    let line_of = |byte: usize| match starts.binary_search(&byte) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1),
    };
    // A BOM has no width, so a fix that adds one would look like no change.
    let shown = |line: &str| {
        let line = line.strip_suffix('\n').unwrap_or(line);
        line.replace('\u{feff}', "<U+FEFF>")
    };
    let mut out = format!("--- {path}\n+++ {path}\n");
    for PlannedEdit {
        start: s,
        end: e,
        edit,
    } in edits
    {
        let (s, e, repl) = (*s, *e, edit.replacement.as_str());
        let start_line = line_of(s);
        let end_line = if e > s { line_of(e - 1) } else { start_line };
        let hunk_start = starts[start_line];
        let hunk_end = starts.get(end_line + 1).copied().unwrap_or(old.len());
        let old_seg = &old[hunk_start..hunk_end];
        let new_seg = format!("{}{}{}", &old[hunk_start..s], repl, &old[e..hunk_end]);
        out.push_str(&format!("@@ -{} +{} @@\n", start_line + 1, start_line + 1));
        for l in old_seg.split_inclusive('\n') {
            out.push_str(&format!("-{}\n", shown(l)));
        }
        for l in new_seg.split_inclusive('\n') {
            out.push_str(&format!("+{}\n", shown(l)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_driver::SessionWithFiles;
    use cwtools_parser::ast::{SourcePos, SourceRange};
    use cwtools_parser::fix::SpanEdit;

    fn edit(l0: u32, c0: u16, l1: u32, c1: u16, repl: &str) -> SpanEdit {
        SpanEdit {
            range: SourceRange {
                start: SourcePos { line: l0, col: c0 },
                end: SourcePos { line: l1, col: c1 },
            },
            replacement: repl.to_string(),
        }
    }

    #[test]
    fn late_changed_source_blocks_fix_planning() {
        use super::super::test_support::{ChangeAt, changed_source};

        let changed = "changed = 2\n";
        for timing in [ChangeAt::BeforeValidation, ChangeAt::AfterValidation] {
            let (_tmp, session, path) = changed_source(timing, changed);
            let source = session
                .parsed_files()
                .iter()
                .find(|source| source.path == path)
                .unwrap();
            assert!(session.read_source_utf8(source).is_err());
            assert!(
                session.is_incomplete(),
                "a source that changed after indexing must block fixing"
            );
            assert_eq!(std::fs::read_to_string(path).unwrap(), changed);
        }
    }

    const UNCLOSED_LOC: &str = "\u{feff}l_english:\n key: \"unclosed\n";

    fn loc_session(contents: &[u8]) -> (tempfile::TempDir, SessionWithFiles, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("mod");
        let loc = root.join("localisation");
        std::fs::create_dir_all(&loc).unwrap();
        let path = loc.join("test_l_english.yml");
        std::fs::write(&path, contents).unwrap();
        let rules = tmp.path().join("rules.cwt");
        std::fs::write(&rules, "").unwrap();
        let session = Session::load(SessionConfig {
            game: Game::Hoi4,
            rules: RulesInput::File(rules),
            directory: root,
            parent_roots: vec![],
            vanilla: None,
            vanilla_cache: None,
            vanilla_cache_auto: None,
            ignore_files: &[],
            ignore_dirs: &[],
            loc_languages: None,
            case_sensitive_files: false,
            on_rules_diagnostic: None,
        });
        (tmp, session, path)
    }

    /// The fixable CW268 diagnostic, as `run` reads it: the file by its reported name.
    fn cw268_fix(session: &SessionWithFiles) -> (std::path::PathBuf, Vec<SpanEdit>) {
        let diagnostic = session
            .loc_project_diagnostics()
            .into_iter()
            .find(|d| d.code == "CW268" && d.fix.is_some())
            .expect("fixable localization diagnostic");
        let edits = diagnostic.fix.unwrap().edits.to_vec();
        (std::path::PathBuf::from(diagnostic.file.as_str()), edits)
    }

    #[test]
    fn localization_fix_applies_to_an_unchanged_source() {
        let (_tmp, session, path) = loc_session(UNCLOSED_LOC.as_bytes());
        let (file, edits) = cw268_fix(&session);
        let text = session.read_loc_source_utf8(&file).unwrap();
        assert_eq!(text, UNCLOSED_LOC);
        assert_eq!(
            cwtools_parser::fix::apply_edits(&text, &edits),
            "\u{feff}l_english:\n key: \"unclosed\"\n"
        );
        assert!(!session.is_incomplete());
        assert_eq!(std::fs::read(path).unwrap(), UNCLOSED_LOC.as_bytes());
    }

    #[test]
    fn localization_fix_refuses_an_inserted_line() {
        let (_tmp, session, path) = loc_session(UNCLOSED_LOC.as_bytes());
        let (file, _edits) = cw268_fix(&session);
        let changed = "\u{feff}l_english:\n inserted:0 \"value\"\n key: \"unclosed\n";
        std::fs::write(&path, changed).unwrap();
        assert!(session.read_loc_source_utf8(&file).is_err());
        assert!(
            session.is_incomplete(),
            "a localization source that changed after indexing must block fixing"
        );
        assert_eq!(std::fs::read(path).unwrap(), changed.as_bytes());
    }

    #[test]
    fn localization_fix_classes_growth_inside_a_multibyte_character_as_changed() {
        let (_tmp, session, path) = loc_session(UNCLOSED_LOC.as_bytes());
        let (file, _edits) = cw268_fix(&session);
        // The one-byte-past-the-end read cuts the appended `é` after its lead byte.
        let grown = format!("{UNCLOSED_LOC}é");
        std::fs::write(&path, &grown).unwrap();
        let error = session.read_loc_source_utf8(&file).unwrap_err();
        assert!(error.to_string().contains("changed"), "{error}");
        assert!(session.is_incomplete());
        assert_eq!(std::fs::read(path).unwrap(), grown.as_bytes());
    }

    #[test]
    fn localization_fix_classes_a_deleted_source_as_changed() {
        let (_tmp, session, path) = loc_session(UNCLOSED_LOC.as_bytes());
        let (file, _edits) = cw268_fix(&session);
        std::fs::remove_file(&path).unwrap();
        assert!(session.read_loc_source_utf8(&file).is_err());
        assert!(session.is_incomplete());
    }

    #[test]
    fn localization_fix_keeps_utf8_only_input_policy() {
        let contents = b"\xef\xbb\xbfl_english:\n key: \"caf\xe9\n";
        let (_tmp, session, path) = loc_session(contents);
        let (file, _edits) = cw268_fix(&session);
        assert!(session.read_loc_source_utf8(&file).is_err());
        assert!(
            !session.is_incomplete(),
            "a non-UTF-8 source is refused by policy, not because it changed"
        );
        assert_eq!(std::fs::read(path).unwrap(), contents);
    }

    #[test]
    fn fix_snapshot_keeps_utf8_only_input_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("mod");
        let scripts = root.join("common/ideas");
        std::fs::create_dir_all(&scripts).unwrap();
        let path = scripts.join("non_utf8.txt");
        std::fs::write(&path, b"x = \xFF\n").unwrap();
        let rules = tmp.path().join("rules.cwt");
        std::fs::write(&rules, "").unwrap();
        let session = Session::load(SessionConfig {
            game: Game::Hoi4,
            rules: RulesInput::File(rules),
            directory: root,
            parent_roots: vec![],
            vanilla: None,
            vanilla_cache: None,
            vanilla_cache_auto: None,
            ignore_files: &[],
            ignore_dirs: &[],
            loc_languages: None,
            case_sensitive_files: false,
            on_rules_diagnostic: None,
        });
        let source = session
            .parsed_files()
            .iter()
            .find(|source| source.path == path)
            .unwrap();
        assert!(session.read_source_utf8(source).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"x = \xFF\n");
    }

    // Step 5: multi-edit-per-file ordering. Two non-overlapping edits on one file
    // apply to the same result regardless of the order they were queued.
    #[test]
    fn multiple_edits_per_file_apply_in_descending_order() {
        let text = "aaaa bbbb\n";
        let forward: Vec<PlannedFix> = vec![
            ("CWA".into(), edit(1, 0, 1, 4, "X")),
            ("CWB".into(), edit(1, 5, 1, 9, "Y")),
        ];
        let reversed: Vec<PlannedFix> = vec![
            ("CWB".into(), edit(1, 5, 1, 9, "Y")),
            ("CWA".into(), edit(1, 0, 1, 4, "X")),
        ];
        for planned in [forward, reversed] {
            let (kept, skipped) = cwtools_parser::fix::plan_file_edits(text, planned);
            assert!(skipped.is_empty(), "no overlap expected");
            assert_eq!(kept.len(), 2);
            assert_eq!(cwtools_parser::fix::apply_edits(text, &kept), "X Y\n");
        }
    }

    // Step 5: overlap skip. When two edits overlap, the later one is dropped (and
    // reported) so it can't corrupt the kept edit.
    #[test]
    fn overlapping_edits_skip_and_warn() {
        let text = "aaaa bbbb\n";
        let planned: Vec<PlannedFix> = vec![
            ("CWA".into(), edit(1, 0, 1, 6, "X")), // covers "aaaa b"
            ("CWB".into(), edit(1, 5, 1, 9, "Y")), // overlaps at col 5
        ];
        let (kept, skipped) = cwtools_parser::fix::plan_file_edits(text, planned);
        assert_eq!(kept.len(), 1, "one edit kept");
        assert_eq!(skipped, vec!["CWB".to_string()], "overlapping edit skipped");
        assert_eq!(cwtools_parser::fix::apply_edits(text, &kept), "Xbbb\n");
    }

    /// Runs the three paths a `fix` run takes over one file: plan, apply and preview.
    fn plan_apply_preview(
        text: &str,
        planned: Vec<(&'static str, SpanEdit)>,
    ) -> (Vec<&'static str>, String, String) {
        let (kept, skipped) = cwtools_parser::fix::plan_resolved_edits(text, planned);
        let applied = cwtools_parser::fix::apply_planned_edits(text, &kept);
        (skipped, applied, fix_preview("f", text, &kept))
    }

    #[test]
    fn equal_starts_keep_the_first_input_edit() {
        let text = "abcdef\n";
        let wide = edit(1, 0, 1, 3, "X");
        let narrow = edit(1, 0, 1, 2, "Y");
        let (skipped, applied, preview) =
            plan_apply_preview(text, vec![("W", wide.clone()), ("N", narrow.clone())]);
        assert_eq!(skipped, ["N"]);
        assert_eq!(applied, "Xdef\n");
        assert_eq!(preview, "--- f\n+++ f\n@@ -1 +1 @@\n-abcdef\n+Xdef\n");

        let (skipped, applied, preview) =
            plan_apply_preview(text, vec![("N", narrow), ("W", wide)]);
        assert_eq!(skipped, ["W"]);
        assert_eq!(applied, "Ycdef\n");
        assert_eq!(preview, "--- f\n+++ f\n@@ -1 +1 @@\n-abcdef\n+Ycdef\n");
    }

    #[test]
    fn touching_edits_are_both_kept() {
        let planned = vec![("A", edit(1, 0, 1, 4, "X")), ("B", edit(1, 4, 1, 8, "Y"))];
        let (skipped, applied, preview) = plan_apply_preview("aaaabbbb\n", planned);
        assert!(skipped.is_empty());
        assert_eq!(applied, "XY\n");
        assert_eq!(
            preview,
            "--- f\n+++ f\n@@ -1 +1 @@\n-aaaabbbb\n+Xbbbb\n@@ -1 +1 @@\n-aaaabbbb\n+aaaaY\n"
        );
    }

    #[test]
    fn overlapping_edit_is_skipped_in_every_path() {
        let planned = vec![("A", edit(1, 0, 1, 6, "X")), ("B", edit(1, 5, 1, 9, "Y"))];
        let (skipped, applied, preview) = plan_apply_preview("aaaa bbbb\n", planned);
        assert_eq!(skipped, ["B"]);
        assert_eq!(applied, "Xbbb\n");
        assert_eq!(preview, "--- f\n+++ f\n@@ -1 +1 @@\n-aaaa bbbb\n+Xbbb\n");
    }

    #[test]
    fn same_point_inserts_apply_by_text_but_preview_in_input_order() {
        let planned = vec![("B", edit(1, 1, 1, 1, "B")), ("A", edit(1, 1, 1, 1, "A"))];
        let (skipped, applied, preview) = plan_apply_preview("abc\n", planned);
        assert!(skipped.is_empty());
        assert_eq!(applied, "aABbc\n");
        assert_eq!(
            preview,
            "--- f\n+++ f\n@@ -1 +1 @@\n-abc\n+aBbc\n@@ -1 +1 @@\n-abc\n+aAbc\n"
        );
    }

    #[test]
    fn insert_then_replace_at_one_start_keeps_both_but_replace_then_insert_skips() {
        let insert = edit(1, 1, 1, 1, "I");
        let replace = edit(1, 1, 1, 3, "R");
        let (skipped, applied, preview) =
            plan_apply_preview("abc\n", vec![("I", insert.clone()), ("R", replace.clone())]);
        assert!(skipped.is_empty());
        assert_eq!(applied, "aIR\n");
        assert_eq!(
            preview,
            "--- f\n+++ f\n@@ -1 +1 @@\n-abc\n+aIbc\n@@ -1 +1 @@\n-abc\n+aR\n"
        );

        let (skipped, applied, _) =
            plan_apply_preview("abc\n", vec![("R", replace), ("I", insert)]);
        assert_eq!(skipped, ["I"]);
        assert_eq!(applied, "aR\n");
    }

    #[test]
    fn eof_edit_replaces_the_tail() {
        let text = "é中x\n尾🙂";
        let eof = SourcePos { line: 0, col: 0 };
        let planned = vec![
            ("A", edit(1, 0, 1, 1, "E")),
            (
                "Z",
                SpanEdit {
                    range: SourceRange {
                        start: SourcePos { line: 2, col: 1 },
                        end: eof,
                    },
                    replacement: "!".to_string(),
                },
            ),
        ];
        let (skipped, applied, preview) = plan_apply_preview(text, planned);
        assert!(skipped.is_empty());
        assert_eq!(applied, "E中x\n尾!");
        assert_eq!(
            preview,
            "--- f\n+++ f\n@@ -1 +1 @@\n-é中x\n+E中x\n@@ -2 +2 @@\n-尾🙂\n+尾!\n"
        );
    }

    #[test]
    fn long_multibyte_line_resolves_columns_by_character() {
        let line = "界".repeat(3000);
        let text = format!("{line}\n");
        let planned = vec![
            ("B", edit(1, 2000, 1, 2002, "bb")),
            ("A", edit(1, 10, 1, 11, "a")),
        ];
        let (skipped, applied, preview) = plan_apply_preview(&text, planned);
        assert!(skipped.is_empty());
        let expected = format!(
            "{}a{}bb{}\n",
            "界".repeat(10),
            "界".repeat(1989),
            "界".repeat(998)
        );
        assert_eq!(applied, expected);
        let first = format!("{}a{}", "界".repeat(10), "界".repeat(2989));
        let second = format!("{}bb{}", "界".repeat(2000), "界".repeat(998));
        assert_eq!(
            preview,
            format!(
                "--- f\n+++ f\n@@ -1 +1 @@\n-{line}\n+{first}\n@@ -1 +1 @@\n-{line}\n+{second}\n"
            )
        );
    }
}
