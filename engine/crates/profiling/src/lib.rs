use std::collections::VecDeque;
use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::sync::{Arc, Mutex, OnceLock};

use tracing::Subscriber;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::{DefaultFields, FmtSpan, Format};
use tracing_subscriber::fmt::{MakeWriter, SubscriberBuilder};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use summary::{Summary, SummaryLayer};

mod summary;

const PROFILE_BUFFER_CAP: usize = 4 * 1024 * 1024;

/// Everything the LSP's profiling export is built from: the newest log text and
/// the span summary that outlives it. One value, so a test can own a copy.
struct ProfileLog {
    tail: Mutex<Tail>,
    tail_cap: usize,
    summary: Arc<Mutex<Summary>>,
}

/// The newest bytes of formatted log output, oldest dropped first.
struct Tail {
    bytes: VecDeque<u8>,
    dropped: u64,
}

impl ProfileLog {
    fn new(tail_cap: usize) -> Self {
        Self {
            tail: Mutex::new(Tail {
                bytes: VecDeque::new(),
                dropped: 0,
            }),
            tail_cap,
            summary: Arc::new(Mutex::new(Summary::new())),
        }
    }

    fn append(&self, buf: &[u8]) {
        let Ok(mut tail) = self.tail.lock() else {
            return;
        };
        tail.bytes.extend(buf.iter().copied());
        if tail.bytes.len() > self.tail_cap {
            let overflow = tail.bytes.len() - self.tail_cap;
            tail.bytes.drain(..overflow);
            tail.dropped += overflow as u64;
        }
    }

    /// The span summary, then the raw tail. Empty until something is logged.
    fn export(&self) -> String {
        let summary = self
            .summary
            .lock()
            .map(|summary| summary.to_string())
            .unwrap_or_default();
        let tail = self
            .tail
            .lock()
            .map(|tail| tail.to_string())
            .unwrap_or_default();
        format!("{summary}{tail}")
    }
}

impl fmt::Display for Tail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { bytes, dropped } = self;
        if bytes.is_empty() {
            return Ok(());
        }
        let text: Vec<u8> = bytes.iter().copied().collect();
        writeln!(
            f,
            "== raw log tail: newest {} bytes, {dropped} older bytes dropped ==",
            bytes.len()
        )?;
        f.write_str(&String::from_utf8_lossy(&text))
    }
}

fn profile_log() -> Arc<ProfileLog> {
    static LOG: OnceLock<Arc<ProfileLog>> = OnceLock::new();
    Arc::clone(LOG.get_or_init(|| Arc::new(ProfileLog::new(PROFILE_BUFFER_CAP))))
}

#[derive(Clone)]
struct BufferWriter(Arc<ProfileLog>);

