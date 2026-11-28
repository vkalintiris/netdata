//! The caller's side of a link: the channel generated clients call through.

use std::sync::Arc;
use std::task::{Context, Poll};

use tonic::codegen::{Service, http};

use crate::call::{LinkClosed, REQUEST_ID_KEY, RequestId};
use crate::link::Shared;

/// A gRPC channel whose calls are served by the far engine. Cloneable; works
/// with any generated client. It adds the metadata key [`REQUEST_ID_KEY`],
/// a new UUID, to every call that has none. Calls fail once the link is
/// closed; the channel never reconnects.
#[derive(Clone)]
pub struct LinkChannel {
    inner: tonic::transport::Channel,
    shared: Arc<Shared>,
    // The inner channel can no longer take calls; they fail as on a closed
    // link, since none of them would be sent.
    broken: bool,
}

impl std::fmt::Debug for LinkChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkChannel")
            .field("closed", &self.shared.is_closed())
            .finish_non_exhaustive()
    }
}

impl LinkChannel {
    pub(crate) fn new(inner: tonic::transport::Channel, shared: Arc<Shared>) -> LinkChannel {
        LinkChannel {
            inner,
            shared,
            broken: false,
        }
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

        let key = http::HeaderName::from_static(REQUEST_ID_KEY);
        let headers = request.headers_mut();
        if !headers.contains_key(&key) {
            headers.insert(key, RequestId::new().header_value());
        }

        let response = self.inner.call(request);
        Box::pin(async move { response.await.map_err(Into::into) })
    }
}
