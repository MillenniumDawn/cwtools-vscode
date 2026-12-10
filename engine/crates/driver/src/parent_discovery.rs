//! Parent-layer discovery: which of a parent mod's files the primary mod still
//! sees (#786). Layering is one rule, so scripts and localisation share
//! [`visible_parent_files`] rather than each re-deriving the shadow. The public
//! entry points are reexported from the crate root, where both front ends name
//! them.

use std::path::{Path, PathBuf};

use cwtools_file_manager::file_manager::{
    DiscoveredFile, DiscoveredPath, FileError, FileKind, FileManagerConfig, LayerShadow,
    ScanBudget, read_root_descriptor,
};
use cwtools_rules::rules_types::RuleSet;

use crate::{
    DiscoveryPolicy, WorkspaceDiscoveryRequest, discover_workspace,
    discover_workspace_files_with_failures, workspace_discovery_config,
};

/// The parent-mod files a primary mod still sees (#786), in load order. Each
/// parent is walked from the last-loaded down, dropping what the primary or
/// a later parent shadows (see [`LayerShadow`]). `discover` lists one root's
/// candidate files and `logical_path` names a file's root-relative path, so
/// scripts and localisation share one layering rule.
pub fn visible_parent_files<T>(
    parent_roots: &[PathBuf],
    primary_root: &Path,
    primary_logical_paths: &[&str],
    mut discover: impl FnMut(&Path) -> Vec<T>,
    logical_path: impl Fn(&T) -> &str,
) -> Vec<T> {
    let replace_paths = |root: &Path| {
        read_root_descriptor(root)
            .map(|descriptor| descriptor.replace_paths)
            .unwrap_or_default()
    };
    let mut shadow = LayerShadow::default();
    shadow.claim(
        primary_logical_paths.iter().copied(),
        &replace_paths(primary_root),
    );
    let mut layers: Vec<Vec<T>> = Vec::with_capacity(parent_roots.len());
    for root in parent_roots.iter().rev() {
        let kept: Vec<T> = discover(root)
            .into_iter()
            .filter(|file| !shadow.hides(logical_path(file)))
            .collect();
        shadow.claim(kept.iter().map(&logical_path), &replace_paths(root));
        layers.push(kept);
    }
    layers.into_iter().rev().flatten().collect()
}

/// File cap left after a primary walk consumed `examined` files.
#[derive(Clone, Copy, Debug)]
pub struct ContinuedScan {
    pub budget: ScanBudget,
    pub examined: usize,
}

/// [`visible_parent_files`] over script files, each parent discovered the way
/// [`workspace_discovery_config`] discovers the primary, continuing from
/// [`ContinuedScan`]. An incomplete walk is an error: no partial list returns.
pub fn discover_parent_script_files_sharing(
    parent_roots: &[PathBuf],
    primary_root: &Path,
    primary_files: &[DiscoveredFile],
    ruleset: Option<&RuleSet>,
    ignore_files: &[String],
    ignore_dirs: &[String],
    prior: ContinuedScan,
) -> Result<Vec<DiscoveredFile>, FileError> {
    let mut status = ParentDiscoveryStatus::after_primary(prior.budget, prior.examined);
    let files = discover_parent_script_files_inner(
        parent_roots,
        primary_root,
        primary_files,
        ruleset,
        ignore_files,
        ignore_dirs,
        &mut status,
    );
    parent_discovery_result(files, status.incomplete)
}

pub(crate) struct ParentDiscoveryStatus {
    pub(crate) incomplete: bool,
    budget: ScanBudget,
    remaining: usize,
}

impl ParentDiscoveryStatus {
    pub(crate) fn new(budget: ScanBudget) -> Self {
        Self {
            incomplete: false,
            remaining: budget.files_remaining(),
            budget,
        }
    }

    /// Continue a scan whose primary walk already consumed `examined` files.
    pub(crate) fn after_primary(budget: ScanBudget, examined: usize) -> Self {
        let mut status = Self::new(budget);
        if budget.max_files != 0 {
            status.remaining = status.remaining.saturating_sub(examined);
        }
        status
    }

    fn next_budget(&self) -> ScanBudget {
        ScanBudget {
            max_files: if self.budget.max_files == 0 {
                0
            } else {
                self.remaining.max(1)
            },
            ..self.budget
        }
    }

    fn record(&mut self, examined: usize, failed: bool) -> bool {
        let omitted = self.budget.max_files != 0 && self.remaining == 0 && examined > 0;
        self.incomplete |= failed || omitted;
        self.remaining = self.remaining.saturating_sub(examined);
        !omitted
    }
}

fn parent_discovery_result<T>(files: Vec<T>, incomplete: bool) -> Result<Vec<T>, FileError> {
    if incomplete {
        Err(FileError::Io(std::io::Error::other(
            "parent discovery incomplete",
        )))
    } else {
        Ok(files)
    }
}

