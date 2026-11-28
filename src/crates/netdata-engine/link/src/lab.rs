//! The lab service: a gRPC service for tests and for the development probe.
//! It belongs to no engine; it exists to exercise links. The schema is
//! `proto/lab.proto`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use crate::{Caller, Direction};

/// Messages and the client and server of the lab service, generated from
/// `proto/lab.proto`.
pub mod pb {
    include!("generated/netdata.engine.lab.v1.rs");
}

/// The handlers of the lab service.
///
/// It counts the `Hold` handlers that are running, so a test can see that a
/// cancelled call's handler ended.
#[derive(Debug, Clone)]
pub struct LabService {
    holds: Arc<tokio::sync::watch::Sender<usize>>,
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
        }
    }

    /// The number of `Hold` handlers running now.
    pub fn holds(&self) -> tokio::sync::watch::Receiver<usize> {
        self.holds.subscribe()
    }

    /// The service, ready to add to a link's routes.
    pub fn server(&self) -> pb::lab_server::LabServer<LabService> {
        pb::lab_server::LabServer::new(self.clone())
    }

    /// Routes holding only this service.
    pub fn routes(&self) -> tonic::service::Routes {
        tonic::service::Routes::new(self.server())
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
    }
}

#[tonic::async_trait]
impl pb::lab_server::Lab for LabService {
    async fn echo(
        &self,
        request: tonic::Request<pb::EchoRequest>,
    ) -> Result<tonic::Response<pb::EchoReply>, tonic::Status> {
        let caller = request.extensions().get::<Caller>().map(caller_message);
        let reply = pb::EchoReply {
            payload: request.into_inner().payload,
            caller,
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
        };

        Ok(tonic::Response::new(stream))
    }

    type HoldStream = HoldStream;

    async fn hold(
        &self,
        _request: tonic::Request<pb::HoldRequest>,
    ) -> Result<tonic::Response<HoldStream>, tonic::Status> {
        self.holds.send_modify(|n| *n += 1);
        let stream = HoldStream {
            sent: false,
            holds: self.holds.clone(),
        };

        Ok(tonic::Response::new(stream))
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

        Poll::Ready(Some(Ok(chunk)))
    }
}

/// The one message of a `Hold` call, then nothing until the caller cancels
/// and the session drops the stream.
pub struct HoldStream {
    sent: bool,
    holds: Arc<tokio::sync::watch::Sender<usize>>,
}

impl Drop for HoldStream {
    fn drop(&mut self) {
        self.holds.send_modify(|n| *n -= 1);
    }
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
