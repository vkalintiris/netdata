// SPDX-License-Identifier: GPL-3.0-or-later
//! The buffer between those who collect and the connection of a host.
//!
//! Writers render their lines first, in memory of their own, and hold the lock only to append them. The task of the
//! connection takes whole chunks out, and compresses and sends them without the lock. So the time under the lock is a copy
//! of a few hundred bytes. The C daemon compresses under its lock, and stops all other collectors of the host in the
//! meantime. Measured with 310 bytes for each commit and zstd on a busy machine with 16 cores, in microseconds:
//!
//! | threads that commit                  |     1 |    4 |    8 |   16 |
//! |--------------------------------------|-------|------|------|------|
//! | chunks, compressed by the task       |  0.13 |  1.2 |  2.0 |  4.2 |
//! | one text, compressed by the task     |  0.08 |  0.8 |  1.3 |  5.2 |
//! | compressed under the lock, like in C |  1.8  |  8.5 | 19   | 50   |
//!
//! The text is kept in chunks although one piece is as fast: that would be copied while it grows to megabytes and
//! collectors wait, and would keep its memory. An answer of replication, up to megabytes long, becomes a chunk without a copy.
//!
//! One buffer for each thread would need no lock at all, but the order of the lines matters to the parent across threads (a
//! definition before its samples, the end of replication before live samples), and each host would need as many buffers as
//! there are threads.

use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

use nd_stream_proto::{Capabilities, handshake::HandshakeReason};
use parking_lot::{Mutex, MutexGuard};
use tokio::sync::Notify;

use super::host::Session;

/// A chunk takes no more lines when it is this long.
const CHUNK: usize = 64 * 1024;
/// The buffer grows, if it must, to hold this many of the longest message.
const TIMES_LONGEST: usize = 3;
/// In percent of the buffer. Replication stops above the first and goes on below the second, so that live samples have room.
const REPLICATION_STOPS: usize = 50;
const REPLICATION_RESUMES: usize = 10;

/// What a line is about, for the statistics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Traffic {
    Data,
    Metadata,
    Functions,
    Replication,
}

/// Bytes for each [`Traffic`].
pub(crate) type ByTraffic = [u64; 4];

#[derive(Debug, Default)]
pub(crate) struct Chunk {
    pub text: Vec<u8>,
    pub by_traffic: ByTraffic,
}

/// The connection ended, or ends now because the buffer is full. What was not accepted is of no use to the next one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Closed;

struct Inner {
    chunks: VecDeque<Chunk>,
    /// Bytes in the chunks.
    waiting: usize,
    /// Bytes the connection took out and did not send yet.
    unsent: usize,
    max: usize,
    /// Why no session is open, when none is.
    closed: HandshakeReason,
}

impl Inner {
    fn new(max: usize, closed: HandshakeReason) -> Self {
        Self {
            chunks: VecDeque::new(),
            waiting: 0,
            unsent: 0,
            max,
            closed,
        }
    }
    fn used(&self) -> usize {
        self.waiting + self.unsent
    }
}

pub(crate) struct Outbox {
    /// The number of the session that is open, zero while none is. It changes only under the lock.
    session: AtomicU64,
    /// Of the last session that was opened.
    capabilities: AtomicU32,
    /// Replication must wait.
    is_full: AtomicBool,
    inner: Mutex<Inner>,
    wake: Notify,
}

impl Default for Outbox {
    fn default() -> Self {
        Self {
            session: AtomicU64::new(0),
            capabilities: AtomicU32::new(0),
            is_full: AtomicBool::new(false),
            inner: Mutex::new(Inner::new(0, HandshakeReason::NEVER)),
            wake: Notify::new(),
        }
    }
}

