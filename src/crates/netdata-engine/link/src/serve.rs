//! The serving side of a link: what wraps the routes the caller gave.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tonic::codegen::{Service, http};

use crate::call::{REQUEST_ID_KEY, RequestId};

const DEADLINE_MESSAGE: &str = "the deadline of the call passed";

/// The routes a link serves, with two additions for every call:
///
/// - the handler gets a [`RequestId`] in the request's extensions: the one
///   the caller sent when it is a UUID, otherwise a new one;
/// - a call whose `grpc-timeout` passes is ended with `DEADLINE_EXCEEDED`,
///   whether the handler has answered yet or is in the middle of a response
///   stream. tonic only bounds the time to the response headers, and answers
///   that with `CANCELLED`, which a caller cannot tell from a cancelled call.
#[derive(Clone)]
pub(crate) struct Serving {
    routes: tonic::service::Routes,
}

impl Serving {
    pub(crate) fn new(routes: tonic::service::Routes) -> Serving {
        Serving {
            routes: routes.prepare(),
        }
    }
}

impl Service<http::Request<tonic::body::Body>> for Serving {
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = tonic::codegen::BoxFuture<Self::Response, Infallible>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Service::<http::Request<tonic::body::Body>>::poll_ready(&mut self.routes, cx)
    }

    fn call(&mut self, mut request: http::Request<tonic::body::Body>) -> Self::Future {
        let id = request_id(request.headers_mut());
        request.extensions_mut().insert(id);

        // tonic's own timer starts after this call returns, so this deadline
        // is never later than tonic's, and fires first.
        let deadline = grpc_timeout(request.headers())
            .and_then(|timeout| tokio::time::Instant::now().checked_add(timeout));

        let response = self.routes.call(request);
        let Some(deadline) = deadline else {
            return Box::pin(response);
        };

        Box::pin(async move {
            tokio::select! {
                biased;
                response = response => {
                    let response = response?;
                    Ok(response.map(|body| {
                        tonic::body::Body::new(DeadlineBody::new(body, deadline, id))
                    }))
                }
                // Dropping the response future drops the handler.
                _ = tokio::time::sleep_until(deadline) => {
                    tracing::debug!(request_id = %id, "the deadline passed before the answer");
                    Ok(tonic::Status::deadline_exceeded(DEADLINE_MESSAGE).into_http())
                }
            }
        })
    }
}

/// The caller's request id when it is a UUID, otherwise a new one. The
/// header is rewritten to match, so a handler that reads the metadata sees
/// the same id as the extension.
fn request_id(headers: &mut http::HeaderMap) -> RequestId {
    let sent = headers
        .get(REQUEST_ID_KEY)
        .and_then(|value| value.to_str().ok())
        .and_then(RequestId::parse);

    let id = match sent {
        Some(id) => id,
        None => {
            let id = RequestId::new();
            tracing::trace!(request_id = %id, "a call came without a usable request id");
            id
        }
    };

    headers.insert(REQUEST_ID_KEY, id.header_value());
    id
}

/// The `grpc-timeout` of a request, as gRPC over HTTP/2 defines it: at most
/// eight digits and a unit. Anything else counts as no timeout, as in tonic.
pub(crate) fn grpc_timeout(headers: &http::HeaderMap) -> Option<Duration> {
    let value = headers.get("grpc-timeout")?.to_str().ok()?;
    if value.is_empty() || value.len() > 9 {
        return None;
    }

    let (digits, unit) = value.split_at(value.len() - 1);
    let n: u64 = digits.parse().ok()?;

    let timeout = match unit {
        "H" => Duration::from_secs(n * 3600),
        "M" => Duration::from_secs(n * 60),
        "S" => Duration::from_secs(n),
        "m" => Duration::from_millis(n),
        "u" => Duration::from_micros(n),
        "n" => Duration::from_nanos(n),
        _ => return None,
    };

    Some(timeout)
}

/// A response body that ends with `DEADLINE_EXCEEDED` trailers when the
/// deadline passes, and drops the handler's body, so its stream stops.
struct DeadlineBody {
    // None once the body ended.
    inner: Option<tonic::body::Body>,
    sleep: Pin<Box<tokio::time::Sleep>>,
    id: RequestId,
}

impl DeadlineBody {
    fn new(
        inner: tonic::body::Body,
        deadline: tokio::time::Instant,
        id: RequestId,
    ) -> DeadlineBody {
        DeadlineBody {
            inner: Some(inner),
            sleep: Box::pin(tokio::time::sleep_until(deadline)),
            id,
        }
    }
}

impl hyper::body::Body for DeadlineBody {
    type Data = tonic::codegen::Bytes;
    type Error = tonic::Status;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let Some(inner) = this.inner.as_mut() else {
            return Poll::Ready(None);
        };

        // The deadline goes first, so a handler that always has a message
        // ready still ends on time.
        if this.sleep.as_mut().poll(cx).is_ready() {
            this.inner = None;
            tracing::debug!(request_id = %this.id, "the deadline passed during the response");

            let mut trailers = http::HeaderMap::new();
            let status = tonic::Status::deadline_exceeded(DEADLINE_MESSAGE);
            if status.add_header(&mut trailers).is_err() {
                unreachable!("a fixed status always makes valid headers");
            }
            return Poll::Ready(Some(Ok(hyper::body::Frame::trailers(trailers))));
        }

        let frame = ready!(Pin::new(inner).poll_frame(cx));
        let ended = match &frame {
            None => true,
            Some(Ok(frame)) => frame.is_trailers(),
            Some(Err(_)) => false,
        };
        if ended {
            this.inner = None;
        }

        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.inner
            .as_ref()
            .is_none_or(hyper::body::Body::is_end_stream)
    }
}