impl Write for BufferWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.append(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for BufferWriter {
    type Writer = BufferWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// The LSP's profiling report, for the export-profiling-log command: a summary
/// of every span that has closed, then the newest raw log text. The summary keeps
/// the slow operations the bounded raw text has since dropped. Empty when nothing
/// has been logged.
pub fn export_profiling_log() -> String {
    profile_log().export()
}

pub fn profile_enabled() -> bool {
    matches!(
        std::env::var("CWTOOLS_PROFILE").ok().as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

/// Where `CWTOOLS_PROFILE` output goes. `RUST_LOG` alone always writes to stderr.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProfileSink {
    /// For a binary whose stderr someone reads, such as the CLI.
    Stderr,
    /// The bounded log and span summary behind [`export_profiling_log`], for a
    /// server whose stdout carries JSON-RPC and whose stderr nobody drains.
    Buffer,
}

/// Install the tracing subscriber when `RUST_LOG` or `CWTOOLS_PROFILE` asks for
/// one, and do nothing otherwise. `RUST_LOG` picks the filter, `info` is the
/// default under `CWTOOLS_PROFILE`, and `profile_sink` picks where profiling goes.
pub fn init_tracing(profile_sink: ProfileSink) {
    let rust_log = std::env::var("RUST_LOG").ok();
    let profile = profile_enabled();
    if rust_log.is_none() && !profile {
        return;
    }

    let filter = match &rust_log {
        Some(_) => EnvFilter::from_default_env(),
        None => EnvFilter::new("info"),
    };

    if profile && profile_sink == ProfileSink::Buffer {
        let _ = buffer_subscriber(profile_log(), filter).try_init();
    } else {
        // No color codes in a `2> trace.log` capture.
        let _ = profile_builder(filter)
            .with_ansi(io::stderr().is_terminal())
            .with_writer(io::stderr)
            .try_init();
    }
}

fn profile_builder(filter: EnvFilter) -> SubscriberBuilder<DefaultFields, Format, EnvFilter> {
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .with_span_events(FmtSpan::CLOSE)
}

/// The profiling subscriber behind [`ProfileSink::Buffer`]: log lines into the
/// tail of `log`, and every span close into its summary.
fn buffer_subscriber(log: Arc<ProfileLog>, filter: EnvFilter) -> impl Subscriber + Send + Sync {
    let summary = SummaryLayer::new(Arc::clone(&log.summary));
    profile_builder(filter)
        .with_ansi(false)
        .with_writer(BufferWriter(log))
        .finish()
        .with(summary)
}

pub fn current_rss_bytes() -> Option<u64> {
    status_bytes(&read_status()?, RSS_FIELD)
}

const RSS_FIELD: &str = "VmRSS:";
const PEAK_RSS_FIELD: &str = "VmHWM:";

fn read_status() -> Option<String> {
    std::fs::read_to_string("/proc/self/status").ok()
}

/// A `/proc/self/status` field reported in kB, in bytes. `None` when the line is
/// missing or malformed, so an unavailable value never reads as zero.
fn status_bytes(status: &str, field: &str) -> Option<u64> {
    let rest = status.lines().find_map(|line| line.strip_prefix(field))?;
    let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
    kb.checked_mul(1024)
}

pub fn format_mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

fn format_optional_mib(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "unavailable".to_owned(), format_mib)
}

pub fn trim_memory() {
    #[cfg(target_os = "linux")]
    // SAFETY: malloc_trim takes no ownership and is safe to call at any time
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Log current RSS and the process-lifetime high-water RSS under `phase`, when
/// profiling is on. The high-water mark covers the whole process, so it is not a
/// phase peak, and the kernel updates it lazily, so it can read slightly lower later.
pub fn log_rss(phase: &str) {
    if !profile_enabled() {
        return;
    }
    let status = read_status();
    let field = |name| {
        status
            .as_deref()
            .and_then(|status| status_bytes(status, name))
    };
    let rss = format_optional_mib(field(RSS_FIELD));
    let process_peak_rss = format_optional_mib(field(PEAK_RSS_FIELD));
    tracing::info!(target: "cwtools::profile", phase, %rss, %process_peak_rss, "rss sample");
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::summary::{FIELDS_CAP, SLOWEST_KEPT};
    use super::*;

    #[test]
    fn format_mib_rounds() {
        assert_eq!(format_mib(1024 * 1024), "1.0 MiB");
        assert_eq!(format_mib(1536 * 1024), "1.5 MiB");
    }

    const SUMMARY_HEADER: &str = "== span summary";
    const TAIL_HEADER: &str = "== raw log tail";

    fn test_subscriber(log: &Arc<ProfileLog>) -> impl Subscriber + Send + Sync {
        buffer_subscriber(Arc::clone(log), EnvFilter::new("info"))
    }

    #[test]
    fn tail_is_bounded_and_keeps_the_newest_bytes() {
        let log = ProfileLog::new(PROFILE_BUFFER_CAP);
        let chunk = vec![b'x'; 1024];
        let writes = (PROFILE_BUFFER_CAP / chunk.len()) + 16;
        for _ in 0..writes {
            log.append(&chunk);
        }
        log.append(b"TAIL");

        let tail = log.tail.lock().unwrap();
        assert_eq!(tail.bytes.len(), PROFILE_BUFFER_CAP);
        assert_eq!(
            tail.dropped,
            (writes * chunk.len() + 4 - PROFILE_BUFFER_CAP) as u64
        );
        assert!(tail.bytes.iter().rev().take(4).eq(b"LIAT"));
    }

    #[test]
    fn buffer_writer_appends_into_global_buffer() {
        let mut w = BufferWriter(profile_log());
        w.write_all(b"profile-line\n").unwrap();
        assert!(export_profiling_log().contains("profile-line"));
    }

    #[test]
    fn export_is_empty_until_something_is_logged() {
        let log = Arc::new(ProfileLog::new(1024));
        assert_eq!(log.export(), "");

        log.append(b"raw line\n");
        let export = log.export();
        assert!(export.starts_with(TAIL_HEADER), "{export}");
        assert!(!export.contains(SUMMARY_HEADER), "{export}");

        let log = Arc::new(ProfileLog::new(1024));
        tracing::subscriber::with_default(test_subscriber(&log), || {
            drop(tracing::info_span!("only_op").entered());
        });
        let export = log.export();
        let summary_at = export.find(SUMMARY_HEADER).expect("summary missing");
        let tail_at = export.find(TAIL_HEADER).expect("tail missing");
        assert!(summary_at < tail_at, "summary comes first: {export}");
    }

    #[test]
    fn summary_keeps_an_early_slow_close_after_the_tail_rolls_over() {
        const TAIL_CAP: usize = 2048;
        const FILLER: u64 = 2000;
        let slow = Duration::from_millis(30);
        let long_note = "n".repeat(1000);
        let log = Arc::new(ProfileLog::new(TAIL_CAP));

        tracing::subscriber::with_default(test_subscriber(&log), || {
            {
                let _span =
                    tracing::info_span!("early_slow_op", file = "early.txt", note = %long_note)
                        .entered();
                std::thread::sleep(slow);
            }
            for i in 0..FILLER {
                drop(tracing::info_span!("filler_op", i).entered());
            }
        });

        // The raw tail lost the early line, as designed.
        let tail = log.tail.lock().unwrap();
        assert!(tail.bytes.len() <= TAIL_CAP);
        assert!(tail.dropped > 0);
        let tail_text = tail.to_string();
        drop(tail);
        assert!(!tail_text.contains("early_slow_op"), "{tail_text}");

        // The export still has it, with its timing.
        let export = log.export();
        assert!(export.contains("early_slow_op"), "{export}");
        let summary = log.summary.lock().unwrap();
        assert_eq!(summary.ops.len(), 2);
        let early = summary.ops[&summary.slowest[0].op];
        assert_eq!(summary.slowest[0].op.name, "early_slow_op");
        assert_eq!(early.count, 1);
        assert!(early.max >= slow && early.total >= slow, "{early:?}");
        let filler = summary
            .ops
            .iter()
            .find_map(|(op, stat)| (op.name == "filler_op").then_some(stat))
            .expect("filler_op missing");
        assert_eq!(filler.count, FILLER);

        // The example carries its fields, cut to a bound.
        let fields = &summary.slowest[0].fields;
        assert!(fields.contains("early.txt"), "{fields}");
        assert!(fields.len() <= FIELDS_CAP + "...".len(), "{fields}");
        assert!(summary.slowest.len() <= SLOWEST_KEPT);
    }

    #[test]
    fn concurrent_writers_and_exports_keep_exact_counts_and_bounds() {
        const THREADS: usize = 8;
        const CLOSES: usize = 250;
        const TAIL_CAP: usize = 4096;
        let log = Arc::new(ProfileLog::new(TAIL_CAP));
        let dispatch = tracing::Dispatch::new(test_subscriber(&log));

        std::thread::scope(|scope| {
            for worker in 0..THREADS {
                let dispatch = &dispatch;
                scope.spawn(move || {
                    tracing::dispatcher::with_default(dispatch, || {
                        for i in 0..CLOSES {
                            if i % 2 == 0 {
                                drop(tracing::info_span!("worker_even", worker, i).entered());
                            } else {
                                drop(tracing::info_span!("worker_odd", worker, i).entered());
                            }
                        }
                    });
                });
            }
            // Export while the writers run: every read is whole and bounded.
            for _ in 0..200 {
                let export = log.export();
                if let (Some(summary_at), Some(tail_at)) =
                    (export.find(SUMMARY_HEADER), export.find(TAIL_HEADER))
                {
                    assert!(summary_at < tail_at);
                }
                assert!(log.tail.lock().unwrap().bytes.len() <= TAIL_CAP);
                let summary = log.summary.lock().unwrap();
                assert!(summary.ops.len() <= 2);
                assert!(summary.slowest.len() <= SLOWEST_KEPT);
            }
        });

        let summary = log.summary.lock().unwrap();
        let count = |name: &str| {
            summary
                .ops
                .iter()
                .find_map(|(op, stat)| (op.name == name).then_some(stat.count))
        };
        assert_eq!(count("worker_even"), Some((THREADS * CLOSES / 2) as u64));
        assert_eq!(count("worker_odd"), Some((THREADS * CLOSES / 2) as u64));
        drop(summary);
        assert_eq!(log.export(), log.export(), "exports do not drain");
    }

    #[test]
    fn rss_is_positive_on_linux() {
        if let Some(bytes) = current_rss_bytes() {
            assert!(bytes > 0);
        }
    }

    const STATUS: &str = "Name:\tcwtools\nVmPeak:\t  900000 kB\nVmHWM:\t    4096 kB\nVmRSS:\t    2048 kB\nRssAnon:\t     512 kB\n";

    #[test]
    fn status_bytes_reads_both_fields_in_bytes() {
        assert_eq!(status_bytes(STATUS, RSS_FIELD), Some(2048 * 1024));
        assert_eq!(status_bytes(STATUS, PEAK_RSS_FIELD), Some(4096 * 1024));
    }

    #[test]
    fn status_bytes_is_none_for_a_missing_line() {
        let status = "Name:\tcwtools\nVmRSS:\t    2048 kB\n";
        assert_eq!(status_bytes(status, PEAK_RSS_FIELD), None);
        assert_eq!(status_bytes(status, RSS_FIELD), Some(2048 * 1024));
        assert_eq!(status_bytes("", RSS_FIELD), None);
    }

    #[test]
    fn status_bytes_keeps_zero_distinct_from_missing() {
        assert_eq!(status_bytes("VmHWM:\t0 kB\n", PEAK_RSS_FIELD), Some(0));
    }

    #[test]
    fn status_bytes_is_none_for_a_malformed_value() {
        assert_eq!(status_bytes("VmRSS:\tlots kB\n", RSS_FIELD), None);
        assert_eq!(status_bytes("VmRSS:\n", RSS_FIELD), None);
        assert_eq!(status_bytes("VmRSS:\t-5 kB\n", RSS_FIELD), None);
        assert_eq!(
            status_bytes("VmRSS:\t18446744073709551615 kB\n", RSS_FIELD),
            None
        );
    }

    #[test]
    fn unavailable_is_not_formatted_as_zero() {
        assert_eq!(format_optional_mib(None), "unavailable");
        assert_eq!(format_optional_mib(Some(0)), "0.0 MiB");
    }

    #[test]
    fn peak_is_not_below_current_in_one_read() {
        let Some(status) = read_status() else {
            return;
        };
        if let (Some(rss), Some(peak)) = (
            status_bytes(&status, RSS_FIELD),
            status_bytes(&status, PEAK_RSS_FIELD),
        ) {
            assert!(peak >= rss, "peak {peak} below current {rss}");
        }
    }
}
