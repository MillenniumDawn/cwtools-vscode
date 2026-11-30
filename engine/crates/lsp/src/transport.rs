use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncBufRead, AsyncRead, BufReader, ReadBuf};
use tower::Service;
use tower_lsp::jsonrpc::{Error, ErrorCode, Request, Response};
use tracing::Instrument as _;

use crate::state::{
    NotificationCompletion, NotificationJobReservation, NotificationQueue, NotificationReservation,
};

/// The transport captures message order before tower-lsp's unordered task
/// buffer polls a handler. Request handlers consume their snapshot inside the
/// tower-lsp cancellation future; notification handlers claim their reserved
/// queue slot when they enqueue their body.
pub(crate) enum MessageContext {
    Request(std::sync::Arc<NotificationCompletion>),
    Notification(NotificationReservation),
}

tokio::task_local! {
    pub(crate) static MESSAGE_CONTEXT: MessageContext;
}

pub(crate) async fn wait_for_notifications(queue: &NotificationQueue) {
    let barrier = MESSAGE_CONTEXT
        .try_with(|context| match context {
            MessageContext::Request(barrier) => Some(barrier.clone()),
            MessageContext::Notification(_) => None,
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| queue.barrier());
    // The span is the timer: a request held here shows the wait as this span's
    // time, apart from its handler's own spans.
    let span = tracing::info_span!("notification_wait", outcome = tracing::field::Empty);
    let mut outcome = Outcome::new(&span);
    barrier.wait().instrument(span).await;
    outcome.set("released");
}

pub(crate) fn claim_notification(queue: &NotificationQueue) -> NotificationJobReservation {
    MESSAGE_CONTEXT
        .try_with(|context| match context {
            MessageContext::Notification(reservation) => reservation.claim(),
            MessageContext::Request(_) => None,
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| {
            queue
                .reserve()
                .claim()
                .expect("a new notification reservation must be claimable")
        })
}

pub(crate) const MAX_LSP_HEADER_BYTES: usize = 8 * 1024;
pub(crate) const MAX_LSP_FRAME_BYTES: usize = 64 * 1024 * 1024;

pub(crate) struct BoundedLspReader<R> {
    inner: BufReader<R>,
    header: Vec<u8>,
    state: ReadState,
}

#[derive(Clone, Copy)]
enum ReadState {
    Header,
    EmitHeader { offset: usize, body_len: usize },
    Body { remaining: usize },
    Closed,
}

impl<R: AsyncRead> BoundedLspReader<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self::with_capacity(inner, MAX_LSP_HEADER_BYTES)
    }

    fn with_capacity(inner: R, capacity: usize) -> Self {
        Self {
            inner: BufReader::with_capacity(capacity, inner),
            header: Vec::with_capacity(MAX_LSP_HEADER_BYTES),
            state: ReadState::Header,
        }
    }

    fn fail(&mut self, kind: io::ErrorKind, message: &'static str) -> Poll<io::Result<()>> {
        self.state = ReadState::Closed;
        Poll::Ready(Err(io::Error::new(kind, message)))
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for BoundedLspReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if output.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let this = self.as_mut().get_mut();

        loop {
            match this.state {
                ReadState::Header => {
                    let consumed = {
                        let inner = &mut this.inner;
                        let header = &mut this.header;
                        let available = ready!(Pin::new(inner).poll_fill_buf(cx))?;
                        if available.is_empty() {
                            if header.is_empty() {
                                this.state = ReadState::Closed;
                                return Poll::Ready(Ok(()));
                            }
                            return this.fail(
                                io::ErrorKind::UnexpectedEof,
                                "LSP input ended inside a frame header",
                            );
                        }

                        let mut consumed = 0;
                        while consumed < available.len() && header.len() < MAX_LSP_HEADER_BYTES {
                            header.push(available[consumed]);
                            consumed += 1;
                            if header.ends_with(b"\r\n\r\n") {
                                break;
                            }
                        }
                        consumed
                    };
                    Pin::new(&mut this.inner).consume(consumed);

                    if this.header.ends_with(b"\r\n\r\n") {
                        let body_len = match content_length(&this.header) {
                            Ok(len) if len <= MAX_LSP_FRAME_BYTES => len,
                            Ok(_) => {
                                return this.fail(
                                    io::ErrorKind::InvalidData,
                                    "LSP frame exceeds the inbound byte limit",
                                );
                            }
                            Err(error) => {
                                this.state = ReadState::Closed;
                                return Poll::Ready(Err(error));
                            }
                        };
                        this.state = ReadState::EmitHeader {
                            offset: 0,
                            body_len,
                        };
                    } else if this.header.len() == MAX_LSP_HEADER_BYTES {
                        return this.fail(
                            io::ErrorKind::InvalidData,
                            "LSP frame header exceeds the inbound byte limit",
                        );
                    }
                }
                ReadState::EmitHeader { offset, body_len } => {
                    let count = output.remaining().min(this.header.len() - offset);
                    output.put_slice(&this.header[offset..offset + count]);
                    let next = offset + count;
                    if next == this.header.len() {
                        this.header.clear();
                        this.state = ReadState::Body {
                            remaining: body_len,
                        };
                    } else {
                        this.state = ReadState::EmitHeader {
                            offset: next,
                            body_len,
                        };
                    }
                    return Poll::Ready(Ok(()));
                }
                ReadState::Body { remaining: 0 } => {
                    this.state = ReadState::Header;
                }
                ReadState::Body { remaining } => {
                    let (count, exhausted) = {
                        let available = ready!(Pin::new(&mut this.inner).poll_fill_buf(cx))?;
                        if available.is_empty() {
                            return this.fail(
                                io::ErrorKind::UnexpectedEof,
                                "LSP input ended inside a frame body",
                            );
                        }
                        let count = output.remaining().min(remaining).min(available.len());
                        output.put_slice(&available[..count]);
                        (count, count == remaining)
                    };
                    Pin::new(&mut this.inner).consume(count);
                    this.state = if exhausted {
                        ReadState::Header
                    } else {
                        ReadState::Body {
                            remaining: remaining - count,
                        }
                    };
                    return Poll::Ready(Ok(()));
                }
                ReadState::Closed => return Poll::Ready(Ok(())),
            }
        }
    }
}

