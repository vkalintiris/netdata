// SPDX-License-Identifier: GPL-3.0-or-later
//! The memory of the requests, and of the answers that are being made or sent, of all connections together.
//!
//! A request takes its share as it arrives ([`Share::hold`]), its answer while it grows ([`Room::grow`]), and both are
//! given back when the answer is sent. Beyond the limit one share at a time may go on, however large, so that nothing
//! is too large for an agent that is not busy. Who needs room gets it from clients that are slow to read or to send.
//!
//! Only who asks can be refused, and asks before the work is done. What is there already counts without a question
//! ([`Share::charge`]): the request may have changed something, and an error would invite the client to repeat it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::workers::Key;

/// Requests and answers up to this size are always possible. A connection costs as much without them.
const SMALL: usize = 16 * 1024;
/// How long a client is watched before it can be called slow.
const WINDOW: Duration = Duration::from_secs(10);
/// Bytes a second. Who is slower loses the transfer when others need its memory, and only then.
const PACE: usize = 64 * 1024;
/// What a request that waits for somebody else takes for its answer, which counts in full once it is there.
const RESERVED: usize = 64 * 1024;

/// How fast a client takes an answer or sends a request.
struct Transfer {
    since: Instant,
    moved: usize,
    /// Bytes a second in the window before this one.
    before: Option<usize>,
}

impl Transfer {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            moved: 0,
            before: None,
        }
    }

    /// The pace of the last window. `None` in the first one.
    fn pace(&self, window: Duration) -> Option<usize> {
        let elapsed = self.since.elapsed();
        if elapsed < window {
            return self.before;
        }
        let ms = usize::try_from(elapsed.as_millis()).unwrap_or(usize::MAX);
        Some(self.moved.saturating_mul(1000) / ms.max(1))
    }

    fn progress(&mut self, bytes: usize, window: Duration) {
        self.moved += bytes;
        if self.since.elapsed() >= window {
            *self = Self {
                before: self.pace(window),
                ..Self::new()
            };
        }
    }
}

struct Holder {
    key: Key,
    bytes: usize,
    /// The part of a request without an answer.
    waiting: usize,
    /// There while the client sends or reads.
    transfer: Option<Transfer>,
    evicted: bool,
    notify: Arc<Notify>,
}

#[derive(Default)]
struct State {
    used: usize,
    next: u64,
    holders: HashMap<u64, Holder>,
    /// What each client has in requests without an answer.
    waiting: HashMap<Key, usize>,
    /// The share that may go beyond the limit.
    beyond: Option<u64>,
}

pub(crate) struct Memory {
    limit: usize,
    window: Duration,
    state: Mutex<State>,
}

impl State {
    fn set(&mut self, id: u64, bytes: usize, waiting: usize) {
        let Some(holder) = self.holders.get_mut(&id) else {
            return;
        };
        self.used = self.used - holder.bytes + bytes;
        holder.bytes = bytes;
        if holder.waiting != waiting {
            let all = self.waiting.entry(holder.key.clone()).or_default();
            *all = *all - holder.waiting + waiting;
            if *all == 0 {
                self.waiting.remove(&holder.key);
            }
            holder.waiting = waiting;
        }
    }

    /// Ends the slowest transfers, if that gives `needed` bytes.
    fn evict(&mut self, needed: usize, window: Duration) {
        let mut slow: Vec<(usize, u64, usize)> = self
            .holders
            .iter()
            // the others would give nothing
            .filter(|(_, holder)| holder.bytes > SMALL)
            .filter_map(|(id, holder)| {
                let pace = holder.transfer.as_ref()?.pace(window)?;
                (pace < PACE).then_some((pace, *id, holder.bytes))
            })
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
            self.set(id, 0, 0);
            if self.beyond == Some(id) {
                self.beyond = None;
            }
            if let Some(holder) = self.holders.get_mut(&id) {
                holder.evicted = true;
                holder.notify.notify_one();
            }
        }
    }
}

impl Memory {
    pub fn new(limit: usize) -> Arc<Self> {
        Self::with(limit, WINDOW)
    }

