//! `cargo bench -p cwtools_lsp --bench loc_references` with a Millennium Dawn checkout.
use std::time::Instant;

use cwtools_driver::{DiscoveryPolicy, WorkspaceDiscoveryRequest, discover_workspace};
use cwtools_file_manager::FileKind;
use cwtools_lsp::bench_support::LocScriptWorkspace;
use cwtools_test_support::checkout;

#[tokio::main]
async fn main() {
    let Some(root) = checkout("CWTOOLS_CORPUS", "Millennium-Dawn") else {
        eprintln!("loc_references: set CWTOOLS_CORPUS or provide the sibling checkout");
        return;
    };
    let discovery = discover_workspace(WorkspaceDiscoveryRequest {
        roots: vec![root.clone()],
        kinds: vec![FileKind::Script],
        config: Default::default(),
        policy: DiscoveryPolicy::Workspace,
    })
    .expect("discover scripts");
    assert!(discovery.failures.is_empty(), "{:?}", discovery.failures);
    let paths: Vec<_> = discovery.files.into_iter().map(|file| file.path).collect();
    assert!(!paths.is_empty());
    println!(
        "{} scripts, cold/warm refer to the word filters, not the OS cache",
        paths.len()
    );
    for key in ["USA_focus_ending_clintonomics", "communism"] {
        let workspace = LocScriptWorkspace::new(&root, &paths);
        // Prime the OS page cache without building any word filters.
        let (baseline, _) = workspace.lookup(key, false).await;
        let mut warm_reads = 0;
        for (phase, order) in [
            ("cold", [true, false]),
            ("warm", [false, true]),
            ("live", [true, false]),
        ] {
            if phase == "live" {
                workspace.open(&paths[0], &format!("title = \"{key}\"\n# {key}"));
            }
            let mut previous = None;
            for filtered in order {
                let start = Instant::now();
                let (hits, reads) = workspace.lookup(key, filtered).await;
                println!(
                    "{key} {phase} filtered={filtered} hits={} reads={reads} elapsed={:?}",
                    hits.len(),
                    start.elapsed()
                );
                assert!(!hits.is_empty());
                if phase != "live" {
                    assert_eq!(hits, baseline);
                }
                if let Some(other) = &previous {
                    assert_eq!(&hits, other);
                }
                previous = Some(hits);
                if filtered {
                    match phase {
                        "cold" => assert_eq!(reads, paths.len()),
                        "warm" => {
                            assert!(reads < paths.len());
                            warm_reads = reads;
                        }
                        _ => assert!(reads <= warm_reads),
                    }
                } else {
                    assert_eq!(reads, paths.len() - usize::from(phase == "live"));
                }
            }
        }
    }
}
