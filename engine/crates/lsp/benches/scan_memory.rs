//! Workspace-scan memory at Millennium Dawn scale, through the real server.
//!
//! Spawns `cwtools-server` with `CWTOOLS_PROFILE=1` against a Millennium-Dawn
//! checkout and the hoi4 rules on a cold cache, waits for the startup scan, then
//! fetches the server's profiling log and prints the scan wall time and one line
//! per `rss sample` event, in order. That is a table, not a timed closure, so
//! this is a plain `main` rather than a criterion group.
//!
//!   CWTOOLS_CORPUS=/path/to/Millennium-Dawn \
//!   CWTOOLS_RULES=/path/to/cwtools-hoi4-config/Config \
//!     cargo bench -p cwtools_lsp --bench scan_memory
//!
//! Both are also found under `CWTOOLS_PROJECTS`, or beside this repo (one folder
//! above a linked worktree's folder too). When either is missing it prints why and
//! measures nothing. No base game is configured. A run takes a few minutes, most
//! of it the workspace scan.
//!
//! It loads English localisation only, as the extension does by default. Set
//! `CWTOOLS_SCAN_LANGUAGES=all` to load every language instead; the header says
//! which lane ran.

#[path = "support/args.rs"]
mod args;

use std::io::BufReader;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use cwtools_test_support::checkout;
use serde_json::{Value, json};

#[path = "support/rss_coverage.rs"]
mod rss_coverage;

#[path = "support/wire.rs"]
mod wire;

use rss_coverage::{RssSample, parse_rss_sample};
use wire::{Reader, file_uri, notification, read_response, request, send, wait_for_scan_done};

#[path = "support/evidence.rs"]
mod evidence;
use evidence::{Evidence, Status};

const NAME: &str = "scan_memory";

/// A cold MD scan takes well under this; it only bounds a wedged server.
const SCAN_TIMEOUT: Duration = Duration::from_secs(600);

/// The server's profiling buffer (`PROFILE_BUFFER_CAP` in `cwtools_profiling`).
const PROFILE_BUFFER_CAP: usize = 4 * 1024 * 1024;

/// Which localisation languages the server loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    /// English only, the extension's default `cwtools.localisation.languages`.
    English,
    /// Every language the corpus ships (`CWTOOLS_SCAN_LANGUAGES=all`).
    All,
}

impl Lane {
    fn from_env(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("all") => Self::All,
            None | Some("") => Self::English,
            Some(v) if v.eq_ignore_ascii_case("english") => Self::English,
            Some(other) => panic!(
                "CWTOOLS_SCAN_LANGUAGES={other:?}: expected `all` or `english` (the default)"
            ),
        }
    }

    fn initialization_options(self, mut options: Value) -> Value {
        if self == Self::English {
            options["localisationLanguages"] = json!(["English"]);
        }
        options
    }

    fn describe(self) -> &'static str {
        match self {
            Self::English => {
                "English only (the extension's default; CWTOOLS_SCAN_LANGUAGES=all for every language)"
            }
            Self::All => "all languages (CWTOOLS_SCAN_LANGUAGES=all)",
        }
    }
}

fn main() {
    args::dispatch(NAME, std::env::args().skip(1), run);
}

