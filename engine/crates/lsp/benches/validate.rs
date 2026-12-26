//! The per-edit work behind diagnostics: what a keystroke pays in a script
//! buffer or a localisation buffer, and what indexing a parsed file costs.
//!
//! `keystroke_validate`, `replace_use_sites`, `loc_edit_parse`, `export_name_snapshot` and
//! `loc_ref_names` run on fixtures and need no checkout. `loc_edit_parse`, `export_name_snapshot` and
//! `loc_ref_names` keep a `before` and `after` pair for the change (#87, #1182) that made
//! them cheaper.
//!
//! `index_parsed_file` indexes three large Millennium-Dawn files (a focus
//! tree, an events file and an equipment file) against the real hoi4 rules.
//! Its collector cases include output drops, like clearing a prior file index:
//!
//!   CWTOOLS_CORPUS=/path/to/Millennium-Dawn \
//!   CWTOOLS_RULES=/path/to/cwtools-hoi4-config/Config \
//!     cargo bench -p cwtools_lsp --bench validate
//!
//! Both are also found under `CWTOOLS_PROJECTS`, or as siblings of this repo.
//! When either is missing that group prints why and measures nothing.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use cwtools_info::{IndexedUseSite, InfoService, SourceLocation, UseSite};
use cwtools_lsp::bench_support::{
    UseSiteReplay, collect_doc_tokens, export_name_tokens, loc_extra_valid_refs,
    logical_path_from_uri, parse_loc_buffer, resolve_source_uris, source_uri, workspace_prefix_of,
};
use cwtools_parser::parser::parse_string;
use cwtools_rules::rules_types::{
    NewField, Options, PathOptions, RootRule, RuleSet, RuleType, TypeDefinition,
};
use cwtools_string_table::string_table::StringTable;
use cwtools_test_support::{checkout, testfiles};
use std::sync::Arc;

/// The same three kinds of file this once ran on from a base-game install: a
/// focus tree, an events file and a plane equipment file.
const CORPUS_FILES: [(&str, &str); 3] = [
    ("focus_tree", "common/national_focus/05_iran.txt"),
    ("events", "events/France.txt"),
    ("equipment", "common/units/equipment/MD_plane_airframes.txt"),
];

fn bench_keystroke_validate(c: &mut Criterion) {
    let text =
        std::fs::read_to_string(testfiles().join("performancetest2/events/cc_colony_events.txt"))
            .expect("keystroke fixture")
            .repeat(8);
    eprintln!("keystroke_validate: {} bytes", text.len());
    let table = StringTable::new();
    let parsed = parse_string(&text, &table);
    let workspace = Some(workspace_prefix_of("file:///mnt/mods/millennium_dawn"));
    let uri = "file:///mnt/mods/millennium_dawn/events/some_event_file.txt";

    let mut group = c.benchmark_group("keystroke_validate");
    group.bench_function("collect_doc_tokens", |b| {
        b.iter(|| collect_doc_tokens(black_box(&parsed), &table, &[]).len())
    });
    group.bench_function("logical_path_from_uri_x1000", |b| {
        b.iter(|| {
            (0..1000)
                .map(|_| logical_path_from_uri(black_box(uri), &workspace).len())
                .sum::<usize>()
        })
    });
    group.finish();
}

/// Replacing an open file's reference sites, which holds the `documents` lock.
fn bench_replace_use_sites(c: &mut Criterion) {
    const SITES: u32 = 2_000;
    const NAMES: u32 = 800;
    let uri = "file:///mnt/mods/millennium_dawn/common/national_focus/some_country.txt";
    let text = "root = value";
    let file: Arc<str> = Arc::from(uri);
    let sites: Vec<_> = (0..SITES)
        .map(|line| {
            let at = |col| SourceLocation {
                line,
                col,
                end: (line, col + 1),
            };
            IndexedUseSite {
                type_name: "focus".to_string(),
                name: format!("USA_some_focus_{}", line % NAMES),
                case_insensitive: false,
                site: UseSite {
                    file: Arc::clone(&file),
                    key: at(0),
                    value: at(10),
                },
            }
        })
        .collect();
    let mut replay = UseSiteReplay::new(uri, text, parse_string(text, &StringTable::new()));
    assert!(replay.replace(uri, sites.clone()));

    c.bench_function("replace_use_sites/2000_sites_800_names", |b| {
        b.iter_batched(
            || sites.clone(),
            |sites| replay.replace(uri, black_box(sites)),
            BatchSize::LargeInput,
        )
    });
}

