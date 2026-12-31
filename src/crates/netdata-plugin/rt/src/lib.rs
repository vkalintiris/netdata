//! Runtime framework for Netdata plugins that expose Functions: the pluginsd
//! event loop over stdin/stdout and asynchronous function handlers.
//!
//! A plugin builds a [`PluginRuntime`], registers [`FunctionHandler`]s, and
//! calls [`PluginRuntime::run`], which drives the whole
//! lifecycle: it publishes the function declarations, reads calls from stdin,
//! executes handlers concurrently with cancellation and progress support, and
//! writes results back over stdout. `run()` also carries the stdout publication
//! contract the agent enforces (what counts as collected data, keepalives,
//! restart-on-error) — see its # Publishing notes before changing startup
//! ordering.
//!
//! Consumers: `netflow-plugin` drives this runtime directly. The otel-plugin workers
//! instead run the protocol-agnostic engine copy in `otel_bridge::function`, fed by
//! the supervisor over IPC. The two crates carry parallel
//! `FunctionHandler`/`FunctionCallContext`/`ProgressState` implementations with
//! different progress semantics: raw work units here, percent over a fixed
//! denominator of 100 there.
//!
//! # Overview
//!
//! The framework is built around the [`FunctionHandler`] trait, which developers implement to
//! create custom functions that Netdata can call. The [`PluginRuntime`] manages these handlers
//! and provides:
//!
//! - Automatic JSON serialization/deserialization
//! - Concurrent function execution
//! - Graceful cancellation support
//! - Progress reporting capabilities
//! - Transaction management
//! - Clean shutdown handling
//!
//! # Example
//!
//! ```no_run
//! use async_trait::async_trait;
//! use netdata_plugin_error::Result;
//! use netdata_plugin_protocol::FunctionDeclaration;
//! use netdata_plugin_rt::{FunctionCallContext, FunctionHandler, PluginRuntime};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Deserialize)]
//! struct MyRequest {
//!     name: String,
//! }
//!
//! #[derive(Serialize)]
//! struct MyResponse {
//!     greeting: String,
//! }
//!
//! struct MyHandler;
//!
//! #[async_trait]
//! impl FunctionHandler for MyHandler {
//!     type Request = MyRequest;
//!     type Response = MyResponse;
//!
//!     async fn on_call(
//!         &self,
//!         _ctx: FunctionCallContext,
//!         request: Self::Request,
//!     ) -> Result<Self::Response> {
//!         Ok(MyResponse {
//!             greeting: format!("Hello, {}!", request.name),
//!         })
//!     }
//!
//!     fn declaration(&self) -> FunctionDeclaration {
//!         FunctionDeclaration::new("greet", "A greeting function")
//!     }
//! }
//!
//! #[tokio::main]
//! async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
//!     let mut runtime = PluginRuntime::new("my_plugin");
//!     runtime.register_handler(MyHandler);
//!     runtime.run().await?;
//!     Ok(())
//! }
//! ```
//!
//! # Architecture
//!
//! ## Communication Flow
//!
//! 1. Plugin declares available functions to Netdata via stdout
//! 2. Netdata sends function calls via stdin
//! 3. Runtime dispatches calls to registered handlers
//! 4. Handlers execute asynchronously with cancellation/progress support
//! 5. Results are sent back to Netdata via stdout
//!
//! ## Concurrency Model
//!
//! The runtime uses Tokio for asynchronous execution, allowing multiple function calls to be
//! processed concurrently. Each call is tracked as a transaction with its own cancellation
//! token; results and progress reports flow through one shared outbound channel into a
//! dedicated writer task, so stdout writes are serialized and never block the read loop.
//!
//! ## Crate Layout
//!
//! - `netdata_env` — the `NETDATA_*` environment variables the agent exports
//!   to plugins (directories, log settings, machine GUID).
//! - `tracing_setup` — `init_tracing_with_identifier`, which initializes
//!   logging to the systemd journal or stderr based on the agent environment.

#![allow(unused_imports)]

