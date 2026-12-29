// SPDX-License-Identifier: GPL-3.0-or-later
//! The memory of the answers that are being made or sent, of all connections together.
//!
//! An answer takes its share while it grows ([`Room::grow`]) and gives it back when it is sent. Beyond the limit one
//! answer at a time may go on, however large, so that nothing is too large for an agent that is not busy. Who needs
//! room gets it from clients that have been reading their answers for long.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

/// Answers up to this size are always possible. A connection costs as much without an answer.
const SMALL: usize = 16 * 1024;
/// For so long nobody loses the answer that is being sent.
const SAFE: Duration = Duration::from_secs(10);

struct Holder {
    bytes: usize,
    sending: Option<Instant>,
    evicted: Arc<Notify>,
}

#[derive(Default)]
struct State {
    used: usize,
    next: u64,
    holders: HashMap<u64, Holder>,
    /// The answer that may go beyond the limit.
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

    /// Ends the sending of the answers that take longest, if that gives `needed` bytes.
    fn evict(&mut self, needed: usize, safe: Duration) {
        let mut slow: Vec<(Instant, u64, usize)> = self
            .holders
            .iter()
            .filter(|(_, holder)| holder.bytes > 0)
            .filter_map(|(id, holder)| Some((holder.sending?, *id, holder.bytes)))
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

    /// Bytes of the answers that are made or sent.
    pub fn used(&self) -> usize {
        self.lock().used
    }

    /// The share of a new answer, still empty.
    pub fn share(self: &Arc<Self>) -> Arc<Share> {
        let evicted = Arc::new(Notify::new());
        let mut state = self.lock();
        let id = state.next;
        state.next += 1;
        state.holders.insert(
            id,
            Holder {
                bytes: 0,
                sending: None,
                evicted: evicted.clone(),
            },
        );
        Arc::new(Share {
            memory: self.clone(),
            id,
            refused: AtomicBool::new(false),
            evicted,
        })
    }

    fn grow(&self, id: u64, bytes: usize) -> bool {
        let mut state = self.lock();
        let has = state.holders.get(&id).map_or(0, |holder| holder.bytes);
        let Some(more) = bytes.checked_sub(has).filter(|more| *more > 0) else {
            return true;
        };
        if state.used + more > self.limit && bytes > SMALL && state.beyond != Some(id) {
            let needed = state.used + more - self.limit;
            state.evict(needed, self.safe);
            if state.used + more > self.limit {
                if state.beyond.is_some() {
                    return false;
                }
                state.beyond = Some(id);
            }
        }
        state.set(id, bytes);
        true
    }
}

/// What one answer holds of the memory, until it is dropped.
pub(crate) struct Share {
    memory: Arc<Memory>,
    id: u64,
    refused: AtomicBool,
    evicted: Arc<Notify>,
}

impl Share {
    /// Makes the share `bytes` large, if it is smaller. Once refused, the answer is given up.
    pub fn grow(&self, bytes: usize) -> bool {
        let granted = !self.refused() && self.memory.grow(self.id, bytes);
        if !granted {
            self.refused.store(true, Ordering::Relaxed);
        }
        granted
    }

    pub fn refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    /// The answer is complete, takes `bytes`, and is now sent.
    pub fn send(&self, bytes: usize) {
        let mut state = self.memory.lock();
        state.set(self.id, bytes);
        if state.beyond == Some(self.id) && state.used <= self.memory.limit {
            state.beyond = None;
        }
        if let Some(holder) = state.holders.get_mut(&self.id) {
            holder.sending = Some(Instant::now());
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
    /// up, and the server answers 503 whatever it returns.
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
    fn what_is_compressed_gives_room() {
        let memory = Memory::new(100 * KIB);
        let (a, b) = (memory.share(), memory.share());
        assert!(a.grow(800 * KIB));
        assert!(!memory.share().grow(20 * KIB));
        a.send(80 * KIB);
        assert!(b.grow(20 * KIB) && b.grow(200 * KIB));
    }

    #[tokio::test]
    async fn a_client_that_reads_for_long_makes_room() {
        let memory = Memory::with(100 * KIB, Duration::from_millis(50));
        let (old, new) = (memory.share(), memory.share());
        assert!(old.grow(90 * KIB) && new.grow(10 * KIB));
        old.send(90 * KIB);
        let beyond = memory.share();
        assert!(beyond.grow(20 * KIB));
        // nobody loses an answer at once
        assert!(!new.grow(50 * KIB));
        std::thread::sleep(Duration::from_millis(60));
        let next = memory.share();
        assert!(next.grow(60 * KIB));
        old.evicted().await;
        assert_eq!(memory.lock().used, 90 * KIB);
        drop(old);
        assert_eq!(memory.lock().used, 90 * KIB);
    }
}
