//! Seeding a `getGraphData` request over a type with tens of thousands of
//! instances (#1434).
//!
//! A rooted request wants one instance. It used to copy and sort every instance
//! of the type to keep that one, so its cost tracked the size of the type
//! instead of the size of the answer. `rooted` is that request and `unrooted` is
//! the control: it seeds the whole type, so its cost should not move with a
//! change to the rooted path.
//!
//! The source is synthetic and has no use sites, so the walk adds nothing and
//! the timings are seeding alone. Files are visited in a scrambled order, as an
//! index built in scan order would hold them, because feeding the sort input
//! that is already ordered would flatter it.
//!
//!   cargo bench -p cwtools_lsp --bench graph_seed

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};

use cwtools_lsp::bench_support::BenchGraph;

const TYPE_NAME: &str = "focus";
const FILES: u32 = 500;
const PER_FILE: u32 = 100;
/// Prime and coprime with `FILES`, so `slot * STRIDE % FILES` visits every file once.
const STRIDE: u32 = 7919;
/// The last instance in sort order, in a different case than it is stored in.
const ROOT: &str = "FOCUS_499_99";
/// The unrooted request keeps half the node cap as seeds.
const UNROOTED_NODES: usize = 250;

fn fixture() -> BenchGraph {
    let instances = (0..FILES).flat_map(|slot| {
        let file = slot * STRIDE % FILES;
        (0..PER_FILE).map(move |i| {
            (
                format!("focus_{file:03}_{i:02}"),
                format!("file:///mod/common/national_focus/{file:03}.txt"),
                1 + i * 10,
                0,
            )
        })
    });
    BenchGraph::new(TYPE_NAME, instances)
}

fn bench_graph_seed(c: &mut Criterion) {
    let graph = fixture();
    let total = (FILES * PER_FILE) as usize;
    assert_eq!(
        graph.build(Some(ROOT)),
        (1, 1),
        "the rooted request must seed exactly the root, or the fixture measures nothing"
    );
    assert_eq!(
        graph.build(None),
        (UNROOTED_NODES, total),
        "the unrooted control must seed every instance"
    );

    c.bench_function("graph_seed/rooted", |b| {
        b.iter(|| black_box(graph.build(black_box(Some(ROOT)))))
    });
    c.bench_function("graph_seed/unrooted", |b| {
        b.iter(|| black_box(graph.build(black_box(None))))
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(30);
    targets = bench_graph_seed
}
criterion_main!(benches);