    pub fn with(limit: usize, window: Duration) -> Arc<Self> {
        Arc::new(Self {
            limit,
            window,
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

    /// The share of a new request of a client, still empty.
    pub fn share(self: &Arc<Self>, key: &Key) -> Arc<Share> {
        let notify = Arc::new(Notify::new());
        let mut state = self.lock();
        let id = state.next;
        state.next += 1;
        state.holders.insert(
            id,
            Holder {
                key: key.clone(),
                bytes: 0,
                waiting: 0,
                transfer: None,
                evicted: false,
                notify: notify.clone(),
            },
        );
        Arc::new(Share {
            memory: self.clone(),
            id,
            refused: AtomicBool::new(false),
            many: AtomicBool::new(false),
            notify,
        })
    }

    /// Whether a share may have `bytes` bytes. `must` makes room, but asks no permission.
    fn fits(&self, state: &mut State, id: u64, bytes: usize, must: bool) -> bool {
        let has = state.holders.get(&id).map_or(0, |holder| holder.bytes);
        let more = bytes.saturating_sub(has);
        if more == 0 || state.used + more <= self.limit || state.beyond == Some(id) {
            return true;
        }
        state.evict(state.used + more - self.limit, self.window);
        if state.used + more > self.limit {
            if state.beyond.is_some() {
                return must;
            }
            state.beyond = Some(id);
        }
        true
    }

    /// Gives back the place beyond the limit when it is not needed any more.
    fn settle(&self, state: &mut State, id: u64) {
        if state.beyond == Some(id) && state.used <= self.limit {
            state.beyond = None;
        }
    }
}

/// What one request and its answer hold of the memory, until it is dropped.
pub(crate) struct Share {
    memory: Arc<Memory>,
    id: u64,
    refused: AtomicBool,
    /// Set for a connection that gives one answer after another: a refusal is then for the one that asked only.
    many: AtomicBool,
    notify: Arc<Notify>,
}

impl Share {
    /// The request, or whatever else a connection keeps, has `bytes` bytes now. One client may have as much of it as is
    /// free, so that it never has more than half of the memory with requests that nobody has answered.
    pub fn hold(&self, bytes: usize) -> bool {
        let mut state = self.memory.lock();
        let Some(holder) = state.holders.get(&self.id) else {
            return false;
        };
        if holder.evicted {
            return false;
        }
        if bytes > SMALL && bytes > holder.bytes {
            let all = state.waiting.get(&holder.key).map_or(0, |all| *all);
            let others = all - holder.waiting;
            let used = state.used - holder.bytes + bytes;
            let free = self.memory.limit.saturating_sub(used);
            // a single one may be larger, like an answer
            if others > 0 && others + bytes > free {
                return false;
            }
            if !self.memory.fits(&mut state, self.id, bytes, false) {
                return false;
            }
        }
        state.set(self.id, bytes, bytes);
        self.memory.settle(&mut state, self.id);
        true
    }

    /// Takes what a request needs before it waits for somebody else.
    pub fn reserve(&self) -> bool {
        !self.refused() && self.hold(self.request() + RESERVED)
    }

    /// From now on the share is for many answers.
    pub fn answers_many(&self) {
        self.many.store(true, Ordering::Relaxed);
    }

    /// The answer has `bytes` bytes by now, or had more. Once refused, it is given up.
    pub fn grow(&self, bytes: usize) -> bool {
        if self.refused() {
            return false;
        }
        let mut state = self.memory.lock();
        let Some((has, waiting)) = state.holders.get(&self.id).map(|h| (h.bytes, h.waiting)) else {
            return true;
        };
        let all = waiting.saturating_add(bytes);
        if all <= has {
            return true;
        }
        if bytes > SMALL && !self.memory.fits(&mut state, self.id, all, false) {
            if !self.many.load(Ordering::Relaxed) {
                self.refused.store(true, Ordering::Relaxed);
            }
            return false;
        }
        state.set(self.id, all, waiting);
        true
    }

    pub fn refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    fn request(&self) -> usize {
        let state = self.memory.lock();
        state.holders.get(&self.id).map_or(0, |h| h.waiting)
    }

    /// The request is done and gone, and its answer is there, with `bytes` bytes.
    pub fn charge(&self, bytes: usize) {
        let mut state = self.memory.lock();
        if bytes > SMALL {
            self.memory.fits(&mut state, self.id, bytes, true);
        }
        state.set(self.id, bytes, 0);
        self.memory.settle(&mut state, self.id);
    }

    /// The request turned out to be of another client than the connection.
    pub fn belongs_to(&self, key: &Key) {
        let mut state = self.memory.lock();
        let Some((bytes, waiting)) = state.holders.get(&self.id).map(|h| (h.bytes, h.waiting))
        else {
            return;
        };
        state.set(self.id, bytes, 0);
        if let Some(holder) = state.holders.get_mut(&self.id) {
            holder.key = key.clone();
        }
        state.set(self.id, bytes, waiting);
    }

    /// The client moved so many bytes of what the share is for. The first call starts the watch.
    pub fn progress(&self, bytes: usize) {
        let mut state = self.memory.lock();
        if let Some(holder) = state.holders.get_mut(&self.id) {
            holder
                .transfer
                .get_or_insert_with(Transfer::new)
                .progress(bytes, self.memory.window);
        }
    }

    /// Nothing is left for the client to do. `false` when it was too slow and others got the memory.
    pub fn complete(&self) -> bool {
        let mut state = self.memory.lock();
        let Some(holder) = state.holders.get_mut(&self.id) else {
            return true;
        };
        holder.transfer = None;
        !std::mem::take(&mut holder.evicted)
    }

    /// Completes when others need the memory of a slow client.
    pub async fn evicted(&self) {
        loop {
            let notified = self.notify.notified();
            let evicted = {
                let state = self.memory.lock();
                state.holders.get(&self.id).is_some_and(|h| h.evicted)
            };
            if evicted {
                return;
            }
            notified.await;
        }
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        let mut state = self.memory.lock();
        state.set(self.id, 0, 0);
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
    /// not at all. The answer of a [`Later`](crate::Later) is sent as it is. A WebSocket has no 503: only the answer
    /// that asked is refused, and the next one asks anew.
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

    fn key(name: &str) -> Key {
        Key::from(name)
    }

    fn share(memory: &Arc<Memory>) -> Arc<Share> {
        memory.share(&key("a"))
    }

    #[test]
    fn beyond_the_limit_only_one_goes_on() {
        let memory = Memory::new(100 * KIB);
        let (a, b, c) = (share(&memory), share(&memory), share(&memory));
        assert!(a.grow(60 * KIB) && b.grow(40 * KIB));
        // the first that needs more gets it, and more again
        assert!(a.grow(500 * KIB) && a.grow(900 * KIB));
        assert!(!b.grow(41 * KIB));
        assert!(b.refused() && !b.grow(1));
        // what is small always goes
        assert!(c.grow(SMALL) && !c.grow(SMALL + 1));
        drop(a);
        let d = share(&memory);
        assert!(d.grow(30 * KIB));
        drop((b, c, d));
        assert_eq!(memory.lock().used, 0);
        assert!(memory.lock().holders.is_empty());
        assert!(memory.lock().waiting.is_empty());
    }

    #[test]
    fn a_request_counts_until_its_answer_is_there() {
        let memory = Memory::new(100 * KIB);
        let (a, b) = (share(&memory), memory.share(&key("b")));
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
        assert!(!share(&memory).grow(SMALL + 1));
        b.charge(1);
        assert!(share(&memory).grow(SMALL + 1));
    }

    #[test]
    fn what_is_compressed_gives_room() {
        let memory = Memory::new(100 * KIB);
        let (a, b) = (share(&memory), share(&memory));
        assert!(a.grow(800 * KIB));
        assert!(!share(&memory).grow(20 * KIB));
        a.charge(80 * KIB);
        assert!(b.grow(20 * KIB) && b.grow(200 * KIB));
    }

    #[test]
    fn requests_of_one_client_take_half() {
        let memory = Memory::new(1200 * KIB);
        let of = |name: &str| {
            let held: Vec<_> = std::iter::from_fn(|| {
                let share = memory.share(&key(name));
                share.hold(100 * KIB).then_some(share)
            })
            .collect();
            held
        };
        let a = of("a");
        assert_eq!(a.len(), 6);
        // the next one gets half of the rest
        let b = of("b");
        assert_eq!(b.len(), 3);
        // another name for a request takes it from the client
        for share in &a {
            share.belongs_to(&key("c"));
        }
        assert_eq!(of("a").len(), 1);
        assert!(of("c").is_empty());
        // a request that waits takes little
        let one = memory.share(&key("d"));
        assert!(one.hold(100) && one.reserve());
        assert_eq!(one.request(), 100 + RESERVED);
        drop((a, b, one));
        assert_eq!(memory.used(), 0);
        assert!(memory.lock().waiting.is_empty());
        // alone, one may have more than all
        assert!(memory.share(&key("a")).hold(5000 * KIB));
    }

    #[tokio::test]
    async fn slow_clients_make_room_and_the_slowest_goes_first() {
        const WINDOW: Duration = Duration::from_millis(100);
        let memory = Memory::with(300 * KIB, WINDOW);
        let (fast, slow, slower) = (share(&memory), share(&memory), share(&memory));
        for share in [&fast, &slow, &slower] {
            share.charge(90 * KIB);
            share.progress(0);
        }
        let _beyond = {
            let share = share(&memory);
            assert!(share.grow(40 * KIB));
            share
        };
        // nobody loses a transfer at once
        assert!(!share(&memory).grow(50 * KIB));
        std::thread::sleep(WINDOW);
        fast.progress(80 * KIB);
        slow.progress(2 * KIB);
        slower.progress(KIB);
        // some progress in this window does not help
        slow.progress(KIB);
        assert!(memory.used() > 300 * KIB);
        let next = share(&memory);
        assert!(next.grow(50 * KIB));
        slower.evicted().await;
        assert!(!slower.hold(1) && !slower.complete() && slower.complete());
        assert!(slow.complete() && fast.complete());
        // nothing is taken from those that are done with their client
        assert!(!share(&memory).grow(200 * KIB));
        assert_eq!(memory.used(), 270 * KIB);
    }
}
