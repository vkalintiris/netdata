//! What a caller gets from a call on a link: the error model, request ids and
//! the caller's side of deadlines.

use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

/// The metadata key of the request id. [`crate::LinkChannel`] adds it to every
/// call that has none; the serving side gives the handler its value as a
/// [`RequestId`].
pub const REQUEST_ID_KEY: &str = "nd-request-id";

/// The one answer a caller gets when a call on a link does not succeed.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The link went away after the call was sent. Nothing says whether the
    /// far side acted on it; repeat only calls that are safe to repeat.
    #[error("the link was lost after the call was sent")]
    LinkLost,
    /// There is no link to the node: the call was never sent.
    #[error("there is no link to the node; the call was not sent")]
    Unreachable,
    /// The far engine does not serve this caller (the message of its status).
    #[error("the far engine refused the call: {0}")]
    Refused(String),
    #[error("the deadline of the call passed")]
    DeadlineExceeded,
    #[error("the call was cancelled")]
    Cancelled,
    /// The far service answered with an error of its own.
    #[error("the far service answered {:?}: {}", .0.code(), .0.message())]
    Service(tonic::Status),
}

/// The classification. A status the far side sent (in its headers or
/// trailers, or as the reset of this one call) is classified by its code. A
/// status made on this side carries the error that caused it: the link was
/// closed before the call was sent, the caller's deadline passed, or the
/// connection failed; whatever else it is, it is taken for a lost link.
///
/// A status made on this side without a cause (a reply that does not decode,
/// a message over the size limit) counts as the far side's: the call was
/// answered, and the link is not in question.
impl From<tonic::Status> for CallError {
    fn from(status: tonic::Status) -> CallError {
        let mut next = match status.source() {
            Some(source) => Some(source),
            None => return sent_by_far_side(status),
        };

        while let Some(err) = next {
            if is_link_closed(err) {
                return CallError::Unreachable;
            }
            if err.is::<tonic::TimeoutExpired>() {
                return CallError::DeadlineExceeded;
            }
            if let Some(h2) = err.downcast_ref::<h2::Error>()
                && h2.is_reset()
                && h2.is_remote()
            {
                return sent_by_far_side(status);
            }
            next = err.source();
        }

        tracing::debug!("a call failed with its link: {status}");
        CallError::LinkLost
    }
}

fn sent_by_far_side(status: tonic::Status) -> CallError {
    match status.code() {
        tonic::Code::Cancelled => CallError::Cancelled,
        tonic::Code::DeadlineExceeded => CallError::DeadlineExceeded,
        tonic::Code::PermissionDenied | tonic::Code::Unauthenticated => {
            CallError::Refused(status.message().to_owned())
        }
        _ => CallError::Service(status),
    }
}

// An io::Error does not list the error it wraps among its sources.
fn is_link_closed(err: &(dyn Error + 'static)) -> bool {
    if err.is::<LinkClosed>() {
        return true;
    }

    match err.downcast_ref::<std::io::Error>() {
        Some(io) => io.get_ref().is_some_and(|inner| inner.is::<LinkClosed>()),
        None => false,
    }
}

/// The error of a call that was not sent because its link was closed.
#[derive(Debug, thiserror::Error)]
#[error("the link is closed")]
pub(crate) struct LinkClosed;

/// The id of one call, for logs and for recognising a repeated call. Always
/// a UUID: the serving side replaces anything else with a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId(uuid::Uuid);

impl RequestId {
    /// A new random id.
    pub fn new() -> RequestId {
        RequestId(uuid::Uuid::new_v4())
    }

    /// An id from text, when the text is a UUID.
    pub fn parse(text: &str) -> Option<RequestId> {
        uuid::Uuid::try_parse(text).ok().map(RequestId)
    }

    pub(crate) fn header_value(&self) -> tonic::codegen::http::HeaderValue {
        let mut buf = uuid::Uuid::encode_buffer();
        let text = self.0.hyphenated().encode_lower(&mut buf);

        tonic::codegen::http::HeaderValue::from_str(text)
            .unwrap_or_else(|_| unreachable!("a UUID is a valid header value"))
    }
}

impl Default for RequestId {
    fn default() -> RequestId {
        RequestId::new()
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0.hyphenated(), f)
    }
}

/// Bounds a response stream on the caller's side: when `deadline` passes, the
/// stream yields [`CallError::DeadlineExceeded`] and drops the inner stream,
/// which cancels the call. Every status the inner stream yields becomes a
/// [`CallError`].
pub fn with_deadline<S>(stream: S, deadline: tokio::time::Instant) -> WithDeadline<S> {
    WithDeadline {
        stream: Some(stream),
        sleep: Box::pin(tokio::time::sleep_until(deadline)),
    }
}

/// The stream [`with_deadline`] returns.
pub struct WithDeadline<S> {
    // Dropped at the deadline, which cancels the call.
    stream: Option<S>,
    sleep: Pin<Box<tokio::time::Sleep>>,
}

impl<S> fmt::Debug for WithDeadline<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WithDeadline")
            .field("deadline", &self.sleep.deadline())
            .field("ended", &self.stream.is_none())
            .finish()
    }
}

impl<S, T> tokio_stream::Stream for WithDeadline<S>
where
    S: tokio_stream::Stream<Item = Result<T, tonic::Status>> + Unpin,
{
    type Item = Result<T, CallError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let Some(stream) = this.stream.as_mut() else {
            return Poll::Ready(None);
        };

        // The deadline goes first, so a stream that always has a message
        // ready still ends on time.
        if this.sleep.as_mut().poll(cx).is_ready() {
            this.stream = None;
            return Poll::Ready(Some(Err(CallError::DeadlineExceeded)));
        }

        let item = match ready!(Pin::new(stream).poll_next(cx)) {
            Some(item) => item,
            None => {
                this.stream = None;
                return Poll::Ready(None);
            }
        };

        Poll::Ready(Some(item.map_err(CallError::from)))
    }
}
