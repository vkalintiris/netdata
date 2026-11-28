//! The largest message of a link. Every body a link sends or receives passes
//! through [`Limited`], which follows the gRPC framing as the frames go by
//! (a flag byte and a big-endian length of four bytes before each message)
//! and refuses a message by the length its prefix states, at its first
//! bytes. Nothing is held: a frame passes as it came. When a refused message
//! starts inside a frame, the complete messages before it are copied out, so
//! the memory of the refused message is freed at once.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, ready};

use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

/// Which way a body's messages go, for the text of a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Way {
    Send,
    Receive,
}

/// Where a body is in the gRPC framing, across its frames.
#[derive(Debug, Default)]
pub(crate) struct Framing {
    // Bytes of the current prefix seen so far; zero between messages.
    prefix: u8,
    // The length the current prefix states, as far as it was read.
    length: u32,
    // Bytes of the current message still to come.
    left: u32,
}

/// A message above the limit, found in one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Oversized {
    /// The bytes of the frame before the refused message's prefix: the
    /// complete messages before it. Zero when its prefix started in an
    /// earlier frame.
    pub(crate) at: usize,
    /// The length its prefix states.
    pub(crate) length: u32,
}

impl Framing {
    /// Follows `data`, the next frame of the body. Returns the first message
    /// whose stated length is above `limit`; the framing is not used again
    /// after that.
    pub(crate) fn scan(&mut self, data: &[u8], limit: u32) -> Option<Oversized> {
        // A prefix that started in an earlier frame has nothing of it here
        // to keep.
        let mut start = 0;
        let mut at = 0;

        while at < data.len() {
            if self.left > 0 {
                let take = (data.len() - at).min(self.left as usize);
                at += take;
                self.left -= take as u32;
                continue;
            }

            if self.prefix == 0 {
                start = at;
            } else {
                self.length = (self.length << 8) | u32::from(data[at]);
            }
            self.prefix += 1;
            at += 1;

            if self.prefix == 5 {
                if self.length > limit {
                    return Some(Oversized {
                        at: start,
                        length: self.length,
                    });
                }
                self.left = self.length;
                self.prefix = 0;
                self.length = 0;
            }
        }
        None
    }
}

/// A refusal of one call, made by one of its bodies and seen by the others.
#[derive(Debug, Clone, Default)]
pub(crate) struct Refusal(Arc<Shared>);

#[derive(Debug, Default)]
struct Shared {
    // Set before the token is cancelled.
    message: OnceLock<String>,
    token: CancellationToken,
}

impl Refusal {
    fn refuse(&self, status: &tonic::Status) {
        let _ = self.0.message.set(status.message().to_owned());
        self.0.token.cancel();
    }

    /// The status of the refusal, once it was made.
    pub(crate) fn status(&self) -> Option<tonic::Status> {
        let message = self.0.message.get()?;
        Some(tonic::Status::resource_exhausted(message.clone()))
    }

    /// Resolves once the refusal is made.
    pub(crate) fn made(&self) -> WaitForCancellationFutureOwned {
        self.0.token.clone().cancelled_owned()
    }
}

/// The status of a refused message.
fn refused(way: Way, length: u32, limit: u32) -> tonic::Status {
    let verb = match way {
        Way::Send => "send",
        Way::Receive => "receive",
    };

    tonic::Status::resource_exhausted(format!(
        "refused to {verb} a message of {length} bytes: a message on a link is at most {limit} bytes"
    ))
}

/// Trailers that carry `status`.
pub(crate) fn trailers(status: &tonic::Status) -> hyper::body::Frame<tonic::codegen::Bytes> {
    let mut trailers = tonic::codegen::http::HeaderMap::new();
    if status.add_header(&mut trailers).is_err() {
        unreachable!("a status made by the link always makes valid headers");
    }
    hyper::body::Frame::trailers(trailers)
}

/// How a body ends at a refused message.
enum End {
    /// With trailers that carry the status: a response, whose call then
    /// ends with it.
    Trailers,
    /// With the status as its error, after the refusal is made: a request.
    /// A caller's HTTP/2 session resets the stream on it; on the serving
    /// side the call's response sees the refusal and ends with it.
    Fail(Refusal),
}

/// A body whose messages are at most `limit` bytes.
///
/// At a message above the limit it drops the inner body, which stops
/// whatever produces it, gives the data before that message, then ends (see
/// `End`). A request makes its refusal when it finds the message, so the call
/// ends without a wait for that data to go. A response also ends with the
/// status of a refusal made by its request (`watched`).
pub(crate) struct Limited {
    // None once the body ended.
    inner: Option<tonic::body::Body>,
    framing: Framing,
    limit: u32,
    way: Way,
    end: End,
    // A refusal made by the call's request, for a response.
    watched: Option<(Refusal, Pin<Box<WaitForCancellationFutureOwned>>)>,
    // The status to end with, once the data before the refused message went.
    next: Option<tonic::Status>,
}

