//! Fixtures shared by the unit tests in this crate's modules.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::DefaultGuard;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;

use crate::state::{Backend, DocumentState, HoldGate, HoldPoint};

/// Keeps a second dispatcher registered for the whole test process.
///
/// With one live dispatcher, tracing-core caches a new callsite's interest
/// from the calling thread's default alone. A callsite first hit on a thread
/// without a capture is then cached as `never`, and parallel tests that do
/// capture lose those spans until the next rebuild. With two or more live
/// dispatchers it asks all of them, so a live capture keeps the callsite on.
fn keep_callsite_interest_shared() {
    static KEEPER: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
    KEEPER.get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new()));
}

/// One span opening or closing, as the capture saw it, with its fields as text.
#[derive(Clone, Debug)]
pub(crate) struct CapturedSpan {
    pub(crate) opened: bool,
    pub(crate) name: &'static str,
    pub(crate) parent: Option<&'static str>,
    pub(crate) fields: BTreeMap<&'static str, String>,
}

impl CapturedSpan {
    pub(crate) fn field(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(String::as_str)
    }
}

/// The spans a `RUST_LOG=info` profile would print, logged as they open and
/// close, for one test thread.
///
/// Await the code under test on the test thread: the dispatcher is thread-local.
#[derive(Clone, Default)]
pub(crate) struct SpanLog(Arc<parking_lot::Mutex<Vec<CapturedSpan>>>);

impl SpanLog {
    /// Capture this thread's spans until the guard drops.
    pub(crate) fn capture() -> (Self, DefaultGuard) {
        keep_callsite_interest_shared();
        let log = Self::default();
        let subscriber =
            tracing_subscriber::registry().with(log.clone().with_filter(LevelFilter::INFO));
        let guard = tracing::subscriber::set_default(subscriber);
        tracing::callsite::rebuild_interest_cache();
        (log, guard)
    }

    /// Every span called `name` that has closed, in close order, with the
    /// fields it closed with.
    pub(crate) fn named(&self, name: &str) -> Vec<CapturedSpan> {
        self.0
            .lock()
            .iter()
            .filter(|span| span.name == name && !span.opened)
            .cloned()
            .collect()
    }

    /// Every open and close seen so far, in order.
    pub(crate) fn events(&self) -> Vec<CapturedSpan> {
        self.0.lock().clone()
    }

    pub(crate) fn clear(&self) {
        self.0.lock().clear();
    }

    fn count(&self, name: &str, opened: bool) -> usize {
        self.0
            .lock()
            .iter()
            .filter(|span| span.name == name && span.opened == opened)
            .count()
    }

    pub(crate) fn opened(&self, name: &str) -> usize {
        self.count(name, true)
    }

    pub(crate) fn closed(&self, name: &str) -> usize {
        self.count(name, false)
    }

    pub(crate) fn is_open(&self, name: &str) -> bool {
        self.opened(name) > self.closed(name)
    }

    /// Where in the log the `nth` span called `name` opened or closed.
    pub(crate) fn position(&self, name: &str, opened: bool, nth: usize) -> usize {
        self.0
            .lock()
            .iter()
            .enumerate()
            .filter(|(_, span)| span.name == name && span.opened == opened)
            .nth(nth)
            .map(|(position, _)| position)
            .unwrap_or_else(|| panic!("no #{nth} {name} span with opened={opened}"))
    }

    /// The `outcome` the `nth` span called `name` closed with.
    pub(crate) fn outcome(&self, name: &str, nth: usize) -> Option<String> {
        self.named(name)
            .get(nth)
            .and_then(|span| span.field("outcome").map(str::to_owned))
    }

