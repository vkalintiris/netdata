//! The account of an engine: the bytes the large messages that all its links
//! receive hold together, and the part of it each link may hold. A message
//! is charged before the decoder allocates it; a charge that does not fit
//! waits. Waits are granted first come, first served, except that a wait
//! whose link is at its part never holds up the waits of other links.
//!
//! A message of up to a quarter of the call's window is never charged: the
//! window of its call covers it. Nothing sent is charged.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use crate::LinkConfig;

/// The account of one engine. Clones share it.
#[derive(Debug, Clone)]
pub(crate) struct Account(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    size: u64,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    used: u64,
    parts: HashMap<u64, PartState>,
    // The waits not granted yet, oldest first.
    queue: VecDeque<u64>,
    // Every wait until its body takes the grant or gives the wait up.
    waits: HashMap<u64, Wait>,
    next_id: u64,
}

#[derive(Debug)]
struct PartState {
    size: u64,
    used: u64,
}

#[derive(Debug)]
struct Wait {
    part: u64,
    bytes: u64,
    waker: Waker,
    granted: bool,
}

/// The outcome of a check of one charge.
enum Check {
    Fits,
    PartFull,
    AccountFull,
}

/// A wait a body holds until it is granted or given up.
#[derive(Debug)]
pub(crate) struct WaitId(u64);

impl Account {
    pub(crate) fn new(size: usize) -> Account {
        Account(Arc::new(Shared {
            size: size as u64,
            state: Mutex::new(State::default()),
        }))
    }

    /// A new part of this account for one link that uses `config`.
    pub(crate) fn part(&self, config: &LinkConfig) -> Part {
        let size = config.message_part as u64;
        let mut state = self.lock();
        let id = state.next_id;
        state.next_id += 1;
        state.parts.insert(id, PartState { size, used: 0 });

        Part(Arc::new(PartHandle {
            account: self.clone(),
            id,
            size,
            free: config.call_window / 4,
        }))
    }

