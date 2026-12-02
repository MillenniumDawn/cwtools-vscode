//! A machine-readable outcome for a plain-main corpus benchmark.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Missing,
    Invalid,
    Complete,
}

pub(super) struct Evidence {
    name: &'static str,
    status: Status,
    strict: bool,
    pub(super) samples: usize,
}

impl Evidence {
    pub(super) fn new(name: &'static str) -> Self {
        Self {
            name,
            // An unexpected protocol or assertion failure is not evidence.
            status: Status::Invalid,
            strict: std::env::var_os("CWTOOLS_BENCH_STRICT").is_some_and(|value| value == "1"),
            samples: 0,
        }
    }

    pub(super) fn finish(mut self, status: Status) {
        self.status = status;
        assert!(
            !self.strict || status == Status::Complete,
            "{}: strict benchmark evidence was not complete",
            self.name
        );
    }

    pub(super) fn roots_valid(&self, corpus: &Path, rules: &Path) -> bool {
        let mut valid = true;
        let common = corpus.join("common");
        for (path, extension) in [(common.as_path(), "txt"), (rules, "cwt")] {
            if !matches!(contains_file(path, extension), Ok(true)) {
                eprintln!(
                    "{}: required input directory has no discoverable .{extension} files: {}",
                    self.name,
                    path.display()
                );
                valid = false;
            }
        }
        valid
    }
}

impl Drop for Evidence {
    fn drop(&mut self) {
        let status = match self.status {
            Status::Missing => "missing",
            Status::Invalid => "invalid",
            Status::Complete => "complete",
        };
        println!(
            "benchmark_evidence name={} status={status} samples={}",
            self.name, self.samples
        );
    }
}

fn contains_file(root: &Path, extension: &str) -> std::io::Result<bool> {
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() && contains_file(&path, extension)?
            || kind.is_file() && path.extension() == Some(std::ffi::OsStr::new(extension))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::{Evidence, Status};

    fn fixture(strict: bool) -> Evidence {
        let mut evidence = Evidence::new("fixture");
        evidence.strict = strict;
        evidence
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
        let evidence = fixture(true);
        assert!(!evidence.roots_valid(&corpus, &rules));

        std::fs::write(common.join("country.txt"), "country = {}").unwrap();
        std::fs::write(rules.join("README.md"), "not rules").unwrap();
        assert!(!evidence.roots_valid(&corpus, &rules));

        std::fs::write(rules.join("rules.cwt"), "country = {}").unwrap();
        assert!(evidence.roots_valid(&corpus, &rules));
    }
}
