use cwtools_driver::Session;
use cwtools_localization::Lang;

use crate::common::{THING_RULES, loc_gate_workspace, workspace_config, write_tree};

#[test]
fn bom_prefixed_csv_loads_without_invalid_key_diagnostic() {
    let ws = write_tree(&[
        ("rules/things.cwt", THING_RULES),
        ("mod/localisation/bom.csv", "\u{feff}csv_key;Text;;;;\n"),
    ]);
    let session = Session::load(workspace_config(ws.path()));
    assert!(session.loc_index().exists_any("csv_key"));
    assert!(
        !session
            .loc_project_diagnostics()
            .iter()
            .any(|d| d.code == "CW276")
    );
}

// ── CW100 loc gate ───────────────────────────────────────────────────────────

fn cw100_count(workspace: &std::path::Path) -> usize {
    let session = Session::load(workspace_config(workspace));
    session
        .validate_all()
        .iter()
        .flat_map(|(_, errs)| errs.iter())
        .filter(|e| e.code == Some("CW100"))
        .count()
}

/// A mod with no `localisation/` at all must not report CW100 for every object:
/// an empty loc index means "loc not loaded", not "nothing is localised". Same
/// gate the LSP applies in `append_missing_loc_errors`.
#[test]
fn cw100_is_suppressed_when_the_loc_index_is_empty() {
    let tmp = loc_gate_workspace(None);
    assert_eq!(
        cw100_count(tmp.path()),
        0,
        "CW100 must not fire when no loc files were loaded"
    );
}

/// With loc data present the gate is open: an object whose required key is
/// missing from a non-empty loc index still reports CW100.
#[test]
fn cw100_still_fires_when_loc_data_exists() {
    let tmp = loc_gate_workspace(Some("l_english:\n unrelated_key:0 \"text\"\n"));
    assert_eq!(
        cw100_count(tmp.path()),
        1,
        "CW100 must still fire for a missing key once loc data is loaded"
    );
}

// ── loc language scoping ─────────────────────────────────────────────────────

/// A temp workspace whose `mod/localisation/` holds one english file, one french
/// file, and one file with an unrecognised language header.
fn loc_language_workspace() -> tempfile::TempDir {
    write_tree(&[
        ("rules/things.cwt", THING_RULES),
        ("mod/common/things/x.txt", "my_thing = { }\n"),
        (
            "mod/localisation/a_l_english.yml",
            "l_english:\n english_key:0 \"e\"\n",
        ),
        (
            "mod/localisation/b_l_french.yml",
            "l_french:\n french_key:0 \"f\"\n",
        ),
        (
            "mod/localisation/c_l_klingon.yml",
            "l_klingon:\n other_key:0 \"k\"\n",
        ),
    ])
}

fn load_scoped(
    workspace: &std::path::Path,
    langs: Option<Vec<Lang>>,
) -> cwtools_driver::SessionWithFiles {
    let mut config = workspace_config(workspace);
    config.loc_languages = langs;
    Session::load(config)
}

#[test]
fn unscoped_loc_load_keeps_every_language() {
    let ws = loc_language_workspace();
    let session = load_scoped(ws.path(), None);
    assert!(session.loc_index().exists_any("english_key"));
    assert!(
        session.loc_index().exists_any("french_key"),
        "the default must keep loading every language"
    );
}

#[test]
fn scoped_loc_load_skips_other_languages() {
    let ws = loc_language_workspace();
    let session = load_scoped(ws.path(), Some(vec![Lang::English]));
    assert!(session.loc_index().exists_any("english_key"));
    assert!(
        !session.loc_index().exists_any("french_key"),
        "a language outside --loc-language should never be parsed"
    );
    assert_eq!(session.loc_index().languages_with_data(), &[Lang::English]);
}

#[test]
fn session_loc_load_filters_the_mod_but_not_vanilla() {
    let ws = loc_language_workspace();
    let mod_loc = ws.path().join("mod/localisation");
    std::fs::write(
        mod_loc.join("skip_mod_l_english.yml"),
        "l_english:\n ignored_mod_key:0 \"m\"\n",
    )
    .unwrap();
    let vanilla = ws.path().join("vanilla");
    let vanilla_loc = vanilla.join("localisation");
    std::fs::create_dir_all(&vanilla_loc).unwrap();
    std::fs::write(
        vanilla_loc.join("skip_vanilla_l_english.yml"),
        "l_english:\n vanilla_key:0 \"v\"\n",
    )
    .unwrap();
    std::fs::write(
        vanilla_loc.join("names.csv"),
        "key;english;french\nvanilla_csv_key;;Nom\n",
    )
    .unwrap();
    let ignore_files = ["skip_*".to_string()];

    let mut config = workspace_config(ws.path());
    config.vanilla = Some(vanilla);
    config.ignore_files = &ignore_files;
    config.loc_languages = Some(vec![Lang::English]);
    let session = Session::load(config);

    assert!(!session.loc_index().exists_any("ignored_mod_key"));
    assert!(session.loc_index().exists_any("vanilla_key"));
    assert!(session.loc_index().exists_any("vanilla_csv_key"));
}