use async_trait::async_trait;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use netdata_plugin_error::Result;
use netdata_plugin_protocol::{
    FunctionCall, FunctionCancel, FunctionDeclaration, FunctionProgressRequest,
    FunctionProgressResponse, FunctionResult, Message, MessageReader, MessageWriter,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use tracing::{error, info, instrument, trace, warn};

pub mod netdata_env;
pub use netdata_env::{LogFormat, LogLevel, LogMethod, NetdataEnv, SyslogFacility};

mod tracing_setup;
pub use tracing_setup::init_tracing_with_identifier;

/// Time left at least after the agent asks for the progress of a call; the agent uses the same
/// (`FUNCTIONS_EXTENDED_TIME_ON_PROGRESS_UT`).
const EXTENSION_ON_PROGRESS: Duration = Duration::from_secs(10);

/// For calls that come without a timeout.
const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Atomic progress counters shared between a handler and the runtime's ticker.
///
/// Handlers write the counters from any context (async, `spawn_blocking`,
/// rayon); the runtime samples them once per second and forwards them to the
/// agent as `FUNCTION_PROGRESS` while the call runs. Nothing is sent until
/// `total` is non-zero, so a handler that never sets a total stays silent.
/// The two counters are independent atomics, so a read may pair a newer `done`
/// with an older `total`. Values are raw work units, sent as-is — the
/// `otel_bridge::function` engine used by the otel-plugin workers instead emits a
/// percent over a fixed denominator of 100.
///
/// # Example
///
/// ```ignore
/// // Set total work items before handing the counter to workers.
/// ctx.progress.set_total(files.len());
///
/// // Give the done counter to a rayon/blocking worker.
/// let counter = ctx.progress.done_counter();
/// rayon::spawn(move || {
///     // ... process item ...
///     counter.fetch_add(1, Ordering::Relaxed);
/// });
///
/// // Or update both at once from async code.
/// ctx.progress.update(done, total);
/// ```
#[derive(Clone)]
pub struct ProgressState {
    done: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};
    use tokio::sync::mpsc;

    #[derive(Debug, Deserialize, Serialize)]
    struct EmptyRequest {}

    #[derive(Debug, Deserialize, Serialize)]
    struct EmptyResponse {
        ok: bool,
    }

    struct CancelledHandler;

    #[async_trait]
    impl FunctionHandler for CancelledHandler {
        type Request = EmptyRequest;
        type Response = EmptyResponse;

        async fn on_call(
            &self,
            _ctx: FunctionCallContext,
            _request: Self::Request,
        ) -> Result<Self::Response> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(EmptyResponse { ok: true })
        }

        fn declaration(&self) -> FunctionDeclaration {
            FunctionDeclaration::new("test-cancelled", "test cancelled handler")
        }
    }

    struct ProgressHandler;

    #[async_trait]
    impl FunctionHandler for ProgressHandler {
        type Request = EmptyRequest;
        type Response = EmptyResponse;

        async fn on_call(
            &self,
            ctx: FunctionCallContext,
            _request: Self::Request,
        ) -> Result<Self::Response> {
            ctx.progress.set_total(10);
            tokio::time::sleep(Duration::from_millis(1_100)).await;
            Ok(EmptyResponse { ok: true })
        }

        fn declaration(&self) -> FunctionDeclaration {
            FunctionDeclaration::new("test-progress", "test progress handler")
        }
    }

    fn test_context(
        transaction: &str,
        outbound_tx: mpsc::UnboundedSender<Message>,
    ) -> Arc<FunctionContext> {
        Arc::new(FunctionContext {
            function_call: Box::new(FunctionCall {
                transaction: transaction.to_string(),
                timeout: 30,
                name: "test".to_string(),
                args: Vec::new(),
                access: None,
                source: None,
                payload: Some(br#"{}"#.to_vec()),
            }),
            cancellation_token: CancellationToken::new(),
            deadline: CallDeadline::after(Duration::from_secs(30)),
            outbound_tx,
        })
    }

    /// Reports the seconds left, after waiting for the text `wait` in the arguments to pass.
    struct TimeLeftHandler;

    #[async_trait]
    impl ResultHandler for TimeLeftHandler {
        async fn on_call(&self, ctx: FunctionCallContext, call: &FunctionCall) -> FunctionResult {
            if call.args.first().is_some_and(|arg| arg == "wait") {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let left = ctx.deadline.get().saturating_duration_since(Instant::now());
            FunctionResult {
                transaction: call.transaction.clone(),
                status: 207,
                expires: 7,
                format: "text/plain".to_string(),
                payload: format!("left {}", left.as_secs_f64().round()).into_bytes(),
            }
        }
    }

    /// Runs the runtime over the given input and returns all it wrote.
    async fn run_with_input(input: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut agent_in, plugin_in) = tokio::io::duplex(4096);
        let (plugin_out, mut agent_out) = tokio::io::duplex(4096);
        let mut runtime = PluginRuntime::with_streams("test", plugin_in, plugin_out);
        runtime.register_result_handler(FunctionDeclaration::new("left", "help"), TimeLeftHandler);
        runtime.register_undeclared_handler("config", TimeLeftHandler);
        agent_in.write_all(input.as_bytes()).await.unwrap();
        let mut output = String::new();
        let (result, read) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(runtime.run(), agent_out.read_to_string(&mut output))
        })
        .await
        .expect("QUIT did not stop the runtime");
        result.unwrap();
        read.unwrap();
        output
    }

    #[tokio::test]
    async fn result_handlers_control_the_whole_result_and_quit_stops_the_plugin() {
        let output = run_with_input("FUNCTION t1 30 \"config id get\" 0x0 \"\"\nQUIT\n").await;
        assert!(output.contains("FUNCTION_RESULT_BEGIN t1 207 text/plain 7\nleft 30\n"));
        assert!(output.contains("FUNCTION left "));
        assert!(!output.contains("FUNCTION config"));
    }

    #[tokio::test]
    async fn a_progress_request_extends_the_deadline() {
        let output = run_with_input(
            "FUNCTION t1 2 \"left wait\" 0x0 \"\"\nFUNCTION t2 2 \"left wait\" 0x0 \"\"\n\
             FUNCTION_PROGRESS t1\nFUNCTION_PROGRESS unknown\nQUIT\n",
        )
        .await;
        assert!(
            output.contains("t1 207 text/plain 7\nleft 10\n"),
            "{output}"
        );
        assert!(output.contains("t2 207 text/plain 7\nleft 2\n"), "{output}");
    }

    #[tokio::test]
    async fn unknown_functions_are_answered() {
        let output = run_with_input("FUNCTION t1 2 \"other\" 0x0 \"\"\nQUIT\n").await;
        assert!(output.contains("FUNCTION_RESULT_BEGIN t1 404 application/json 0\n"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_handlers_return_499() {
        let adapter = HandlerAdapter {
            handler: Arc::new(CancelledHandler),
        };
        let (outbound_tx, _outbound_rx) = mpsc::unbounded_channel();
        let ctx = test_context("tx-cancelled", outbound_tx);
        let cancel = ctx.cancellation_token.clone();

        let task = tokio::spawn({
            let ctx = Arc::clone(&ctx);
            async move { adapter.handle_raw(ctx).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();

        let result = task.await.expect("cancelled handler task");
        assert_eq!(result.status, 499);

        let payload: serde_json::Value =
            serde_json::from_slice(&result.payload).expect("parse cancelled payload");
        assert_eq!(payload["status"], 499);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handlers_emit_progress_when_total_is_set() {
        let adapter = HandlerAdapter {
            handler: Arc::new(ProgressHandler),
        };
        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel();
        let ctx = test_context("tx-progress", outbound_tx);

        let task = tokio::spawn({
            let ctx = Arc::clone(&ctx);
            async move { adapter.handle_raw(ctx).await }
        });

        let progress = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match outbound_rx.recv().await {
                    Some(Message::FunctionProgressResponse(progress)) => break progress,
                    Some(_) => continue,
                    None => panic!("outbound channel closed before progress"),
                }
            }
        })
        .await
        .expect("timed out waiting for progress");

        assert_eq!(progress.transaction, "tx-progress");
        assert_eq!(progress.done, 0);
        assert_eq!(progress.all, 10);

        let result = task.await.expect("progress handler task");
        assert_eq!(result.status, 200);
    }
}

impl ProgressState {
    fn new() -> Self {
        Self {
            done: Arc::new(AtomicUsize::new(0)),
            total: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Update both done and total. Safe from any context.
    pub fn update(&self, done: usize, total: usize) {
        self.done.store(done, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    /// Set the total work items (e.g. before handing `done_counter` to workers).
    pub fn set_total(&self, total: usize) {
        self.total.store(total, Ordering::Relaxed);
    }

    /// Get a clone of the done counter for sharing with worker threads.
    /// Workers call `counter.fetch_add(1, Ordering::Relaxed)` directly.
    pub fn done_counter(&self) -> Arc<AtomicUsize> {
        self.done.clone()
    }

    fn load(&self) -> (usize, usize) {
        (
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }

    /// Snapshot current progress counters.
    pub fn snapshot(&self) -> (usize, usize) {
        self.load()
    }
}

impl Default for ProgressState {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-call context handed to a [`FunctionHandler::on_call`].
///
/// The runtime cancels `cancellation` when the agent cancels the call or the
/// plugin shuts down; `progress` reaches the agent through the runtime ticker
/// (see [`ProgressState`]).
pub struct FunctionCallContext {
    transaction: String,
    /// When the caller stops waiting. The runtime moves it when the agent asks for progress.
    pub deadline: CallDeadline,
    /// Progress counters sampled by the runtime's ticker; see [`ProgressState`].
    pub progress: ProgressState,
    /// Cancelled on agent cancel or runtime shutdown. Check `is_cancelled()`
    /// from sync code, or `.await` the `cancelled()` future from async code.
    pub cancellation: CancellationToken,
}

impl FunctionCallContext {
    /// Echoed on the progress responses and the result for this call; the
    /// agent uses it to route them back to the caller.
    pub fn transaction(&self) -> &str {
        &self.transaction
    }
}

/// The time by which a call must have its result. Clones share it, so a handler that works in
/// another thread sees the extensions too.
#[derive(Debug, Clone)]
pub struct CallDeadline(Arc<std::sync::Mutex<Instant>>);

impl CallDeadline {
    fn after(timeout: Duration) -> Self {
        Self(Arc::new(std::sync::Mutex::new(Instant::now() + timeout)))
    }

    pub fn get(&self) -> Instant {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Leaves at least `remaining` until the deadline.
    fn extend_to(&self, remaining: Duration) {
        let mut deadline = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *deadline = (*deadline).max(Instant::now() + remaining);
    }
}

/// An in-flight function call, held in the runtime's registry from call
/// receipt to result delivery; its token is what [`FunctionCancel`] targets.
struct Transaction {
    id: String,
    cancellation_token: CancellationToken,
    deadline: CallDeadline,
}

/// Everything needed to execute one function call, shared with the spawned
/// handler task via `Arc`.
struct FunctionContext {
    function_call: Box<FunctionCall>,
    cancellation_token: CancellationToken,
    deadline: CallDeadline,
    /// Feeds the writer task; the per-call progress ticker pushes through it
    /// while the call is still running.
    outbound_tx: mpsc::UnboundedSender<Message>,
}

impl FunctionContext {
    fn call_context(&self) -> FunctionCallContext {
        FunctionCallContext {
            transaction: self.function_call.transaction.clone(),
            deadline: self.deadline.clone(),
            progress: ProgressState::new(),
            cancellation: self.cancellation_token.clone(),
        }
    }

    fn report_progress(&self, progress: &ProgressState) -> AbortOnDropHandle<()> {
        // Progress ticker: samples the counters once a second (missed ticks
        // are skipped, not bursted) and pushes FUNCTION_PROGRESS while the
        // call runs; the caller drops it as soon as the call completes. Dropping the
        // handle aborts it, so a handler that panics past the select stops it
        // too.
        let progress = progress.clone();
        let ticker_tx = self.outbound_tx.clone();
        let ticker_transaction = self.function_call.transaction.clone();

        AbortOnDropHandle::new(tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let (done, total) = progress.load();
                if total > 0 {
                    let msg =
                        Message::FunctionProgressResponse(Box::new(FunctionProgressResponse {
                            transaction: ticker_transaction.clone(),
                            done,
                            all: total,
                        }));
                    tracing::trace!(
                        "[{}] progress {}/{}",
                        ticker_transaction.clone(),
                        done,
                        total
                    );
                    if ticker_tx.send(msg).is_err() {
                        tracing::error!(
                            "[{}] outbound channel closed, stopping progress ticker",
                            ticker_transaction
                        );
                        break;
                    }
                }
            }
        }))
    }
}

/// One running function call; resolves to `(transaction_id, result)` so the
/// main loop can remove the transaction from its registry on completion.
type FunctionFuture = BoxFuture<'static, (String, FunctionResult)>;

/// Trait for implementing Netdata function handlers.
///
/// Implement this to expose a custom function: the runtime deserializes the
/// call's JSON payload into `Request`, runs [`FunctionHandler::on_call`], and
/// serializes the `Response` back to the agent. Cancellation handling and
/// progress reporting come from the [`FunctionCallContext`] the handler
/// receives.
///
/// # Example
///
/// ```
/// use async_trait::async_trait;
/// use netdata_plugin_error::Result;
/// use netdata_plugin_protocol::FunctionDeclaration;
/// use netdata_plugin_rt::{FunctionCallContext, FunctionHandler};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Deserialize)]
/// struct AddRequest {
///     a: i32,
///     b: i32,
/// }
///
/// #[derive(Serialize)]
/// struct AddResponse {
///     sum: i32,
/// }
///
/// struct AddHandler;
///
/// #[async_trait]
/// impl FunctionHandler for AddHandler {
///     type Request = AddRequest;
///     type Response = AddResponse;
///
///     async fn on_call(
///         &self,
///         _ctx: FunctionCallContext,
///         request: Self::Request,
///     ) -> Result<Self::Response> {
///         Ok(AddResponse {
///             sum: request.a + request.b,
///         })
///     }
///
///     fn declaration(&self) -> FunctionDeclaration {
///         FunctionDeclaration::new("add", "Adds two numbers")
///     }
/// }
/// ```
#[async_trait]
pub trait FunctionHandler: Send + Sync + 'static {
    /// The request payload, deserialized from the call's JSON payload.
    type Request: DeserializeOwned + Send;

    /// The response payload, serialized to JSON for the agent.
    type Response: Serialize + Send;

    /// Run the function: called once per invocation with the deserialized
    /// request and the per-call context.
    ///
    /// # Cancellation
    ///
    /// When the call is cancelled (by the agent, or by runtime shutdown), the
    /// runtime cancels `ctx.cancellation`, stops polling and drops this
    /// future, and answers the agent with status 499. Check
    /// `ctx.cancellation.is_cancelled()` in synchronous code paths; in async
    /// code prefer `.await`ing `ctx.cancellation.cancelled()` so the future
    /// completes promptly at an await point.
    async fn on_call(
        &self,
        ctx: FunctionCallContext,
        request: Self::Request,
    ) -> Result<Self::Response>;

    /// Parse the raw [`FunctionCall`] into this handler's request.
    ///
    /// The default parses the call's `payload` as JSON, or `{}` when there is
    /// no payload. Handlers can override it to support legacy request shapes
    /// while keeping the runtime itself protocol-agnostic.
    ///
    /// Returning `Err(result)` short-circuits the call: `result` is sent back
    /// to the agent unmodified and `on_call` never runs.
    fn parse_request(
        &self,
        function_call: &FunctionCall,
    ) -> std::result::Result<Self::Request, FunctionResult> {
        let transaction = function_call.transaction.clone();
        match &function_call.payload {
            Some(bytes) => match serde_json::from_slice(bytes) {
                Ok(request) => Ok(request),
                Err(e) => {
                    error!("failed to deserialize request payload: {}", e);
                    Err(FunctionResult {
                        transaction,
                        status: 400,
                        expires: 0,
                        format: "text/plain".to_string(),
                        payload: format!("Invalid request: {}", e).as_bytes().to_vec(),
                    })
                }
            },
            None => match serde_json::from_slice(b"{}") {
                Ok(request) => Ok(request),
                Err(e) => {
                    let payload = serde_json::to_vec(&json!({
                        "error": "Request payload is empty",
                    }))
                    .expect("serializing a json value to work");

                    error!("failed to deserialize empty payload: {}", e);
                    Err(FunctionResult {
                        transaction,
                        status: 400,
                        expires: 0,
                        format: "text/plain".to_string(),
                        payload,
                    })
                }
            },
        }
    }

    /// The function's declaration, published to the agent when the runtime
    /// starts. Its name is also the dispatch key for incoming calls.
    fn declaration(&self) -> FunctionDeclaration;
}

/// Type-erased handler interface the runtime dispatches on.
///
/// Bridges the raw `FunctionCall`/`FunctionResult` protocol to the typed
/// [`FunctionHandler`]; [`HandlerAdapter`] is the only implementation.
#[async_trait]
trait RawFunctionHandler: Send + Sync {
    /// Run one call and return the result to send back to the agent.
    async fn handle_raw(&self, ctx: Arc<FunctionContext>) -> FunctionResult;

    fn declaration(&self) -> Option<FunctionDeclaration>;
}

/// Wraps a typed [`FunctionHandler`] so the runtime can dispatch on
/// [`RawFunctionHandler`]: parses the request, runs `on_call`, serializes the
/// response, and reports progress from a per-call ticker.
struct HandlerAdapter<H: FunctionHandler> {
    handler: Arc<H>,
}

/// A handler that makes the complete result of a call: its status, expiry, content type and body.
///
/// Use it where [`FunctionHandler`] says too little: for responses with a status of their own, and
/// for calls that the agent makes without a declaration, such as `config`. The handler must return
/// soon after `ctx.cancellation` is cancelled.
#[async_trait]
pub trait ResultHandler: Send + Sync + 'static {
    async fn on_call(&self, ctx: FunctionCallContext, call: &FunctionCall) -> FunctionResult;
}

struct ResultHandlerAdapter<H: ResultHandler> {
    handler: H,
    declaration: Option<FunctionDeclaration>,
}

#[async_trait]
impl<H: ResultHandler> RawFunctionHandler for ResultHandlerAdapter<H> {
    async fn handle_raw(&self, ctx: Arc<FunctionContext>) -> FunctionResult {
        let call_ctx = ctx.call_context();
        let _ticker = ctx.report_progress(&call_ctx.progress);
        self.handler.on_call(call_ctx, &ctx.function_call).await
    }

    fn declaration(&self) -> Option<FunctionDeclaration> {
        self.declaration.clone()
    }
}

#[async_trait]
impl<H: FunctionHandler> RawFunctionHandler for HandlerAdapter<H> {
    async fn handle_raw(&self, ctx: Arc<FunctionContext>) -> FunctionResult {
        let transaction = ctx.function_call.transaction.clone();

        let payload: H::Request = match self.handler.parse_request(&ctx.function_call) {
            Ok(payload) => payload,
            Err(result) => return result,
        };

        let call_ctx = ctx.call_context();

        let ticker = ctx.report_progress(&call_ctx.progress);

        let handler = self.handler.clone();

        let result = tokio::select! {
            result = handler.on_call(call_ctx, payload) => result,
            _ = ctx.cancellation_token.cancelled() => {
                Err(netdata_plugin_error::NetdataPluginError::Other {
                    message: "Function cancelled".to_string(),
                })
            }
        };

        drop(ticker);

        let current_timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("Time went backwards")
            .as_secs();

        let expires: u64 = current_timestamp + 2;

        // Unix-seconds cache deadline carried on successful results; the agent
        // stores it on the HTTP response it serves for the call. Error results
        // below are sent with `expires: 0`.
        match result {
            Ok(response) => match serde_json::to_vec_pretty(&response) {
                Ok(payload) => FunctionResult {
                    transaction,
                    status: 200,
                    expires,
                    format: "application/json".to_string(),
                    payload,
                },
                Err(e) => {
                    error!("failed to serialize response: {}", e);
                    FunctionResult {
                        transaction,
                        status: 500,
                        expires: 0,
                        format: "text/plain".to_string(),
                        payload: format!("Serialization error: {}", e).as_bytes().to_vec(),
                    }
                }
            },
            Err(e) => {
                // 499 marks a cancelled call (client closed the request);
                // anything else is an internal error.
                let status = if ctx.cancellation_token.is_cancelled() {
                    499
                } else {
                    500
                };
                if ctx.cancellation_token.is_cancelled() {
                    info!("function handler cancelled: {}", e);
                } else {
                    error!("function handler error: {}", e);
                }
                let error_json = json!({
                    "error": format!("{}", e),
                    "status": status
                });
                FunctionResult {
                    transaction,
                    status,
                    expires: 0,
                    format: "application/json".to_string(),
                    payload: serde_json::to_vec_pretty(&error_json).unwrap_or_else(|_| {
                        br#"{"error": "Failed to serialize error response"}"#.to_vec()
                    }),
                }
            }
        }
    }

    fn declaration(&self) -> Option<FunctionDeclaration> {
        Some(self.handler.declaration())
    }
}

/// Main runtime for managing Netdata plugin execution.
///
/// The `PluginRuntime` orchestrates all aspects of a Netdata plugin's lifecycle:
/// - Registering function handlers
/// - Communicating with Netdata via streams (stdio, TCP, etc.)
/// - Managing concurrent function executions
/// - Handling cancellation and progress requests
/// - Graceful shutdown on signals
///
/// # Type Parameters
///
/// * `R` - The reader type: `AsyncRead + Unpin + Send + 'static`
/// * `W` - The writer type: `AsyncWrite + Unpin + Send + 'static`
///
/// # Example
///
/// ```no_run
/// use netdata_plugin_rt::PluginRuntime;
///
/// #[tokio::main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     let mut runtime = PluginRuntime::new("my_plugin");
///     // Register handlers here
///     runtime.run().await?;
///     Ok(())
/// }
/// ```
pub struct PluginRuntime<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    /// Plugin name, used in log lines.
    plugin_name: String,
    reader: MessageReader<R>,
    /// All protocol output (framed messages, chart text, keepalives) funnels
    /// through this shared writer; the mutex serializes concurrent writers.
    writer: Arc<Mutex<MessageWriter<W>>>,

    /// Function names mapped to their type-erased handlers; the key is each
    /// handler's `declaration().name`.
    function_handlers: HashMap<String, Arc<dyn RawFunctionHandler>>,

    /// In-flight calls, keyed by transaction id.
    transaction_registry: HashMap<String, Arc<Transaction>>,
    futures: FuturesUnordered<FunctionFuture>,

    /// Cancelled by the signal task or when stdin ends.
    shutdown_token: CancellationToken,

    outbound_tx: mpsc::UnboundedSender<Message>,
    /// Taken by the writer task spawned in `run`.
    outbound_rx: Option<mpsc::UnboundedReceiver<Message>>,

    /// The program around it handles signals and sends keepalives.
    is_embedded: bool,
}

impl PluginRuntime<tokio::io::Stdin, tokio::io::Stdout> {
    /// Create a plugin runtime over stdin/stdout, ready for handler
    /// registration. `name` appears in log lines.
    pub fn new(name: &str) -> Self {
        Self::with_streams(name, tokio::io::stdin(), tokio::io::stdout())
    }
}

impl<R, W> PluginRuntime<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    /// Create a plugin runtime over custom streams — anything implementing
    /// `AsyncRead`/`AsyncWrite`, such as TCP, Unix sockets, or in-memory
    /// buffers. `name` appears in log lines.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use netdata_plugin_rt::PluginRuntime;
    /// use tokio::net::TcpStream;
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///     let stream = TcpStream::connect("127.0.0.1:8080").await?;
    ///     let (reader, writer) = stream.into_split();
    ///
    ///     let mut runtime = PluginRuntime::with_streams("my_plugin", reader, writer);
    ///     // Register handlers here
    ///     runtime.run().await?;
    ///     Ok(())
    /// }
    /// ```
    pub fn with_streams(name: &str, reader: R, writer: W) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();

        Self {
            plugin_name: String::from(name),
            reader: MessageReader::new(reader),
            writer: Arc::new(Mutex::new(MessageWriter::new(writer))),

            function_handlers: HashMap::new(),
            transaction_registry: HashMap::new(),
            futures: FuturesUnordered::new(),

            shutdown_token: CancellationToken::default(),
            outbound_tx,
            outbound_rx: Some(outbound_rx),
            is_embedded: false,
        }
    }

    /// For a program that has more than Functions: the runtime handles no signals and sends no
    /// keepalives, because the program does. It ends the runtime by ending its reader.
    pub fn embedded(self) -> Self {
        Self {
            is_embedded: true,
            ..self
        }
    }

    /// Get a clone of the shared message writer.
    ///
    /// External code writes through the same mutex-protected writer the
    /// runtime uses for function results, so all protocol output stays
    /// serialized on the one stream. Chart text, for example from
    /// `netdata-plugin-metrics`, goes out this way.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let writer = runtime.writer();
    ///
    /// // Write raw protocol lines — e.g. PLUGIN_KEEPALIVE while fallible
    /// // startup steps that must precede `run()` are still in progress
    /// // (see the publishing notes on `run`).
    /// let mut w = writer.lock().await;
    /// w.write_raw(b"PLUGIN_KEEPALIVE\n").await?;
    /// ```
    pub fn writer(&self) -> Arc<Mutex<MessageWriter<W>>> {
        Arc::clone(&self.writer)
    }

    /// Register a function handler.
    ///
    /// The handler's [`FunctionHandler::declaration`] is published to the
    /// agent when `run()` starts, and its `declaration().name` becomes the
    /// dispatch key for incoming calls. Names must be unique: registering a
    /// second handler with the name of an existing one silently replaces the
    /// first. A call for a name that was never registered is answered
    /// with status 404.
    pub fn register_handler<H: FunctionHandler + 'static>(&mut self, handler: H) {
        let adapter = HandlerAdapter {
            handler: Arc::new(handler),
        };
        let name = adapter.handler.declaration().name;
        self.function_handlers.insert(name, Arc::new(adapter));
    }

    /// Registers a handler that makes complete results, for a declared function.
    pub fn register_result_handler<H: ResultHandler>(
        &mut self,
        declaration: FunctionDeclaration,
        handler: H,
    ) {
        self.function_handlers.insert(
            declaration.name.clone(),
            Arc::new(ResultHandlerAdapter {
                handler,
                declaration: Some(declaration),
            }),
        );
    }

    /// Registers a handler for calls that need no declaration, such as `config`, which the agent
    /// sends for the configurations that the plugin declared.
    pub fn register_undeclared_handler<H: ResultHandler>(&mut self, name: &str, handler: H) {
        self.function_handlers.insert(
            name.to_string(),
            Arc::new(ResultHandlerAdapter {
                handler,
                declaration: None,
            }),
        );
    }

    /// Start the plugin runtime and process messages until shutdown.
    ///
    /// 1. Installs signal handlers (SIGINT/SIGTERM) that trigger graceful shutdown, unless it is
    ///    [`embedded`](Self::embedded)
    /// 2. Declares all registered functions to the agent
    /// 3. Spawns the writer task and enters the main loop, dispatching calls,
    ///    cancels and results until the shutdown token is cancelled or stdin ends
    /// 4. Cancels in-flight functions (10s grace period) and waits for the
    ///    writer task to drain
    ///
    /// Consumes the runtime; it cannot be reused after `run()`. Protocol write
    /// failures during declaration or the main loop abort `run()` with that
    /// error.
    ///
    /// # Publishing
    ///
    /// Calling `run()` publishes the plugin: the Agent counts function declarations and chart
    /// updates as collected data. A plugin that exits with an error before collecting anything is
    /// disabled; one that collected something is restarted, and a startup failure that follows
    /// publication collects something on every run, so it is restarted forever. Call `run()`
    /// only after every fallible startup step (binding listeners, opening storage) has succeeded,
    /// and send `PLUGIN_KEEPALIVE` through [`writer`](Self::writer) while waiting for them: the
    /// Agent gives up on a plugin that stays silent for two minutes. Chart text the plugin writes
    /// through [`writer`](Self::writer) publishes it too: start it at the same point as `run()`.
    ///
    /// # Leaving
    ///
    /// When `run()` has returned and the plugin has stopped its own work, end the process with
    /// `std::process::exit`. A return from `main` drops the tokio runtime, and that waits for the
    /// read of stdin, which tokio cannot cancel. The read ends only when the Agent closes the
    /// pipe: after a SIGTERM that is two minutes later, when the Agent gives up on the silent
    /// plugin.
    pub async fn run(mut self) -> Result<()> {
        info!("starting plugin runtime: {}", self.plugin_name);

        if !self.is_embedded {
            self.handle_shutdown_signals();
        }

        self.declare_functions().await?;

        // Spawn a dedicated writer task so stdout I/O never blocks the
        // main select loop (which must keep reading stdin).
        let writer = Arc::clone(&self.writer);
        let mut outbound_rx = self
            .outbound_rx
            .take()
            .expect("outbound_rx consumed only once");

        let sends_keepalives = !self.is_embedded;
        let writer_task = tokio::spawn(async move {
            let mut keepalive = tokio::time::interval(tokio::time::Duration::from_secs(60));

            loop {
                tokio::select! {
                    msg = outbound_rx.recv() => {
                        match msg {
                            Some(msg) => {
                                if let Err(e) = writer.lock().await.send(msg).await {
                                    error!("outbound writer error: {}", e);
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    _ = keepalive.tick(), if sends_keepalives => {
                        if let Err(e) = writer.lock().await.write_raw(b"PLUGIN_KEEPALIVE\n").await {
                            error!("keepalive write error: {}", e);
                            break;
                        }
                    }
                }
            }
        });

        self.process_messages().await?;
        self.shutdown().await?;

        // All outbound senders (including those in handler contexts) are now
        // dropped, so the writer task will drain and exit.
        drop(self);
        let _ = writer_task.await;

        Ok(())
    }

    /// Spawn the runtime-lifetime task that cancels `shutdown_token` when a
    /// shutdown signal arrives (see `wait_for_shutdown_signal`); never joined.
    fn handle_shutdown_signals(&self) {
        let shutdown_token = self.shutdown_token.clone();

        tokio::spawn(async move {
            match wait_for_shutdown_signal().await {
                Ok(()) => info!("received shutdown signal, initiating graceful shutdown"),
                Err(e) => error!(
                    "failed to wait for shutdown signal: {}, initiating shutdown",
                    e
                ),
            }
            shutdown_token.cancel();
        });
    }
}

/// Waits for a shutdown signal (SIGINT or SIGTERM on Unix, SIGINT on other platforms).
async fn wait_for_shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut sigterm = signal(SignalKind::terminate())?;

        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = sigterm.recv() => Ok(()),
        }
    }

    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}

impl<R: AsyncRead + Unpin + Send, W: AsyncWrite + Unpin + Send> PluginRuntime<R, W> {
    /// Publish one [`FunctionDeclaration`] per registered handler to the agent.
    ///
    /// Runs before the main loop starts; a write failure aborts `run()`. The
    /// agent counts these declarations as collected data — see the publishing
    /// notes on [`Self::run`].
    async fn declare_functions(&self) -> Result<()> {
        let mut writer = self.writer.lock().await;

        for (name, handler) in self.function_handlers.iter() {
            let Some(declaration) = handler.declaration() else {
                continue;
            };
            info!("declaring function: {}", name);

            let message = Message::FunctionDeclaration(Box::new(declaration));
            if let Err(e) = writer.send(message).await {
                error!("failed to declare function {}: {}", name, e);
                return Err(e);
            }
        }

        writer.flush().await?;

        Ok(())
    }

    /// Main loop: dispatches completed function results, incoming agent
    /// messages, and shutdown, whichever is ready first. Exits on shutdown or
    /// when `handle_message` reports the stream ended.
    async fn process_messages(&mut self) -> Result<()> {
        info!("starting message processing loop");

        loop {
            tokio::select! {
                _ = self.shutdown_token.cancelled() => {
                    info!("shutdown requested, stop processing messages from stdin");
                    break;
                }
                Some((transaction, result)) = self.futures.next() => {
                    self.handle_completed(transaction, result).await?;
                }
                message = self.reader.next() => {
                    if self.handle_message(message).await? {
                        break;
                    }
                }
            }
        }

        Ok(())
    }

    /// Handle one message from the agent.
    ///
    /// Parse errors are logged and skipped — the loop keeps reading. Inbound
    /// progress requests are ignored: progress is pushed by the per-call
    /// ticker, not polled. Returns `true` to end the loop, which happens only
    /// when stdin closes; the runtime then cancels its own shutdown token.
    async fn handle_message(&mut self, message: Option<Result<Message>>) -> Result<bool> {
        match message {
            Some(Ok(Message::FunctionCall(function_call))) => {
                self.handle_function_call(function_call);
            }
            Some(Ok(Message::FunctionCancel(function_cancel))) => {
                self.handle_function_cancel(function_cancel.as_ref());
            }
            Some(Ok(Message::FunctionProgressRequest(req))) => {
                // The agent extends its own deadline of the call in the same way.
                if let Some(transaction) = self.transaction_registry.get(&req.transaction) {
                    transaction.deadline.extend_to(EXTENSION_ON_PROGRESS);
                }
            }
            Some(Ok(Message::Quit)) => {
                info!("the agent asked the plugin to quit");
                self.shutdown_token.cancel();
                return Ok(true);
            }
            Some(Ok(msg)) => {
                trace!("received message: {:?}", msg);
            }
            Some(Err(e)) => {
                error!("error parsing message: {:?}", e);
            }
            None => {
                info!("input stream ended");
                self.shutdown_token.cancel();
                return Ok(true);
            }
        }

        Ok(false)
    }

    /// Handle an incoming function call request.
    ///
    /// Registers the transaction (id → cancellation token), builds the
    /// execution context, and queues the handler future. A duplicate
    /// transaction id is ignored with a warning. A call for an unknown
    /// function name is logged and dropped without a result, leaving the
    /// agent's in-flight request to time out on its side.
    fn handle_function_call(&mut self, function_call: Box<FunctionCall>) {
        if self
            .transaction_registry
            .contains_key(&function_call.transaction)
        {
            warn!(
                "Ignoring existing transaction {:#?} for function {:#?}",
                function_call.transaction, function_call.name
            );
            return;
        }

        // patch function-call for otel-logs GET requests. will remove this
        // once we convert the frontend request from a GET to POST.
        //
        // Legacy URL form puts args after the function name, space-separated:
        //   ?function=otel-logs info after:N before:M           → capability discovery
        //   ?function=otel-logs after:N before:M slice:true     → data request
        // `info` is true only when the literal token is in the args; without
        // it the request is a data query and `info:false` must reach the
        // handler so it runs the query path instead of returning capabilities.
        let mut function_call = function_call;
        {
            if function_call.name == "otel-logs" && !function_call.args.is_empty() {
                let info = function_call.args.iter().any(|a| a == "info");
                let mut map = serde_json::Map::new();
                map.insert("info".to_string(), serde_json::json!(info));

                for arg in &function_call.args {
                    if let Some(after_str) = arg.strip_prefix("after:") {
                        if let Ok(after_val) = after_str.parse::<u64>() {
                            map.insert("after".to_string(), serde_json::json!(after_val));
                        }
                    } else if let Some(before_str) = arg.strip_prefix("before:") {
                        if let Ok(before_val) = before_str.parse::<u64>() {
                            map.insert("before".to_string(), serde_json::json!(before_val));
                        }
                    }
                }

                let json = serde_json::Value::Object(map);
                let payload = serde_json::to_vec(&json).unwrap();
                function_call.payload = Some(payload);
            }
        }

        let Some(handler) = self.function_handlers.get(&function_call.name).cloned() else {
            error!("could not find function {:#?}", function_call.name);
            let result = FunctionResult {
                transaction: function_call.transaction.clone(),
                status: 404,
                expires: 0,
                format: "application/json".to_string(),
                payload: json!({
                    "status": 404,
                    "errorMessage": "No function with this name found",
                })
                .to_string()
                .into_bytes(),
            };
            if self
                .outbound_tx
                .send(Message::FunctionResult(Box::new(result)))
                .is_err()
            {
                error!("outbound channel closed, cannot send the result of an unknown function");
            }
            return;
        };

        let cancellation_token = CancellationToken::new();
        let deadline = CallDeadline::after(match function_call.timeout {
            0 => DEFAULT_CALL_TIMEOUT,
            seconds => Duration::from_secs(seconds.into()),
        });

        let function_context = Arc::new(FunctionContext {
            function_call,
            cancellation_token: cancellation_token.clone(),
            deadline: deadline.clone(),
            outbound_tx: self.outbound_tx.clone(),
        });

        let id = function_context.function_call.transaction.clone();
        let transaction = Arc::new(Transaction {
            id,
            cancellation_token,
            deadline,
        });
        self.transaction_registry
            .insert(transaction.id.clone(), transaction.clone());

        let future = Box::pin(async move {
            let result = handler.handle_raw(function_context).await;
            (transaction.id.clone(), result)
        });
        self.futures.push(future);
    }

    /// Cancel the transaction the agent names; unknown ids are warned about
    /// and ignored.
    fn handle_function_cancel(&mut self, function_cancel: &FunctionCancel) {
        let Some(transaction) = self.transaction_registry.get(&function_cancel.transaction) else {
            warn!(
                "Can not cancel non-existing transaction {}",
                function_cancel.transaction
            );
            return;
        };

        info!("cancelling transaction {}", function_cancel.transaction);
        transaction.cancellation_token.cancel();
    }

    /// Remove the completed call from the registry and hand its result to the
    /// writer task, which serializes it to stdout.
    async fn handle_completed(
        &mut self,
        transaction: String,
        result: FunctionResult,
    ) -> Result<()> {
        self.transaction_registry.remove(&transaction);
        let msg = Message::FunctionResult(Box::new(result));
        if self.outbound_tx.send(msg).is_err() {
            error!(
                "outbound channel closed, cannot send result for transaction {}",
                transaction
            );
        }
        Ok(())
    }

    /// Graceful shutdown: cancel every in-flight call and drain their results
    /// for up to 10 seconds.
    ///
    /// Calls that miss the deadline are dropped with `self`: their futures are
    /// never polled again and their results never reach the agent.
    async fn shutdown(&mut self) -> Result<()> {
        let in_flight = self.transaction_registry.len();

        if in_flight == 0 {
            info!("clean shutdown - no in-flight functions");
        } else {
            info!("shutting down with {} in-flight functions...", in_flight);

            for transaction in self.transaction_registry.values() {
                transaction.cancellation_token.cancel();
            }

            let timeout = Duration::from_secs(10);
            let mut completed = 0;

            match tokio::time::timeout(timeout, async {
                while let Some((transaction, result)) = self.futures.next().await {
                    if let Err(e) = self.handle_completed(transaction, result).await {
                        error!("error handling completed function during shutdown: {}", e);
                    }
                    completed += 1;
                }
            })
            .await
            {
                Ok(()) => {
                    info!("clean shutdown - all {} functions completed", completed);
                }
                Err(_) => {
                    let aborted = in_flight - completed;
                    warn!(
                        "shutdown timeout - {} functions completed, {} aborted",
                        completed, aborted
                    );
                }
            }
        }

        Ok(())
    }
}
