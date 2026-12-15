//! "Create localisation key" actions for many diagnostics aimed at one file (#1552).
//!
//! A request with N missing keys resolves each to the same sibling's file. Every anchored
//! insertion used to parse the whole file again and every insertion counted its lines again, so
//! the cost grew with N times the file size. `after_key` inserts each stub after an existing
//! key, `append` adds them all at the end; both build one action per key.
//!
//!   cargo bench -p cwtools_lsp --bench create_loc_key

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use tower_lsp::lsp_types::{PositionEncodingKind, Url};

use cwtools_lsp::bench_support::single_file_actions;

/// Keys in the target file.
const FILE_KEYS: usize = 2_000;
/// Missing keys one request asks about.
const REQUEST_KEYS: [usize; 2] = [10, 100];

fn fixture() -> String {
    let mut out = String::from("\u{FEFF}l_english:\n");
    for i in 0..FILE_KEYS {
        out.push_str(&format!(" key_{i}:0 \"Value {i}\"\n"));
    }
    out
}

fn bench(c: &mut Criterion) {
    let text = fixture();
    let uri = Url::parse("file:///ws/localisation/bench_l_english.yml").expect("uri");
    let encoding = PositionEncodingKind::UTF16;
    let anchors: Vec<String> = (0..*REQUEST_KEYS.last().expect("sizes"))
        .map(|i| format!("key_{}", i * (FILE_KEYS / 100)))
        .collect();

    let mut group = c.benchmark_group("create_loc_key");
    for n in REQUEST_KEYS {
        let after_key: Vec<Option<&str>> =
            anchors.iter().take(n).map(|a| Some(a.as_str())).collect();
        let append: Vec<Option<&str>> = vec![None; n];
        for (name, targets) in [("after_key", &after_key), ("append", &append)] {
            assert_eq!(
                single_file_actions(&uri, &text, targets, &encoding).len(),
                n
            );
            group.bench_with_input(BenchmarkId::new(name, n), targets, |b, targets| {
                b.iter(|| black_box(single_file_actions(&uri, &text, targets, &encoding)));
            });
        }
    }
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
