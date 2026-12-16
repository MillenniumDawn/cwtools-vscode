//! The LSP framing the real-server benches share: spawn-side `send`, frame
//! reads, and the wait for the workspace scan to finish. Included with
//! `#[path]` so each bench stays a plain `main`.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdout};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tower_lsp::lsp_types::Url;

pub type Reader = BufReader<ChildStdout>;

pub fn file_uri(path: &Path) -> String {
    Url::from_file_path(path)
        .expect("the checkout path must be absolute")
        .to_string()
}

pub fn request(id: i64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

pub fn send(child: &mut Child, message: &Value) {
    let body = message.to_string();
    let stdin = child.stdin.as_mut().expect("server stdin");
    write!(stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).expect("write frame");
    stdin.flush().expect("flush frame");
}

/// One framed message body; empty when the frame carries no body.
pub fn read_frame(reader: &mut Reader) -> std::io::Result<String> {
    let mut content_length: usize = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the server closed its stdout",
            ));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(val) = trimmed.strip_prefix("Content-Length: ") {
            content_length = val.parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body)?;
    String::from_utf8(body).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// The next frame that answers a request, skipping notifications.
pub fn read_response(reader: &mut Reader) -> std::io::Result<String> {
    loop {
        let raw = read_frame(reader)?;
        match serde_json::from_str::<Value>(&raw) {
            Ok(val) if val.get("id").is_none() => {}
            _ => return Ok(raw),
        }
    }
}

pub fn wait_for_scan_done(reader: &mut Reader, timeout: Duration, mut observe: impl FnMut(&Value)) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let raw = read_frame(reader).expect("server closed stdout before the scan finished");
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            observe(&v);
            if v["method"] == "loadingBar" && v["params"]["enable"] == Value::Bool(false) {
                return;
            }
        }
    }
    panic!("workspace scan did not finish within {timeout:?}");
}