impl Outbox {
    /// The connection that takes data. Commits of a session that ended in the meantime fail, so its capabilities cannot be
    /// mixed up with those of the next.
    #[inline]
    pub fn session(&self) -> Option<Session> {
        let id = self.session.load(Ordering::Acquire);
        (id != 0).then(|| Session {
            id,
            capabilities: Capabilities::from_bits_retain(self.capabilities.load(Ordering::Relaxed)),
        })
    }
    /// Why the session does not take data any more; None while it does.
    pub fn closed(&self, session: u64) -> Option<HandshakeReason> {
        if self.session.load(Ordering::Acquire) == session {
            return None;
        }
        Some(self.inner.lock().closed)
    }
    pub fn open(&self, session: Session, max: usize) {
        let mut inner = self.inner.lock();
        *inner = Inner::new(max, HandshakeReason::NEVER);
        self.is_full.store(false, Ordering::Relaxed);
        self.capabilities
            .store(session.capabilities.bits(), Ordering::Relaxed);
        self.session.store(session.id, Ordering::Release);
    }
    /// After this nobody of the old connection can add anything.
    pub fn close(&self, reason: HandshakeReason) {
        let mut inner = self.inner.lock();
        self.session.store(0, Ordering::Release);
        *inner = Inner::new(0, reason);
    }
    /// Closes the session before its connection ends, and wakes the connection so that it does. The next one replicates what
    /// is lost here.
    pub fn give_up(&self, session: u64, reason: HandshakeReason) {
        let inner = self.inner.lock();
        if session != 0 && self.session.load(Ordering::Relaxed) == session {
            self.close_early(inner, reason);
        }
    }
    fn close_early(&self, mut inner: MutexGuard<'_, Inner>, reason: HandshakeReason) {
        self.session.store(0, Ordering::Release);
        inner.chunks = VecDeque::new();
        inner.waiting = 0;
        inner.closed = reason;
        drop(inner);
        self.wake.notify_one();
    }

    pub fn commit(&self, session: u64, traffic: Traffic, text: &[u8]) -> Result<(), Closed> {
        self.append(session, traffic, text.len(), |chunks| {
            let fits = |chunk: &&mut Chunk| chunk.text.len() + text.len() <= CHUNK;
            match chunks.back_mut().filter(fits) {
                Some(last) => {
                    last.text.extend_from_slice(text);
                    if let Some(count) = last.by_traffic.get_mut(traffic as usize) {
                        *count += text.len() as u64;
                    }
                }
                None => chunks.push_back(Chunk::new(traffic, text.to_vec())),
            }
        })
    }
    /// The same without a copy, for long texts.
    pub fn commit_long(&self, session: u64, traffic: Traffic, text: Vec<u8>) -> Result<(), Closed> {
        self.append(session, traffic, text.len(), |chunks| {
            chunks.push_back(Chunk::new(traffic, text));
        })
    }
    fn append(
        &self,
        session: u64,
        traffic: Traffic,
        length: usize,
        push: impl FnOnce(&mut VecDeque<Chunk>),
    ) -> Result<(), Closed> {
        if length == 0 {
            return Ok(());
        }
        let was_empty = {
            let mut inner = self.inner.lock();
            if session == 0 || self.session.load(Ordering::Relaxed) != session {
                return Err(Closed);
            }
            inner.max = inner.max.max(length.saturating_mul(TIMES_LONGEST));
            let used = inner.used() + length;
            if used > inner.max {
                self.close_early(inner, HandshakeReason::BUFFER_OVERFLOW);
                return Err(Closed);
            }
            if used > inner.max / 100 * REPLICATION_STOPS && traffic == Traffic::Replication {
                self.is_full.store(true, Ordering::Release);
            }
            let was_empty = inner.waiting == 0;
            push(&mut inner.chunks);
            inner.waiting += length;
            was_empty
        };
        if was_empty {
            self.wake.notify_one();
        }
        Ok(())
    }

    /// Resolves after something was added to an empty buffer, or after the session was closed early.
    pub fn changed(&self) -> impl Future<Output = ()> + '_ {
        self.wake.notified()
    }
    /// The next chunk. Its bytes count as unsent until [`set_unsent`](Self::set_unsent) says otherwise.
    pub fn take(&self) -> Option<Chunk> {
        let mut inner = self.inner.lock();
        let chunk = inner.chunks.pop_front()?;
        inner.waiting -= chunk.text.len();
        inner.unsent += chunk.text.len();
        Some(chunk)
    }
    /// How much of what was taken the connection still has, now compressed. True when replication can go on.
    pub fn set_unsent(&self, unsent: usize) -> bool {
        let mut inner = self.inner.lock();
        inner.unsent = unsent;
        inner.used() <= inner.max / 100 * REPLICATION_RESUMES
            && self.is_full.swap(false, Ordering::AcqRel)
    }
    /// Whether replication has to wait. Once true it stays so until [`set_unsent`](Self::set_unsent) returns true.
    pub fn is_full(&self) -> bool {
        if self.is_full.load(Ordering::Acquire) {
            return true;
        }
        let inner = self.inner.lock();
        let full = inner.used() > inner.max / 100 * REPLICATION_STOPS;
        if full {
            self.is_full.store(true, Ordering::Release);
        }
        full
    }
    pub fn used(&self) -> usize {
        self.inner.lock().used()
    }
    pub fn max(&self) -> usize {
        self.inner.lock().max
    }
}