impl Limited {
    /// A request body; its refusal is made in `refusal`.
    pub(crate) fn request(
        inner: tonic::body::Body,
        limit: u32,
        way: Way,
        refusal: Refusal,
    ) -> Limited {
        Limited::new(inner, limit, way, End::Fail(refusal), None)
    }

    /// A response body, which also ends with the refusal of its request.
    pub(crate) fn response(
        inner: tonic::body::Body,
        limit: u32,
        way: Way,
        request: Refusal,
    ) -> Limited {
        let made = Box::pin(request.made());
        Limited::new(inner, limit, way, End::Trailers, Some((request, made)))
    }

    fn new(
        inner: tonic::body::Body,
        limit: u32,
        way: Way,
        end: End,
        watched: Option<(Refusal, Pin<Box<WaitForCancellationFutureOwned>>)>,
    ) -> Limited {
        Limited {
            inner: Some(inner),
            framing: Framing::default(),
            limit,
            way,
            end,
            watched,
            next: None,
        }
    }

    fn end_with(
        &mut self,
        status: tonic::Status,
    ) -> Poll<Option<Result<hyper::body::Frame<tonic::codegen::Bytes>, tonic::Status>>> {
        self.inner = None;

        match &self.end {
            End::Trailers => Poll::Ready(Some(Ok(trailers(&status)))),
            End::Fail(refusal) => {
                refusal.refuse(&status);
                Poll::Ready(Some(Err(status)))
            }
        }
    }

    /// The status of the request's refusal, once it was made.
    fn watched_status(&self) -> Option<tonic::Status> {
        let (refusal, _) = self.watched.as_ref()?;
        refusal.status()
    }
}

impl hyper::body::Body for Limited {
    type Data = tonic::codegen::Bytes;
    type Error = tonic::Status;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        if let Some(status) = this.next.take() {
            return this.end_with(status);
        }
        let Some(inner) = this.inner.as_mut() else {
            return Poll::Ready(None);
        };

        if let Some((refusal, made)) = this.watched.as_mut()
            && made.as_mut().poll(cx).is_ready()
            && let Some(status) = refusal.status()
        {
            this.inner = None;
            return Poll::Ready(Some(Ok(trailers(&status))));
        }

        let frame = match ready!(Pin::new(inner).poll_frame(cx)) {
            None => {
                this.inner = None;
                return Poll::Ready(None);
            }
            Some(Err(status)) => {
                // The request's refusal reset the stream under this response.
                if let Some(refused) = this.watched_status() {
                    this.inner = None;
                    return Poll::Ready(Some(Ok(trailers(&refused))));
                }
                return Poll::Ready(Some(Err(status)));
            }
            Some(Ok(frame)) => frame,
        };

        let Some(data) = frame.data_ref() else {
            return Poll::Ready(Some(Ok(frame)));
        };
        let Some(oversized) = this.framing.scan(data, this.limit) else {
            return Poll::Ready(Some(Ok(frame)));
        };

        tracing::debug!(
            way = ?this.way,
            length = oversized.length,
            limit = this.limit,
            "a message above the limit was refused"
        );
        let status = refused(this.way, oversized.length, this.limit);
        if oversized.at == 0 {
            return this.end_with(status);
        }

        // A view into the frame would keep the refused message's memory for
        // as long as this data waits for the call's window.
        let before = tonic::codegen::Bytes::copy_from_slice(&data[..oversized.at]);
        this.inner = None;
        if let End::Fail(refusal) = &this.end {
            refusal.refuse(&status);
        }
        this.next = Some(status);
        Poll::Ready(Some(Ok(hyper::body::Frame::data(before))))
    }

    fn is_end_stream(&self) -> bool {
        self.next.is_none()
            && self
                .inner
                .as_ref()
                .is_none_or(hyper::body::Body::is_end_stream)
    }

    // A refusal can cut the body short, so only the inner body's upper
    // bound holds.
    fn size_hint(&self) -> hyper::body::SizeHint {
        let Some(inner) = self.inner.as_ref() else {
            return hyper::body::SizeHint::with_exact(0);
        };

        let mut hint = hyper::body::SizeHint::new();
        if let Some(upper) = inner.size_hint().upper() {
            hint.set_upper(upper);
        }
        hint
    }
}
