//! The caller's side of a link: the channel generated clients call through.

use std::sync::Arc;
use std::task::{Context, Poll};

use tonic::codegen::{Service, http};

use crate::account::Parts;
use crate::call::{
    GRPC_TIMEOUT_KEY, LinkClosed, REQUEST_ID_KEY, RequestId, TARGET_KEY, grpc_timeout_value,
};
use crate::limit::{Limited, Refusal, Way};
use crate::link::Shared;

/// A gRPC channel whose calls go over one link. Cloneable; works with any
/// generated client. It adds two metadata keys to every call that has none:
/// [`REQUEST_ID_KEY`], a new UUID, and [`TARGET_KEY`], the node the channel
/// was made for (the far node of the link, or a node behind it). Calls fail
/// once the link is closed; the channel never reconnects.
///
/// The channel that [`crate::Manager::call`] gives an attempt adds the
/// request id of that call instead of a new one, and a `grpc-timeout` of
/// the time the call has left, to every call that has none of its own.
///
/// The messages of its calls are charged to the link's parts of the
/// engine's accounts (one for what it sends, one for what it receives), and
/// wait while there is no room. A message larger than
/// the part, sent or received, ends its call with `RESOURCE_EXHAUSTED`. The
/// caller reads it as the status of the call (`CallError::Service`),
/// whichever end refused it. The link stays.
#[derive(Clone)]
pub struct LinkChannel {
    inner: tonic::transport::Channel,
    shared: Arc<Shared>,
    // The link's parts of the engine's accounts; none for a channel that
    // passes calls on, whose bodies carry no account.
    parts: Option<Parts>,
    // The machine GUID of the node the calls are for.
    target: http::HeaderValue,
    // The inner channel can no longer take calls; they fail as on a closed
    // link, since none of them would be sent.
    broken: bool,
    // The call of the manager this channel was given to.
    call: Option<CallScope>,
}

/// What a channel of [`crate::Manager::call`] adds to its calls.
#[derive(Debug, Clone, Copy)]
struct CallScope {
    id: RequestId,
    deadline: tokio::time::Instant,
}

impl std::fmt::Debug for LinkChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkChannel")
            .field("target", &self.target)
            .field("closed", &self.shared.is_closed())
            .finish_non_exhaustive()
    }
}

impl LinkChannel {
    pub(crate) fn new(
        inner: tonic::transport::Channel,
        shared: Arc<Shared>,
        parts: Parts,
        target: http::HeaderValue,
    ) -> LinkChannel {
        LinkChannel {
            inner,
            shared,
            parts: Some(parts),
            target,
            broken: false,
            call: None,
        }
    }

    /// This channel for one call of the manager: its calls carry `id` and
    /// the time left until `deadline`, unless they have their own.
    pub(crate) fn for_call(mut self, id: RequestId, deadline: tokio::time::Instant) -> LinkChannel {
        self.call = Some(CallScope { id, deadline });
        self
    }

    /// This channel for calls an engine passes on: their bodies go as they
    /// came, with no account and no check of their messages.
    pub(crate) fn passing(mut self) -> LinkChannel {
        self.parts = None;
        self
    }

    fn sendable(&self) -> bool {
        !self.broken && !self.shared.is_closed()
    }
}

impl Service<http::Request<tonic::body::Body>> for LinkChannel {
    type Response = http::Response<tonic::body::Body>;
    type Error = tonic::codegen::StdError;
    type Future = tonic::codegen::BoxFuture<Self::Response, Self::Error>;

    // Never an error: generated clients turn an error here into a status
    // without its source, which the classification could not recognise.
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        if !self.sendable() {
            return Poll::Ready(Ok(()));
        }

        match self.inner.poll_ready(cx) {
            Poll::Ready(Err(err)) => {
                tracing::debug!("the link's gRPC channel failed: {err}");
                self.broken = true;
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Pending => Poll::Pending,
        }
    }

    fn call(&mut self, mut request: http::Request<tonic::body::Body>) -> Self::Future {
        if !self.sendable() {
            return Box::pin(std::future::ready(Err(LinkClosed.into())));
        }

        let headers = request.headers_mut();
        if !headers.contains_key(REQUEST_ID_KEY) {
            let id = match &self.call {
                Some(call) => call.id,
                None => RequestId::new(),
            };
            headers.insert(REQUEST_ID_KEY, id.header_value());
        }
        if let Some(call) = &self.call
            && !headers.contains_key(GRPC_TIMEOUT_KEY)
        {
            let left = call
                .deadline
                .saturating_duration_since(tokio::time::Instant::now());
            headers.insert(GRPC_TIMEOUT_KEY, grpc_timeout_value(left));
        }
        if !headers.contains_key(TARGET_KEY) {
            headers.insert(TARGET_KEY, self.target.clone());
        }

        let Some(parts) = self.parts.clone() else {
            let response = self.inner.call(request);
            return Box::pin(async move { response.await.map_err(Into::into) });
        };

        // A request that refuses its own message makes the refusal here,
        // and the call's answer becomes its status: before the response it
        // is the response, after it the response body ends with it. The
        // reset that hyper sends for the failed request body would
        // otherwise reach the caller as a lost link.
        let refusal = Refusal::default();
        let sending = parts.sent;
        let request = request.map(|body| {
            tonic::body::Body::new(Limited::request(body, sending, Way::Send, refusal.clone()))
        });
        let response = self.inner.call(request);
        let lost = self.shared.stopped();

        Box::pin(async move {
            let response = tokio::select! {
                biased;
                _ = refusal.made() => None,
                response = response => Some(response),
            };

            match (response, refusal.status()) {
                (_, Some(status)) => Ok(status.into_http()),
                (Some(Ok(response)), None) => Ok(response.map(|body| {
                    let body =
                        Limited::response(body, parts.received, Way::Receive, refusal, Some(lost));
                    tonic::body::Body::new(body)
                })),
                (Some(Err(err)), None) => Err(err.into()),
                (None, None) => unreachable!("the refusal is made before it is signalled"),
            }
        })
    }
}
