// SPDX-License-Identifier: GPL-3.0-or-later
//! What waits between the threads that log and the threads that write. A disk, a pipe or a socket that takes no data
//! holds a writer only; the memory for what waits is bounded, and what finds no room is counted.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::field::Packed;
use crate::types::{Priority, Source};

/// The most memory that the lines of one queue take, about ten thousand of them.
const LIMIT: usize = 8 << 20;

/// Losses are told when this much waits at most: at the limit itself there would be a notice for every line.
const RELIEVED: usize = LIMIT / 4;

/// How long one line may wait for an output that does not take data.
pub(crate) const STALL: Duration = Duration::from_secs(1);

/// How long the end of the process waits for the lines that are not written yet.
pub(crate) const FLUSH: Duration = Duration::from_secs(5);

/// The queues of the logger that has writers first, which is the one of the process: exit and signal handlers have
/// no other way to them.
pub(crate) static OF_PROCESS: OnceLock<std::sync::Arc<Queues>> = OnceLock::new();

pub(crate) enum Work {
    Line {
        source: Source,
        priority: Priority,
        record: Packed,
    },
    /// A finished line of a plugin, for the collector log.
    Raw(Vec<u8>),
}

impl Work {
    pub(crate) fn source(&self) -> Source {
        match self {
            Self::Line { source, .. } => *source,
            Self::Raw(_) => Source::Collector,
        }
    }

    fn size(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Line { record, .. } => record.size(),
                Self::Raw(line) => line.capacity(),
            }
    }

    /// How full the queue may get with this: requests are lost first, errors late, and what ends
    /// the daemon last.
    fn room(&self) -> usize {
        match self {
            Self::Line {
                source: Source::Access,
                ..
            } => LIMIT / 2,
            Self::Line { priority, .. } if *priority <= Priority::Critical => LIMIT,
            Self::Line { priority, .. } if *priority <= Priority::Warning => LIMIT / 8 * 7,
            _ => LIMIT / 4 * 3,
        }
    }
}

#[derive(Default)]
struct Waiting {
    lines: VecDeque<Work>,
    bytes: usize,
    lost: [u64; 5],
}