fn content_length(header: &[u8]) -> io::Result<usize> {
    let header = std::str::from_utf8(header)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "LSP frame header is not UTF-8"))?;
    let mut length = None;
    for line in header
        .strip_suffix("\r\n\r\n")
        .unwrap_or(header)
        .split("\r\n")
    {
        let Some((name, value)) = line.split_once(':') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "LSP frame header is malformed",
            ));
        };
        if name.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "LSP frame has duplicate Content-Length headers",
                ));
            }
            length = Some(value.trim().parse::<usize>().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "LSP frame Content-Length is invalid",
                )
            })?);
        }
    }
    length.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "LSP frame is missing Content-Length",
        )
    })
}

/// How many requests `Server::serve` will keep in flight at once. tower-lsp's
/// own default is 4, which was enough while every handler ran to completion on
/// the pump. Now that [`SpawnRequests`] puts each one on its own task a slot is
/// usually held only for a `JoinHandle` await — except a long `executeCommand`
/// (`reindexWorkspace` and friends), which holds one for its whole run. Sized
/// well above the number of those a client can have outstanding so a slow
/// command can never wall off the queue.
pub(crate) const CONCURRENCY_LEVEL: usize = 64;

/// Runs request handlers on a task of their own so they stop owning the message
/// pump (#470).
///
/// `Server::serve` ends in `join!(print_output, read_input,
/// process_server_tasks)` — one task for all three — and tower-lsp never
/// `tokio::spawn`s a handler future, deliberately, to stay executor agnostic. A
/// handler that blocks its thread therefore stalls the whole protocol channel:
/// stdin is not read, stdout is not written, and no notification is dispatched.
/// `block_in_place` does not help, because it moves *other* tasks off the worker
/// and never unblocks its own caller — so the fenced sections on the hover,
/// close and scan paths used to freeze the channel for their whole duration, and
/// a `window/workDoneProgress/cancel` aimed at a running scan could not even be
/// read until that scan had finished.
///
/// Notifications pass through untouched. They have to stay in the order the
/// client sent them, and the two that matter most here — `$/cancelRequest` and
/// `window/workDoneProgress/cancel` — are a map lookup and an atomic store, so
/// answering them inline is exactly what makes a cancel land promptly. The
/// document notifications that do carry real work go through the serial queue in
/// `Backend::enqueue_notification` instead.
pub(crate) struct SpawnRequests<S> {
    inner: S,
    notifications: NotificationQueue,
}

impl<S> SpawnRequests<S> {
    #[cfg(test)]
    pub(crate) fn new(inner: S) -> Self {
        Self::with_notifications(inner, NotificationQueue::new())
    }

    pub(crate) fn with_notifications(inner: S, notifications: NotificationQueue) -> Self {
        Self {
            inner,
            notifications,
        }
    }
}

/// Aborts the spawned handler if the future awaiting it is dropped.
///
/// tower-lsp answers `$/cancelRequest` by dropping the handler future
/// (`Pending::execute` wraps it in `future::abortable`), and a bare `JoinHandle`
/// detaches rather than cancels, so without this a cancelled request would keep
/// running to completion. Aborting a task that already finished is a no-op, so
/// the guard can simply drop on the success path too.
///
/// An abort only lands at a yield point: a `block_in_place` section still runs
/// to its next poll. Stopping a long scan early remains the job of
/// `CommandProgress`'s `CancelFlag`, which this change is what finally lets the
/// server observe.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Stamps `outcome` on a profiling span when dropped. It starts as `cancelled`,
/// so a future dropped before it finishes is recorded as such; the owner calls
/// `set` once the work completes.
struct Outcome {
    span: tracing::Span,
    value: &'static str,
}

impl Outcome {
    fn new(span: &tracing::Span) -> Self {
        Self {
            span: span.clone(),
            value: "cancelled",
        }
    }

    // A method, not a field write: an `async move` block would otherwise
    // capture only the copied field and leave the guard behind in `call`.
    fn set(&mut self, value: &'static str) {
        self.value = value;
    }
}

impl Drop for Outcome {
    fn drop(&mut self) {
        self.span.record("outcome", self.value);
    }
}

/// How a request ended. tower-lsp answers `$/cancelRequest` inside the handler
/// task with a `RequestCancelled` error, so the answer is the only place that
/// shows it.
fn response_outcome(response: Option<&Response>) -> &'static str {
    match response.and_then(Response::error) {
        Some(error) if error.code == ErrorCode::RequestCancelled => "cancelled",
        Some(_) => "error",
        None => "ok",
    }
}

fn notification_is_ordered(method: &str) -> bool {
    // These notifications are deliberately not put behind document work. In
    // particular, tower-lsp's $/cancelRequest must reach Pending immediately,
    // and exit must be able to finish shutdown even if a queued job is stuck.
    !matches!(
        method,
        "$/cancelRequest" | "window/workDoneProgress/cancel" | "exit"
    )
}

