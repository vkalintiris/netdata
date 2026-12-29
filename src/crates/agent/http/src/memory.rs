// SPDX-License-Identifier: GPL-3.0-or-later
//! The memory of the requests, and of the answers that are being made or sent, of all connections together.
//!
//! A request takes its share as it arrives ([`Share::hold`]), its answer while it grows ([`Room::grow`]), and both are
//! given back when the answer is sent. Beyond the limit one share at a time may go on, however large, so that nothing
//! is too large for an agent that is not busy. Who needs room gets it from clients that have stopped to read their
//! answers.
//!
//! Only who asks can be refused, and asks before the work is done. What is there already counts without a question
//! ([`Share::charge`]): the request may have changed something, and an error would invite the client to repeat it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

/// Requests and answers up to this size are always possible. A connection costs as much without them.
const SMALL: usize = 16 * 1024;
/// Nobody loses an answer of which the client took something within this time.
const SAFE: Duration = Duration::from_secs(10);

struct Holder {
    bytes: usize,
    /// When the client last took something of the answer.
    progress: Option<Instant>,
    evicted: Arc<Notify>,
}

#[derive(Default)]
struct State {
    used: usize,
    next: u64,
    holders: HashMap<u64, Holder>,
    /// The share that may go beyond the limit.
    beyond: Option<u64>,
}

pub(crate) struct Memory {
    limit: usize,
    safe: Duration,
    state: Mutex<State>,
}

impl State {
    fn set(&mut self, id: u64, bytes: usize) {
        if let Some(holder) = self.holders.get_mut(&id) {
            self.used = self.used - holder.bytes + bytes;
            holder.bytes = bytes;
        }
    }

    /// Ends the sending of the answers that nobody has read for longest, if that gives `needed` bytes.
    fn evict(&mut self, needed: usize, safe: Duration) {
        let mut slow: Vec<(Instant, u64, usize)> = self
            .holders
            .iter()
            .filter(|(_, holder)| holder.bytes > 0)
            .filter_map(|(id, holder)| Some((holder.progress?, *id, holder.bytes)))
            .filter(|(since, ..)| since.elapsed() >= safe)
            .collect();
        if slow.iter().map(|(.., bytes)| bytes).sum::<usize>() < needed {
            return;
        }
        slow.sort_unstable();
        let mut got = 0;
        for (_, id, bytes) in slow {
            if got >= needed {
                break;
            }
            got += bytes;
            self.set(id, 0);
            if self.beyond == Some(id) {
                self.beyond = None;
            }
            if let Some(holder) = self.holders.get(&id) {
                holder.evicted.notify_one();
            }
        }
    }
}

impl Memory {
    pub fn new(limit: usize) -> Arc<Self> {
        Self::with(limit, SAFE)
    }

