#[path = "../benches/support/args.rs"]
mod args;

#[test]
fn runs_only_selected_measurements_and_never_lists_by_running() {
    for (flags, expected) in [
        (&[][..], false),
        (&["scan"], false),
        (&["--bench"], true),
        (&["--bench", "scan", "memory"], true),
        (&["--bench", "scan", "completion"], false),
        (&["--bench", "--ignored", "memory"], true),
        (&["--list", "--bench", "scan"], false),
    ] {
        let mut ran = false;
        args::dispatch("scan_memory", flags.iter().map(|s| s.to_string()), || {
            ran = true;
        });
        assert_eq!(ran, expected, "flags: {flags:?}");
    }
}