impl Chunk {
    fn new(traffic: Traffic, text: Vec<u8>) -> Self {
        let mut by_traffic = ByTraffic::default();
        if let Some(count) = by_traffic.get_mut(traffic as usize) {
            *count = text.len() as u64;
        }
        Self { text, by_traffic }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        pin::pin,
        task::{Context, Waker},
    };

    use super::*;

    fn session(id: u64) -> Session {
        Session {
            id,
            capabilities: Capabilities::empty(),
        }
    }

    fn is_woken(outbox: &Outbox) -> bool {
        let mut context = Context::from_waker(Waker::noop());
        pin!(outbox.changed()).poll(&mut context).is_ready()
    }

    #[test]
    fn only_the_open_session_is_heard() {
        let outbox = Outbox::default();
        assert_eq!(outbox.commit(0, Traffic::Data, b"x"), Err(Closed));
        outbox.open(session(7), 1000);
        assert_eq!(outbox.commit(6, Traffic::Data, b"x"), Err(Closed));
        assert_eq!(outbox.commit(7, Traffic::Data, b"abc"), Ok(()));
        assert_eq!(outbox.commit(7, Traffic::Metadata, b"de"), Ok(()));
        let chunk = outbox.take().unwrap();
        assert_eq!(chunk.text, b"abcde");
        assert_eq!(chunk.by_traffic, [3, 2, 0, 0]);
        assert!(outbox.take().is_none());
        assert_eq!(outbox.used(), 5);
        outbox.set_unsent(1);
        assert_eq!(outbox.used(), 1);
        assert_eq!(outbox.closed(7), None);
        outbox.close(HandshakeReason::SHUTDOWN);
        assert_eq!(outbox.closed(7), Some(HandshakeReason::SHUTDOWN));
        assert_eq!(outbox.commit(7, Traffic::Data, b"x"), Err(Closed));
        assert_eq!(outbox.used(), 0);
    }

    #[test]
    fn overflow_ends_the_session() {
        let outbox = Outbox::default();
        outbox.open(session(1), 1000);
        for _ in 0..10 {
            outbox.commit(1, Traffic::Data, &[b'x'; 100]).unwrap();
        }
        assert_eq!(outbox.commit(1, Traffic::Data, b"x"), Err(Closed));
        assert_eq!(outbox.session(), None);
        assert_eq!(outbox.closed(1), Some(HandshakeReason::BUFFER_OVERFLOW));
        assert_eq!(outbox.used(), 0);
    }

    #[test]
    fn only_the_open_session_is_given_up() {
        let outbox = Outbox::default();
        outbox.open(session(2), 1000);
        outbox.commit(2, Traffic::Data, b"x").unwrap();
        assert!(is_woken(&outbox));
        outbox.give_up(1, HandshakeReason::INTERNAL_ERROR);
        assert_eq!(outbox.session(), Some(session(2)));
        assert!(!is_woken(&outbox));
        outbox.give_up(2, HandshakeReason::INTERNAL_ERROR);
        // or the connection finds out only when it looks whether it still works
        assert!(is_woken(&outbox));
        assert_eq!(outbox.closed(2), Some(HandshakeReason::INTERNAL_ERROR));
        // the first reason stays
        outbox.give_up(2, HandshakeReason::TIMEOUT);
        assert_eq!(outbox.closed(2), Some(HandshakeReason::INTERNAL_ERROR));
        assert!(outbox.take().is_none());
    }

    #[test]
    fn the_longest_message_makes_room_for_itself() {
        let outbox = Outbox::default();
        outbox.open(session(1), 1000);
        outbox
            .commit_long(1, Traffic::Replication, vec![b'x'; 5000])
            .unwrap();
        assert_eq!(outbox.max(), 15_000);
    }

    #[test]
    fn replication_waits_for_room() {
        let outbox = Outbox::default();
        outbox.open(session(1), 1000);
        outbox.commit(1, Traffic::Data, &[b'x'; 300]).unwrap();
        assert!(!outbox.is_full());
        outbox.commit(1, Traffic::Data, &[b'x'; 300]).unwrap();
        assert!(outbox.is_full());
        outbox.take();
        assert!(!outbox.set_unsent(300));
        assert!(outbox.is_full());
        assert!(outbox.set_unsent(100));
        assert!(!outbox.is_full());
        assert!(!outbox.set_unsent(0));
    }
}
