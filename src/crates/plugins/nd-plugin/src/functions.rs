// SPDX-License-Identifier: GPL-3.0-or-later
//! Functions: questions of a user that the plugin answers.
//!
//! The protocol is that of `netdata-plugin-rt`, on a thread of its own. An answer is made on another thread, by a plain
//! function that may block. The caller always gets a result: when the time is over or the call was cancelled, at once.

use std::{
    io,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use nd_collect_framework::Stop;
use nd_plugin_proto::{
    command::Access,
    write::{self, FunctionDefinition},
};
use nd_text::{JsonOptions, JsonWriter, fields::finalize_with_expiry};
pub use netdata_plugin_protocol::HttpAccess;
use netdata_plugin_protocol::{FunctionCall, FunctionResult};
use netdata_plugin_rt::{CallDeadline, FunctionCallContext, PluginRuntime, ResultHandler};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{
        OwnedSemaphorePermit, Semaphore,
        mpsc::{UnboundedReceiver, unbounded_channel},
    },
};

use crate::{Output, input, output::clean};

/// How long a function may go on after nobody waits for it. Then another worker takes its place.
const GRACE: Duration = Duration::from_secs(5);
/// After this time it does not count as slow any more: it hangs.
const HOPELESS: Duration = Duration::from_secs(60);
/// With more functions that hang than this the program ends, and the daemon starts it again.
const MOST_HANGING: usize = 2;

const JSON: &str = "application/json";

type Handler = dyn Fn(&Call) -> Answer + Send + Sync;

/// A Function that the plugin offers.
pub struct Function {
    name: &'static str,
    help: String,
    tags: &'static str,
    access: HttpAccess,
    timeout: u32,
    priority: u32,
    version: u32,
    answer: Arc<Handler>,
}

impl Function {
    /// `answer` runs on a thread of its own and may block. By default everybody who may see sensitive data in the space of
    /// the agent may call it, it has 60 seconds, and it is the one of `top` with priority 100.
    pub fn new(
        name: &'static str,
        help: impl Into<String>,
        answer: impl Fn(&Call) -> Answer + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            help: help.into(),
            tags: "top",
            access: HttpAccess::SIGNED_ID
                .union(HttpAccess::SAME_SPACE)
                .union(HttpAccess::SENSITIVE_DATA),
            timeout: 60,
            priority: 100,
            version: 0,
            answer: Arc::new(answer),
        }
    }
    #[must_use]
    pub fn tags(self, tags: &'static str) -> Self {
        Self { tags, ..self }
    }
    /// What a caller needs.
    #[must_use]
    pub fn access(self, access: HttpAccess) -> Self {
        Self { access, ..self }
    }
    /// The seconds that a call has when the caller says nothing.
    #[must_use]
    pub fn timeout(self, timeout: u32) -> Self {
        Self { timeout, ..self }
    }
    #[must_use]
    pub fn priority(self, priority: u32) -> Self {
        Self { priority, ..self }
    }
    #[must_use]
    pub fn version(self, version: u32) -> Self {
        Self { version, ..self }
    }

    fn declare(&self, out: &mut Vec<u8>) {
        write::function(
            out,
            &FunctionDefinition {
                name: &clean(self.name),
                timeout_s: i32::try_from(self.timeout).unwrap_or(i32::MAX),
                help: &clean(&self.help),
                tags: &clean(self.tags),
                access: Access(self.access.bits()),
                priority: i32::try_from(self.priority).unwrap_or(i32::MAX),
                version: self.version,
            },
        );
    }
}

/// The Functions of a plugin.
#[derive(Default)]
pub struct Functions {
    pub all: Vec<Function>,
    /// How many are answered at a time; the others wait. Zero is one. A function that goes on for five seconds after its call
    /// ended does not count any more: so more of them can run at once, and also one of them twice.
    pub workers: usize,
}