impl<S> Service<Request> for SpawnRequests<S>
where
    S: Service<Request, Response = Option<Response>>,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Option<Response>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Option<Response>, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let id = request.id().cloned();
        let method = request.method().to_string();
        let context = match id.as_ref() {
            Some(_) => Some(MessageContext::Request(self.notifications.barrier())),
            None if notification_is_ordered(&method) => {
                Some(MessageContext::Notification(self.notifications.reserve()))
            }
            None => None,
        };
        let handler = self.inner.call(request);

        if let Some(context) = context {
            let handler = MESSAGE_CONTEXT.scope(context, handler);
            if let Some(id) = id {
                // Opened here, not on the first poll, so its total runs from
                // dispatch and includes any wait at the barrier. The method
                // name is the only thing it records, never the params.
                let span = tracing::info_span!(
                    parent: None,
                    "lsp_request",
                    %method,
                    outcome = tracing::field::Empty
                );
                let mut outcome = Outcome::new(&span);
                return Box::pin(async move {
                    // `tokio::spawn` does not carry the current span over.
                    let handle = tokio::spawn(handler.instrument(span));
                    let _abort = AbortOnDrop(handle.abort_handle());
                    match handle.await {
                        Ok(response) => {
                            outcome.set(match &response {
                                Ok(response) => response_outcome(response.as_ref()),
                                Err(_) => "error",
                            });
                            response
                        }
                        // Only reachable through `_abort`, which fires when nobody is
                        // left to read this value; answering with nothing is right
                        // either way.
                        Err(error) if error.is_cancelled() => Ok(None),
                        Err(error) => {
                            outcome.set("panicked");
                            // On the pump a panicking handler unwound into `serve()` and
                            // took the process with it. Off it, it is one failed request.
                            tracing::error!(%error, %method, "request handler panicked");
                            Ok(Some(Response::from_error(id, Error::internal_error())))
                        }
                    }
                });
            }
            let span = tracing::info_span!(parent: None, "lsp_notification", %method);
            return Box::pin(handler.instrument(span));
        }

        Box::pin(handler)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use crate::state::NotificationJob;

    use super::*;

    fn frame(body: &str) -> Vec<u8> {
        format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
    }

    #[tokio::test]
    async fn passes_multiple_frames_without_crossing_boundaries() {
        let mut input = frame("first");
        input.extend(frame("second"));
        let mut reader = BoundedLspReader::with_capacity(input.as_slice(), 2);
        let mut output = Vec::new();

        reader.read_to_end(&mut output).await.unwrap();

        assert_eq!(output, input);
    }

    #[tokio::test]
    async fn returns_one_complete_frame_without_waiting_for_the_next() {
        let input = frame("body");
        let (mut writer, reader) = tokio::io::duplex(1024);
        writer.write_all(&input).await.unwrap();
        let mut reader = BoundedLspReader::new(reader);
        let mut output = vec![0; input.len()];

        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            reader.read_exact(&mut output),
        )
        .await
        .expect("reader waited for another frame")
        .unwrap();

        assert_eq!(output, input);
    }

    #[tokio::test]
    async fn rejects_an_oversized_frame_before_reading_its_body() {
        let input = format!("Content-Length: {}\r\n\r\n", MAX_LSP_FRAME_BYTES + 1);
        let mut reader = BoundedLspReader::new(input.as_bytes());
        let mut output = Vec::new();

        let error = reader.read_to_end(&mut output).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(output.is_empty());
    }

    #[tokio::test]
    async fn rejects_a_header_over_the_limit() {
        let input = vec![b'x'; MAX_LSP_HEADER_BYTES + 1];
        let mut reader = BoundedLspReader::new(input.as_slice());
        let mut output = Vec::new();

        let error = reader.read_to_end(&mut output).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(output.is_empty());
    }

    #[tokio::test]
    async fn accepts_a_header_at_the_limit() {
        let prefix = b"Content-Length: 0\r\nX-Pad: ";
        let suffix = b"\r\n\r\n";
        let padding = MAX_LSP_HEADER_BYTES - prefix.len() - suffix.len();
        let mut input = prefix.to_vec();
        input.extend(vec![b'x'; padding]);
        input.extend(suffix);
        let mut reader = BoundedLspReader::new(input.as_slice());
        let mut output = Vec::new();

        reader.read_to_end(&mut output).await.unwrap();

        assert_eq!(output, input);
    }

    #[tokio::test]
    async fn accepts_a_declared_body_at_the_limit() {
        let input = format!("Content-Length: {MAX_LSP_FRAME_BYTES}\r\n\r\n");
        let mut reader = BoundedLspReader::new(input.as_bytes());
        let mut output = Vec::new();

        let error = reader.read_to_end(&mut output).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(output, input.as_bytes());
    }

    #[tokio::test]
    async fn passes_a_zero_length_frame_before_the_next_frame() {
        let mut input = frame("");
        input.extend(frame("next"));
        let mut reader = BoundedLspReader::with_capacity(input.as_slice(), 2);
        let mut output = Vec::new();

        reader.read_to_end(&mut output).await.unwrap();

        assert_eq!(output, input);
    }

    #[tokio::test]
    async fn rejects_input_ending_inside_a_header() {
        let input = b"Content-Length: 4\r\n";
        let mut reader = BoundedLspReader::new(input.as_slice());
        let mut output = Vec::new();

        let error = reader.read_to_end(&mut output).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert!(output.is_empty());
    }

    #[tokio::test]
    async fn rejects_input_ending_inside_a_body() {
        let input = b"Content-Length: 4\r\n\r\nab";
        let mut reader = BoundedLspReader::new(input.as_slice());
        let mut output = Vec::new();

        let error = reader.read_to_end(&mut output).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(output, input);
    }

    #[test]
    fn rejects_missing_duplicate_and_invalid_content_lengths() {
        for header in [
            b"Content-Type: application/json\r\n\r\n".as_slice(),
            b"Content-Length: 1\r\nContent-Length: 2\r\n\r\n".as_slice(),
            b"Content-Length: nope\r\n\r\n".as_slice(),
            b"Content-Length 1\r\n\r\n".as_slice(),
            b"Content-Length: \xff\r\n\r\n".as_slice(),
        ] {
            assert_eq!(
                content_length(header).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn parses_content_length_case_insensitively() {
        assert_eq!(content_length(b"content-length: 12\r\n\r\n").unwrap(), 12);
    }

    /// A handler that owns its thread the way a scan pass does. `Blocking`
    /// answers a request by parking the thread until the test sends on the
    /// `release` channel, and answers a notification immediately; the
    /// difference is what the two tests below measure.
    #[derive(Clone)]
    struct Blocking {
        release: std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
    }

    impl Service<Request> for Blocking {
        type Response = Option<Response>;
        type Error = std::convert::Infallible;
        type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

        fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, request: Request) -> Self::Future {
            let release = self.release.clone();
            let id = request.id().cloned();
            Box::pin(async move {
                let Some(id) = id else {
                    return Ok(None);
                };
                release.lock().expect("release mutex").recv().ok();
                Ok(Some(Response::from_ok(id, serde_json::Value::Null)))
            })
        }
    }

    fn request(id: i64) -> Request {
        Request::build("textDocument/hover").id(id).finish()
    }

    fn notification() -> Request {
        Request::build("window/workDoneProgress/cancel").finish()
    }

    async fn run_notification_worker(mut receiver: tokio::sync::mpsc::Receiver<NotificationJob>) {
        while let Some(job) = receiver.recv().await {
            job.await;
        }
    }

    /// A small service that uses the same queue/context hooks as `Backend`.
    /// Keeping the notification body behind a pair of barriers makes the
    /// message-order tests deterministic instead of relying on scheduler luck.
    struct Ordered {
        queue: NotificationQueue,
        first_started: std::sync::Arc<tokio::sync::Notify>,
        first_release: std::sync::Arc<tokio::sync::Notify>,
        later_started: std::sync::Arc<tokio::sync::Notify>,
        later_release: std::sync::Arc<tokio::sync::Notify>,
        request_started: std::sync::Arc<tokio::sync::Notify>,
    }

    impl Service<Request> for Ordered {
        type Response = Option<Response>;
        type Error = std::convert::Infallible;
        type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

        fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, request: Request) -> Self::Future {
            let method = request.method().to_string();
            if request.id().is_some() {
                let queue = self.queue.clone();
                let started = self.request_started.clone();
                return Box::pin(async move {
                    wait_for_notifications(&queue).await;
                    started.notify_one();
                    Ok(Some(Response::from_ok(
                        request.id().cloned().expect("request id"),
                        serde_json::Value::Null,
                    )))
                });
            }

            let queue = self.queue.clone();
            let started = if method == "ordered/first" {
                self.first_started.clone()
            } else {
                self.later_started.clone()
            };
            let release = if method == "ordered/first" {
                self.first_release.clone()
            } else {
                self.later_release.clone()
            };
            Box::pin(async move {
                let reservation = claim_notification(&queue);
                reservation
                    .send(Box::pin(async move {
                        started.notify_one();
                        release.notified().await;
                    }))
                    .await;
                Ok(None)
            })
        }
    }

    fn ordered_service(queue: NotificationQueue) -> Ordered {
        let notify = || std::sync::Arc::new(tokio::sync::Notify::new());
        Ordered {
            queue,
            first_started: notify(),
            first_release: notify(),
            later_started: notify(),
            later_release: notify(),
            request_started: notify(),
        }
    }

    /// A request snapshots the notification prefix at transport dispatch time:
    /// it waits for the first blocked notification, but not for a later blocked
    /// notification. This is the regression for stale request state (#775).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn requests_wait_for_preceding_notifications_only() {
        let queue = NotificationQueue::new();
        let receiver = queue.take_receiver().expect("one worker");
        let worker = tokio::spawn(run_notification_worker(receiver));
        let ordered = ordered_service(queue.clone());
        let first_started = ordered.first_started.clone();
        let first_release = ordered.first_release.clone();
        let later_started = ordered.later_started.clone();
        let later_release = ordered.later_release.clone();
        let request_started = ordered.request_started.clone();
        let mut service = SpawnRequests::with_notifications(ordered, queue);

        let first = service.call(Request::build("ordered/first").finish());
        let request = service.call(request(10));
        let later = service.call(Request::build("ordered/later").finish());
        // Poll the later notification before its predecessor. This used to
        // deadlock when the later job occupied the only worker while awaiting
        // the predecessor's completion.
        let later_task = tokio::spawn(later);
        tokio::task::yield_now().await;
        let request_task = tokio::spawn(request);
        let first_task = tokio::spawn(first);
        first_started.notified().await;

        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                request_started.notified()
            )
            .await
            .is_err(),
            "request must remain behind the blocked preceding notification"
        );

        // Completing the first notification must release the request even
        // while the later notification is still blocked.
        first_release.notify_one();
        tokio::time::timeout(
            std::time::Duration::from_millis(500),
            request_started.notified(),
        )
        .await
        .expect("request waited for a later notification");
        request_task
            .await
            .expect("request task panicked")
            .expect("request failed");

        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(500),
                later_started.notified()
            )
            .await
            .is_ok(),
            "later notification did not reach the worker"
        );
        later_release.notify_one();
        first_task
            .await
            .expect("first notification panicked")
            .expect("first notification transport error");
        later_task
            .await
            .expect("later notification panicked")
            .expect("later notification transport error");
        worker.abort();
    }

    #[tokio::test]
    async fn dropped_reservations_preserve_completion_transitivity() {
        let queue = NotificationQueue::new();
        let first = queue.reserve();
        let second = queue.reserve();
        let third = queue.reserve();
        let barrier = queue.barrier();
        drop(third);
        drop(second);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), barrier.clone().wait())
                .await
                .is_err(),
            "a dropped suffix must not skip an unfinished predecessor"
        );
        drop(first);
        tokio::time::timeout(std::time::Duration::from_millis(500), barrier.wait())
            .await
            .expect("dropped reservation chain did not complete");
    }

    #[tokio::test]
    async fn dropping_an_unpolled_sender_releases_waiters() {
        let queue = NotificationQueue::new();
        let reservation = queue.reserve().claim().expect("claim");
        let barrier = queue.barrier();
        drop(reservation);
        tokio::time::timeout(std::time::Duration::from_millis(500), barrier.wait())
            .await
            .expect("dropping an unpolled sender stranded a waiter");
    }

    #[tokio::test]
    async fn dropping_an_unpolled_queued_job_releases_waiters() {
        let queue = NotificationQueue::new();
        let receiver = queue.take_receiver().expect("one worker");
        let first = queue.reserve();
        let second = queue.reserve();
        let barrier = queue.barrier();
        first
            .claim()
            .expect("first claim")
            .send(Box::pin(std::future::pending()))
            .await;
        drop(second);
        drop(receiver);
        tokio::time::timeout(std::time::Duration::from_millis(500), barrier.wait())
            .await
            .expect("dropping an unpolled queue future stranded a waiter");
    }

    #[tokio::test]
    async fn panicking_notification_releases_the_next_job() {
        let queue = NotificationQueue::new();
        let receiver = queue.take_receiver().expect("one worker");
        let worker = tokio::spawn(async move {
            let mut receiver = receiver;
            while let Some(job) = receiver.recv().await {
                let _ = tokio::spawn(job).await;
            }
        });
        let first = queue.reserve();
        first
            .claim()
            .expect("first claim")
            .send(Box::pin(async { panic!("test notification panic") }))
            .await;
        let second_started = std::sync::Arc::new(tokio::sync::Notify::new());
        let second = queue.reserve();
        let marker = second_started.clone();
        second
            .claim()
            .expect("second claim")
            .send(Box::pin(async move { marker.notify_one() }))
            .await;
        tokio::time::timeout(
            std::time::Duration::from_millis(500),
            second_started.notified(),
        )
        .await
        .expect("next notification was stranded by a panic");
        worker.abort();
    }

    #[derive(Clone)]
    struct CancellableProbe {
        queue: NotificationQueue,
        notification_started: std::sync::Arc<tokio::sync::Notify>,
        notification_release: std::sync::Arc<tokio::sync::Notify>,
        request_started: std::sync::Arc<tokio::sync::Notify>,
    }

    impl CancellableProbe {
        async fn notification(&self) {
            let queue = self.queue.clone();
            let started = self.notification_started.clone();
            let release = self.notification_release.clone();
            let reservation = claim_notification(&queue);
            reservation
                .send(Box::pin(async move {
                    started.notify_one();
                    release.notified().await;
                }))
                .await;
        }

        async fn request(&self, _: serde_json::Value) -> tower_lsp::jsonrpc::Result<i32> {
            wait_for_notifications(&self.queue).await;
            self.request_started.notify_one();
            Ok(1)
        }
    }

    #[tower_lsp::async_trait]
    impl tower_lsp::LanguageServer for CancellableProbe {
        async fn initialize(
            &self,
            _: tower_lsp::lsp_types::InitializeParams,
        ) -> tower_lsp::jsonrpc::Result<tower_lsp::lsp_types::InitializeResult> {
            Ok(tower_lsp::lsp_types::InitializeResult::default())
        }

        async fn shutdown(&self) -> tower_lsp::jsonrpc::Result<()> {
            Ok(())
        }
    }

    /// Cancellation must bypass a blocked state notification. The request's
    /// wait lives inside tower-lsp's Pending future, so aborting it produces a
    /// prompt response instead of waiting for the notification queue.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_passes_a_blocked_notification() {
        let queue = NotificationQueue::new();
        let receiver = queue.take_receiver().expect("one worker");
        let worker = tokio::spawn(run_notification_worker(receiver));
        let probe = CancellableProbe {
            queue: queue.clone(),
            notification_started: std::sync::Arc::new(tokio::sync::Notify::new()),
            notification_release: std::sync::Arc::new(tokio::sync::Notify::new()),
            request_started: std::sync::Arc::new(tokio::sync::Notify::new()),
        };
        let notification_started = probe.notification_started.clone();
        let notification_release = probe.notification_release.clone();
        let request_started = probe.request_started.clone();
        let (service, _) = tower_lsp::LspService::build({
            let probe = probe.clone();
            move |_| probe
        })
        .custom_method("ordered/notification", CancellableProbe::notification)
        .custom_method("ordered/request", CancellableProbe::request)
        .finish();
        let mut service = SpawnRequests::with_notifications(service, queue);

        let initialize = service.call(
            Request::build("initialize")
                .id(0)
                .params(serde_json::json!({"capabilities": {}}))
                .finish(),
        );
        initialize
            .await
            .expect("initialize transport error")
            .expect("initialize response");

        let notification = service.call(Request::build("ordered/notification").finish());
        let request = service.call(
            Request::build("ordered/request")
                .id(1)
                .params(serde_json::Value::Null)
                .finish(),
        );
        let notification_task = tokio::spawn(notification);
        notification_started.notified().await;
        let request_task = tokio::spawn(request);
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                request_started.notified()
            )
            .await
            .is_err(),
            "request ran before its blocked preceding notification"
        );

        let cancel = service.call(
            Request::build("$/cancelRequest")
                .params(serde_json::json!({"id": 1}))
                .finish(),
        );
        let cancel_response = tokio::time::timeout(std::time::Duration::from_millis(500), cancel)
            .await
            .expect("cancel was held behind the blocked notification")
            .expect("cancel transport error");
        assert!(cancel_response.is_none(), "cancel is a notification");
        let response = tokio::time::timeout(std::time::Duration::from_millis(500), request_task)
            .await
            .expect("cancelled request did not finish promptly")
            .expect("request task panicked")
            .expect("request transport error")
            .expect("cancelled request had no response");
        assert!(
            response.is_error(),
            "expected a cancellation response: {response:?}"
        );

        notification_release.notify_one();
        notification_task
            .await
            .expect("notification task panicked")
            .expect("notification transport error");
        worker.abort();
    }

    /// The whole point of #470: a request that owns its thread must not stop the
    /// notification behind it from being dispatched. The two futures are polled
    /// together on one task, which is what `Server::serve`'s
    /// `buffer_unordered` does — poll them on tasks of their own and the bug
    /// cannot reproduce at all.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_blocking_request_does_not_hold_up_the_notification_behind_it() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
        let mut service = SpawnRequests::new(Blocking {
            release: release.clone(),
        });

        let blocked = service.call(request(1));
        let passed_through = service.call(notification());
        let dispatched = std::sync::Arc::new(AtomicBool::new(false));
        let marker = dispatched.clone();
        let pump = std::pin::pin!(async move {
            tokio::join!(blocked, async move {
                let response = passed_through.await;
                marker.store(true, Ordering::Relaxed);
                response
            })
        });

        // The request is still parked, so the pair cannot have finished.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(500), pump)
                .await
                .is_err()
        );
        assert!(
            dispatched.load(Ordering::Relaxed),
            "a notification behind a blocking request must still be dispatched"
        );

        // Release the blocked request only after the notification has passed.
        release_tx.send(()).expect("blocked handler still waiting");
    }

    /// Dropping the returned future is how tower-lsp delivers `$/cancelRequest`,
    /// so it has to reach the spawned task rather than detaching it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_future_aborts_the_spawned_handler() {
        let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();

        struct Marked {
            started: std::sync::Arc<std::sync::atomic::AtomicBool>,
            finished: std::sync::Arc<std::sync::atomic::AtomicBool>,
            dropped: Option<tokio::sync::oneshot::Sender<()>>,
        }

        impl Service<Request> for Marked {
            type Response = Option<Response>;
            type Error = std::convert::Infallible;
            type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

            fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
                Poll::Ready(Ok(()))
            }

            fn call(&mut self, _: Request) -> Self::Future {
                let started = self.started.clone();
                let finished = self.finished.clone();
                let dropped = self.dropped.take().expect("one request");
                Box::pin(async move {
                    struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);
                    impl Drop for DropSignal {
                        fn drop(&mut self) {
                            if let Some(tx) = self.0.take() {
                                let _ = tx.send(());
                            }
                        }
                    }
                    let _drop_signal = DropSignal(Some(dropped));
                    started.store(true, std::sync::atomic::Ordering::Relaxed);
                    std::future::pending::<()>().await;
                    finished.store(true, std::sync::atomic::Ordering::Relaxed);
                    Ok(None)
                })
            }
        }

        let mut service = SpawnRequests::new(Marked {
            started: started.clone(),
            finished: finished.clone(),
            dropped: Some(dropped_tx),
        });
        // One poll to get the task spawned, then drop the waiting future as
        // tower-lsp does on request cancellation.
        let timed_out = {
            let in_flight = service.call(request(2));
            let in_flight = std::pin::pin!(in_flight);
            tokio::time::timeout(std::time::Duration::from_millis(500), in_flight)
                .await
                .is_err()
        };
        assert!(timed_out);

        assert!(
            started.load(std::sync::atomic::Ordering::Relaxed),
            "the handler must have been spawned at all"
        );
        tokio::time::timeout(std::time::Duration::from_millis(500), dropped_rx)
            .await
            .expect("aborted handler drop was not observed")
            .expect("drop signal sender was lost");
        assert!(
            !finished.load(std::sync::atomic::Ordering::Relaxed),
            "a dropped request future must abort its handler, not detach it"
        );
    }

    /// On the pump a panicking handler unwound into `serve()`. Off it, the
    /// request has to come back as an error instead of taking the server down.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_panicking_handler_answers_with_an_internal_error() {
        struct Panicking;

        impl Service<Request> for Panicking {
            type Response = Option<Response>;
            type Error = std::convert::Infallible;
            type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

            fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
                Poll::Ready(Ok(()))
            }

            fn call(&mut self, _: Request) -> Self::Future {
                Box::pin(async { panic!("handler exploded") })
            }
        }

        let mut service = SpawnRequests::new(Panicking);

        let response = service
            .call(request(3))
            .await
            .expect("infallible")
            .expect("a request must be answered");

        assert!(
            response.is_error(),
            "a panicking handler must answer with an error: {response:?}"
        );
    }

    // The profiling tests below assert on which spans are open at a point the
    // test controls, never on how long they were open: a held notification or
    // handler is a coordination point, not a stopwatch.

    const SECRET_URI: &str = "file:///private/SENTINEL.txt";

    struct Seen {
        opened: bool,
        name: &'static str,
        parent: Option<&'static str>,
        fields: std::collections::BTreeMap<&'static str, String>,
    }

    #[derive(Default)]
    struct Fields(std::collections::BTreeMap<&'static str, String>);

    impl tracing::field::Visit for Fields {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.insert(field.name(), value.to_string());
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name(), format!("{value:?}"));
        }
    }

    /// Logs each span as it opens and closes, with the fields it ended with.
    #[derive(Clone, Default)]
    struct Capture(std::sync::Arc<parking_lot::Mutex<Vec<Seen>>>);

    impl<S> tracing_subscriber::Layer<S> for Capture
    where
        S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            id: &tracing::span::Id,
            ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let span = ctx.span(id).expect("a new span is registered");
            let mut fields = Fields::default();
            attrs.record(&mut fields);
            self.0.lock().push(Seen {
                opened: true,
                name: span.name(),
                parent: span.parent().map(|parent| parent.name()),
                fields: fields.0.clone(),
            });
            span.extensions_mut().insert(fields);
        }

        fn on_record(
            &self,
            id: &tracing::span::Id,
            values: &tracing::span::Record<'_>,
            ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let span = ctx.span(id).expect("a recorded span is registered");
            if let Some(fields) = span.extensions_mut().get_mut::<Fields>() {
                values.record(fields);
            }
        }

        fn on_close(&self, id: tracing::span::Id, ctx: tracing_subscriber::layer::Context<'_, S>) {
            let span = ctx.span(&id).expect("a closing span is registered");
            let fields = span
                .extensions()
                .get::<Fields>()
                .map(|fields| fields.0.clone())
                .unwrap_or_default();
            self.0.lock().push(Seen {
                opened: false,
                name: span.name(),
                parent: span.parent().map(|parent| parent.name()),
                fields,
            });
        }
    }

    impl Capture {
        fn install(&self) -> tracing::subscriber::DefaultGuard {
            use tracing_subscriber::layer::SubscriberExt as _;
            tracing::subscriber::set_default(tracing_subscriber::registry().with(self.clone()))
        }

        fn clear(&self) {
            self.0.lock().clear();
        }

        fn count(&self, name: &str, opened: bool) -> usize {
            let log = self.0.lock();
            log.iter()
                .filter(|seen| seen.name == name && seen.opened == opened)
                .count()
        }

        fn opened(&self, name: &str) -> usize {
            self.count(name, true)
        }

        fn closed(&self, name: &str) -> usize {
            self.count(name, false)
        }

        fn is_open(&self, name: &str) -> bool {
            self.opened(name) > self.closed(name)
        }

        /// Where in the log the `nth` span called `name` opened or closed.
        fn position(&self, name: &str, opened: bool, nth: usize) -> usize {
            let log = self.0.lock();
            log.iter()
                .enumerate()
                .filter(|(_, seen)| seen.name == name && seen.opened == opened)
                .nth(nth)
                .map(|(position, _)| position)
                .unwrap_or_else(|| panic!("no #{nth} {name} span with opened={opened}"))
        }

        /// The `outcome` the `nth` span called `name` closed with.
        fn outcome(&self, name: &str, nth: usize) -> Option<String> {
            let log = self.0.lock();
            log.iter()
                .filter(|seen| seen.name == name && !seen.opened)
                .nth(nth)
                .and_then(|seen| seen.fields.get("outcome").cloned())
        }

        fn parent_of(&self, name: &str) -> Option<&'static str> {
            let log = self.0.lock();
            log.iter()
                .find(|seen| seen.name == name && seen.opened)
                .and_then(|seen| seen.parent)
        }

        /// Spans carry the method name and the outcome, nothing from the params.
        fn assert_records_no_payload(&self) {
            let log = self.0.lock();
            for seen in log.iter() {
                for (name, value) in &seen.fields {
                    assert!(
                        matches!(*name, "method" | "outcome"),
                        "{} span recorded a {name} field",
                        seen.name
                    );
                    assert!(
                        !value.contains("SENTINEL"),
                        "{} span recorded request params: {value}",
                        seen.name
                    );
                }
            }
        }

        async fn until(&self, what: &str, ready: impl Fn(&Self) -> bool) {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !ready(self) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        }
    }

    async fn finish<T>(task: tokio::task::JoinHandle<T>) -> T {
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("task did not finish")
            .expect("task panicked")
    }

    /// Handlers behind a real `LspService`, so `$/cancelRequest` takes the path
    /// it takes in production. The `handler` span stands in for the work a
    /// request does once it is past the barrier.
    #[derive(Clone)]
    struct Profiled {
        queue: NotificationQueue,
        notification_started: std::sync::Arc<tokio::sync::Notify>,
        notification_gate: std::sync::Arc<tokio::sync::Semaphore>,
        handler_gate: std::sync::Arc<tokio::sync::Semaphore>,
    }

    impl Profiled {
        /// A notification whose body holds until the test adds a gate permit.
        async fn hold(&self) {
            let started = self.notification_started.clone();
            let gate = self.notification_gate.clone();
            claim_notification(&self.queue)
                .send_background(Box::pin(async move {
                    started.notify_one();
                    gate.acquire().await.expect("gate open").forget();
                }))
                .await;
        }

        /// Its body opens a `work` span, to show where the body's own spans nest.
        async fn quick(&self) {
            claim_notification(&self.queue)
                .send_background(Box::pin(async {
                    drop(tracing::info_span!("work"));
                }))
                .await;
        }

        async fn fast(&self, _: serde_json::Value) -> tower_lsp::jsonrpc::Result<i32> {
            wait_for_notifications(&self.queue).await;
            async {}.instrument(tracing::info_span!("handler")).await;
            Ok(1)
        }

        /// Keeps its `handler` span open until the test adds a gate permit.
        async fn slow(&self, _: serde_json::Value) -> tower_lsp::jsonrpc::Result<i32> {
            wait_for_notifications(&self.queue).await;
            async {
                self.handler_gate
                    .acquire()
                    .await
                    .expect("gate open")
                    .forget()
            }
            .instrument(tracing::info_span!("handler"))
            .await;
            Ok(1)
        }
    }

    #[tower_lsp::async_trait]
    impl tower_lsp::LanguageServer for Profiled {
        async fn initialize(
            &self,
            _: tower_lsp::lsp_types::InitializeParams,
        ) -> tower_lsp::jsonrpc::Result<tower_lsp::lsp_types::InitializeResult> {
            Ok(tower_lsp::lsp_types::InitializeResult::default())
        }

        async fn shutdown(&self) -> tower_lsp::jsonrpc::Result<()> {
            Ok(())
        }
    }

    struct ProfileRig {
        service: SpawnRequests<tower_lsp::LspService<Profiled>>,
        probe: Profiled,
        capture: Capture,
        worker: tokio::task::JoinHandle<()>,
        _default: tracing::subscriber::DefaultGuard,
    }

    impl ProfileRig {
        /// Serves the handlers, then forgets the spans of the `initialize`
        /// request that got the service going.
        async fn start() -> Self {
            let capture = Capture::default();
            let default = capture.install();
            let queue = NotificationQueue::new();
            let receiver = queue.take_receiver().expect("one worker");
            let worker = tokio::spawn(run_notification_worker(receiver));
            let probe = Profiled {
                queue: queue.clone(),
                notification_started: std::sync::Arc::new(tokio::sync::Notify::new()),
                notification_gate: std::sync::Arc::new(tokio::sync::Semaphore::new(0)),
                handler_gate: std::sync::Arc::new(tokio::sync::Semaphore::new(0)),
            };
            let (service, _) = tower_lsp::LspService::build({
                let probe = probe.clone();
                move |_| probe
            })
            .custom_method("profile/hold", Profiled::hold)
            .custom_method("profile/quick", Profiled::quick)
            .custom_method("profile/fast", Profiled::fast)
            .custom_method("profile/slow", Profiled::slow)
            .finish();
            let mut service = SpawnRequests::with_notifications(service, queue);
            service
                .call(
                    Request::build("initialize")
                        .id(0)
                        .params(serde_json::json!({"capabilities": {}}))
                        .finish(),
                )
                .await
                .expect("initialize transport error")
                .expect("initialize response");
            capture
                .until("initialize to close", |capture| {
                    capture.closed("lsp_request") == 1
                })
                .await;
            capture.clear();
            Self {
                service,
                probe,
                capture,
                worker,
                _default: default,
            }
        }

        fn request(&mut self, id: i64, method: &'static str) -> tokio::task::JoinHandle<Response> {
            let call = self.service.call(
                Request::build(method)
                    .id(id)
                    .params(serde_json::json!({"textDocument": {"uri": SECRET_URI}}))
                    .finish(),
            );
            tokio::spawn(async move {
                call.await
                    .expect("request transport error")
                    .expect("request response")
            })
        }

        fn notify(&mut self, method: &'static str) -> tokio::task::JoinHandle<()> {
            let call = self.service.call(Request::build(method).finish());
            tokio::spawn(async move {
                call.await.expect("notification transport error");
            })
        }

        async fn cancel(&mut self, id: i64) {
            let call = self.service.call(
                Request::build("$/cancelRequest")
                    .params(serde_json::json!({ "id": id }))
                    .finish(),
            );
            call.await.expect("cancel transport error");
        }
    }

    impl Drop for ProfileRig {
        fn drop(&mut self) {
            self.worker.abort();
        }
    }

    /// The case the issue is about: the request's own time is the wait for a
    /// notification, and its handler has not started.
    #[tokio::test(flavor = "current_thread")]
    async fn a_request_behind_a_held_notification_waits_at_the_barrier_not_in_its_handler() {
        let mut rig = ProfileRig::start().await;
        let held = rig.notify("profile/hold");
        rig.probe.notification_started.notified().await;
        let request = rig.request(10, "profile/fast");
        rig.capture
            .until("the request to reach the barrier", |capture| {
                capture.is_open("notification_wait")
            })
            .await;

        assert!(rig.capture.is_open("lsp_request"));
        assert_eq!(
            rig.capture.parent_of("notification_wait"),
            Some("lsp_request")
        );
        assert_eq!(
            rig.capture.opened("handler"),
            0,
            "handler ran before the barrier"
        );

        rig.probe.notification_gate.add_permits(1);
        let response = finish(request).await;
        finish(held).await;

        assert!(response.is_ok(), "{response:?}");
        let capture = &rig.capture;
        assert!(
            capture.position("notification_wait", false, 0) < capture.position("handler", true, 0)
        );
        assert!(capture.position("handler", false, 0) < capture.position("lsp_request", false, 0));
        assert_eq!(
            capture.outcome("notification_wait", 0).as_deref(),
            Some("released")
        );
        assert_eq!(capture.outcome("lsp_request", 0).as_deref(), Some("ok"));
        assert_eq!(capture.parent_of("handler"), Some("lsp_request"));
        capture.assert_records_no_payload();
    }

    /// Control for the test above: with nothing queued the request never stops
    /// at the barrier. Nobody releases anything, so a wait would hang the test.
    #[tokio::test(flavor = "current_thread")]
    async fn an_uncontended_request_clears_the_barrier_at_once() {
        let mut rig = ProfileRig::start().await;
        let request = rig.request(11, "profile/fast");
        let response = finish(request).await;

        assert!(response.is_ok(), "{response:?}");
        let capture = &rig.capture;
        assert_eq!(
            capture.outcome("notification_wait", 0).as_deref(),
            Some("released")
        );
        assert!(
            capture.position("notification_wait", false, 0) < capture.position("handler", true, 0)
        );
        assert_eq!(capture.outcome("lsp_request", 0).as_deref(), Some("ok"));
    }

    /// The other half of the distinction: a slow handler is open after the
    /// barrier closed, where a request held at the barrier has no handler yet.
    #[tokio::test(flavor = "current_thread")]
    async fn a_slow_handler_stays_open_after_the_barrier_has_closed() {
        let mut rig = ProfileRig::start().await;
        let request = rig.request(12, "profile/slow");
        rig.capture
            .until("the handler to start", |capture| capture.is_open("handler"))
            .await;

        assert!(!rig.capture.is_open("notification_wait"));
        assert_eq!(
            rig.capture.outcome("notification_wait", 0).as_deref(),
            Some("released")
        );
        assert!(rig.capture.is_open("lsp_request"));

        rig.probe.handler_gate.add_permits(1);
        let response = finish(request).await;

        assert!(response.is_ok(), "{response:?}");
        assert_eq!(rig.capture.outcome("lsp_request", 0).as_deref(), Some("ok"));
    }

    /// tower-lsp answers a cancel from inside the handler task, so the request
    /// finishes with an error response while its notification is still held.
    #[tokio::test(flavor = "current_thread")]
    async fn a_request_cancelled_at_the_barrier_is_recorded_as_cancelled() {
        let mut rig = ProfileRig::start().await;
        let held = rig.notify("profile/hold");
        rig.probe.notification_started.notified().await;
        let request = rig.request(13, "profile/fast");
        rig.capture
            .until("the request to reach the barrier", |capture| {
                capture.is_open("notification_wait")
            })
            .await;

        rig.cancel(13).await;
        let response = finish(request).await;

        assert!(response.is_error(), "{response:?}");
        let capture = &rig.capture;
        assert_eq!(
            capture.outcome("notification_wait", 0).as_deref(),
            Some("cancelled")
        );
        assert_eq!(
            capture.outcome("lsp_request", 0).as_deref(),
            Some("cancelled")
        );
        assert_eq!(capture.opened("handler"), 0);
        assert!(
            capture.is_open("notification_body"),
            "the notification was released, so this is not a cancellation at the barrier"
        );

        rig.probe.notification_gate.add_permits(1);
        finish(held).await;
    }

    /// A notification's queue wait ends when the worker starts its body, and a
    /// held body is time in the body, not in the queue.
    #[tokio::test(flavor = "current_thread")]
    async fn a_queued_notification_waits_before_its_body_opens() {
        let mut rig = ProfileRig::start().await;
        let first = rig.notify("profile/hold");
        rig.probe.notification_started.notified().await;
        let second = rig.notify("profile/quick");
        rig.capture
            .until("the second notification to queue", |capture| {
                capture.opened("notification_queued") == 2
            })
            .await;

        let capture = &rig.capture;
        // The first is past its queue wait and held in its body; the second
        // is still queued behind it, with no body yet.
        assert_eq!(capture.closed("notification_queued"), 1);
        assert_eq!(capture.opened("notification_body"), 1);
        assert_eq!(capture.closed("notification_body"), 0);
        assert_eq!(
            capture.parent_of("notification_queued"),
            Some("lsp_notification")
        );

        rig.probe.notification_gate.add_permits(1);
        finish(first).await;
        finish(second).await;
        rig.capture
            .until("both notifications to close", |capture| {
                capture.closed("lsp_notification") == 2
            })
            .await;

        let capture = &rig.capture;
        assert!(
            capture.position("notification_queued", false, 1)
                < capture.position("notification_body", true, 1)
        );
        assert!(
            capture.position("notification_body", false, 1)
                < capture.position("lsp_notification", false, 1)
        );
        assert_eq!(capture.parent_of("work"), Some("notification_body"));
        capture.assert_records_no_payload();
    }
}
