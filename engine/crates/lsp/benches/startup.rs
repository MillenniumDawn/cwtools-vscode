//! Compare first checkout with and without deferral, then restart on a warm cache.
//! Stage rules locally so network latency is outside the measurements.

#[path = "support/args.rs"]
mod args;
#[path = "support/evidence.rs"]
mod evidence;
#[path = "support/wire.rs"]
mod wire;

use std::collections::BTreeMap;
use std::fs;
use std::io::BufReader;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cwtools_test_support::checkout;
use evidence::{Evidence, Status};
use serde_json::{Value, json};
use wire::{file_uri, notification, read_response, request, send, wait_for_scan_done};

const NAME: &str = "startup";

fn main() {
    args::dispatch(NAME, std::env::args().skip(1), run);
}

fn run() {
    let mut evidence = Evidence::new(NAME);
    let (Some(root), Some(rules)) = (
        checkout("CWTOOLS_CORPUS", "Millennium-Dawn"),
        checkout("CWTOOLS_RULES", "cwtools-hoi4-config/Config"),
    ) else {
        eprintln!("Set CWTOOLS_CORPUS and CWTOOLS_RULES to the mod and Config checkouts");
        evidence.finish(Status::Missing);
        return;
    };
    if !evidence.roots_valid(&root, &rules) {
        evidence.finish(Status::Invalid);
        return;
    }
    println!("corpus: {}\nrules: {}", root.display(), rules.display());
    let mut expected = None;
    for deferred in [false, true] {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("rules")).unwrap();
        stage(&rules, &home.path().join("staged"));
        for warm in [false, true] {
            let diagnostics = measure(&root, home.path(), warm, deferred && !warm);
            if let Some(previous) = &expected {
                assert!(previous == &diagnostics, "final diagnostics changed");
            } else {
                expected = Some(diagnostics);
            }
            evidence.samples += 1;
        }
    }
    evidence.finish(Status::Complete);
}

fn stage(source: &Path, target: &Path) {
    fs::create_dir(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = target.join(entry.file_name());
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            stage(&entry.path(), &path);
        } else if kind.is_file() {
            fs::copy(entry.path(), path).unwrap();
        }
    }
}

// read_response skips notifications, including an unexpected second scan.
fn finish_reload(reader: &mut wire::Reader) {
    loop {
        let raw = wire::read_frame(reader).unwrap();
        let reply: Value = serde_json::from_str(&raw).unwrap();
        assert_ne!(reply["method"], "loadingBar", "unexpected extra scan");
        if reply["id"] == 2 {
            assert!(reply["error"].is_null(), "{reply}");
            return;
        }
    }
}

fn measure(root: &Path, home: &Path, warm: bool, deferred: bool) -> BTreeMap<String, Value> {
    let rules = home.join("rules");
    let mut child = Command::new(env!("CARGO_BIN_EXE_cwtools-server"))
        .env("RUST_LOG", "error")
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("LOCALAPPDATA", home.join("localappdata"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let root_uri = file_uri(root);
    let started = Instant::now();
    send(
        &mut child,
        &request(
            1,
            "initialize",
            json!({
                "processId": std::process::id(), "rootUri": root_uri, "capabilities": {},
                "initializationOptions": {
                    "language": "hoi4", "localisationLanguages": ["English"],
                    "rulesCache": rules, "cacheDir": home.join("workspace"), "deferInitialScan": deferred,
                },
            }),
        ),
    );
    let init: Value = serde_json::from_str(&read_response(&mut reader).unwrap()).unwrap();
    assert!(init["result"].is_object(), "{init}");
    send(&mut child, &notification("initialized", json!({})));
    println!("\nwarm={warm} deferred={deferred}");
    if !warm {
        fs::rename(home.join("staged"), rules.join("Config")).unwrap();
    }
    let mut diagnostics = BTreeMap::new();
    let mut last = None;
    let mut scans = 0;
    let mut scan = |reader: &mut wire::Reader| {
        wait_for_scan_done(reader, Duration::from_secs(600), |frame| {
            let params = &frame["params"];
            if frame["method"] == "textDocument/publishDiagnostics" {
                let uri = params["uri"].as_str().unwrap();
                if uri.starts_with(&root_uri) {
                    last = Some(started.elapsed());
                    if params["diagnostics"].as_array().unwrap().is_empty() {
                        diagnostics.remove(uri);
                    } else {
                        diagnostics.insert(uri.to_owned(), params["diagnostics"].clone());
                    }
                }
            } else if let Some(message) = params["message"].as_str()
                && (message.starts_with("Scan phase finished:")
                    || message.starts_with("Indexing pass:")
                    || message.starts_with("Workspace validation complete:"))
            {
                println!("  {message}");
                scans += usize::from(message.starts_with("Workspace validation complete:"));
            }
        });
    };
    if !warm {
        if !deferred {
            scan(&mut reader);
        }
        send(
            &mut child,
            &request(
                2,
                "workspace/executeCommand",
                json!({"command": "reloadrulesconfig", "arguments": []}),
            ),
        );
    }
    scan(&mut reader);
    if !warm {
        finish_reload(&mut reader);
    }
    assert_eq!(scans, if warm || deferred { 1 } else { 2 });
    println!(
        "scans={scans} last diagnostics={:.3}s ({} files with diagnostics)",
        last.unwrap().as_secs_f64(),
        diagnostics.len()
    );
    send(
        &mut child,
        &json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
    );
    read_response(&mut reader).unwrap();
    send(&mut child, &notification("exit", json!({})));
    drop(child.stdin.take());
    child.wait().unwrap();
    diagnostics
}
