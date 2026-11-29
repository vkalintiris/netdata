//! What the messages of a link hold. Every body a link sends or receives for
//! a call served or made here passes through [`Limited`], which follows the
//! gRPC framing as the frames go by (a flag byte and a big-endian length of
//! four bytes before each message) and charges the link's part of one of
//! the engine's accounts (see `account`): the sent one for what it sends,
//! the received one for what it receives:
//!
//! - a received message is charged with the length its prefix states, before
//!   the byte that completes the prefix goes on, because the decoder
//!   reserves the whole message at that byte. It is released at the first
//!   poll after its last byte went on, when the decoder has handed it over.
//!   When it does not fit, the body waits: the frame stays here, the call's
//!   window runs out and the far side stops sending;
//! - a sent chunk is charged whole when it leaves the service, and released
//!   when HTTP/2 drops it after its last byte was written. The body asks the
//!   service for the next chunk only while there is room.
//!
//! A message larger than the part can never be admitted and is refused by
//! its stated length, at its first bytes. When it starts inside a frame, the
//! complete messages before it are copied out, so the memory of the refused
//! message is freed at once. A body that an engine passes on to another link
//! does not pass through here.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, ready};

use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use crate::account::{Need, Part, WaitId};

type Frame = hyper::body::Frame<tonic::codegen::Bytes>;

/// Which way a body's messages go.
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

/// The next boundary [`Framing::step`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// The data holds no further boundary; all of it was read.
    End,
    /// The current message's last byte is the one before this place.
    Ended(usize),
    /// The byte at `at` completes the prefix of a message of `length`
    /// bytes. The framing does not read that byte until [`Framing::admit`].
    Prefix { at: usize, length: u32 },
}

impl Framing {
    /// Reads `data`, the current frame of the body, from `at` to the next
    /// boundary.
    pub(crate) fn step(&mut self, data: &[u8], mut at: usize) -> Step {
        while at < data.len() {
            if self.left > 0 {
                let take = (data.len() - at).min(self.left as usize);
                at += take;
                self.left -= take as u32;
                if self.left == 0 {
                    return Step::Ended(at);
                }
                continue;
            }

            if self.prefix == 4 {
                let length = (self.length << 8) | u32::from(data[at]);
                return Step::Prefix { at, length };
            }
            if self.prefix > 0 {
                self.length = (self.length << 8) | u32::from(data[at]);
            }
            self.prefix += 1;
            at += 1;
        }
        Step::End
    }