    fn with(limit: usize, safe: Duration) -> Arc<Self> {
        Arc::new(Self {
            limit,
            safe,
            state: Mutex::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // nothing under the lock can leave the state half changed
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Bytes of all shares.
    pub fn used(&self) -> usize {
        self.lock().used
    }

    /// The share of a new request, still empty.
    pub fn share(self: &Arc<Self>) -> Arc<Share> {
        let evicted = Arc::new(Notify::new());
        let mut state = self.lock();
        let id = state.next;
        state.next += 1;
        state.holders.insert(
            id,
            Holder {
                bytes: 0,
                progress: None,
                evicted: evicted.clone(),
            },
        );
        Arc::new(Share {
            memory: self.clone(),
            id,
            request: AtomicUsize::new(0),
            refused: AtomicBool::new(false),
            evicted,
        })
    }

    /// Makes a share `bytes` large. With `must` it cannot fail.
    fn set(&self, id: u64, bytes: usize, must: bool) -> bool {
        let mut state = self.lock();
        let has = state.holders.get(&id).map_or(0, |holder| holder.bytes);
        let more = bytes.saturating_sub(has);
        if more > 0 && state.used + more > self.limit && state.beyond != Some(id) {
            let needed = state.used + more - self.limit;
            state.evict(needed, self.safe);
            if state.used + more > self.limit {
                if state.beyond.is_none() && bytes > SMALL {
                    state.beyond = Some(id);
                } else if !must {
                    return false;
                }
            }
        }
        state.set(id, bytes);
        if state.beyond == Some(id) && state.used <= self.limit {
            state.beyond = None;
        }
        true
    }
}

/// What one request and its answer hold of the memory, until it is dropped.
pub(crate) struct Share {
    memory: Arc<Memory>,
    id: u64,
    /// Bytes of the request, which the answer comes on top of.
    request: AtomicUsize,
    refused: AtomicBool,
    evicted: Arc<Notify>,
}

impl Share {
    /// The request, or whatever else a connection keeps, has `bytes` bytes now.
    pub fn hold(&self, bytes: usize) -> bool {
        self.request.store(bytes, Ordering::Relaxed);
        self.memory.set(self.id, bytes, bytes <= SMALL)
    }

    /// The answer has `bytes` bytes by now, or had more. Once refused, it is given up.
    pub fn grow(&self, bytes: usize) -> bool {
        let all = self.request.load(Ordering::Relaxed).saturating_add(bytes);
        let granted = !self.refused()
            && (all <= self.bytes() || self.memory.set(self.id, all, bytes <= SMALL));
        if !granted {
            self.refused.store(true, Ordering::Relaxed);
        }
        granted
    }

    pub fn refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    fn bytes(&self) -> usize {
        let state = self.memory.lock();
        state.holders.get(&self.id).map_or(0, |holder| holder.bytes)
    }

    /// The request is done and gone, and its answer is there, with `bytes` bytes.
    pub fn charge(&self, bytes: usize) {
        self.request.store(0, Ordering::Relaxed);
        self.memory.set(self.id, bytes, true);
    }

    /// The client took something of the answer, or begins to.
    pub fn progress(&self) {
        if let Some(holder) = self.memory.lock().holders.get_mut(&self.id) {
            holder.progress = Some(Instant::now());
        }
    }

    /// Completes when others need the memory more.
    pub async fn evicted(&self) {
        self.evicted.notified().await;
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        let mut state = self.memory.lock();
        state.set(self.id, 0);
        state.holders.remove(&self.id);
        if state.beyond == Some(self.id) {
            state.beyond = None;
        }
    }
}

/// The memory that the answer to a request may take. See [`Request::room`](crate::Request::room).
#[derive(Clone, Default)]
pub struct Room(pub(crate) Weak<Share>);

impl Room {
    /// Says that the answer has `bytes` bytes by now. `false` when there is no memory for it: the handler should give
    /// up, and the server answers 503 whatever it returns. So a request that changes something asks before it does, or
    /// not at all. The answer of a [`Later`](crate::Later) is sent as it is.
    pub fn grow(&self, bytes: usize) -> bool {
        self.0.upgrade().is_none_or(|share| share.grow(bytes))
    }
}

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Room")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: usize = 1024;

    #[test]
    fn beyond_the_limit_only_one_goes_on() {
        let memory = Memory::new(100 * KIB);
        let (a, b, c) = (memory.share(), memory.share(), memory.share());
        assert!(a.grow(60 * KIB) && b.grow(40 * KIB));
        // the first that needs more gets it, and more again
        assert!(a.grow(500 * KIB) && a.grow(900 * KIB));
        assert!(!b.grow(41 * KIB));
        assert!(b.refused() && !b.grow(1));
        // what is small always goes
        assert!(c.grow(SMALL) && !c.grow(SMALL + 1));
        drop(a);
        let d = memory.share();
        assert!(d.grow(30 * KIB));
        drop((b, c, d));
        assert_eq!(memory.lock().used, 0);
        assert!(memory.lock().holders.is_empty());
    }

    #[test]
    fn a_request_counts_until_its_answer_is_there() {
        let memory = Memory::new(100 * KIB);
        let (a, b) = (memory.share(), memory.share());
        assert!(a.hold(60 * KIB) && a.grow(30 * KIB));
        assert_eq!(memory.used(), 90 * KIB);
        assert!(b.hold(10 * KIB));
        // what is there is there
        a.charge(500 * KIB);
        assert_eq!(memory.used(), 510 * KIB);
        assert!(!b.hold(21 * KIB));
        b.charge(200 * KIB);
        assert_eq!(memory.used(), 700 * KIB);
        a.charge(1);
        assert!(!memory.share().grow(SMALL + 1));
        b.charge(1);
        assert!(memory.share().grow(SMALL + 1));
    }

    #[test]
    fn what_is_compressed_gives_room() {
        let memory = Memory::new(100 * KIB);
        let (a, b) = (memory.share(), memory.share());
        assert!(a.grow(800 * KIB));
        assert!(!memory.share().grow(20 * KIB));
        a.charge(80 * KIB);
        assert!(b.grow(20 * KIB) && b.grow(200 * KIB));
    }

    #[tokio::test]
    async fn a_client_that_stopped_to_read_makes_room() {
        let memory = Memory::with(100 * KIB, Duration::from_millis(50));
        let (old, new) = (memory.share(), memory.share());
        assert!(old.grow(90 * KIB) && new.grow(10 * KIB));
        old.charge(90 * KIB);
        old.progress();
        let beyond = memory.share();
        assert!(beyond.grow(20 * KIB));
        // nobody loses an answer at once
        assert!(!new.grow(50 * KIB));
        std::thread::sleep(Duration::from_millis(60));
        // nor one who reads slowly
        old.progress();
        assert!(!memory.share().grow(50 * KIB));
        std::thread::sleep(Duration::from_millis(60));
        let next = memory.share();
        assert!(next.grow(60 * KIB));
        old.evicted().await;
        assert_eq!(memory.lock().used, 90 * KIB);
        drop(old);
        assert_eq!(memory.lock().used, 90 * KIB);
    }
}
