//! Finding the uses of a name at workspace scale: every use of one high-traffic
//! type, such as scripted effects (#866).
//!
//! The workspace grows by adding files and distinct names, never by repeating one
//! name: each name has `SITES_PER_NAME` sites in as many files and each file has
//! `SITES_PER_FILE` sites, so work proportional to the file's own sites or to a
//! name's hits stays flat across `SIZES`, while work proportional to the workspace
//! grows 100x. A name's sites are values and keys by turns, and every fourth name
//! has uppercase spellings on half of them, which count for the keys alone.
//! The largest size matches the 190k type instances of `perf_loc_ref_names`.

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use cwtools_info::{CollectedTypeInstances, InfoService};
use cwtools_parser::ast::ParsedFile;
use cwtools_parser::parser::parse_string;
use cwtools_rules::rules_converter::ast_to_ruleset;
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::StringTable;

const SIZES: [usize; 3] = [1_900, 19_000, 190_000];
const SITES_PER_FILE: usize = 100;
const SITES_PER_NAME: usize = 4;
const TYPE_NAME: &str = "scripted_effect";
const DEFINITIONS: &str = "common/scripted_effects/all.txt";
const RULES: &str = r#"
types = {
    type[decision] = { path = "common/decisions" }
    type[scripted_effect] = { path = "common/scripted_effects" }
}
decision = { my_ref = <scripted_effect> }
alias[effect:<scripted_effect>] = yes
"#;

fn name(n: usize) -> String {
    format!("ref_{n:06}")
}

/// Two sites in a row are the two kinds of use, and the pool of names starts again
/// `SITES_PER_NAME` times, one site further each time.
fn site(site: usize, names: usize) -> String {
    let (n, round) = (site % names, site / names);
    let name = if round % 4 > 1 && n.is_multiple_of(4) {
        name(n).to_ascii_uppercase()
    } else {
        name(n)
    };
    if (n + round).is_multiple_of(2) {
        format!("    my_ref = {name}\n")
    } else {
        format!("    {name} = yes\n")
    }
}

struct Workspace {
    table: StringTable,
    rules: RuleSet,
    files: Vec<(String, ParsedFile)>,
    names: usize,
}

impl Workspace {
    fn new(size: usize) -> Self {
        let table = StringTable::new();
        let rules = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let names = size / SITES_PER_NAME;
        let definitions: String = (0..names).map(|n| name(n) + " = { }\n").collect();
        let mut files = vec![(DEFINITIONS.to_string(), definitions)];
        files.extend((0..size / SITES_PER_FILE).map(|file| {
            let sites = file * SITES_PER_FILE..(file + 1) * SITES_PER_FILE;
            let body: String = sites.map(|index| site(index, names)).collect();
            (
                format!("common/decisions/{file}.txt"),
                format!("test = {{\n{body}}}\n"),
            )
        }));
        let files = files
            .into_iter()
            .map(|(path, text)| (path, parse_string(&text, &table)))
            .collect();
        Self {
            table,
            rules,
            files,
            names,
        }
    }

    fn index(&self, info: &mut InfoService, file: usize) {
        let (path, ast) = &self.files[file];
        info.index_file_with_path(path, ast, &self.table, &self.rules, path);
    }

    fn indexed(&self) -> InfoService {
        let mut info = InfoService::new();
        for file in 0..self.files.len() {
            self.index(&mut info, file);
        }
        info
    }

    /// A name with uppercase spellings.
    fn queried(&self) -> String {
        name(self.names / 2 / 4 * 4)
    }
}

fn bench_merge(c: &mut Criterion) {
    let mut group = c.benchmark_group("use_index/merge");
    group.sample_size(10);
    for size in SIZES {
        let workspace = Workspace::new(size);
        group.bench_function(BenchmarkId::from_parameter(size), |b| {
            b.iter_batched(
                || {
                    let info = InfoService::new();
                    let collector = info.file_collector(&workspace.rules);
                    let collected: Vec<_> = workspace
                        .files
                        .iter()
                        .map(|(path, ast)| {
                            let types = CollectedTypeInstances::default();
                            let Workspace { table, rules, .. } = &workspace;
                            collector.collect(path, ast, table, rules, path, types)
                        })
                        .collect();
                    (info, collected)
                },
                // Returning the service lets criterion drop it after the timing.
                |(mut info, collected)| {
                    for file in collected {
                        assert!(info.merge_collected_file(file, false));
                    }
                    info
                },
                BatchSize::PerIteration,
            )
        });
    }
    group.finish();
}

fn bench_lookup(c: &mut Criterion) {
    let mut group = c.benchmark_group("use_index/lookup");
    for size in SIZES {
        let workspace = Workspace::new(size);
        let info = workspace.indexed();
        let name = workspace.queried();
        assert_eq!(info.uses_of(TYPE_NAME, &name).count(), 3);
        group.bench_function(BenchmarkId::from_parameter(size), |b| {
            b.iter(|| {
                info.uses_of(black_box(TYPE_NAME), black_box(&name))
                    .collect::<Vec<_>>()
            })
        });
    }
    group.finish();
}

fn bench_clear_file(c: &mut Criterion) {
    let mut group = c.benchmark_group("use_index/clear_file");
    group.sample_size(20);
    for size in SIZES {
        let workspace = Workspace::new(size);
        let mut info = workspace.indexed();
        let target = workspace.files.len() / 2;
        let path = &workspace.files[target].0;
        group.bench_function(BenchmarkId::from_parameter(size), |b| {
            b.iter_custom(|iters| {
                let mut total = Duration::ZERO;
                for _ in 0..iters {
                    let start = Instant::now();
                    info.clear_file(black_box(path));
                    total += start.elapsed();
                    workspace.index(&mut info, target);
                }
                total
            })
        });
    }
    group.finish();
}

criterion_group!(benches, bench_merge, bench_lookup, bench_clear_file);
criterion_main!(benches);
