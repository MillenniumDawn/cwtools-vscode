//! Paths the engine's tests and benches build from the same few places.

use std::path::{Path, PathBuf};

/// An absolute path spelled the host's way, for tests that must not hardcode a
/// leading `/`: on Windows that names the current drive's root, which
/// `Url::from_file_path` and `Path::is_absolute` both refuse.
pub fn abs(tail: &str) -> String {
    if cfg!(windows) {
        format!("C:/{tail}")
    } else {
        format!("/{tail}")
    }
}

/// [`abs`] as a `PathBuf`.
pub fn abs_path(tail: &str) -> PathBuf {
    PathBuf::from(abs(tail))
}

/// The `engine/testfiles` fixture root, shared by the parser, cache, driver and
/// `cwtools_lsp` tests. Join `performancetest2` for the Stellaris mod slice.
pub fn testfiles() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testfiles")
}

/// The folder holding the sibling checkouts the benches read: `CWTOOLS_PROJECTS`,
/// else the folder this repo sits in.
pub fn projects_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("CWTOOLS_PROJECTS") {
        return Some(PathBuf::from(dir));
    }
    // From crates/test_support, the repo root is ../../.., and siblings sit next to it.
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    repo.join("..").canonicalize().ok()
}

/// A checkout for the benches: the folder `var` names, else `name` under
/// [`projects_dir`]. Without `CWTOOLS_PROJECTS`, search up to two parents for
/// sibling checkouts outside linked worktrees. `None` when none exists.
pub fn checkout(var: &str, name: &str) -> Option<PathBuf> {
    if let Ok(dir) = std::env::var(var) {
        return Some(PathBuf::from(dir));
    }
    let explicit = std::env::var_os("CWTOOLS_PROJECTS").is_some();
    find_checkout(&projects_dir()?, name, !explicit)
}

/// Check the nearest folder first. Nested worktrees under
/// `<projects>/worktrees/<repo>/<tree>` can be two levels below the sibling
/// checkouts. An explicit projects directory never searches outside itself.
fn find_checkout(dir: &Path, name: &str, search_parents: bool) -> Option<PathBuf> {
    let candidates = if search_parents { 3 } else { 1 };
    dir.ancestors()
        .take(candidates)
        .map(|base| base.join(name))
        .find(|candidate| candidate.is_dir())
}

/// The `cwtools-hoi4-config/Config` [`checkout`], named by `CWTOOLS_RULES`.
pub fn rules_dir() -> Option<PathBuf> {
    checkout("CWTOOLS_RULES", "cwtools-hoi4-config/Config")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_checkout_reads_the_folder_above_a_worktree_root() {
        let tree = tempfile::tempdir().unwrap();
        let worktrees = tree.path().join("worktrees");
        std::fs::create_dir_all(&worktrees).unwrap();
        std::fs::create_dir_all(tree.path().join("rules/Config")).unwrap();

        assert_eq!(
            find_checkout(&worktrees, "rules/Config", true),
            Some(tree.path().join("rules/Config"))
        );
        assert_eq!(find_checkout(&worktrees, "rules/Config", false), None);
    }

    #[test]
    fn find_checkout_finds_corpus_and_rules_from_nested_worktrees() {
        let tree = tempfile::tempdir().unwrap();
        let root = tree.path();
        let nested = root.join("worktrees/cwtools-vscode");
        std::fs::create_dir_all(&nested).unwrap();
        for name in ["Millennium-Dawn", "cwtools-hoi4-config/Config"] {
            let checkout = root.join(name);
            std::fs::create_dir_all(&checkout).unwrap();
            assert_eq!(find_checkout(&nested, name, true), Some(checkout));
            assert_eq!(find_checkout(&nested, name, false), None);
        }
        std::fs::create_dir_all(nested.join("Millennium-Dawn")).unwrap();
        assert_eq!(
            find_checkout(&nested, "Millennium-Dawn", false),
            Some(nested.join("Millennium-Dawn"))
        );
    }

    #[test]
    fn find_checkout_does_not_walk_above_two_parents() {
        let tree = tempfile::tempdir().unwrap();
        let nested = tree.path().join("worktrees/cwtools-vscode/extra");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(tree.path().join("corpus")).unwrap();
        assert_eq!(find_checkout(&nested, "corpus", true), None);
    }

    #[test]
    fn find_checkout_prefers_the_folder_it_is_given() {
        let tree = tempfile::tempdir().unwrap();
        let worktrees = tree.path().join("worktrees");
        std::fs::create_dir_all(worktrees.join("corpus")).unwrap();
        std::fs::create_dir_all(tree.path().join("corpus")).unwrap();

        assert_eq!(
            find_checkout(&worktrees, "corpus", true),
            Some(worktrees.join("corpus"))
        );
    }

    #[test]
    fn find_checkout_is_none_when_neither_folder_has_it() {
        let tree = tempfile::tempdir().unwrap();
        let worktrees = tree.path().join("worktrees");
        std::fs::create_dir_all(&worktrees).unwrap();
        // A file is not a checkout.
        std::fs::write(tree.path().join("corpus"), b"").unwrap();

        assert_eq!(find_checkout(&worktrees, "corpus", true), None);
    }
}