#[derive(Default)]
pub(crate) struct Queue {
    waiting: Mutex<Waiting>,
    arrived: Condvar,
    /// How many lines were taken in, and how many of them are dealt with. Outside the lock for signal handlers.
    accepted: AtomicU64,
    done: AtomicU64,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        nd_base::lock(&self.waiting)
    }

    /// Never waits for an output.
    pub(crate) fn push(&self, work: Work) {
        let size = work.size();
        let mut waiting = self.lock();
        // whatever its size, a line that nothing is before gets its chance
        if waiting.bytes > 0 && waiting.bytes + size > work.room() {
            count(&mut waiting.lost, work.source(), 1);
            return;
        }
        waiting.bytes += size;
        waiting.lines.push_back(work);
        self.accepted.fetch_add(1, Ordering::SeqCst);
        drop(waiting);
        self.arrived.notify_one();
    }

    /// The next line, for the only writer of this queue. It calls [`Queue::finish`] when it is done with it.
    pub(crate) fn next(&self) -> Work {
        let mut waiting = self.lock();
        loop {
            if let Some(work) = waiting.lines.pop_front() {
                waiting.bytes = waiting.bytes.saturating_sub(work.size());
                return work;
            }
            waiting = self
                .arrived
                .wait(waiting)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(crate) fn finish(&self) {
        self.done.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn lose(&self, source: Source, lines: u64) {
        count(&mut self.lock().lost, source, lines);
    }

    /// The losses to tell about now. They are the caller's from here on.
    pub(crate) fn take_lost(&self) -> [u64; 5] {
        let mut waiting = self.lock();
        if waiting.bytes > RELIEVED {
            return [0; 5];
        }
        std::mem::take(&mut waiting.lost)
    }

    /// Waits until `target` lines are done. It takes no lock and no memory: signal handlers come here.
    fn wait(&self, target: u64, deadline: Instant) -> bool {
        while self.done.load(Ordering::SeqCst) < target {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        true
    }
}

fn count(lost: &mut [u64; 5], source: Source, lines: u64) {
    if let Some(n) = lost.get_mut(source as usize) {
        *n = n.saturating_add(lines);
    }
}

/// Files have a writer of their own: a disk that hangs must not keep an error from the journal.
#[derive(Default)]
pub(crate) struct Queues {
    pub(crate) files: Queue,
    pub(crate) others: Queue,
    /// A flush was in vain, so the next one, a step later in the same end, does not wait again.
    gave_up: AtomicBool,
}

impl Queues {
    /// Waits until everything logged before the call is written, for [`FLUSH`] at most. Safe in a signal handler.
    pub(crate) fn flush(&self) -> bool {
        let wait = if self.gave_up.load(Ordering::SeqCst) {
            Duration::ZERO
        } else {
            FLUSH
        };
        let deadline = Instant::now() + wait;
        let mut flushed = true;
        // the outputs that a disk cannot hold come first
        for queue in [&self.others, &self.files] {
            flushed &= queue.wait(queue.accepted.load(Ordering::SeqCst), deadline);
        }
        self.gave_up.store(!flushed, Ordering::SeqCst);
        flushed
    }

    /// Waits for the lines that are being written, not for those behind them.
    pub(crate) fn pass_current(&self) {
        let deadline = Instant::now() + FLUSH;
        for queue in [&self.others, &self.files] {
            let next = queue.done.load(Ordering::SeqCst) + 1;
            queue.wait(next.min(queue.accepted.load(Ordering::SeqCst)), deadline);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(source: Source, priority: Priority) -> Work {
        let mut record = crate::field::Record::default();
        record.text(crate::field::Field::Msg, "x".repeat(1000));
        Work::Line {
            source,
            priority,
            record: record.into(),
        }
    }

    #[test]
    fn requests_are_lost_first_and_errors_last() {
        let queue = Queue::default();
        let accepted = |source, priority| {
            let before = queue.accepted.load(Ordering::SeqCst);
            for _ in 0..LIMIT / 1000 {
                queue.push(line(source, priority));
            }
            queue.accepted.load(Ordering::SeqCst) - before
        };
        assert!(accepted(Source::Access, Priority::Info) > 1000);
        assert_eq!(accepted(Source::Access, Priority::Info), 0);
        assert!(accepted(Source::Daemon, Priority::Info) > 500);
        assert_eq!(accepted(Source::Health, Priority::Notice), 0);
        assert!(accepted(Source::Daemon, Priority::Error) > 500);
        assert_eq!(accepted(Source::Daemon, Priority::Warning), 0);
        assert!(accepted(Source::Daemon, Priority::Alert) > 500);
        assert_eq!(accepted(Source::Daemon, Priority::Alert), 0);
        assert!(queue.lock().bytes <= LIMIT);

        assert_eq!(queue.take_lost(), [0; 5], "too early");
        for _ in 0..queue.accepted.load(Ordering::SeqCst) {
            queue.next();
            queue.finish();
        }
        assert_eq!(queue.lock().bytes, 0);
        let lost = queue.take_lost();
        assert!(lost[Source::Access as usize] > 0 && lost[Source::Daemon as usize] > 0);
        assert_eq!(queue.take_lost(), [0; 5]);
    }

    #[test]
    fn a_flush_ends_when_a_write_does_not() {
        let queues = Queues::default();
        assert!(queues.flush());
        queues.files.push(line(Source::Daemon, Priority::Error));
        // as a writer that a disk holds
        queues.files.next();
        let start = Instant::now();
        assert!(!queues.flush());
        assert!((FLUSH..FLUSH * 2).contains(&start.elapsed()));
        // the steps after it do not add up
        assert!(!queues.flush());
        assert!(start.elapsed() < FLUSH * 2);
        queues.files.finish();
        assert!(queues.flush());
    }

    #[test]
    fn a_line_larger_than_the_queue_gets_its_chance() {
        let queue = Queue::default();
        queue.push(Work::Raw(vec![b'x'; LIMIT + 1]));
        queue.push(Work::Raw(vec![b'x']));
        assert_eq!(queue.accepted.load(Ordering::SeqCst), 1);
    }
}