impl Functions {
    /// One call at a time.
    pub fn new(all: Vec<Function>) -> Self {
        Self { all, workers: 1 }
    }
}

/// One call. The function that answers it should look at [`Call::is_over`] when it works for long.
pub struct Call {
    pub name: String,
    /// The words after the name.
    pub arguments: Vec<String>,
    /// What the caller may do.
    pub access: HttpAccess,
    /// Who calls, as text.
    pub source: String,
    /// What came with a `POST`.
    pub payload: Option<Vec<u8>>,
    context: Option<FunctionCallContext>,
}

impl Call {
    /// For tests: a call that nobody cancels.
    pub fn of(name: &str, arguments: &[&str], payload: Option<&[u8]>) -> Self {
        Self {
            name: name.into(),
            arguments: arguments.iter().map(|one| (*one).into()).collect(),
            access: HttpAccess::ALL,
            source: String::new(),
            payload: payload.map(<[u8]>::to_vec),
            context: None,
        }
    }
    /// Nobody waits for the answer any more: it was cancelled, its time is over, or the plugin ends.
    pub fn is_over(&self) -> bool {
        self.context.as_ref().is_some_and(|context| {
            context.cancellation.is_cancelled() || Instant::now() >= context.deadline.get()
        })
    }
    /// When the time of the call is over, as far as is known now: it may move later. For what has to answer in part
    /// before that.
    pub fn deadline(&self) -> Instant {
        self.context.as_ref().map_or_else(
            || Instant::now() + Duration::from_secs(3600),
            |context| context.deadline.get(),
        )
    }
    /// Tells the caller how much of the work is done. It is sent once a second at most.
    pub fn progress(&self, done: usize, all: usize) {
        if let Some(context) = &self.context {
            context.progress.update(done, all);
        }
    }
}

/// What a call ends with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    /// As of HTTP.
    pub status: u16,
    pub format: &'static str,
    /// Seconds since the epoch until which the answer may be used again. Zero: only once.
    pub expires: u64,
    pub body: Vec<u8>,
}

impl Answer {
    /// JSON that is good for `seconds`.
    pub fn json(body: impl Into<Vec<u8>>, seconds: u64) -> Self {
        Self {
            status: 200,
            format: JSON,
            expires: match seconds {
                0 => 0,
                seconds => now().saturating_add(seconds),
            },
            body: body.into(),
        }
    }
    /// A table that is good for `seconds`, which it says itself too: see [`function_table`](crate::function_table).
    pub fn table(json: JsonWriter, seconds: u64) -> Self {
        let expires = now().saturating_add(seconds);
        let body = finalize_with_expiry(json, i64::try_from(expires).unwrap_or(i64::MAX));
        Self {
            expires,
            ..Self::json(body, 0)
        }
    }
    /// The error answer of every Function: `{"status": ..., "errorMessage": ...}`.
    pub fn error(status: u16, message: &str) -> Self {
        let mut json = JsonWriter::new(JsonOptions::MINIFY);
        json.member_add_int64("status", status.into());
        json.member_add_string("errorMessage", message);
        Self {
            status,
            ..Self::json(json.finalize(), 0)
        }
    }
}

fn now() -> u64 {
    nd_base::now_s().cast_unsigned()
}

/// Returns when the time of a call is over. The deadline may move meanwhile.
async fn over(of: CallDeadline) {
    loop {
        let at = of.get();
        if Instant::now() >= at {
            return;
        }
        tokio::time::sleep_until(at.into()).await;
    }
}

/// What all Functions share.
struct Shop {
    workers: Arc<Semaphore>,
    hanging: AtomicUsize,
    /// Ends the program, for a reason.
    give_up: Box<dyn Fn(String) + Send + Sync>,
}

/// What the function of one call does.
enum Work {
    Waits,
    /// It has the place of a worker, until this is dropped.
    Runs {
        _place: OwnedSemaphorePermit,
    },
    /// It goes on, but another has its place.
    Late,
    /// So for long that nobody expects it to return.
    Hangs,
    Returned,
}

