#[path = "../benches/support/rss_coverage.rs"]
mod rss_coverage;

use rss_coverage::{Coverage, PHASES, classify, parse_rss_sample};

fn classify_phases(phases: &[&str]) -> Coverage {
    classify(phases.iter().copied().map(|p| (p, "1 MiB", "2 MiB")))
}

#[test]
fn tracing_log_lines_preserve_available_and_unavailable_values() {
    let log = " INFO cwtools::profile: rss sample phase=\"workspace_scan_start\" rss=10.0 MiB process_peak_rss=20.0 MiB\n\
               INFO cwtools::profile: unrelated log\n\
               INFO cwtools::profile: rss sample phase=\"after_trim\" rss=unavailable process_peak_rss=unavailable";
    let samples: Vec<_> = log.lines().filter_map(parse_rss_sample).collect();
    assert_eq!(samples.len(), 2);
    assert_eq!(samples[0].phase, "workspace_scan_start");
    assert_eq!(samples[0].rss, "10.0 MiB");
    assert_eq!(samples[0].process_peak_rss, "20.0 MiB");
    assert_eq!(samples[1].phase, "after_trim");
    assert_eq!(samples[1].rss, "unavailable");
    assert_eq!(samples[1].process_peak_rss, "unavailable");
}

#[test]
fn full_and_quiet_are_distinct() {
    assert_eq!(
        classify_phases(PHASES),
        Coverage::Complete {
            samples_available: true
        }
    );
    assert_eq!(classify_phases(&[PHASES[0]]), Coverage::QuietOrTruncated);
}

#[test]
fn missing_repeated_and_reordered_are_incomplete() {
    let mut phases = PHASES.to_vec();
    phases.remove(5);
    assert_eq!(classify_phases(&phases), Coverage::Incomplete);
    let mut phases = PHASES.to_vec();
    phases.pop();
    assert_eq!(classify_phases(&phases), Coverage::Incomplete);
    let mut phases = PHASES.to_vec();
    phases.insert(5, PHASES[4]);
    assert_eq!(classify_phases(&phases), Coverage::Incomplete);
    let mut phases = PHASES.to_vec();
    phases.swap(4, 5);
    assert_eq!(classify_phases(&phases), Coverage::Incomplete);
}

#[test]
fn unavailable_is_not_zero_or_complete_measurement() {
    let samples = PHASES
        .iter()
        .enumerate()
        .map(|(i, &p)| (p, if i == 3 { "unavailable" } else { "1 MiB" }, "2 MiB"));
    assert_eq!(
        classify(samples),
        Coverage::Complete {
            samples_available: false
        }
    );
}

#[test]
fn unrelated_samples_do_not_change_coverage() {
    let mut phases = PHASES.to_vec();
    phases.insert(5, "loc_rebuild_done");
    assert_eq!(
        classify_phases(&phases),
        Coverage::Complete {
            samples_available: true
        }
    );
}
