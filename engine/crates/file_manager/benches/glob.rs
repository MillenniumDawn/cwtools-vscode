use criterion::{Criterion, criterion_group, criterion_main};
use cwtools_file_manager::file_manager::{glob_match, is_ignored_logical_path, is_ignored_path};
use std::hint::black_box;

// Patterns with embedded wildcards bypass the *.ext / prefix* fast paths and
// hit the general greedy matcher. Mix of matching and non-matching, realistic
// lengths.
const CASES: &[(&str, &str)] = &[
    (
        "common/*/scripted_effects/*.txt",
        "common/ai_strategy/scripted_effects/foo.txt",
    ),
    ("events/*_events.txt", "events/germany_events.txt"),
    ("*/ideas/*_ideas.txt", "common/ideas/usa_ideas.txt"),
    ("gfx/**/*.dds", "gfx/interface/goals/focus_generic.dds"),
    (
        "history/countries/*-*.txt",
        "history/countries/GER-Germany.txt",
    ),
    ("common/*/*/*.txt", "common/units/equipment/infantry.txt"),
    ("*no*match*here*", "completely/unrelated/path/file.yml"),
];

// The per-edit ignore check: a handful of script paths that are not excluded,
// which is the common case, plus one that is.
const IGNORE_CASES: &[&str] = &[
    "common/ai_strategy/scripted_effects/foo.txt",
    "events/germany_events.txt",
    "history/countries/GER-Germany.txt",
    "gfx/interface/goals/focus_generic.gfx",
    "common/README.md",
];

fn bench_glob(c: &mut Criterion) {
    c.bench_function("glob_match/general", |b| {
        b.iter(|| {
            for (pat, text) in CASES {
                black_box(glob_match(black_box(pat), black_box(text)));
            }
        })
    });
    c.bench_function("is_ignored_logical_path/defaults", |b| {
        b.iter(|| {
            for path in IGNORE_CASES {
                black_box(is_ignored_logical_path(black_box(path), &[]));
            }
        })
    });
}

// Replay filter decisions only: generating paths, reading the optional corpus and
// allocating settings all happen outside the timed loop. Supply a NUL-delimited
// list produced by git -C <MD> ls-files -z, not absolute host paths.
fn bench_discovery_filter(c: &mut Criterion) {
    let files = vec!["**/skip_?.txt".to_owned(), "*_backup.*".to_owned()];
    let dirs = vec!["common/**/archive/".to_owned(), "generated".to_owned()];
    let synthetic: Vec<String> = (0..50_000)
        .map(|i| match i % 5 {
            0 => format!("common/ideas/{i}/archive/key.txt"),
            1 => format!("events/{i}/skip_é.txt"),
            2 => format!(r"history\countries\{i}\focus.txt"),
            3 => format!("localisation/english/{i}_backup.yml"),
            _ => format!("common/decisions/{i}/active.txt"),
        })
        .collect();

    let mut group = c.benchmark_group("discovery_filter");
    let mut replay = |name: &str, paths: &[String]| {
        group.throughput(criterion::Throughput::Elements(paths.len() as u64));
        group.bench_function(name, |b| {
            b.iter(|| {
                let count = paths
                    .iter()
                    .filter(|p| is_ignored_path(black_box(p), &files, &dirs))
                    .count();
                black_box(count)
            })
        });
    };
    replay("synthetic_50000", &synthetic);

    if let Some(file) = std::env::var_os("CWTOOLS_MD_TRACKED_PATHS") {
        let bytes = std::fs::read(file).expect("read CWTOOLS_MD_TRACKED_PATHS");
        assert_eq!(bytes.last(), Some(&0), "expected git ls-files -z output");
        let paths: Vec<String> = bytes[..bytes.len() - 1]
            .split(|&b| b == 0)
            .map(|p| {
                std::str::from_utf8(p)
                    .expect("non-UTF-8 corpus path")
                    .to_owned()
            })
            .collect();
        replay("md_tracked", &paths);
    }
}

criterion_group!(benches, bench_glob, bench_discovery_filter);
criterion_main!(benches);
