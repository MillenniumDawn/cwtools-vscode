//! Classify the scan's phase samples before treating a memory run as evidence.

pub const PHASES: &[&str] = &[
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