type SharedWork = Arc<Mutex<Work>>;

fn lock(work: &SharedWork) -> MutexGuard<'_, Work> {
    work.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shop {
    fn returned(&self, work: &SharedWork) {
        let before = std::mem::replace(&mut *lock(work), Work::Returned);
        if matches!(before, Work::Hangs) {
            self.hanging.fetch_sub(1, Relaxed);
        }
    }

    /// Looks what becomes of a function whose call is over.
    async fn look_after(self: Arc<Self>, name: String, work: SharedWork) {
        tokio::time::sleep(GRACE).await;
        {
            let mut work = lock(&work);
            if !matches!(*work, Work::Runs { .. }) {
                return;
            }
            // this gives the place back
            *work = Work::Late;
        }
        tracing::error!(
            "the Function {name} is stuck: it goes on {} seconds after the end of its call",
            GRACE.as_secs()
        );

        tokio::time::sleep(HOPELESS - GRACE).await;
        let hanging = {
            let mut work = lock(&work);
            if !matches!(*work, Work::Late) {
                return;
            }
            *work = Work::Hangs;
            self.hanging.fetch_add(1, Relaxed) + 1
        };
        if hanging > MOST_HANGING {
            (self.give_up)(format!(
                "{hanging} calls of Functions hang, the last one of {name}"
            ));
        }
    }
}

struct Answering {
    answer: Arc<Handler>,
    shop: Arc<Shop>,
}

impl Answering {
    async fn answer(&self, context: FunctionCallContext, call: &FunctionCall) -> Answer {
        let cancelled = context.cancellation.clone();
        let deadline = context.deadline.clone();
        let too_late = || Answer::error(504, "the Function took too long");
        let (answer, shop) = (self.answer.clone(), self.shop.clone());
        let state = Arc::new(Mutex::new(Work::Waits));
        let own_state = state.clone();
        let call_ = Call {
            name: call.name.clone(),
            arguments: call.args.clone(),
            access: call.access.unwrap_or_default(),
            source: call.source.clone().unwrap_or_default(),
            payload: call.payload.clone(),
            context: Some(context),
        };
        let work = async move {
            let Ok(permit) = shop.workers.clone().acquire_owned().await else {
                return Answer::error(503, "the plugin ends");
            };
            *lock(&own_state) = Work::Runs { _place: permit };
            let work = tokio::task::spawn_blocking(move || {
                let answer = std::panic::catch_unwind(AssertUnwindSafe(|| answer(&call_)));
                shop.returned(&own_state);
                answer.unwrap_or_else(|_| Answer::error(500, "the Function failed"))
            });
            let failed = |_| Answer::error(500, "the Function failed");
            work.await.unwrap_or_else(failed)
        };
        // When the call is over first, this drops `work`. One that still waits for a place then never runs. One that runs
        // goes on, since nothing can stop its thread; its answer is lost, and `look_after` cares for its place.
        let early = tokio::select! {
            // First whether the call is over: a function that saw it may have returned with half of its work.
            biased;
            () = cancelled.cancelled() => Answer::error(499, "the call was cancelled"),
            () = over(deadline.clone()) => {
                // the function that answers sees it at its next look
                cancelled.cancel();
                too_late()
            }
            answer = work => {
                // the timer of `over` can be a little late
                if Instant::now() < deadline.get() {
                    return answer;
                }
                return too_late();
            }
        };
        tokio::spawn(self.shop.clone().look_after(call.name.clone(), state));
        early
    }
}

#[async_trait]
impl ResultHandler for Answering {
    async fn on_call(&self, context: FunctionCallContext, call: &FunctionCall) -> FunctionResult {
        let answer = self.answer(context, call).await;
        FunctionResult {
            transaction: call.transaction.clone(),
            status: answer.status.into(),
            format: answer.format.into(),
            expires: answer.expires,
            payload: answer.body,
        }
    }
}