    /// Reads the byte that completed the prefix of a message of `length`
    /// bytes. True when the message is empty, and so ended with its prefix.
    pub(crate) fn admit(&mut self, length: u32) -> bool {
        self.left = length;
        self.prefix = 0;
        self.length = 0;
        length == 0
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
fn refused(way: Way, length: u32, part: u64) -> tonic::Status {
    let verb = match way {
        Way::Send => "send",
        Way::Receive => "receive",
    };

    tonic::Status::resource_exhausted(format!(
        "refused to {verb} a message of {length} bytes: the messages of a link may hold at most {part} bytes"
    ))
}

/// The error of a received body whose link was lost while it waited for
/// room; the caller reads it as a lost link.
#[derive(Debug, thiserror::Error)]
#[error("the link was lost while a message waited for room")]
struct LostWhileWaiting;

/// Trailers that carry `status`.
pub(crate) fn trailers(status: &tonic::Status) -> Frame {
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

/// A body whose messages are charged to the part of its link.
///
/// At a message above the part it drops the inner body, which stops
/// whatever produces it, gives the data before that message, then ends (see
/// `End`). A request makes its refusal when it finds the message, so the call
/// ends without a wait for that data to go. A response also ends with the
/// status of a refusal made by its request (`watched`). Dropping the body
/// gives up its wait and releases what it holds.
pub(crate) struct Limited {
    // None once the body ended.
    inner: Option<tonic::body::Body>,
    part: Part,
    framing: Framing,
    way: Way,
    end: End,
    // A refusal made by the call's request, for a response.
    watched: Option<(Refusal, Pin<Box<WaitForCancellationFutureOwned>>)>,
    // The status to end with, once the data before the refused message went.
    next: Option<tonic::Status>,
    // The wait for room, while one is queued.
    wait: Option<WaitId>,
    // Receiving: the rest of a frame, from the byte that completes a prefix
    // whose message waits for room.
    held: Option<tonic::codegen::Bytes>,
    // Receiving: the charge of the message whose last byte has not gone on.
    current: u64,
    // Receiving: the charges of messages whose last byte went on, released
    // at the next poll.
    passed: u64,
    // Receiving on the calling side: the loss of the link, which ends a
    // wait for room. The serving side's session drops its bodies itself.
    lost: Option<Pin<Box<WaitForCancellationFutureOwned>>>,
}

impl Limited {
    /// A request body; its refusal is made in `refusal`.
    pub(crate) fn request(
        inner: tonic::body::Body,
        part: Part,
        way: Way,
        refusal: Refusal,
    ) -> Limited {
        Limited::new(inner, part, way, End::Fail(refusal), None, None)
    }

    /// A response body, which also ends with the refusal of its request.
    /// `lost` resolves when the link is lost.
    pub(crate) fn response(
        inner: tonic::body::Body,
        part: Part,
        way: Way,
        request: Refusal,
        lost: Option<WaitForCancellationFutureOwned>,
    ) -> Limited {
        let made = Box::pin(request.made());
        Limited::new(
            inner,
            part,
            way,
            End::Trailers,
            Some((request, made)),
            lost.map(Box::pin),
        )
    }

    fn new(
        inner: tonic::body::Body,
        part: Part,
        way: Way,
        end: End,
        watched: Option<(Refusal, Pin<Box<WaitForCancellationFutureOwned>>)>,
        lost: Option<Pin<Box<WaitForCancellationFutureOwned>>>,
    ) -> Limited {
        Limited {
            inner: Some(inner),
            part,
            framing: Framing::default(),
            way,
            end,
            watched,
            next: None,
            wait: None,
            held: None,
            current: 0,
            passed: 0,
            lost,
        }
    }

    fn end_with(&mut self, status: tonic::Status) -> Poll<Option<Result<Frame, tonic::Status>>> {
        self.inner = None;
        self.held = None;

        match &self.end {
            End::Trailers => Poll::Ready(Some(Ok(trailers(&status)))),
            End::Fail(refusal) => {
                refusal.refuse(&status);
                Poll::Ready(Some(Err(status)))
            }
        }
    }

    /// Refuses the message of `length` bytes whose prefix completes at
    /// `last` in `data`.
    fn refuse(
        &mut self,
        data: &tonic::codegen::Bytes,
        last: usize,
        length: u32,
    ) -> Poll<Option<Result<Frame, tonic::Status>>> {
        tracing::debug!(
            way = ?self.way,
            length,
            part = self.part.size(),
            "a message larger than the part of its link was refused"
        );
        let status = refused(self.way, length, self.part.size());

        // A prefix that started before this data has nothing of it here to
        // keep: it went on already.
        let start = last.saturating_sub(4);
        if start == 0 {
            return self.end_with(status);
        }

        // A view into the frame would keep the refused message's memory for
        // as long as this data waits for the call's window.
        let before = tonic::codegen::Bytes::copy_from_slice(&data[..start]);
        self.inner = None;
        self.held = None;
        if let End::Fail(refusal) = &self.end {
            refusal.refuse(&status);
        }
        self.next = Some(status);
        Poll::Ready(Some(Ok(hyper::body::Frame::data(before))))
    }

    /// The status of the request's refusal, once it was made.
    fn watched_status(&self) -> Option<tonic::Status> {
        let (refusal, _) = self.watched.as_ref()?;
        refusal.status()
    }

    fn poll_inner(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Frame, tonic::Status>>> {
        let Some(inner) = self.inner.as_mut() else {
            return Poll::Ready(None);
        };

        match ready!(hyper::body::Body::poll_frame(Pin::new(inner), cx)) {
            None => {
                self.inner = None;
                Poll::Ready(None)
            }
            Some(Err(status)) => {
                // The request's refusal reset the stream under this response.
                if let Some(refused) = self.watched_status() {
                    self.inner = None;
                    return Poll::Ready(Some(Ok(trailers(&refused))));
                }
                Poll::Ready(Some(Err(status)))
            }
            Some(Ok(frame)) => Poll::Ready(Some(Ok(frame))),
        }
    }

    /// Asks the inner body for a chunk only with room, and charges the chunk
    /// it gets whole.
    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Frame, tonic::Status>>> {
        if self.inner.is_none() {
            return Poll::Ready(None);
        }
        let reserved = ready!(self.part.poll_admit(cx, &mut self.wait, Need::Room));

        let frame = match self.poll_inner(cx) {
            Poll::Ready(Some(Ok(frame))) => frame,
            other => {
                self.part.end_room(reserved, 0);
                return other;
            }
        };
        let Some(data) = frame.data_ref() else {
            self.part.end_room(reserved, 0);
            return Poll::Ready(Some(Ok(frame)));
        };

        let mut at = 0;
        loop {
            match self.framing.step(data, at) {
                Step::End => break,
                Step::Ended(end) => at = end,
                Step::Prefix { at: last, length } => {
                    if u64::from(length) > self.part.size() {
                        return match self.refuse(data, last, length) {
                            Poll::Ready(Some(Ok(frame))) if frame.is_data() => {
                                let before = frame.into_data().unwrap_or_else(|_| unreachable!());
                                self.part.end_room(reserved, before.len() as u64);
                                Poll::Ready(Some(Ok(self.charged(before))))
                            }
                            other => {
                                self.part.end_room(reserved, 0);
                                other
                            }
                        };
                    }
                    self.framing.admit(length);
                    at = last + 1;
                }
            }
        }

        let data = frame.into_data().unwrap_or_else(|_| unreachable!());
        self.part.end_room(reserved, data.len() as u64);
        Poll::Ready(Some(Ok(self.charged(data))))
    }

    /// `data`, charged already, as a chunk whose charge is released when its
    /// memory is dropped.
    fn charged(&self, data: tonic::codegen::Bytes) -> Frame {
        if data.is_empty() {
            return hyper::body::Frame::data(data);
        }

        let chunk = Chunk {
            data,
            part: self.part.clone(),
        };
        hyper::body::Frame::data(tonic::codegen::Bytes::from_owner(chunk))
    }

    /// Charges each message at the byte that completes its prefix, and holds
    /// the frame there while the message waits for room.
    fn poll_receive(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Frame, tonic::Status>>> {
        let data = match self.held.take() {
            Some(data) => data,
            None => {
                let polled = ready!(self.poll_inner(cx));
                match polled {
                    Some(Ok(frame)) if frame.is_data() => {
                        frame.into_data().unwrap_or_else(|_| unreachable!())
                    }
                    // The body ends: a message cut short is not coming.
                    other => {
                        self.part.release(std::mem::take(&mut self.current));
                        return Poll::Ready(other);
                    }
                }
            }
        };

        let mut at = 0;
        loop {
            match self.framing.step(&data, at) {
                Step::End => return Poll::Ready(Some(Ok(hyper::body::Frame::data(data)))),
                Step::Ended(end) => {
                    self.passed += std::mem::take(&mut self.current);
                    at = end;
                }
                Step::Prefix { at: last, length } => {
                    if u64::from(length) > self.part.size() {
                        return self.refuse(&data, last, length);
                    }

                    let admitted = match length {
                        0 => Poll::Ready(0),
                        _ => {
                            let need = Need::Bytes(u64::from(length));
                            self.part.poll_admit(cx, &mut self.wait, need)
                        }
                    };
                    if let Poll::Ready(charged) = admitted {
                        self.current = charged;
                        if self.framing.admit(length) {
                            self.passed += std::mem::take(&mut self.current);
                        }
                        at = last + 1;
                        continue;
                    }

                    if let Some(lost) = self.lost.as_mut()
                        && lost.as_mut().poll(cx).is_ready()
                    {
                        return self.lose();
                    }
                    let mut rest = data;
                    let before = rest.split_to(last);
                    self.held = Some(rest);
                    if before.is_empty() {
                        return Poll::Pending;
                    }
                    return Poll::Ready(Some(Ok(hyper::body::Frame::data(before))));
                }
            }
        }
    }

    /// Ends a body whose link was lost while it waited for room.
    fn lose(&mut self) -> Poll<Option<Result<Frame, tonic::Status>>> {
        self.part.cancel(&mut self.wait);
        self.part
            .release(std::mem::take(&mut self.current) + std::mem::take(&mut self.passed));
        self.inner = None;
        self.held = None;
        self.lost = None;

        Poll::Ready(Some(Err(tonic::Status::from_error(Box::new(
            LostWhileWaiting,
        )))))
    }
}

impl hyper::body::Body for Limited {
    type Data = tonic::codegen::Bytes;
    type Error = tonic::Status;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame, Self::Error>>> {
        let this = self.get_mut();
        // The decoder handed over every message whose last byte went on
        // before it asked again.
        if this.passed > 0 {
            this.part.release(std::mem::take(&mut this.passed));
        }
        if let Some(status) = this.next.take() {
            return this.end_with(status);
        }
        if this.inner.is_none() {
            return Poll::Ready(None);
        }

        if let Some((refusal, made)) = this.watched.as_mut()
            && made.as_mut().poll(cx).is_ready()
            && let Some(status) = refusal.status()
        {
            this.inner = None;
            this.held = None;
            this.part.cancel(&mut this.wait);
            return Poll::Ready(Some(Ok(trailers(&status))));
        }

        match this.way {
            Way::Send => this.poll_send(cx),
            Way::Receive => this.poll_receive(cx),
        }
    }

    fn is_end_stream(&self) -> bool {
        self.next.is_none()
            && self.held.is_none()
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

impl Drop for Limited {
    fn drop(&mut self) {
        self.part.cancel(&mut self.wait);
        self.part.release(self.current + self.passed);
    }
}

/// A sent chunk, whose charge is released when HTTP/2 drops its memory.
struct Chunk {
    data: tonic::codegen::Bytes,
    part: Part,
}

impl AsRef<[u8]> for Chunk {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl Drop for Chunk {
    fn drop(&mut self) {
        self.part.release(self.data.len() as u64);
    }
}
