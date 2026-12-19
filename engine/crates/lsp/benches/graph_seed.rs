//! Seeding a `getGraphData` request over a type with tens of thousands of
//! instances (#1434).
//!
//! A rooted request wants one instance. An unrooted request counts every
//! instance but keeps only the earliest distinct IDs up to the seed cap (#1550).
//!
//! The seed cases have no use sites. Files are visited in a scrambled order, as
//! an index built in scan order would hold them, because feeding the sort input
//! that is already ordered would flatter it.
//!
//! The separate graph_request case times the full handler with 128 open buffers
//! whose unsaved edits form a chain of references (#1549).
//!
//!   cargo bench -p cwtools_lsp --bench graph_seed

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};

use cwtools_lsp::bench_support::{BenchGraph, BenchGraphRequest};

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
        "the unrooted request must count every instance and fill its seed budget"
    );

    c.bench_function("graph_seed/rooted", |b| {
        b.iter(|| black_box(graph.build(black_box(Some(ROOT)))))
    });
    c.bench_function("graph_seed/unrooted", |b| {
        b.iter(|| black_box(graph.build(black_box(None))))
    });
}

fn bench_graph_request(c: &mut Criterion) {
    const BUFFERS: usize = 128;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let graph = BenchGraphRequest::open_chain(BUFFERS);
    let response = runtime.block_on(graph.run());
    let nodes = response.as_array().unwrap();
    assert_eq!(nodes.len(), BUFFERS);
    assert_eq!(nodes[0]["references"], serde_json::json!([]));
    for (i, node) in nodes.iter().enumerate().skip(1) {
        assert_eq!(node["id"], format!("f_{i}"));
        assert_eq!(node["references"].as_array().unwrap().len(), 1);
        assert_eq!(node["references"][0]["key"], nodes[i - 1]["id"]);
    }

    c.bench_function("graph_request/128_open_buffers", |b| {
        b.iter(|| black_box(runtime.block_on(graph.run())))
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(30);
    targets = bench_graph_seed, bench_graph_request
}
criterion_main!(benches);