fn bench_loc_edit_parse(c: &mut Criterion) {
    const ENTRIES: usize = 4_000;
    let path = "localisation/bench_l_english.yml";
    let mut text = String::from("\u{FEFF}l_english:\n");
    for i in 0..ENTRIES {
        text.push_str(&format!(
            " key_{i:05}:0 \"Localised text for $other_key_{i:05}$ with [GetName] in it\"\n"
        ));
    }
    eprintln!("loc_edit_parse: {} bytes, {ENTRIES} entries", text.len());

    let mut group = c.benchmark_group("loc_edit_parse");
    group.bench_function("after_x1", |b| {
        b.iter(|| parse_loc_buffer(black_box(&text), path).len())
    });
    group.bench_function("before_x3_with_2_copies", |b| {
        b.iter(|| {
            let owned = text.to_string();
            let first = parse_loc_buffer(&owned, path);
            let second = parse_loc_buffer(black_box(&text), path);
            let owned = text.to_string();
            let third = parse_loc_buffer(&owned, path);
            first.len() + second.len() + third.len()
        })
    });
    group.finish();
}

/// The old `InfoService::export_names`: every name copied and lowercased into an owned set.
fn owned_export_names(info: &InfoService, uri: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    if let Some(file) = info.files.get(uri) {
        names.extend(file.export_instance_names.iter().cloned());
        for variables in file.defined_variables_ns.values() {
            for variable in variables {
                names.insert(variable.name.to_ascii_lowercase());
            }
        }
        for target in &file.saved_event_targets {
            names.insert(target.to_ascii_lowercase());
        }
    }
    names
}

/// The snapshot `debounced_validate` takes before and after each edit, on an edit that leaves
/// the file's exports alone (#1182).
fn bench_export_name_snapshot(c: &mut Criterion) {
    const INSTANCES: usize = 500;
    const VARIABLES: usize = 4_000;
    const TARGETS: usize = 200;
    let uri = "file:///bench/common/scripted_effects/exports.txt";
    let at = cwtools_info::SourceLocation {
        line: 1,
        col: 0,
        end: (1, 0),
    };
    let mut file = cwtools_info::FileInfo {
        export_instance_names: (0..INSTANCES)
            .map(|i| format!("instance_name_{i:05}"))
            .collect(),
        saved_event_targets: (0..TARGETS)
            .map(|i| format!("Event_Target_{i:05}"))
            .collect(),
        ..Default::default()
    };
    for i in 0..VARIABLES {
        let name = if i % 10 == 0 {
            format!("Mixed_Variable_{i:05}")
        } else {
            format!("variable_name_{i:05}")
        };
        let namespace = if i % 3 == 0 { "global" } else { "variable" };
        file.defined_variables_ns
            .entry(namespace.to_string())
            .or_default()
            .push(cwtools_info::DefinedVariable {
                name,
                location: at,
                value: None,
                write: Default::default(),
            });
    }
    let mut info = InfoService::new();
    info.files.insert(uri.to_string(), file);
    eprintln!(
        "export_name_snapshot: {INSTANCES} instances, {VARIABLES} variables, {TARGETS} event targets"
    );

    let mut group = c.benchmark_group("export_name_snapshot");
    group.bench_function("before_owned_names_x2_and_diff", |b| {
        b.iter(|| {
            let before = owned_export_names(black_box(&info), uri);
            let after = owned_export_names(black_box(&info), uri);
            before.symmetric_difference(&after).count()
        })
    });
    group.bench_function("after_tokens_x2_and_diff", |b| {
        b.iter(|| {
            let before = export_name_tokens(black_box(&info), uri);
            let after = export_name_tokens(black_box(&info), uri);
            before.symmetric_difference(&after).count()
        })
    });
    group.finish();
}

