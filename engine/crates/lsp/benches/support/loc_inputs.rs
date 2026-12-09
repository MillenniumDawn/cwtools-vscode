use cwtools_driver::{DiscoveryPolicy, WorkspaceDiscoveryRequest, discover_workspace};
use cwtools_file_manager::{FileKind, ScanBudget};
use cwtools_localization::{Lang, LocIndex, LocService};
use cwtools_test_support::checkout;

pub fn each(mut measure: impl FnMut(&str, &LocService, &LocIndex)) {
    let Some(corpus) = checkout("CWTOOLS_CORPUS", "Millennium-Dawn") else {
        eprintln!("loc_display: set CWTOOLS_CORPUS or provide the sibling checkout");
        return;
    };
    // The scan's localisation walk uses default filters, not the script ruleset folders.
    let discovery = discover_workspace(WorkspaceDiscoveryRequest {
        roots: vec![corpus],
        kinds: vec![FileKind::Localisation],
        config: Default::default(),
        policy: DiscoveryPolicy::Workspace,
    })
    .expect("discover corpus");
    assert!(
        discovery.failures.is_empty(),
        "incomplete discovery: {:?}",
        discovery.failures
    );
    let paths: Vec<_> = discovery.files.into_iter().map(|file| file.path).collect();
    assert!(!paths.is_empty(), "corpus has no localisation files");
    let english = [Lang::English];
    for (name, langs) in [
        ("english_only", Some(&english[..])),
        ("all_languages", None),
    ] {
        let service = LocService::from_paths(paths.clone(), ScanBudget::default(), langs);
        assert!(
            service.errors().is_empty(),
            "localisation read/parse failed: {:?}",
            service.errors()
        );
        let entries: usize = service.files().iter().map(|f| f.entries.len()).sum();
        assert!(entries > 0, "{name}: no localisation entries");
        println!("{name}: {} files, {entries} entries", service.files().len());
        let index = LocIndex::build_scoped(&service, langs);
        measure(name, &service, &index);
    }
}
