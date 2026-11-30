//! Fixtures shared by the unit tests in this crate's modules.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::{DefaultGuard, Interest};
use tracing::{Dispatch, Event, Level, Metadata, Subscriber};

use crate::state::{Backend, DocumentState, HoldGate, HoldPoint};

/// A span the capture saw: its name and each field's latest value as text.
#[derive(Clone, Debug)]
pub(crate) struct CapturedSpan {
    name: &'static str,
    fields: BTreeMap<&'static str, String>,
}

impl CapturedSpan {
    pub(crate) fn field(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(String::as_str)
    }
}

/// The spans a `RUST_LOG=info` profile would print, kept for one test thread.
///
/// Await the code under test on the test thread: the dispatcher is thread-local.
#[derive(Clone, Default)]
pub(crate) struct SpanLog {
    spans: Arc<parking_lot::Mutex<Vec<CapturedSpan>>>,
}

impl SpanLog {
    /// Capture this thread's spans until the guard drops.
    pub(crate) fn capture() -> (Self, DefaultGuard) {
        let log = Self::default();
        let dispatch = Dispatch::new(log.clone());
        let guard = tracing::dispatcher::set_default(&dispatch);
        tracing::callsite::rebuild_interest_cache();
        (log, guard)
    }

    /// Every span called `name`, in the order it opened.
    pub(crate) fn named(&self, name: &str) -> Vec<CapturedSpan> {
        let spans = self.spans.lock();
        spans
            .iter()
            .filter(|span| span.name == name)
            .cloned()
            .collect()
    }

    /// Where the span `id` sits in `spans`: ids are one more than the index.
    fn slot(id: &Id) -> Option<usize> {
        usize::try_from(id.into_u64() - 1).ok()
    }
}

impl Subscriber for SpanLog {
    fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
        Interest::sometimes()
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_span() && *metadata.level() <= Level::INFO
    }

    fn new_span(&self, attributes: &Attributes<'_>) -> Id {
        let mut fields = BTreeMap::new();
        attributes.record(&mut FieldText(&mut fields));
        let mut spans = self.spans.lock();
        spans.push(CapturedSpan {
            name: attributes.metadata().name(),
            fields,
        });
        Id::from_u64(spans.len() as u64)
    }

    fn record(&self, id: &Id, values: &Record<'_>) {
        let mut spans = self.spans.lock();
        if let Some(span) = Self::slot(id).and_then(|slot| spans.get_mut(slot)) {
            values.record(&mut FieldText(&mut span.fields));
        }
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, _: &Event<'_>) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

struct FieldText<'a>(&'a mut BTreeMap<&'static str, String>);

impl Visit for FieldText<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        self.0.insert(field.name(), format!("{value:?}"));
    }
}

/// Fails unless the only async worker stays free to run other tasks while
/// the `request` is parked at `point`. Use it on a
/// `#[tokio::test(flavor = "multi_thread", worker_threads = 1)]` runtime.
///
/// A parked worker also stops the timer driver, so the timeouts below cannot
/// fire without a fence. A watchdog thread releases the gate after a longer
/// wait, so a missing fence fails the test instead of hanging it.
pub(crate) async fn assert_walk_releases_worker<F>(backend: &Backend, point: HoldPoint, request: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let gate = HoldGate::new(point);
    *backend.state.hold_gate.lock() = Some(gate.clone());
    let watchdog_fired = Arc::new(AtomicBool::new(false));
    let (cancel, cancelled) = std::sync::mpsc::channel::<()>();
    let watchdog = std::thread::spawn({
        let gate = gate.clone();
        let fired = watchdog_fired.clone();
        move || {
            if cancelled.recv_timeout(Duration::from_secs(15)).is_err() {
                fired.store(true, Ordering::Release);
                gate.release();
            }
        }
    });
    let walk = tokio::spawn(request);
    let arrived = tokio::time::timeout(Duration::from_secs(5), async {
        while !gate.has_arrived() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let ping = match arrived {
        Ok(()) => tokio::time::timeout(Duration::from_secs(5), tokio::spawn(async { 42 }))
            .await
            .ok(),
        Err(_) => None,
    };
    gate.release();
    let _ = cancel.send(());
    watchdog.join().unwrap();
    assert!(arrived.is_ok(), "walk did not reach its gate: {point:?}");
    walk.await.unwrap();
    assert!(
        !watchdog_fired.load(Ordering::Acquire),
        "watchdog released a blocked runtime during {point:?}"
    );
    assert_eq!(
        ping.transpose().unwrap(),
        Some(42),
        "worker blocked by {point:?}"
    );
}

/// A `Backend` over fresh state and a live `Client`, for tests that call its
/// methods directly. The socket is dropped, so nothing it sends is read.
pub(crate) fn test_backend() -> Backend {
    test_backend_with_socket().0
}

/// A [`test_backend`] whose workspace root is a fresh directory, so a file
/// written there is readable through the access boundary and a read of it
/// shows in `access::recorded_reads_under`.
pub(crate) fn workspace_backend() -> (Backend, tempfile::TempDir) {
    let workspace = tempfile::tempdir().expect("tempdir");
    let backend = test_backend();
    {
        let mut config = backend.state.config.write();
        config.workspace_roots = vec![workspace.path().to_path_buf()];
        config.refresh_roots();
    }
    (backend, workspace)
}

/// Open `uri` with `text`, as the editor holds it.
pub(crate) fn open_document(backend: &Backend, uri: &str, text: &str) {
    backend
        .state
        .documents
        .lock()
        .open(
            uri.to_string(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from(text),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .expect("the store accepts one small doc");
}

/// [`test_backend`] with the socket kept, for tests that read what the server
/// sends to the client.
pub(crate) fn test_backend_with_socket() -> (Backend, tower_lsp::ClientSocket) {
    let state = Arc::new(DocumentState::new());
    let captured = Arc::new(parking_lot::Mutex::new(None));
    let slot = captured.clone();
    let server_state = state.clone();
    let (_service, socket) = tower_lsp::LspService::new(move |client| {
        *slot.lock() = Some(client.clone());
        Backend {
            client,
            state: server_state.clone(),
        }
    });
    let client = captured.lock().take().unwrap();
    (Backend { client, state }, socket)
}