pub(crate) fn discover_parent_script_files_inner(
    parent_roots: &[PathBuf],
    primary_root: &Path,
    primary_files: &[DiscoveredFile],
    ruleset: Option<&RuleSet>,
    ignore_files: &[String],
    ignore_dirs: &[String],
    status: &mut ParentDiscoveryStatus,
) -> Vec<DiscoveredFile> {
    if parent_roots.is_empty() {
        return Vec::new();
    }
    let primary: Vec<&str> = primary_files
        .iter()
        .map(|file| file.logical_path.as_str())
        .collect();
    visible_parent_files(
        parent_roots,
        primary_root,
        &primary,
        |root| {
            let mut config = workspace_discovery_config(root, ruleset);
            config.scan_budget = status.next_budget();
            config.exclude_patterns.extend(ignore_files.iter().cloned());
            config
                .exclude_dir_patterns
                .extend(ignore_dirs.iter().cloned());
            discover_workspace_files_with_failures(config)
                .map(|(files, failures, examined)| {
                    if status.record(examined, !failures.is_empty()) {
                        files
                    } else {
                        Vec::new()
                    }
                })
                .unwrap_or_else(|error| {
                    status.incomplete = true;
                    eprintln!(
                        "warn: parent mod discovery failed for {}: {error}",
                        root.display()
                    );
                    Vec::new()
                })
        },
        |file| file.logical_path.as_str(),
    )
}

/// [`visible_parent_files`] over localisation files, under `budget`. An
/// incomplete walk is an error: no partial list returns.
pub fn discover_parent_localisation_files_with_budget(
    parent_roots: &[PathBuf],
    primary_root: &Path,
    primary_files: &[DiscoveredPath],
    ignore_files: &[String],
    ignore_dirs: &[String],
    budget: ScanBudget,
) -> Result<Vec<DiscoveredPath>, FileError> {
    let mut status = ParentDiscoveryStatus::new(budget);
    let files = discover_parent_localisation_files_inner(
        parent_roots,
        primary_root,
        primary_files,
        ignore_files,
        ignore_dirs,
        &mut status,
    );
    parent_discovery_result(files, status.incomplete)
}

