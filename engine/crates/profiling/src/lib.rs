use std::collections::VecDeque;
use std::io::{self, IsTerminal, Write};
use std::sync::{Mutex, OnceLock};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::FmtSpan;

const PROFILE_BUFFER_CAP: usize = 4 * 1024 * 1024;

fn profile_buffer() -> &'static Mutex<VecDeque<u8>> {
    static BUFFER: OnceLock<Mutex<VecDeque<u8>>> = OnceLock::new();
    BUFFER.get_or_init(|| Mutex::new(VecDeque::new()))
}

#[derive(Clone, Copy)]
struct BufferWriter;

impl Write for BufferWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut ring) = profile_buffer().lock() {
            ring.extend(buf.iter().copied());
            if ring.len() > PROFILE_BUFFER_CAP {
                let overflow = ring.len() - PROFILE_BUFFER_CAP;
                ring.drain(..overflow);
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for BufferWriter {
    type Writer = BufferWriter;

    fn make_writer(&'a self) -> Self::Writer {
        *self
    }
}

pub fn export_profiling_log() -> String {
    let Ok(ring) = profile_buffer().lock() else {
        return String::new();
    };
    String::from_utf8_lossy(&ring.iter().copied().collect::<Vec<u8>>()).into_owned()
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
    /// The bounded log behind [`export_profiling_log`], for a server whose
    /// stdout carries JSON-RPC and whose stderr nobody drains.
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
        Some(_) => tracing_subscriber::EnvFilter::from_default_env(),
        None => tracing_subscriber::EnvFilter::new("info"),
    };

    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .with_span_events(FmtSpan::CLOSE);

    let _ = if profile && profile_sink == ProfileSink::Buffer {
        builder
            .with_ansi(false)
            .with_writer(BufferWriter)
            .try_init()
    } else {
        // No color codes in a `2> trace.log` capture.
        builder
            .with_ansi(io::stderr().is_terminal())
            .with_writer(io::stderr)
            .try_init()
    };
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
    use super::*;

    #[test]
    fn format_mib_rounds() {
        assert_eq!(format_mib(1024 * 1024), "1.0 MiB");
        assert_eq!(format_mib(1536 * 1024), "1.5 MiB");
    }

    #[test]
    fn buffer_writer_is_bounded_and_readable() {
        let ring = Mutex::new(VecDeque::<u8>::new());
        let push = |buf: &[u8]| {
            let mut r = ring.lock().unwrap();
            r.extend(buf.iter().copied());
            if r.len() > PROFILE_BUFFER_CAP {
                let overflow = r.len() - PROFILE_BUFFER_CAP;
                r.drain(..overflow);
            }
        };

        let chunk = vec![b'x'; 1024];
        let writes = (PROFILE_BUFFER_CAP / chunk.len()) + 16;
        for _ in 0..writes {
            push(&chunk);
        }
        push(b"TAIL");

        let r = ring.lock().unwrap();
        assert!(r.len() <= PROFILE_BUFFER_CAP);
        let contents: Vec<u8> = r.iter().copied().collect();
        assert!(contents.ends_with(b"TAIL"));
    }

    #[test]
    fn buffer_writer_appends_into_global_buffer() {
        use std::io::Write;
        let mut w = BufferWriter;
        w.write_all(b"profile-line\n").unwrap();
        assert!(export_profiling_log().contains("profile-line"));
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