    /// The bytes charged now.
    #[cfg(all(test, feature = "lab"))]
    pub(crate) fn used(&self) -> u64 {
        self.lock().used
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The part of an account one link may hold. Clones share it; the link's
/// bodies hold clones until their charges are released.
#[derive(Debug, Clone)]
pub(crate) struct Part(Arc<PartHandle>);

#[derive(Debug)]
struct PartHandle {
    account: Account,
    id: u64,
    size: u64,
    free: u32,
}

impl Drop for PartHandle {
    fn drop(&mut self) {
        let mut state = self.account.lock();
        let part = state.parts.remove(&self.id);
        debug_assert!(part.is_none_or(|part| part.used == 0));
    }
}

impl Part {
    /// A part with an account of its own of the same size: the part of a
    /// link made without a manager.
    pub(crate) fn alone(config: &LinkConfig) -> Part {
        Account::new(config.message_part).part(config)
    }

    /// The most one message may be: one larger can never be admitted.
    pub(crate) fn size(&self) -> u64 {
        self.0.size
    }

    /// Whether a message of `length` bytes is charged at all.
    pub(crate) fn charges(&self, length: u32) -> bool {
        length > self.0.free
    }

    /// The bytes this part holds now.
    #[cfg(all(test, feature = "lab"))]
    pub(crate) fn used(&self) -> u64 {
        let state = self.0.account.lock();
        state.parts.get(&self.0.id).map_or(0, |part| part.used)
    }

    /// The account this part belongs to.
    #[cfg(all(test, feature = "lab"))]
    pub(crate) fn account(&self) -> &Account {
        &self.0.account
    }

    /// Charges `bytes` when they fit and nothing is waiting before them,
    /// else queues a wait in `wait` and returns `Pending` until it is
    /// granted.
    pub(crate) fn poll_admit(
        &self,
        cx: &mut Context<'_>,
        wait: &mut Option<WaitId>,
        bytes: u64,
    ) -> Poll<()> {
        let account = &self.0.account;
        let mut state = account.lock();

        if let Some(id) = wait.as_ref() {
            let Some(entry) = state.waits.get_mut(&id.0) else {
                unreachable!("a wait stays until its body takes it or gives it up");
            };
            if entry.granted {
                state.waits.remove(&id.0);
                *wait = None;
                return Poll::Ready(());
            }
            if !entry.waker.will_wake(cx.waker()) {
                entry.waker = cx.waker().clone();
            }
            return Poll::Pending;
        }

        if state.queue.is_empty()
            && let Check::Fits = check(&state, account.0.size, self.0.id, bytes)
        {
            state.charge(self.0.id, bytes);
            return Poll::Ready(());
        }

        let id = state.next_id;
        state.next_id += 1;
        state.waits.insert(
            id,
            Wait {
                part: self.0.id,
                bytes,
                waker: cx.waker().clone(),
                granted: false,
            },
        );
        state.queue.push_back(id);
        let woken = state.grant(account.0.size);

        let granted = state.waits.get(&id).is_some_and(|entry| entry.granted);
        let poll = match granted {
            true => {
                state.waits.remove(&id);
                Poll::Ready(())
            }
            false => {
                *wait = Some(WaitId(id));
                Poll::Pending
            }
        };
        drop(state);

        wake(woken);
        poll
    }

    pub(crate) fn release(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let account = &self.0.account;
        let mut state = account.lock();
        state.discharge(self.0.id, bytes);
        let woken = state.grant(account.0.size);
        drop(state);

        wake(woken);
    }

    /// Gives up the wait in `wait`, if any; a grant that came meanwhile is
    /// released.
    pub(crate) fn cancel(&self, wait: &mut Option<WaitId>) {
        let Some(id) = wait.take() else {
            return;
        };
        let account = &self.0.account;
        let mut state = account.lock();

        let Some(entry) = state.waits.remove(&id.0) else {
            unreachable!("a wait stays until its body takes it or gives it up");
        };
        match entry.granted {
            true => state.discharge(self.0.id, entry.bytes),
            false => state.queue.retain(|queued| *queued != id.0),
        }
        let woken = state.grant(account.0.size);
        drop(state);

        wake(woken);
    }
}

fn check(state: &State, size: u64, part: u64, bytes: u64) -> Check {
    let Some(held) = state.parts.get(&part) else {
        unreachable!("a part is in its account while a clone of it lives");
    };

    if held.used.saturating_add(bytes) > held.size {
        return Check::PartFull;
    }
    if state.used.saturating_add(bytes) > size {
        return Check::AccountFull;
    }
    Check::Fits
}

impl State {
    fn charge(&mut self, part: u64, bytes: u64) {
        self.used += bytes;
        if let Some(held) = self.parts.get_mut(&part) {
            held.used += bytes;
        }
    }

    fn discharge(&mut self, part: u64, bytes: u64) {
        self.used -= bytes;
        if let Some(held) = self.parts.get_mut(&part) {
            held.used -= bytes;
        }
    }

    /// Grants the waits that fit now, oldest first. A wait whose part is
    /// full is passed over, and so are the later waits of that part; the
    /// first wait whose part has room but the account has not stops the
    /// others. Gives the wakers to wake once the lock is released.
    fn grant(&mut self, size: u64) -> Vec<Waker> {
        let mut woken = Vec::new();
        let mut full_parts = Vec::new();
        let mut at = 0;

        while at < self.queue.len() {
            let id = self.queue[at];
            let Some(entry) = self.waits.get(&id) else {
                unreachable!("a queued wait is in the waits");
            };
            let (part, bytes) = (entry.part, entry.bytes);
            if full_parts.contains(&part) {
                at += 1;
                continue;
            }

            match check(self, size, part, bytes) {
                Check::PartFull => {
                    full_parts.push(part);
                    at += 1;
                }
                Check::AccountFull => break,
                Check::Fits => {
                    self.charge(part, bytes);
                    self.queue.remove(at);
                    if let Some(entry) = self.waits.get_mut(&id) {
                        entry.granted = true;
                        woken.push(entry.waker.clone());
                    }
                }
            }
        }
        woken
    }
}

fn wake(woken: Vec<Waker>) {
    for waker in woken {
        waker.wake();
    }
}