fn run() {
    let mut evidence = Evidence::new(NAME);
    let lane = Lane::from_env(std::env::var("CWTOOLS_SCAN_LANGUAGES").ok().as_deref());
    let (Some(mod_path), Some(rules_dir)) = (
        checkout("CWTOOLS_CORPUS", "Millennium-Dawn"),
        checkout("CWTOOLS_RULES", "cwtools-hoi4-config/Config"),
    ) else {
        eprintln!(
            "{NAME}: no corpus. Set CWTOOLS_CORPUS to a Millennium-Dawn checkout and \
             CWTOOLS_RULES to a cwtools-hoi4-config/Config checkout (or CWTOOLS_PROJECTS \
             to the folder holding both)"
        );
        evidence.finish(Status::Missing);
        return;
    };
    if !evidence.roots_valid(&mod_path, &rules_dir) {
        evidence.finish(Status::Invalid);
        return;
    }

    // Both fresh, so the scan starts cold and the server finds no base game and
    // never writes the real cache.
    let cache_dir = tempfile::tempdir().expect("cache dir");
    let home = tempfile::tempdir().expect("scratch home");
    let mut child = Command::new(env!("CARGO_BIN_EXE_cwtools-server"))
        // The plain `info` filter buffers a span line per file, which overflows the
        // 4 MiB log at this scale and drops the scan's first samples.
        .env("RUST_LOG", "cwtools::profile=info")
        .env("CWTOOLS_PROFILE", "1")
        .env("HOME", home.path())
        .env("XDG_CACHE_HOME", home.path().join("cache"))
        .env("LOCALAPPDATA", home.path().join("localappdata"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("failed to spawn cwtools-server");
    let mut reader = BufReader::new(child.stdout.take().expect("server stdout"));

    send(
        &mut child,
        &request(
            1,
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": file_uri(&mod_path),
                "capabilities": {},
                "initializationOptions": lane.initialization_options(json!({
                    "language": "hoi4",
                    "rulesCache": rules_dir.to_string_lossy(),
                    "cacheDir": cache_dir.path().to_string_lossy(),
                })),
            }),
        ),
    );
    read_response(&mut reader).expect("no init response");

    eprintln!("{NAME}: waiting for workspace scan to finish...");
    let started = Instant::now();
    send(&mut child, &notification("initialized", json!({})));
    wait_for_scan_done(&mut reader, SCAN_TIMEOUT, |_| {});
    let scan_time = started.elapsed();

    let log = export_profiling_log(&mut child, &mut reader);
    shutdown(&mut child, &mut reader);

    let samples: Vec<RssSample> = log.lines().filter_map(parse_rss_sample).collect();
    match rss_coverage::classify(
        samples
            .iter()
            .map(|sample| (sample.phase, sample.rss, sample.process_peak_rss)),
    ) {
        rss_coverage::Coverage::Complete {
            samples_available: true,
        } => {
            println!("phase coverage: complete; all RSS samples available");
        }
        rss_coverage::Coverage::Complete {
            samples_available: false,
        } => {
            println!("phase coverage: complete; RSS data unavailable on this platform");
        }
        rss_coverage::Coverage::QuietOrTruncated => {
            panic!("fresh cold scan only logged its start; no complete measurement");
        }
        rss_coverage::Coverage::Incomplete => panic!(
            "incomplete or unordered scan phase coverage ({} of {PROFILE_BUFFER_CAP} bytes)",
            log.len()
        ),
    }

    println!("\ncorpus: {} @ {}", mod_path.display(), revision(&mod_path));
    println!("rules:  {} @ {}", rules_dir.display(), revision(&rules_dir));
    println!("cache:  cold (fresh cacheDir and scratch HOME)");
    println!("langs:  {}", lane.describe());
    println!(
        "scan:   {:.2} s, `initialized` sent to the closing loadingBar",
        scan_time.as_secs_f64()
    );
    println!("\n{:<24} {:>14} {:>18}", "phase", "rss", "process_peak_rss");
    evidence.samples = samples
        .iter()
        .filter(|sample| rss_coverage::PHASES.contains(&sample.phase))
        .filter(|sample| measured_rss(sample.rss) && measured_rss(sample.process_peak_rss))
        .count();
    let status = if evidence.samples == rss_coverage::PHASES.len()
        && samples
            .iter()
            .any(|sample| sample.phase == "workspace_scan_done")
    {
        Status::Complete
    } else {
        Status::Invalid
    };
    for RssSample {
        phase,
        rss,
        process_peak_rss,
    } in &samples
    {
        println!("{phase:<24} {rss:>14} {process_peak_rss:>18}");
    }
    let display_samples: Vec<_> = log
        .lines()
        .filter(|line| line.contains("localisation display collected"))
        .collect();
    let start: Vec<_> = samples
        .iter()
        .filter(|sample| sample.phase == "loc_display_start")
        .collect();
    let end: Vec<_> = samples
        .iter()
        .filter(|sample| sample.phase == "loc_display_done")
        .collect();
    if display_samples.len() == 1
        && start.len() == 1
        && end.len() == 1
        && measured_rss(start[0].rss)
        && measured_rss(end[0].rss)
    {
        println!("localisation display evidence: present");
        println!("{}", display_samples[0]);
    } else {
        println!("localisation display evidence: unavailable or ambiguous");
    }
    println!("\nprocess_peak_rss is the process-lifetime high-water mark, not a phase peak.");
    evidence.finish(status);
}

fn measured_rss(value: &str) -> bool {
    value
        .strip_suffix(" MiB")
        .and_then(|number| number.parse::<f64>().ok())
        .is_some_and(|mib| mib.is_finite() && mib >= 0.0)
}

/// The server's in-memory profiling log, which `CWTOOLS_PROFILE` routes tracing
/// into instead of stderr.
fn export_profiling_log(child: &mut Child, reader: &mut Reader) -> String {
    const ID: i64 = 100;
    send(
        child,
        &request(
            ID,
            "workspace/executeCommand",
            json!({ "command": "exportProfilingLog", "arguments": [] }),
        ),
    );
    let raw = read_response(reader).expect("no exportProfilingLog response");
    let response: Value = serde_json::from_str(&raw).expect("exportProfilingLog response");
    assert_eq!(response["id"], ID, "got: {raw}");
    response["result"]
        .as_str()
        .unwrap_or_else(|| panic!("exportProfilingLog returned a non-string: {raw}"))
        .to_owned()
}

fn shutdown(child: &mut Child, reader: &mut Reader) {
    send(
        child,
        &json!({ "jsonrpc": "2.0", "id": 999, "method": "shutdown" }),
    );
    read_response(reader).ok();
    send(child, &notification("exit", json!({})));
    drop(child.stdin.take());
    child.wait().ok();
}

/// The checkout's `HEAD`, or `unknown` when git cannot read it.
fn revision(dir: &Path) -> String {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map_or_else(
            || "unknown".to_owned(),
            |output| String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        )
}
