//! Classify the scan's phase samples before treating a memory run as evidence.

const PHASES: &[&str] = &[
    "workspace_scan_start",
    "parse_collect_start",
    "parse_collect_done",
    "index_merge_done",
    "vanilla_done",
    "localisation_done",
    "validation_done",
    "publication_done",
    "parsed_files_dropped",
    "workspace_scan_done",
    "after_trim",
];

#[derive(Debug, PartialEq, Eq)]
pub enum Coverage {
    Complete { samples_available: bool },
    QuietOrTruncated,
    Incomplete,
}

/// Ignore unrelated RSS events, but reject missing, repeated or reordered scan
/// phases. A lone start is indistinguishable from a truncated log, so it is
/// never represented as a complete scan.
pub fn classify<'a>(samples: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>) -> Coverage {
    let mut phases = Vec::new();
    let mut available = true;
    for (phase, rss, peak) in samples {
        if PHASES.contains(&phase) {
            phases.push(phase);
            available &= rss != "unavailable" && peak != "unavailable";
        }
    }
    if phases == [PHASES[0]] {
        Coverage::QuietOrTruncated
    } else if phases == PHASES {
        Coverage::Complete {
            samples_available: available,
        }
    } else {
        Coverage::Incomplete
    }
}

/// One `rss sample` event, with `rss` and `process_peak_rss` as the server wrote
/// them, so `unavailable` stays `unavailable`.
pub struct RssSample<'log> {
    pub phase: &'log str,
    pub rss: &'log str,
    pub process_peak_rss: &'log str,
}

/// Parse one profiling-log line (`log_rss` in `cwtools_profiling`); `None` for any
/// other line. Whatever the subscriber puts before the message is ignored.
pub fn parse_rss_sample(line: &str) -> Option<RssSample<'_>> {
    let (_, fields) = line.split_once("rss sample phase=\"")?;
    let (phase, fields) = fields.split_once('"')?;
    let (rss, process_peak_rss) = fields
        .strip_prefix(" rss=")?
        .split_once(" process_peak_rss=")?;
    Some(RssSample {
        phase,
        rss,
        process_peak_rss: process_peak_rss.trim_end(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