#[test]
fn scoped_loc_load_still_validates_unrecognised_headers() {
    // A file whose header language can't be read isn't scoped out by the loc
    // validator, so the parse-time filter must not drop it either (CW256).
    let ws = loc_language_workspace();
    let session = load_scoped(ws.path(), Some(vec![Lang::English]));
    let diagnostics = session.loc_project_diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|d| d.file.ends_with("c_l_klingon.yml")),
        "unrecognised-header files must still be parsed and linted, got {:?}",
        diagnostics.iter().map(|d| &d.file).collect::<Vec<_>>()
    );
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.file.ends_with("b_l_french.yml")),
        "a scoped-out language reports nothing, same as before"
    );
}

// ── filtered loc linting ─────────────────────────────────────────────────────

/// Files that reference keys defined in other files, a CSV (several projections of one
/// path), an unrecognised header, a parent-only key and a mod-only key.
fn loc_filter_workspace() -> tempfile::TempDir {
    write_tree(&[
        ("rules/things.cwt", THING_RULES),
        ("mod/common/things/x.txt", "my_thing = { }\n"),
        (
            "mod/localisation/a_l_english.yml",
            "l_english:\n a_key:0 \"see $b_key$ and $vanilla_only$ and $missing_key$\"\n",
        ),
        (
            "mod/localisation/b_l_english.yml",
            "l_english:\n b_key:0 \"see $a_key$ and $missing_two$\"\n",
        ),
        (
            "mod/localisation/b_l_french.yml",
            "l_french:\n b_key:0 \"voir $a_key$\"\n",
        ),
        (
            "mod/localisation/names.csv",
            "key;english;french\ncsv_key;see $a_key$ $nope$;x\n",
        ),
        (
            "mod/localisation/c_l_klingon.yml",
            "l_klingon:\n k_key:0 \"k\"\n",
        ),
        (
            "vanilla/localisation/v_l_english.yml",
            "l_english:\n vanilla_only:0 \"v\"\n",
        ),
    ])
}

fn linted_with(
    session: &Session,
    keep: impl Fn(&str) -> bool,
) -> (Vec<cwtools_localization::LocDiagnostic>, usize) {
    let mut linted = 0;
    let diagnostics = session.loc_project_diagnostics_where(|file| {
        let kept = keep(file);
        linted += usize::from(kept);
        kept
    });
    (diagnostics, linted)
}

#[test]
fn filtered_loc_diagnostics_are_the_full_report_filtered_by_path() {
    let ws = loc_filter_workspace();
    let vanilla = ws.path().join("vanilla");
    for langs in [None, Some(vec![Lang::English])] {
        let mut config = workspace_config(ws.path());
        config.vanilla = Some(vanilla.clone());
        config.loc_languages = langs;
        let session = Session::load(config);
        let full = session.loc_project_diagnostics();
        assert!(!full.is_empty());

        let (all, all_linted) = linted_with(&session, |_| true);
        assert_eq!(all, full, "an accept-all filter is the unfiltered report");

        for suffix in [
            "a_l_english.yml",
            "b_l_french.yml",
            "names.csv",
            "c_l_klingon.yml",
        ] {
            let (got, linted) = linted_with(&session, |f| f.ends_with(suffix));
            let want: Vec<_> = full
                .iter()
                .filter(|d| d.file.ends_with(suffix))
                .cloned()
                .collect();
            assert_eq!(got, want, "suffix {suffix}");
            assert!(
                linted < all_linted,
                "suffix {suffix}: {linted} of {all_linted}"
            );
        }

        let (none, linted) = linted_with(&session, |_| false);
        assert!(none.is_empty());
        assert_eq!(linted, 0, "an empty selection lints nothing");
    }
}

#[test]
fn base_game_loc_supplies_keys_but_is_not_linted() {
    let ws = loc_filter_workspace();
    let vanilla = ws.path().join("vanilla");
    let mut config = workspace_config(ws.path());
    config.vanilla = Some(vanilla.clone());
    let session = Session::load(config);

    assert!(session.loc_index().exists_any("vanilla_only"));
    let diagnostics = session.loc_project_diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|d| d.message.contains("missing_key")),
        "the mod's own files are still linted: {diagnostics:?}"
    );
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.message.contains("vanilla_only")),
        "a base-game key resolves: {diagnostics:?}"
    );
    assert!(
        !diagnostics
            .iter()
            .any(|d| std::path::Path::new(&d.file).starts_with(&vanilla)),
        "base-game files are not linted: {diagnostics:?}"
    );
}

#[test]
fn filtered_loc_diagnostics_still_resolve_keys_from_excluded_files() {
    let ws = loc_filter_workspace();
    let vanilla = ws.path().join("vanilla");
    let mut config = workspace_config(ws.path());
    config.vanilla = Some(vanilla);
    let session = Session::load(config);

    let (diagnostics, _) = linted_with(&session, |f| f.ends_with("a_l_english.yml"));
    let messages: Vec<_> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert!(
        messages.iter().any(|m| m.contains("missing_key")),
        "an undefined reference is still reported: {messages:?}"
    );
    assert!(
        !messages
            .iter()
            .any(|m| m.contains("b_key") || m.contains("vanilla_only")),
        "keys from excluded and parent files still resolve: {messages:?}"
    );
}
