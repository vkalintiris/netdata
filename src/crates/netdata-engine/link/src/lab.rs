//! The lab service: a gRPC service for tests and for the development probe.
//! It belongs to no engine; it exists to exercise links. The schema is
//! `proto/lab.proto`.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use crate::{CallError, Caller, Deadline, Direction, Manager, Repeat, RequestId};

/// Messages and the client and server of the lab service, generated from
/// `proto/lab.proto`.
pub mod pb {
    include!("generated/netdata.engine.lab.v1.rs");
}

/// The handlers of the lab service.
///
/// It counts the `Hold` handlers and the delayed `Echo` handlers that are
/// running, so a test can see that a cancelled call's handler ended, and the
/// `Count` messages it made, so a test can see a handler stop producing. It
/// keeps the request id of every `Echo` and `Fail` handler that started, so
/// a test can see how many times a call ran and with which id, and the
/// outcome of every call an `Ask` task made.
#[derive(Debug, Clone)]
pub struct LabService {
    holds: Arc<tokio::sync::watch::Sender<usize>>,
    delayed_echoes: Arc<tokio::sync::watch::Sender<usize>>,
    counted: Arc<AtomicU64>,
    request_ids: Arc<Mutex<Vec<RequestId>>>,
    asked: Arc<tokio::sync::watch::Sender<Vec<pb::Asked>>>,
}

impl Default for LabService {
    fn default() -> LabService {
        LabService::new()
    }
}

impl LabService {
    pub fn new() -> LabService {
        LabService {
            holds: Arc::new(tokio::sync::watch::channel(0).0),
            delayed_echoes: Arc::new(tokio::sync::watch::channel(0).0),
            counted: Arc::new(AtomicU64::new(0)),
            request_ids: Arc::new(Mutex::new(Vec::new())),
            asked: Arc::new(tokio::sync::watch::channel(Vec::new()).0),
        }
    }

    /// The number of `Hold` handlers running now.
    pub fn holds(&self) -> tokio::sync::watch::Receiver<usize> {
        self.holds.subscribe()
    }

    /// The number of `Echo` handlers waiting out their delay now.
    pub fn delayed_echoes(&self) -> tokio::sync::watch::Receiver<usize> {
        self.delayed_echoes.subscribe()
    }

    /// The `Count` messages made so far, by all calls.
    pub fn counted(&self) -> u64 {
        self.counted.load(Ordering::Relaxed)
    }

