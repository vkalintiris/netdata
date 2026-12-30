// SPDX-License-Identifier: GPL-3.0-or-later
//! The processor time of exporting. In C each instance has a thread, and its time is that of the instance. Here the work moves
//! between threads that also do other things, so the time is taken around each piece of it.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use nix::sys::resource::{UsageWho, getrusage};
use nix::sys::time::TimeValLike as _;

/// Microseconds since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTime {
    pub user: u64,
    pub system: u64,
}

#[derive(Default)]
pub(crate) struct Meter {
    user: AtomicU64,
    system: AtomicU64,
}

/// Of this thread.
fn now() -> CpuTime {
    let microseconds = |time: nix::sys::time::TimeVal| time.num_microseconds().unsigned_abs();
    getrusage(UsageWho::RUSAGE_THREAD).map_or(CpuTime::default(), |usage| CpuTime {
        user: microseconds(usage.user_time()),
        system: microseconds(usage.system_time()),
    })
}

impl Meter {
    pub(crate) fn time(&self) -> CpuTime {
        CpuTime {
            user: self.user.load(Ordering::Relaxed),
            system: self.system.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn measure<T>(&self, work: impl FnOnce() -> T) -> T {
        let before = now();
        let done = work();
        let after = now();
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
    use std::time::{Duration, Instant};

    fn burn() {
        let used = now().user + now().system;
        while now().user + now().system < used + 30_000 {}
    }

    #[tokio::test]
    async fn only_the_work_counts_not_the_waits() {
        let (one, other) = (Meter::default(), Meter::default());
        let start = Instant::now();
        let work = async {
            burn();
            tokio::time::sleep(Duration::from_millis(300)).await;
            burn();
        };
        // on the same thread
        tokio::join!(one.measure_all(work), other.measure_all(async { burn() }));
        assert!(start.elapsed() >= Duration::from_millis(300));
        let sum = |meter: &Meter| meter.time().user + meter.time().system;
        assert!((60_000..90_000).contains(&sum(&one)), "{:?}", one.time());
        assert!((30_000..50_000).contains(&sum(&other)));
    }
}