pub(crate) fn discover_parent_localisation_files_inner(
    parent_roots: &[PathBuf],
    primary_root: &Path,
    primary_files: &[DiscoveredPath],
    ignore_files: &[String],
    ignore_dirs: &[String],
    status: &mut ParentDiscoveryStatus,
) -> Vec<DiscoveredPath> {
    if parent_roots.is_empty() {
        return Vec::new();
    }
    let primary: Vec<&str> = primary_files
        .iter()
        .map(|file| file.root_relative_path.as_str())
        .collect();
    visible_parent_files(
        parent_roots,
        primary_root,
        &primary,
        |root| {
            let mut config = FileManagerConfig {
                scan_budget: status.next_budget(),
                ..Default::default()
            };
            config.exclude_patterns.extend(ignore_files.iter().cloned());
            config
                .exclude_dir_patterns
                .extend(ignore_dirs.iter().cloned());
            match discover_workspace(WorkspaceDiscoveryRequest {
                roots: vec![root.to_path_buf()],
                kinds: vec![FileKind::Localisation],
                config,
                policy: DiscoveryPolicy::Workspace,
            }) {
                Ok(report) => {
                    if !status.record(report.examined, !report.failures.is_empty()) {
                        return Vec::new();
                    }
                    report
                        .files
                        .into_iter()
                        .filter(|file| file.kind == FileKind::Localisation)
                        .collect()
                }
                Err(error) => {
                    status.incomplete = true;
                    eprintln!(
                        "warn: parent mod localisation discovery failed for {}: {error}",
                        root.display()
                    );
                    Vec::new()
                }
            }
        },
        |file| file.root_relative_path.as_str(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_discovery_rejects_partial_script_and_localisation_walks() {
        let tmp = tempfile::tempdir().unwrap();
        let primary = tmp.path().join("primary");
        let parent = tmp.path().join("parent");
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::create_dir_all(parent.join("common")).unwrap();
        std::fs::create_dir_all(parent.join("localisation")).unwrap();
        for name in ["a.txt", "b.txt"] {
            std::fs::write(parent.join("common").join(name), "x").unwrap();
        }
        for name in ["a_l_english.yml", "b_l_english.yml"] {
            std::fs::write(parent.join("localisation").join(name), "l_english:\n").unwrap();
        }
        let budget = ScanBudget {
            max_files: 1,
            ..ScanBudget::default()
        };
        let mut status = ParentDiscoveryStatus::new(budget);
        let scripts = discover_parent_script_files_inner(
            std::slice::from_ref(&parent),
            &primary,
            &[],
            None,
            &[],
            &[],
            &mut status,
        );
        assert!(parent_discovery_result(scripts, status.incomplete).is_err());
        let mut status = ParentDiscoveryStatus::new(budget);
        let locs = discover_parent_localisation_files_inner(
            std::slice::from_ref(&parent),
            &primary,
            &[],
            &[],
            &[],
            &mut status,
        );
        assert!(parent_discovery_result(locs, status.incomplete).is_err());

        std::fs::remove_file(parent.join("common/b.txt")).unwrap();
        std::fs::remove_file(parent.join("localisation/b_l_english.yml")).unwrap();
        let mut status = ParentDiscoveryStatus::new(budget);
        let scripts = discover_parent_script_files_inner(
            std::slice::from_ref(&parent),
            &primary,
            &[],
            None,
            &[],
            &[],
            &mut status,
        );
        assert_eq!(
            parent_discovery_result(scripts, status.incomplete)
                .unwrap()
                .len(),
            1
        );
        let mut status = ParentDiscoveryStatus::new(budget);
        let locs = discover_parent_localisation_files_inner(
            std::slice::from_ref(&parent),
            &primary,
            &[],
            &[],
            &[],
            &mut status,
        );
        assert_eq!(
            parent_discovery_result(locs, status.incomplete)
                .unwrap()
                .len(),
            1
        );

        let second = tmp.path().join("second_parent");
        std::fs::create_dir_all(second.join("common")).unwrap();
        std::fs::create_dir_all(second.join("localisation")).unwrap();
        std::fs::write(second.join("common/c.txt"), "x").unwrap();
        std::fs::write(second.join("localisation/c_l_english.yml"), "l_english:\n").unwrap();
        let parents = [parent, second];
        let mut status = ParentDiscoveryStatus::new(budget);
        let scripts = discover_parent_script_files_inner(
            &parents,
            &primary,
            &[],
            None,
            &[],
            &[],
            &mut status,
        );
        assert!(parent_discovery_result(scripts, status.incomplete).is_err());
        let mut status = ParentDiscoveryStatus::new(budget);
        let locs = discover_parent_localisation_files_inner(
            &parents,
            &primary,
            &[],
            &[],
            &[],
            &mut status,
        );
        assert!(parent_discovery_result(locs, status.incomplete).is_err());
    }

    #[test]
    fn primary_examination_reduces_the_parent_file_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let primary = tmp.path().join("primary");
        let parent = tmp.path().join("parent");
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::create_dir_all(parent.join("common")).unwrap();
        std::fs::write(parent.join("common/a.txt"), "x").unwrap();
        let budget = ScanBudget {
            max_files: 1,
            ..ScanBudget::default()
        };
        let mut status = ParentDiscoveryStatus::after_primary(budget, 1);
        let scripts = discover_parent_script_files_inner(
            std::slice::from_ref(&parent),
            &primary,
            &[],
            None,
            &[],
            &[],
            &mut status,
        );
        assert!(parent_discovery_result(scripts, status.incomplete).is_err());

        let mut status = ParentDiscoveryStatus::after_primary(budget, 0);
        let scripts = discover_parent_script_files_inner(
            std::slice::from_ref(&parent),
            &primary,
            &[],
            None,
            &[],
            &[],
            &mut status,
        );
        assert_eq!(
            parent_discovery_result(scripts, status.incomplete)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn shared_parent_script_discovery_layers_through_the_public_entry_point() {
        let tmp = tempfile::tempdir().unwrap();
        let primary = tmp.path().join("primary");
        let earlier = tmp.path().join("earlier");
        let later = tmp.path().join("later");
        for (root, names) in [
            (&primary, &["primary.txt"][..]),
            (&earlier, &["earlier.txt", "shared.txt"][..]),
            (&later, &["later.txt", "shared.txt"][..]),
        ] {
            std::fs::create_dir_all(root.join("common")).unwrap();
            for name in names {
                std::fs::write(root.join("common").join(name), "x").unwrap();
            }
        }
        let parents = [earlier, later];
        let primary_files = [DiscoveredFile {
            path: primary.join("common/primary.txt"),
            logical_path: "common/primary.txt".to_string(),
        }];
        let scan = |prior| {
            discover_parent_script_files_sharing(
                &parents,
                &primary,
                &primary_files,
                None,
                &[],
                &[],
                prior,
            )
        };
        let files = scan(ContinuedScan {
            budget: ScanBudget::default(),
            examined: 0,
        })
        .expect("uncapped parent walk");
        let logical: Vec<&str> = files
            .iter()
            .map(|file| file.logical_path.as_str())
            .collect();
        assert_eq!(
            logical,
            [
                "common/earlier.txt",
                "common/later.txt",
                "common/shared.txt"
            ],
            "parents keep load order and drop the earlier parent's shadowed copy"
        );
        let shared = files
            .iter()
            .find(|file| file.logical_path == "common/shared.txt")
            .expect("the shared path survives from exactly one layer");
        assert_eq!(
            shared.path,
            parents[1].join("common/shared.txt"),
            "the later parent's own copy wins the shared path"
        );

        assert!(
            scan(ContinuedScan {
                budget: ScanBudget {
                    max_files: 1,
                    ..ScanBudget::default()
                },
                examined: 1,
            })
            .is_err(),
            "a primary walk that spent the cap leaves no parent budget"
        );
    }
}
