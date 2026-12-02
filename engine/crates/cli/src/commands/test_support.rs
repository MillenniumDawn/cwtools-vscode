//! Shared test fixture for a source changing after the driver has indexed it.

use cwtools_driver::{RulesInput, Session, SessionConfig, SessionWithFiles};
use cwtools_game::Game;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug)]
pub(super) enum ChangeAt {
    BeforeValidation,
    AfterValidation,
}

pub(super) fn changed_source(
    timing: ChangeAt,
    replacement: &str,
) -> (tempfile::TempDir, SessionWithFiles, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("mod");
    let scripts = root.join("common/ideas");
    std::fs::create_dir_all(&scripts).unwrap();
    let path = scripts.join("test.txt");
    std::fs::write(&path, "x = 1\n").unwrap();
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
    if matches!(timing, ChangeAt::BeforeValidation) {
        std::fs::write(&path, replacement).unwrap();
    }
    let _ = session.validate_all();
    if matches!(timing, ChangeAt::AfterValidation) {
        assert!(!session.is_incomplete(), "unchanged at validation time");
        std::fs::write(&path, replacement).unwrap();
    }
    (tmp, session, path)
}