    pub(crate) fn parent_of(&self, name: &str) -> Option<&'static str> {
        self.0
            .lock()
            .iter()
            .find(|span| span.name == name && span.opened)
            .and_then(|span| span.parent)
    }

    /// Yield until `ready` holds, failing after five seconds.
    pub(crate) async fn until(&self, what: &str, ready: impl Fn(&Self) -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !ready(self) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    fn push<S>(&self, span: &tracing_subscriber::registry::SpanRef<'_, S>, opened: bool)
    where
        S: for<'a> LookupSpan<'a>,
    {
        let fields = span
            .extensions()
            .get::<FieldMap>()
            .map(|fields| fields.0.clone())
            .unwrap_or_default();
        self.0.lock().push(CapturedSpan {
            opened,
            name: span.name(),
            parent: span.parent().map(|parent| parent.name()),
            fields,
        });
    }
}

impl<S> Layer<S> for SpanLog
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let span = ctx.span(id).expect("a new span is registered");
        let mut fields = FieldMap::default();
        attrs.record(&mut fields);
        span.extensions_mut().insert(fields);
        self.push(&span, true);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let span = ctx.span(id).expect("a recorded span is registered");
        if let Some(fields) = span.extensions_mut().get_mut::<FieldMap>() {
            values.record(fields);
        }
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        let span = ctx.span(&id).expect("a closing span is registered");
        self.push(&span, false);
    }
}

/// A span's fields as text, kept in its extensions until it closes.
#[derive(Default)]
struct FieldMap(BTreeMap<&'static str, String>);

impl Visit for FieldMap {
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

/// A `Backend` over `state` whose client has passed the `initialize` handshake,
/// so `publish_diagnostics` reaches the returned socket: tower-lsp suppresses
/// every server-to-client message before that. Only the inbound half is
/// stubbed, as in `lib.rs`; the `Backend` under test never sees the handshake.
pub(crate) async fn handshaken_backend_for(
    state: Arc<DocumentState>,
) -> (Backend, tower_lsp::ClientSocket) {
    use tower::Service;
    use tower_lsp::jsonrpc;
    use tower_lsp::lsp_types::{InitializeParams, InitializeResult};
    use tower_lsp::{LanguageServer, LspService};

    struct Handshake;
    #[tower_lsp::async_trait]
    impl LanguageServer for Handshake {
        async fn initialize(&self, _: InitializeParams) -> jsonrpc::Result<InitializeResult> {
            Ok(InitializeResult::default())
        }

        async fn shutdown(&self) -> jsonrpc::Result<()> {
            Ok(())
        }
    }

    let captured = Arc::new(parking_lot::Mutex::new(None));
    let slot = captured.clone();
    let (mut service, socket) = LspService::new(move |client| {
        *slot.lock() = Some(client);
        Handshake
    });
    std::future::poll_fn(|cx| service.poll_ready(cx))
        .await
        .expect("the service must accept the handshake");
    let handshake = service
        .call(
            jsonrpc::Request::build("initialize")
                .params(serde_json::json!({ "capabilities": {} }))
                .id(1_i64)
                .finish(),
        )
        .await
        .expect("initialize must route");
    assert!(
        handshake.is_some_and(|res| res.is_ok()),
        "tower-lsp suppresses server-to-client messages until the handshake succeeds"
    );
    let client = captured.lock().take().expect("client");
    (Backend { client, state }, socket)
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

pub(crate) fn ruleset_with_subtype(
    type_name: &str,
    subtype_name: &str,
    display_name: Option<&str>,
) -> cwtools_rules::rules_types::RuleSet {
    use cwtools_rules::rules_types::{RuleSet, SubTypeDefinition};

    let mut rs = RuleSet::new();
    rs.types.push(cwtools_rules::rules_types::TypeDefinition {
        name: type_name.to_string(),
        name_field: None,
        path_options: cwtools_rules::rules_types::PathOptions::default(),
        subtypes: vec![SubTypeDefinition {
            name: subtype_name.to_string(),
            display_name: display_name.map(str::to_string),
            abbreviation: None,
            rules: Vec::new(),
            type_key_field: None,
            starts_with: None,
            push_scope: None,
            localisation: Vec::new(),
            only_if_not: Vec::new(),
            modifiers: Vec::new(),
            type_key_filter: Vec::new(),
            required_instances: Vec::new(),
            severity: None,
        }],
        type_key_filter: None,
        skip_root_key: Vec::new(),
        starts_with: None,
        type_per_file: false,
        key_prefix: None,
        name_prefix: None,
        warning_only: false,
        unique: false,
        should_be_referenced: false,
        localisation: Vec::new(),
        graph_related_types: Vec::new(),
        modifiers: Vec::new(),
    });
    rs.reindex();
    rs
}
