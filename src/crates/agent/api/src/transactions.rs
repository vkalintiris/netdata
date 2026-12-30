// SPDX-License-Identifier: GPL-3.0-or-later
//! The API requests that run, and the last ones that finished: what `progress` answers from. C: `progress.c`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nd_base::Microseconds;
use nd_http::{Method, Request, Transport};
use uuid::Uuid;

/// How many finished requests are kept.
const KEPT: usize = 200;
/// How much of the URL of a request is kept.
const MAX_QUERY: usize = 4096;

/// A request, for the function that lists them.
#[derive(Clone, Debug)]
pub struct Transaction {
    pub id: Uuid,
    pub method: Method,
    pub query: String,
    /// Empty when unknown.
    pub client: String,
    pub from_cloud: bool,
    pub started: Microseconds,
    pub done: u64,
    /// 0 while the amount of work is not known.
    pub all: u64,
    pub finished: Option<Finished>,
    clock: Instant,
}

#[derive(Clone, Copy, Debug)]
pub struct Finished {
    pub at: Microseconds,
    pub duration: Duration,
    pub code: u16,
    pub size: usize,
    /// After compression. 0 until the web server reports it with [`Transactions::sent`].
    pub sent: usize,
}

#[derive(Default)]
struct State {
    all: HashMap<Uuid, Transaction>,
    /// The finished ones, oldest first.
    finished: VecDeque<Uuid>,
}

#[derive(Default)]
pub struct Transactions(Mutex<State>);

/// Ends the transaction when it goes away, whatever happens to the handler.
pub(crate) struct Running {
    of: Arc<Transactions>,
    id: Uuid,
    pub code: u16,
    pub size: usize,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.of.finish(self.id, self.code, self.size);
    }
}

pub(crate) fn now() -> Microseconds {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as Microseconds)
}

impl Transactions {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // a panic elsewhere leaves at worst an entry that never finishes
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn start(self: &Arc<Self>, req: &Request) -> Running {
        let id = req.transaction;
        // users see it in the function that lists the requests
        let mut query = req.url_for_log();
        query.truncate(query.floor_char_boundary(MAX_QUERY));
        // or the memory of a long one stays
        query.shrink_to_fit();
        let transaction = Transaction {
            id,
            method: req.method,
            query,
            client: req.client_address().to_string(),
            from_cloud: req.client.transport == Transport::Cloud,
            started: now(),
            done: 0,
            all: 0,
            finished: None,
            clock: Instant::now(),
        };
        if !id.is_nil() {
            let mut state = self.lock();
            if state.all.insert(id, transaction).is_some() {
                state.finished.retain(|other| *other != id);
            }
        }
        Running {
            of: self.clone(),
            id,
            code: 500,
            size: 0,
        }
    }

    fn finish(&self, id: Uuid, code: u16, size: usize) {
        let mut state = self.lock();
        let Some(t) = state.all.get_mut(&id).filter(|t| t.finished.is_none()) else {
            return;
        };
        t.finished = Some(Finished {
            at: now(),
            duration: t.clock.elapsed(),
            code,
            size,
            sent: 0,
        });
        state.finished.push_back(id);
        if state.finished.len() > KEPT
            && let Some(oldest) = state.finished.pop_front()
        {
            state.all.remove(&oldest);
        }
    }

    /// The web server sent the answer (`nd_http::Handler::completed`).
    pub fn sent(&self, id: Uuid, bytes: usize) {
        if let Some(finished) = self
            .lock()
            .all
            .get_mut(&id)
            .and_then(|t| t.finished.as_mut())
        {
            finished.sent = bytes;
        }
    }

    /// `all` units of work are to be done. A smaller number than before is ignored.
    pub fn expect(&self, id: Uuid, all: u64) {
        if let Some(t) = self.lock().all.get_mut(&id) {
            t.all = t.all.max(all);
        }
    }

    /// `more` units are done.
    pub fn step(&self, id: Uuid, more: u64) {
        if let Some(t) = self.lock().all.get_mut(&id) {
            t.done = t.done.saturating_add(more);
        }
    }

    /// The totals that a function reports. Zeros tell nothing.
    pub fn report(&self, id: Uuid, done: u64, all: u64) {
        if let Some(t) = self.lock().all.get_mut(&id) {
            t.done = if done == 0 { t.done } else { done };
            t.all = if all == 0 { t.all } else { all };
        }
    }

    pub fn get(&self, id: Uuid) -> Option<Transaction> {
        self.lock().all.get(&id).cloned()
    }

    pub fn list(&self) -> Vec<Transaction> {
        self.lock().all.values().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: u128) -> Request {
        let mut request = Request::default();
        request.transaction = Uuid::from_u128(id);
        request
    }

    #[test]
    fn the_url_is_cut_at_a_character_and_has_no_secrets() {
        let all = Transactions::new();
        let mut request = request(1);
        let secret = "s".repeat(MAX_QUERY);
        request.url_as_received = format!("/api/v3/claim?key={secret}&token={secret}&a=b").into();
        let running = all.start(&request);
        let query = |id| all.get(id).unwrap().query;
        assert_eq!(
            query(request.transaction),
            "/api/v3/claim?key=XXX&token=XXX&a=b"
        );
        drop(running);
        request.url_as_received = format!("/{}", "\u{e9}".repeat(MAX_QUERY)).into();
        let _running = all.start(&request);
        // the last one would end a byte after the limit
        assert_eq!(query(request.transaction).len(), MAX_QUERY - 1);
    }

    #[test]
    fn keeps_what_runs_and_the_last_finished() {
        let all = Transactions::new();
        let running = all.start(&request(1));
        for id in 2..=(KEPT as u128 + 3) {
            drop(all.start(&request(id)));
        }
        assert_eq!(all.list().len(), KEPT + 1);
        assert!(all.get(Uuid::from_u128(2)).is_none());
        all.expect(Uuid::from_u128(1), 10);
        all.step(Uuid::from_u128(1), 3);
        let t = all.get(Uuid::from_u128(1)).unwrap();
        assert_eq!((t.done, t.all, t.finished.is_none()), (3, 10, true));
        drop(running);
        assert_eq!(
            all.get(Uuid::from_u128(1)).unwrap().finished.unwrap().code,
            500
        );
        // a finished one that comes again runs, and is there once
        let again = all.start(&request(1));
        assert_eq!(all.lock().finished.len(), KEPT - 1);
        drop(again);
        assert_eq!(all.lock().finished.len(), KEPT);
    }
}