fn bench_loc_ref_names(c: &mut Criterion) {
    const MODIFIER_KEYS: usize = 50_000;
    const TYPE_INSTANCES: usize = 190_000;

    let modifier_keys: HashSet<String> = (0..MODIFIER_KEYS)
        .map(|i| format!("modifier_key_{:06}", i))
        .collect();
    let mut type_index = cwtools_info::TypeIndex::new();
    let mut per_type: HashMap<String, Vec<cwtools_info::TypeInstance>> = HashMap::new();
    for i in 0..TYPE_INSTANCES {
        per_type
            .entry(format!("type_{:02}", i % 40))
            .or_default()
            .push(cwtools_info::TypeInstance {
                name: format!("instance_name_{:06}", i),
                location: cwtools_info::SourceLocation {
                    line: 1,
                    col: 0,
                    end: (1, 0),
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            });
    }
    type_index.merge("file:///bench/defs.txt", per_type);
    eprintln!(
        "loc_ref_names: {} modifier keys, {TYPE_INSTANCES} type instances",
        modifier_keys.len(),
    );
    let base = loc_extra_valid_refs(&modifier_keys, &type_index);
    let overlay: HashSet<String> = (0..4_000).map(|i| format!("overlay_key_{i:06}")).collect();

    let mut group = c.benchmark_group("loc_ref_names");
    group.bench_function("loc_extra_valid_refs", |b| {
        b.iter(|| loc_extra_valid_refs(black_box(&modifier_keys), &type_index).len())
    });
    group.bench_function("overlay_merge_before", |b| {
        b.iter(|| {
            let mut combined = base.clone();
            combined.extend(overlay.iter().cloned());
            combined.len()
        })
    });
    group.bench_function("overlay_rebuild_after", |b| {
        b.iter(|| {
            let mut keys = HashSet::new();
            keys.extend(overlay.iter().cloned());
            keys.len()
        })
    });
    group.finish();
}

fn bench_index_parsed_file(c: &mut Criterion) {
    let (Some(rules_dir), Some(corpus)) = (
        checkout("CWTOOLS_RULES", "cwtools-hoi4-config/Config"),
        checkout("CWTOOLS_CORPUS", "Millennium-Dawn"),
    ) else {
        eprintln!(
            "index_parsed_file: no corpus. Set CWTOOLS_RULES to a cwtools-hoi4-config/Config \
             checkout and CWTOOLS_CORPUS to a Millennium-Dawn checkout (or CWTOOLS_PROJECTS \
             to the folder holding both)"
        );
        return;
    };

    let table = StringTable::new();
    let (ruleset, _errors) = cwtools_rules::ruleset_loader::load_ruleset_from_dir(
        &rules_dir,
        &table,
        cwtools_file_manager::file_manager::ScanBudget::default(),
    );
    eprintln!(
        "index_parsed_file: ruleset has {} types / {} aliases from {}",
        ruleset.types.len(),
        ruleset.aliases.len(),
        rules_dir.display()
    );

    for (label, logical_path) in CORPUS_FILES {
        let game_file = corpus.join(logical_path);
        let Ok(text) = std::fs::read_to_string(&game_file) else {
            eprintln!(
                "index_parsed_file: skipping missing fixture {}",
                game_file.display()
            );
            continue;
        };
        let parsed = parse_string(&text, &table);
        let uri = format!("file:///bench/{logical_path}");
        eprintln!(
            "index_parsed_file/{label}: {logical_path} ({} bytes)",
            text.len()
        );

        let mut group = c.benchmark_group(format!("index_parsed_file/{label}"));
        group.bench_function("collect_defined_variables", |b| {
            b.iter(|| {
                black_box(cwtools_info::collect_defined_variables_from_rules(
                    &ruleset,
                    &parsed,
                    logical_path,
                    &table,
                    None,
                ))
            })
        });
        group.bench_function("collect_value_sets", |b| {
            b.iter(|| {
                black_box(cwtools_info::collect_variables_and_value_sets(
                    &parsed, &ruleset, &table, None,
                ))
            })
        });
        group.bench_function("collect_complex_enums", |b| {
            b.iter(|| {
                black_box(cwtools_info::dynamic_values::collect_complex_enum_values(
                    &ruleset,
                    &parsed,
                    logical_path,
                    &table,
                ))
            })
        });
        group.bench_function("collect_type_instances_with_subtypes", |b| {
            b.iter(|| {
                let collected = cwtools_info::collect_type_instances_with_subtypes(
                    &ruleset,
                    &parsed,
                    logical_path,
                    &table,
                    cwtools_validation::subtype_membership_for_instance,
                );
                collected.instances.len() + collected.subtype_instances.len()
            })
        });
        let mut info = cwtools_info::InfoService::new();
        group.bench_function("collect_clear_file_index_file", |b| {
            b.iter(|| {
                let collected = cwtools_info::collect_type_instances_with_subtypes(
                    &ruleset,
                    &parsed,
                    logical_path,
                    &table,
                    cwtools_validation::subtype_membership_for_instance,
                );
                info.clear_file(&uri);
                info.index_file_with_precomputed_instances(
                    &uri,
                    &parsed,
                    &table,
                    &ruleset,
                    logical_path,
                    collected,
                    false,
                );
                info.export_fingerprint(&uri)
            })
        });

        info.clear_file(&uri);
        info.index_file_with_path(&uri, &parsed, &table, &ruleset, logical_path);
        for shared_files in [1, 32] {
            if shared_files > 1 {
                for other in 1..shared_files {
                    info.index_file_with_path(
                        &format!("file:///bench/shared_{other}.txt"),
                        &parsed,
                        &table,
                        &ruleset,
                        logical_path,
                    );
                }
            }
            let records = |sites: Vec<cwtools_info::IndexedUseSite>| {
                let mut records: Vec<_> = sites.iter().map(|site| format!("{site:?}")).collect();
                records.sort();
                records
            };
            assert_eq!(
                records(info.file_reference_sites(&uri)),
                records(info.file_reference_sites_for_ast(
                    &uri,
                    &parsed,
                    &table,
                    &ruleset,
                    logical_path
                )),
            );
            for pass in 0..2 {
                group.bench_function(
                    format!("open_references/{shared_files}/{pass}/before"),
                    |b| {
                        b.iter(|| {
                            black_box(info.file_reference_sites_for_ast(
                                &uri,
                                &parsed,
                                &table,
                                &ruleset,
                                logical_path,
                            ))
                        })
                    },
                );
                group.bench_function(
                    format!("open_references/{shared_files}/{pass}/after"),
                    |b| b.iter(|| black_box(info.file_reference_sites(&uri))),
                );
            }
        }

        let mut type_index = cwtools_info::TypeIndex::new();
        type_index.merge(
            &uri,
            cwtools_info::collect_type_instances(&ruleset, &parsed, logical_path, &table),
        );
        let mut collectors = cwtools_info::bench_support::FileCollectors::new(&ruleset);
        let mut reference_check = InfoService::new();
        cwtools_info::bench_support::merge(
            &mut reference_check.reference_index,
            &uri,
            collectors.type_refs(&parsed, &table, &ruleset, logical_path),
        );
        eprintln!(
            "index_parsed_file/{label}: type-reference fingerprint {:016x}",
            reference_check.reference_fingerprint(&uri)
        );
        group.bench_function("collect_type_refs", |b| {
            b.iter(|| black_box(collectors.type_refs(&parsed, &table, &ruleset, logical_path)))
        });
        group.bench_function("replace_alias_candidates", |b| {
            b.iter(|| collectors.replace_alias_candidates(&uri, &parsed, &table))
        });
        collectors.replace_alias_candidates(&uri, &parsed, &table);
        eprintln!(
            "index_parsed_file/{label}: {}",
            collectors.alias_summary(&uri)
        );
        group.bench_function("classify_alias_keys", |b| {
            b.iter(|| black_box(collectors.alias_refs(&uri, &type_index)))
        });
        group.bench_function("cw100_recollect_check", |b| {
            b.iter(|| {
                let per_type =
                    cwtools_info::collect_type_instances(&ruleset, &parsed, logical_path, &table);
                let instances: Vec<_> = per_type
                    .iter()
                    .flat_map(|(type_name, values)| {
                        values
                            .iter()
                            .map(move |instance| (type_name.as_str(), instance))
                    })
                    .collect();
                cwtools_validation::missing_loc::check_missing_localisation(
                    &instances,
                    logical_path,
                    &logical_path.into(),
                    &ruleset,
                    |_| true,
                )
                .len()
            })
        });
        group.bench_function("cw100_indexed_check", |b| {
            b.iter(|| {
                let instances = type_index.instances_in_file(&uri);
                cwtools_validation::missing_loc::check_missing_localisation(
                    &instances,
                    logical_path,
                    &logical_path.into(),
                    &ruleset,
                    |_| true,
                )
                .len()
            })
        });
        group.finish();
    }
}

/// Isolate the edit-time variable-set collector with many root types matching
/// one path and many root children. The real MD corpus bench above remains the
/// representative end-to-end measurement; this synthetic case makes the
/// repeated-traversal workload stable and easy to reproduce.
fn bench_synthetic_many_type_index_edit(c: &mut Criterion) {
    const MATCHING_TYPES: usize = 64;
    let table = StringTable::new();
    let mut ruleset = RuleSet::new();
    let mut source = String::from("object = {\n");
    for i in 0..MATCHING_TYPES {
        let type_name = format!("synthetic_{i}");
        let section_name = format!("section_{i}");
        let variable_name = format!("variable_{i}");
        source.push_str(&format!(
            "  {section_name} = {{ {variable_name} = {{}} }}\n"
        ));
        ruleset.types.push(TypeDefinition {
            name: type_name.clone(),
            name_field: None,
            path_options: PathOptions {
                paths: vec!["common/synthetic".to_string()],
                ..Default::default()
            },
            subtypes: Vec::new(),
            type_key_filter: None,
            skip_root_key: Vec::new(),
            starts_with: None,
            type_per_file: false,
            key_prefix: None,
            name_prefix: None,
            warning_only: false,
            unique: false,
            should_be_referenced: false,
            localisation: Vec::new(),
            graph_related_types: Vec::new(),
            modifiers: Vec::new(),
        });
        let variable_rule = (
            RuleType::NodeRule {
                left: NewField::VariableSetField("variable".to_string()),
                rules: Arc::from([]),
            },
            Options::default(),
        );
        let section_rule = (
            RuleType::NodeRule {
                left: NewField::SpecificField(section_name),
                rules: Arc::from([variable_rule]),
            },
            Options::default(),
        );
        ruleset.root_rules.push(RootRule::TypeRule(
            type_name,
            (
                RuleType::NodeRule {
                    left: NewField::ScalarField,
                    rules: Arc::from([section_rule]),
                },
                Options::default(),
            ),
        ));
    }
    source.push_str("}\n");
    ruleset.reindex();
    let parsed = parse_string(&source, &table);
    let uri = "file:///bench/synthetic/common/example.txt";
    let mut info = InfoService::new();
    let logical_path = "common/synthetic/example.txt";

    let mut group = c.benchmark_group("index_parsed_file/synthetic_many_types");
    group.bench_function("collect_clear_file_index_file", |b| {
        b.iter(|| {
            info.clear_file(uri);
            info.index_file_with_precomputed_instances(
                uri,
                &parsed,
                &table,
                &ruleset,
                logical_path,
                cwtools_info::CollectedTypeInstances::default(),
                false,
            );
            black_box(&info);
        })
    });
    group.finish();
}

/// The pre-#1153 implementation of `cwtools_lsp`'s scan stat signature, kept
/// here so the candidate is measured against the code it replaces. Bench-only.
fn baseline_stat_signature(files: &[std::path::PathBuf]) -> u64 {
    let mut sorted: Vec<&std::path::Path> = files.iter().map(|p| p.as_path()).collect();
    sorted.sort_unstable();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for path in sorted {
        path.to_string_lossy().hash(&mut hasher);
        if let Ok(meta) = std::fs::metadata(path) {
            meta.len().hash(&mut hasher);
            if let Ok(modified) = meta.modified()
                && let Ok(since_epoch) = modified.duration_since(std::time::UNIX_EPOCH)
            {
                since_epoch.as_nanos().hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

/// The size sweep doubles as the crossover record for the parallel threshold:
/// sizes left below it measure serial vs serial and must not move, sizes above
/// it are where the parallel metadata sweep has to win.
const STAT_SIGNATURE_SIZES: [usize; 5] = [3, 64, 256, 512, 1024];

/// `size` generated files in a temp dir. The caller holds the dir for as long
/// as it stats the paths; dropping it removes the files.
fn generated_stat_signature_files(size: usize) -> (tempfile::TempDir, Vec<std::path::PathBuf>) {
    let dir = tempfile::TempDir::new().expect("stat_signature tempdir");
    let paths = (0..size)
        .map(|i| {
            let path = dir.path().join(format!("f_{i:05}.yml"));
            std::fs::write(&path, format!("l_english:\n key_{i:05}:0 \"value\"\n"))
                .expect("stat_signature fixture file");
            path
        })
        .collect();
    (dir, paths)
}

/// The primary files a scan of the Millennium-Dawn checkout fingerprints: the
/// editor's own discovery, narrowed by the hoi4 rules' `folders`. `None` when a
/// checkout is missing.
fn corpus_scan_files() -> Option<Vec<std::path::PathBuf>> {
    let (Some(rules_dir), Some(corpus)) = (
        checkout("CWTOOLS_RULES", "cwtools-hoi4-config/Config"),
        checkout("CWTOOLS_CORPUS", "Millennium-Dawn"),
    ) else {
        eprintln!(
            "stat_signature: no corpus. Set CWTOOLS_RULES to a cwtools-hoi4-config/Config \
             checkout and CWTOOLS_CORPUS to a Millennium-Dawn checkout (or CWTOOLS_PROJECTS \
             to the folder holding both)"
        );
        return None;
    };
    let table = StringTable::new();
    let (ruleset, _errors) = cwtools_rules::ruleset_loader::load_ruleset_from_dir(
        &rules_dir,
        &table,
        cwtools_file_manager::file_manager::ScanBudget::default(),
    );
    let config = cwtools_driver::workspace_discovery_config(&corpus, Some(&ruleset));
    match cwtools_driver::discover_workspace_files(config) {
        Ok(files) => Some(files.into_iter().map(|file| file.path).collect()),
        Err(error) => {
            eprintln!("stat_signature: corpus discovery failed: {error}");
            None
        }
    }
}

fn bench_stat_signature(c: &mut Criterion) {
    use cwtools_lsp::bench_support::stat_signature_for;

    let generated: Vec<_> = STAT_SIGNATURE_SIZES
        .iter()
        .map(|&size| (size, generated_stat_signature_files(size)))
        .collect();
    let corpus = corpus_scan_files();

    let mut group = c.benchmark_group("stat_signature");
    for (size, (_dir, paths)) in &generated {
        group.bench_function(format!("n{size}/baseline_serial"), |b| {
            b.iter(|| baseline_stat_signature(black_box(paths)))
        });
        group.bench_function(format!("n{size}/candidate"), |b| {
            b.iter(|| stat_signature_for(black_box(paths)))
        });
    }
    if let Some(paths) = &corpus {
        eprintln!(
            "stat_signature: corpus has {} discovered files",
            paths.len()
        );
        group.bench_function("corpus/baseline_serial", |b| {
            b.iter(|| baseline_stat_signature(black_box(paths)))
        });
        group.bench_function("corpus/candidate", |b| {
            b.iter(|| stat_signature_for(black_box(paths)))
        });
    }
    group.finish();
}

/// The pre-#1165 serial canonicalize loop over the distinct source paths, kept
/// here so the candidate is measured against the code it replaces. Bench-only.
fn baseline_vanilla_uris(
    paths: &HashSet<&Arc<str>>,
    root: &std::path::Path,
) -> HashMap<Arc<str>, Option<Arc<str>>> {
    paths
        .iter()
        .map(|&path| (Arc::clone(path), source_uri(path, Some(root))))
        .collect()
}

/// Sizes straddling the parallel cutoff: 256 stays serial in the candidate, 512
/// is the first parallel size, and 4096 is a base-game-sized set.
const VANILLA_CANONICALIZE_SIZES: [usize; 4] = [256, 512, 1024, 4096];

/// `size` generated files spread over 32 folders under a canonical root in a
/// temp dir. The caller holds the dir for as long as it resolves the paths.
fn generated_vanilla_sources(
    size: usize,
) -> (tempfile::TempDir, std::path::PathBuf, Vec<Arc<str>>) {
    let dir = tempfile::TempDir::new().expect("vanilla_canonicalize tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("vanilla_canonicalize root");
    let paths = (0..size)
        .map(|i| {
            let folder = root.join("common").join(format!("dir_{:02}", i % 32));
            std::fs::create_dir_all(&folder).expect("vanilla_canonicalize fixture folder");
            let path = folder.join(format!("f_{i:05}.txt"));
            std::fs::write(&path, "").expect("vanilla_canonicalize fixture file");
            Arc::from(path.to_string_lossy().as_ref())
        })
        .collect();
    (dir, root, paths)
}

fn bench_vanilla_canonicalize(c: &mut Criterion) {
    let generated: Vec<_> = VANILLA_CANONICALIZE_SIZES
        .iter()
        .map(|&size| (size, generated_vanilla_sources(size)))
        .collect();

    let mut group = c.benchmark_group("vanilla_canonicalize");
    for (size, (_dir, root, paths)) in &generated {
        let distinct: HashSet<&Arc<str>> = paths.iter().collect();
        group.bench_function(format!("n{size}/baseline_serial"), |b| {
            b.iter(|| baseline_vanilla_uris(black_box(&distinct), root))
        });
        group.bench_function(format!("n{size}/candidate"), |b| {
            b.iter(|| resolve_source_uris(black_box(&distinct), Some(root)))
        });
    }
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(20);
    targets = bench_keystroke_validate, bench_replace_use_sites, bench_loc_edit_parse, bench_export_name_snapshot, bench_loc_ref_names, bench_index_parsed_file, bench_synthetic_many_type_index_edit, bench_stat_signature, bench_vanilla_canonicalize
}
criterion_main!(benches);