    /// The request ids of the `Echo` and `Fail` handlers that started, in
    /// order. A handler without a request id is not counted.
    pub fn request_ids(&self) -> Vec<RequestId> {
        self.request_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The outcomes of the calls of every `Ask` task, in order.
    pub fn asked(&self) -> tokio::sync::watch::Receiver<Vec<pb::Asked>> {
        self.asked.subscribe()
    }

    fn started(&self, id: Option<RequestId>) {
        if let Some(id) = id {
            let mut ids = self.request_ids.lock().unwrap_or_else(|e| e.into_inner());
            ids.push(id);
        }
    }

    /// The service, ready to add to [`crate::Services`]. tonic's own limit
    /// on a received message is lifted: the link refuses what can never fit
    /// its part.
    pub fn server(&self) -> pb::lab_server::LabServer<LabService> {
        pb::lab_server::LabServer::new(self.clone()).max_decoding_message_size(usize::MAX)
    }

    /// Services holding only this one, offered to any caller: it is a lab.
    pub fn services(&self) -> crate::Services {
        crate::Services::new().add(crate::Callers::Any, self.server())
    }
}

/// Counts one running handler for as long as it lives.
struct Running(Arc<tokio::sync::watch::Sender<usize>>);

impl Running {
    fn start(count: &Arc<tokio::sync::watch::Sender<usize>>) -> Running {
        count.send_modify(|n| *n += 1);
        Running(count.clone())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

fn caller_message(caller: &Caller) -> pb::Caller {
    let direction = match caller.direction {
        Direction::Accepted => pb::caller::Direction::Child,
        Direction::Dialled => pb::caller::Direction::Parent,
    };

    pb::Caller {
        machine_guid: caller.machine_guid.clone(),
        hostname: caller.hostname.clone(),
        direction: direction as i32,
        origin: caller.origin.clone(),
        passed: caller.passed,
    }
}

#[tonic::async_trait]
impl pb::lab_server::Lab for LabService {
    async fn echo(
        &self,
        request: tonic::Request<pb::EchoRequest>,
    ) -> Result<tonic::Response<pb::EchoReply>, tonic::Status> {
        let caller = request.extensions().get::<Caller>().map(caller_message);
        let id = request.extensions().get::<RequestId>().copied();
        let request_id = match id {
            Some(id) => id.to_string(),
            None => String::new(),
        };
        let deadline_left_ms = request.extensions().get::<Deadline>().map(|deadline| {
            let left = deadline
                .0
                .saturating_duration_since(tokio::time::Instant::now());
            u64::try_from(left.as_millis()).unwrap_or(u64::MAX)
        });
        self.started(id);
        let pb::EchoRequest { payload, delay_ms } = request.into_inner();

        // Dropping this future (a cancelled call, a deadline) ends the wait.
        if delay_ms > 0 {
            let _running = Running::start(&self.delayed_echoes);
            tokio::time::sleep(Duration::from_millis(u64::from(delay_ms))).await;
        }

        let reply = pb::EchoReply {
            payload,
            caller,
            request_id,
            deadline_left_ms,
        };

        Ok(tonic::Response::new(reply))
    }

    type CountStream = CountStream;

    async fn count(
        &self,
        request: tonic::Request<pb::CountRequest>,
    ) -> Result<tonic::Response<CountStream>, tonic::Status> {
        let pb::CountRequest {
            count,
            size,
            pause_ms,
        } = request.into_inner();

        let pause = match pause_ms {
            0 => None,
            ms => Some(Duration::from_millis(u64::from(ms))),
        };
        let stream = CountStream {
            next: 0,
            count,
            payload: prost::bytes::Bytes::from(vec![0u8; size as usize]),
            pause,
            sleep: None,
            counted: self.counted.clone(),
        };

        Ok(tonic::Response::new(stream))
    }

    type HoldStream = HoldStream;

    async fn hold(
        &self,
        _request: tonic::Request<pb::HoldRequest>,
    ) -> Result<tonic::Response<HoldStream>, tonic::Status> {
        let stream = HoldStream {
            sent: false,
            _running: Running::start(&self.holds),
        };

        Ok(tonic::Response::new(stream))
    }

    async fn fail(
        &self,
        request: tonic::Request<pb::FailRequest>,
    ) -> Result<tonic::Response<pb::FailReply>, tonic::Status> {
        self.started(request.extensions().get::<RequestId>().copied());
        let pb::FailRequest { code, message } = request.into_inner();

        // Codes outside the gRPC range become UNKNOWN, as on the wire.
        let code = tonic::Code::from(i32::try_from(code).unwrap_or(i32::MAX));
        Err(tonic::Status::new(code, message))
    }

    async fn ask(
        &self,
        request: tonic::Request<pb::AskRequest>,
    ) -> Result<tonic::Response<pb::AskReply>, tonic::Status> {
        let Some(manager) = request.extensions().get::<Manager>().cloned() else {
            return Err(tonic::Status::failed_precondition(
                "the link of this call has no manager",
            ));
        };
        let pb::AskRequest {
            target,
            within_ms,
            again_after_ms,
        } = request.into_inner();
        let within = Duration::from_millis(u64::from(within_ms));
        let record = self.asked.clone();

        // A task of its own: the session drops this handler when the link
        // closes, while the task, and the manager it holds, run on.
        let task = tokio::spawn(async move {
            let mut asked = Vec::new();

            let first = ask_once(&manager, &target, within).await;
            record.send_modify(|all| all.push(first.clone()));
            asked.push(first);

            if again_after_ms > 0 {
                tokio::time::sleep(Duration::from_millis(u64::from(again_after_ms))).await;
                let second = ask_once(&manager, &target, within).await;
                record.send_modify(|all| all.push(second.clone()));
                asked.push(second);
            }
            asked
        });

        match task.await {
            Ok(asked) => Ok(tonic::Response::new(pb::AskReply { asked })),
            Err(err) => Err(tonic::Status::internal(format!(
                "the ask task failed: {err}"
            ))),
        }
    }
}

/// One `Echo` at `target` through `manager`, as an `Ask` task makes it.
async fn ask_once(manager: &Manager, target: &str, within: Duration) -> pb::Asked {
    let started = tokio::time::Instant::now();
    let outcome = manager
        .call(target, within, Repeat::NotDelivered, |channel| async move {
            let request = pb::EchoRequest {
                payload: prost::bytes::Bytes::from_static(b"asked"),
                delay_ms: 1,
            };
            pb::lab_client::LabClient::new(channel)
                .max_decoding_message_size(usize::MAX)
                .echo(request)
                .await
        })
        .await;
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let (outcome, payload) = match outcome {
        Ok(reply) => ("ok", reply.into_inner().payload),
        Err(err) => (outcome_name(&err), Default::default()),
    };
    pb::Asked {
        outcome: outcome.to_owned(),
        payload,
        elapsed_ms,
    }
}

fn outcome_name(err: &CallError) -> &'static str {
    match err {
        CallError::LinkLost => "link_lost",
        CallError::Unreachable => "unreachable",
        CallError::Refused(_) => "refused",
        CallError::DeadlineExceeded => "deadline_exceeded",
        CallError::Cancelled => "cancelled",
        CallError::Unimplemented => "unimplemented",
        CallError::Service(_) => "service",
    }
}

/// The messages of one `Count` call, made as the session asks for them, so a
/// caller that stops reading stops the handler too.
pub struct CountStream {
    next: u64,
    count: u64,
    payload: prost::bytes::Bytes,
    pause: Option<Duration>,
    // The pause before the next message, once started.
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    counted: Arc<AtomicU64>,
}

impl tokio_stream::Stream for CountStream {
    type Item = Result<pb::CountChunk, tonic::Status>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.next >= this.count {
            return Poll::Ready(None);
        }

        if this.next > 0
            && let Some(pause) = this.pause
        {
            let sleep = this
                .sleep
                .get_or_insert_with(|| Box::pin(tokio::time::sleep(pause)));
            if sleep.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            this.sleep = None;
        }

        let chunk = pb::CountChunk {
            seq: this.next,
            payload: this.payload.clone(),
        };
        this.next += 1;
        this.counted.fetch_add(1, Ordering::Relaxed);

        Poll::Ready(Some(Ok(chunk)))
    }
}

/// The one message of a `Hold` call, then nothing until the caller cancels
/// and the session drops the stream.
pub struct HoldStream {
    sent: bool,
    _running: Running,
}

impl tokio_stream::Stream for HoldStream {
    type Item = Result<pb::HoldChunk, tonic::Status>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.sent {
            // Nothing wakes this stream again; the session drops it when the
            // caller cancels.
            return Poll::Pending;
        }
        this.sent = true;

        Poll::Ready(Some(Ok(pb::HoldChunk {})))
    }
}