/// The way of the runtime to stdout: what it writes goes out whole when it flushes, which is after each message.
struct Messages {
    output: Arc<Output>,
    message: Vec<u8>,
}

impl AsyncWrite for Messages {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.message.extend_from_slice(bytes);
        Poll::Ready(Ok(bytes.len()))
    }
    fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        let message = std::mem::take(&mut self.message);
        if !message.is_empty() {
            self.output.send(&message);
        }
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

/// Pieces of stdin. `None` is the end.
type Pieces = UnboundedReceiver<Option<Vec<u8>>>;

/// stdin, as the runtime of Functions wants it.
struct Input {
    pieces: Pieces,
    piece: Vec<u8>,
    used: usize,
    ended: bool,
}

impl Input {
    fn new(pieces: Pieces) -> Self {
        Self {
            pieces,
            piece: Vec::new(),
            used: 0,
            ended: false,
        }
    }
}

impl AsyncRead for Input {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        to: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        while self.used >= self.piece.len() && !self.ended {
            match self.pieces.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Some(piece))) => {
                    self.piece = piece;
                    self.used = 0;
                }
                Poll::Ready(_) => self.ended = true,
            }
        }
        let left = self.piece.get(self.used..).unwrap_or_default();
        let count = left.len().min(to.remaining());
        to.put_slice(left.get(..count).unwrap_or_default());
        self.used += count;
        Poll::Ready(Ok(()))
    }
}

/// Functions that are answered.
pub(crate) struct Serving {
    /// Ends what the runtime reads: it finishes the calls that are under way.
    pub finish: Box<dyn Fn()>,
    /// Hears when it finished.
    pub finished: mpsc::Receiver<()>,
}

/// Offers the Functions, and answers on a thread of its own until stdin ends or the daemon says so. That ends the program.
pub(crate) fn start(
    program: &'static str,
    functions: Functions,
    output: Arc<Output>,
    stop: Arc<Stop>,
    give_up: impl Fn(String) + Send + Sync + 'static,
) -> io::Result<Serving> {
    let (feed, pieces) = unbounded_channel();
    let from_stdin = feed.clone();
    input::read_stdin(move |piece| from_stdin.send(piece.map(<[u8]>::to_vec)).is_ok())?;
    let (ended, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("FUNCTIONS".into())
        .spawn(move || {
            if let Err(error) = serve(program, functions, pieces, &output, give_up) {
                tracing::error!("cannot serve Functions: {error}");
            }
            // also when the daemon closed stdin
            stop.set();
            let _ = ended.send(());
        })?;
    let finish = move || {
        let _ = feed.send(None);
    };
    Ok(Serving {
        finish: Box::new(finish),
        finished,
    })
}

fn serve(
    program: &str,
    functions: Functions,
    pieces: Pieces,
    output: &Arc<Output>,
    give_up: impl Fn(String) + Send + Sync + 'static,
) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .thread_name("FUNCTION")
        .build()?;
    let messages = Messages {
        output: output.clone(),
        message: Vec::new(),
    };
    let shop = Arc::new(Shop {
        workers: Arc::new(Semaphore::new(functions.workers.max(1))),
        hanging: AtomicUsize::new(0),
        give_up: Box::new(give_up),
    });
    let mut plugin = PluginRuntime::with_streams(program, Input::new(pieces), messages).embedded();
    for function in functions.all {
        output.add(|out| function.declare(out));
        let answering = Answering {
            answer: function.answer,
            shop: shop.clone(),
        };
        plugin.register_undeclared_handler(function.name, answering);
    }
    output.flush();
    let result = runtime.block_on(plugin.run());
    // one that still answers is not waited for
    runtime.shutdown_background();
    result.map_err(|error| io::Error::other(error.to_string()))
}

#[cfg(test)]
mod tests;
