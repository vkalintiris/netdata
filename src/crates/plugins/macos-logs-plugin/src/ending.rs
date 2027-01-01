// SPDX-License-Identifier: GPL-3.0-or-later
//! The end of a plugin that can soon read no more, so that the daemon starts it again.

use std::{
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use crate::{MacosLogs, TIMEOUT_SECONDS, log_store::LogStore};

const WHY: &str = "ending to be started again: the log framework of this macOS keeps a thread for each reading, and few are \
                   left";

/// A query may take so long. One that goes on hangs in the framework, and is not waited for.
const LONGEST_WAIT: Duration = Duration::from_secs(TIMEOUT_SECONDS as u64);

/// The last answer is written after the Function returned it.
const TO_WRITE: Duration = Duration::from_secs(1);

/// The calls that are being answered.
#[derive(Default)]
pub struct Calls {
    running: Mutex<usize>,
    ended: Condvar,
    is_ending: AtomicBool,
}

/// One call, until it is dropped.
pub struct Running<'a>(&'a Calls);

impl Calls {
    fn lock(&self) -> MutexGuard<'_, usize> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn enter(&self) -> Running<'_> {
        *self.lock() += 1;
        Running(self)
    }

    fn wait(&self, longest: Duration) {
        let is_busy = |running: &mut usize| *running > 0;
        // whether the time was over makes no difference
        let _ = self.ended.wait_timeout_while(self.lock(), longest, is_busy);
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        *self.0.lock() -= 1;
        self.0.ended.notify_all();
    }
}

impl<S: LogStore> MacosLogs<S> {
    /// To be called after each answer. When the store is worn out, this calls `end` with the reason: once, on another thread,
    /// and when no query runs any more.
    pub fn end_if_worn_out(self: &Arc<Self>, end: impl FnOnce(String) + Send + 'static) {
        self.end_within(LONGEST_WAIT, end);
    }

    fn end_within(self: &Arc<Self>, longest: Duration, end: impl FnOnce(String) + Send + 'static) {
        if !self.store.is_worn_out() || self.calls.is_ending.swap(true, Relaxed) {
            return;
        }
        let logs = self.clone();
        let wait = move || {
            logs.calls.wait(longest);
            std::thread::sleep(TO_WRITE);
            end(WHY.to_owned());
        };
        if let Err(error) = std::thread::Builder::new().spawn(wait) {
            tracing::error!("cannot start a thread: {error}");
            // the next call tries again
            self.calls.is_ending.store(false, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, time::Instant};

    use logs_query::Control;

    use super::*;
    use crate::{
        Response,
        fake::{FakeLog, entry},
    };

    fn ask(logs: &MacosLogs<FakeLog>) -> Response {
        let deadline = Instant::now() + Duration::from_secs(60);
        let deadline = || deadline;
        let mut ignore = |_, _| {};
        let mut control = Control::new(&deadline, &|| false, &mut ignore);
        logs.answer(
            &[],
            Some(br#"{"after":1700000000,"before":1700000100}"#),
            &mut control,
        )
    }

    /// Asks until the store is worn out, and returns what hears of the end.
    fn wear_out(logs: &Arc<MacosLogs<FakeLog>>, longest: Duration) -> mpsc::Receiver<String> {
        logs.store.loses_threads.store(3, Relaxed);
        let (send, ended) = mpsc::channel();
        for status in [200, 200, 200, 503, 503] {
            assert_eq!(ask(logs).status, status);
            let send = send.clone();
            logs.end_within(longest, move |why| send.send(why).unwrap());
        }
        ended
    }

    #[test]
    fn a_store_that_is_worn_out_ends_the_plugin_once() {
        let logs = Arc::new(MacosLogs::new(FakeLog::new([entry(1)])));
        let ended = wear_out(&logs, Duration::from_secs(600));
        assert_eq!(ended.recv_timeout(Duration::from_secs(20)).unwrap(), WHY);
        // all senders are gone: nobody else ends it
        assert!(ended.recv_timeout(Duration::from_secs(20)).is_err());
        let refused = String::from_utf8(ask(&logs).body).unwrap();
        assert!(refused.contains("starts again"), "{refused}");
    }

    #[test]
    fn the_end_waits_for_a_query_but_not_for_one_that_hangs() {
        let logs = Arc::new(MacosLogs::new(FakeLog::new([entry(1)])));
        let query = logs.calls.enter();
        let ended = wear_out(&logs, Duration::from_secs(600));
        assert!(ended.recv_timeout(TO_WRITE * 2).is_err());
        drop(query);
        assert!(ended.recv_timeout(Duration::from_secs(20)).is_ok());

        let logs = Arc::new(MacosLogs::new(FakeLog::new([entry(1)])));
        let _hangs = logs.calls.enter();
        let ended = wear_out(&logs, Duration::from_millis(100));
        assert!(ended.recv_timeout(Duration::from_secs(20)).is_ok());
    }
}
