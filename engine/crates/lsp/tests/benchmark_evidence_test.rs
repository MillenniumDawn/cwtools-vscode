//! Exercise the plain-main MD benches' evidence policy under the test harness.
#[path = "../benches/support/evidence.rs"]
mod evidence;

use evidence::{Evidence, Status};

fn fixture(strict: bool) -> Evidence {
    Evidence::with_mode("fixture", strict)
}

#[test]
fn only_complete_evidence_passes_in_strict_mode() {
    fixture(true).finish(Status::Complete);
    for status in [Status::Missing, Status::Invalid] {
        fixture(false).finish(status);
        assert!(std::panic::catch_unwind(|| fixture(true).finish(status)).is_err());
    }
}

#[test]
fn empty_or_unrelated_input_trees_are_invalid() {
    let root = tempfile::tempdir().unwrap();
    let corpus = root.path().join("mod");
    let common = corpus.join("common").join("test");
    let rules = root.path().join("rules");
    std::fs::create_dir_all(&common).unwrap();
    std::fs::create_dir_all(&rules).unwrap();
    let evidence = Evidence::new("fixture");
    assert!(!evidence.roots_valid(&corpus, &rules));

    std::fs::write(common.join("country.txt"), "country = {}").unwrap();
    std::fs::write(rules.join("README.md"), "not rules").unwrap();
    assert!(!evidence.roots_valid(&corpus, &rules));

    std::fs::write(rules.join("rules.cwt"), "country = {}").unwrap();
    assert!(evidence.roots_valid(&corpus, &rules));
}
