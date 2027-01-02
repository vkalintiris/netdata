// SPDX-License-Identifier: GPL-3.0-or-later
//! The processor time of exporting. In C each instance has a thread, and its time is that of the instance. Here the work moves
//! between threads that also do other things, so the time is taken around each piece of it.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

/// Microseconds since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTime {
    pub user: u64,
    pub system: u64,
}

/// The processor time of this thread.
fn thread_time() -> CpuTime {
    nd_sys::thread_processor_time()
        .map_or_else(CpuTime::default, |(user, system)| CpuTime { user, system })
}

#[derive(Default)]
pub(crate) struct Meter {
    user: AtomicU64,
    system: AtomicU64,
}

impl Meter {
    pub(crate) fn time(&self) -> CpuTime {
        CpuTime {
            user: self.user.load(Ordering::Relaxed),
            system: self.system.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn measure<T>(&self, work: impl FnOnce() -> T) -> T {
        let before = thread_time();
        let done = work();
        let after = thread_time();
        let user = after.user.saturating_sub(before.user);
        let system = after.system.saturating_sub(before.system);
        self.user.fetch_add(user, Ordering::Relaxed);
        self.system.fetch_add(system, Ordering::Relaxed);
        done
    }

    /// Measures each piece of a future between two waits.
    pub(crate) async fn measure_all<F: Future>(&self, work: F) -> F::Output {
        let mut work = pin!(work);
        std::future::poll_fn(|cx| self.poll(work.as_mut(), cx)).await
    }

    fn poll<F: Future>(&self, work: Pin<&mut F>, cx: &mut Context<'_>) -> Poll<F::Output> {
        self.measure(|| work.poll(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn burn() {
        let total = || {
            let time = thread_time();
            time.user + time.system
        };
        let used = total();
        while total() < used + 30_000 {}
    }

    #[tokio::test]
    async fn only_the_work_counts_not_the_waits() {
        let sum = |time: CpuTime| time.user + time.system;
        let (one, other) = (Meter::default(), Meter::default());
        let before = sum(thread_time());
        let work = async {
            burn();
            tokio::time::sleep(Duration::from_millis(300)).await;
            burn();
        };
        // on the same thread
        tokio::join!(one.measure_all(work), other.measure_all(async { burn() }));
        let used = sum(thread_time()) - before;
        let (one, other) = (sum(one.time()), sum(other.time()));
        assert!(one >= 60_000 && other >= 30_000, "{one} {other}");
        // nothing is counted twice, and nothing that the thread did not work
        assert!(one + other <= used, "{one} + {other} > {used}");
    }
}
