//! The accounts of an engine: the bytes the messages of all its links hold
//! together, one account for what it sends and one for what it receives, and
//! the part of each that one link may hold. The two never wait for each
//! other: the received account drains when the local consumers read, the
//! sent one when the far engines read. Were they one, two engines sending to
//! each other could each fill it with chunks the other cannot admit.
//!
//! A received message is charged before the decoder allocates it, a sent
//! chunk when it leaves the service; a charge that does not fit waits. Waits
//! are granted first come, first served, except that a wait whose link is at
//! its part never holds up the waits of other links.
//!
//! A sent chunk is charged whole, also beyond the room, because it exists
//! once the service made it. So only one body at a time may ask for a chunk:
//! the sent account then goes beyond its size by one chunk at most.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

/// The two accounts of an engine, each of the same size. Clones share them.
#[derive(Debug, Clone)]
pub(crate) struct Accounts {
    pub(crate) sent: Account,
    pub(crate) received: Account,
}

impl Accounts {
    pub(crate) fn new(size: usize) -> Accounts {
        Accounts {
            sent: Account::new(size),
            received: Account::new(size),
        }
    }

    /// The parts of one link, of `size` bytes each.
    pub(crate) fn part(&self, size: usize) -> Parts {
        Parts {
            sent: self.sent.part(size),
            received: self.received.part(size),
        }
    }
}

/// The parts of one link: of the sent account and of the received one.
#[derive(Debug, Clone)]
pub(crate) struct Parts {
    pub(crate) sent: Part,
    pub(crate) received: Part,
}

impl Parts {
    /// Parts with accounts of their own of the same size: the parts of a
    /// link made without a manager.
    pub(crate) fn alone(size: usize) -> Parts {
        Accounts::new(size).part(size)
    }
}

/// One account of an engine. Clones share it.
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
    // A grant of room that its body has not turned into a chunk yet.
    room_granted: bool,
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
    need: Need,
    waker: Waker,
    // The bytes charged when the wait was granted.
    granted: Option<u64>,
}

/// What a body waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Need {
    /// A received message of this many bytes, charged whole.
    Bytes(u64),
    /// Room for the next chunk a sending body gets: at least one free byte
    /// in the part and in the account, and no other grant of room open. The
    /// grant reserves all the room that is free; the body ends it with
    /// [`Part::end_room`] once it has the chunk, or has none.
    Room,
}

/// The outcome of a check of one need.
enum Check {
    Fits(u64),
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

    /// A new part of this account, of `size` bytes, for one link.
    fn part(&self, size: usize) -> Part {
        let mut state = self.lock();
        let id = state.next_id;
        state.next_id += 1;
        state.parts.insert(
            id,
            PartState {
                size: size as u64,
                used: 0,
            },
        );

        Part(Arc::new(PartHandle {
            account: self.clone(),
            id,
            size: size as u64,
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
/// bodies and the chunks they sent hold clones until their charges are
/// released.
#[derive(Debug, Clone)]
pub(crate) struct Part(Arc<PartHandle>);

#[derive(Debug)]
struct PartHandle {
    account: Account,
    id: u64,
    size: u64,
}

impl Drop for PartHandle {
    fn drop(&mut self) {
        let mut state = self.account.lock();
        let part = state.parts.remove(&self.id);
        debug_assert!(part.is_none_or(|part| part.used == 0));
    }
}

impl Part {
    /// The most one message may be: one larger can never be admitted.
    pub(crate) fn size(&self) -> u64 {
        self.0.size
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

    /// Charges `need` when it fits and nothing is waiting before it, else
    /// queues a wait in `wait` and returns `Pending` until it is granted.
    /// Gives the bytes charged.
    pub(crate) fn poll_admit(
        &self,
        cx: &mut Context<'_>,
        wait: &mut Option<WaitId>,
        need: Need,
    ) -> Poll<u64> {
        let account = &self.0.account;
        let mut state = account.lock();

        if let Some(id) = wait.as_ref() {
            let Some(entry) = state.waits.get_mut(&id.0) else {
                unreachable!("a wait stays until its body takes it or gives it up");
            };
            if let Some(charged) = entry.granted {
                state.waits.remove(&id.0);
                *wait = None;
                return Poll::Ready(charged);
            }
            if !entry.waker.will_wake(cx.waker()) {
                entry.waker = cx.waker().clone();
            }
            return Poll::Pending;
        }

        if state.queue.is_empty()
            && let Check::Fits(charged) = check(&state, account.0.size, self.0.id, need)
        {
            state.admit(self.0.id, need, charged);
            return Poll::Ready(charged);
        }

        let id = state.next_id;
        state.next_id += 1;
        state.waits.insert(
            id,
            Wait {
                part: self.0.id,
                need,
                waker: cx.waker().clone(),
                granted: None,
            },
        );
        state.queue.push_back(id);
        let woken = state.grant(account.0.size);

        let granted = state.waits.get(&id).and_then(|entry| entry.granted);
        let poll = match granted {
            Some(charged) => {
                state.waits.remove(&id);
                Poll::Ready(charged)
            }
            None => {
                *wait = Some(WaitId(id));
                Poll::Pending
            }
        };
        drop(state);

        wake(woken);
        poll
    }

    /// Ends a grant of room: the `reserved` bytes become a charge of
    /// `chunk`, whatever room is left, because a chunk that exists is counted
    /// whole; zero when the body got no chunk.
    pub(crate) fn end_room(&self, reserved: u64, chunk: u64) {
        let account = &self.0.account;
        let mut state = account.lock();
        state.room_granted = false;
        state.discharge(self.0.id, reserved);
        state.charge(self.0.id, chunk);
        let woken = state.grant(account.0.size);
        drop(state);

        wake(woken);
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
            Some(charged) => {
                state.discharge(self.0.id, charged);
                if entry.need == Need::Room {
                    state.room_granted = false;
                }
            }
            None => state.queue.retain(|queued| *queued != id.0),
        }
        let woken = state.grant(account.0.size);
        drop(state);

        wake(woken);
    }
}

fn check(state: &State, size: u64, part: u64, need: Need) -> Check {
    let Some(held) = state.parts.get(&part) else {
        unreachable!("a part is in its account while a clone of it lives");
    };

    match need {
        Need::Bytes(bytes) => {
            if held.used.saturating_add(bytes) > held.size {
                return Check::PartFull;
            }
            if state.used.saturating_add(bytes) > size {
                return Check::AccountFull;
            }
            Check::Fits(bytes)
        }
        Need::Room => {
            if held.used >= held.size {
                return Check::PartFull;
            }
            if state.used >= size || state.room_granted {
                return Check::AccountFull;
            }
            Check::Fits((held.size - held.used).min(size - state.used))
        }
    }
}

impl State {
    fn admit(&mut self, part: u64, need: Need, charged: u64) {
        self.charge(part, charged);
        if need == Need::Room {
            self.room_granted = true;
        }
    }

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
            let (part, need) = (entry.part, entry.need);
            if full_parts.contains(&part) {
                at += 1;
                continue;
            }

            match check(self, size, part, need) {
                Check::PartFull => {
                    full_parts.push(part);
                    at += 1;
                }
                Check::AccountFull => break,
                Check::Fits(charged) => {
                    self.admit(part, need, charged);
                    self.queue.remove(at);
                    if let Some(entry) = self.waits.get_mut(&id) {
                        entry.granted = Some(charged);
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
