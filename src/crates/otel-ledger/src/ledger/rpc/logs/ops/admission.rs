//! Admission: a limit of calls in flight per operation, with a short wait
//! before a call over it is answered busy (design 2.2, "Busy").
//!
//! The limits are sized so that one page never reaches them by itself: it
//! has at most one `rows` and one `stats` call in flight per question, and a
//! few light calls (`fields`, `suggest`, `record`). A second tab or user
//! shares them. A `search` call is a `rows` walk and takes a place of `rows`.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::wire::Op;

const ROWS_IN_FLIGHT: usize = 4;
const STATS_IN_FLIGHT: usize = 4;
const FIELDS_IN_FLIGHT: usize = 4;
const SUGGEST_IN_FLIGHT: usize = 8;
const RECORD_IN_FLIGHT: usize = 8;

/// How long a call over the limit waits for a place before it is answered
/// busy: long enough to absorb a burst, short against the agent's 10 s.
pub(super) const ADMISSION_WAIT: Duration = Duration::from_millis(500);

/// What a busy answer asks the page to wait before it tries again; the page
/// spreads its retries around it.
pub(super) const RETRY_AFTER_MS: u64 = 1_000;

/// A call's place, shared by the call and the blocking work it starts. A
/// cancelled call's future is dropped where it waits, with its share, while
/// its blocking work runs on until it next checks the call's token: the
/// place frees once both are gone, so the limit holds for the work too.
pub(super) type Place = Arc<OwnedSemaphorePermit>;

pub(crate) struct Admission {
    rows: Arc<Semaphore>,
    stats: Arc<Semaphore>,
    fields: Arc<Semaphore>,
    suggest: Arc<Semaphore>,
    record: Arc<Semaphore>,
    wait: Duration,
}

impl Admission {
    pub(super) fn new() -> Self {
        Self {
            rows: Arc::new(Semaphore::new(ROWS_IN_FLIGHT)),
            stats: Arc::new(Semaphore::new(STATS_IN_FLIGHT)),
            fields: Arc::new(Semaphore::new(FIELDS_IN_FLIGHT)),
            suggest: Arc::new(Semaphore::new(SUGGEST_IN_FLIGHT)),
            record: Arc::new(Semaphore::new(RECORD_IN_FLIGHT)),
            wait: ADMISSION_WAIT,
        }
    }

    /// The same limit for every operation and another wait, for tests.
    #[cfg(test)]
    pub(super) fn with_limit(limit: usize, wait: Duration) -> Self {
        let semaphore = || Arc::new(Semaphore::new(limit));
        Self {
            rows: semaphore(),
            stats: semaphore(),
            fields: semaphore(),
            suggest: semaphore(),
            record: semaphore(),
            wait,
        }
    }

    /// A place for a call of `op`, held until every share of it drops;
    /// `None` when none freed within the wait: the call is answered busy.
    pub(super) async fn admit(&self, op: Op) -> Option<Place> {
        let semaphore = match op {
            Op::Rows | Op::Search => &self.rows,
            Op::Stats => &self.stats,
            Op::Fields => &self.fields,
            Op::Suggest => &self.suggest,
            Op::Record => &self.record,
        };
        let permit = tokio::time::timeout(self.wait, Arc::clone(semaphore).acquire_owned()).await;
        match permit {
            Ok(Ok(permit)) => Some(Arc::new(permit)),
            // The semaphores are never closed; a closed one admits nobody.
            Ok(Err(_)) | Err(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A call over the limit waits; it gets the place freed during its wait,
    // and is refused when none frees. Other operations are not affected.
    #[tokio::test]
    async fn a_call_over_the_limit_waits_briefly_then_is_refused() {
        let wait = Duration::from_millis(200);
        let admission = Arc::new(Admission::with_limit(1, wait));
        let held = admission
            .admit(Op::Stats)
            .await
            .expect("the first call is admitted");

        assert!(
            admission.admit(Op::Rows).await.is_some(),
            "another operation has its own limit"
        );

        let waiting = tokio::spawn({
            let admission = Arc::clone(&admission);
            async move { admission.admit(Op::Stats).await.is_some() }
        });
        tokio::time::sleep(wait / 4).await;
        drop(held);
        assert!(
            waiting.await.unwrap(),
            "a place freed during the wait is taken"
        );

        let _held = admission.admit(Op::Stats).await.unwrap();
        let started = std::time::Instant::now();
        assert!(admission.admit(Op::Stats).await.is_none());
        assert!(started.elapsed() >= wait, "refused after the wait");
    }

    // A `search` call is a rows walk: it shares the places of `rows`, and
    // leaves those of `stats` alone.
    #[tokio::test]
    async fn a_search_call_takes_a_place_of_rows() {
        let admission = Admission::with_limit(1, Duration::from_millis(20));
        let held = admission.admit(Op::Search).await.expect("admitted");
        let admitted = (
            admission.admit(Op::Rows).await.is_some(),
            admission.admit(Op::Search).await.is_some(),
            admission.admit(Op::Stats).await.is_some(),
        );
        drop(held);
        assert_eq!(
            (admitted, admission.admit(Op::Rows).await.is_some()),
            ((false, false, true), true)
        );
    }

    // One page in flight: one rows, one stats and the light calls of a page
    // are all admitted at once.
    #[tokio::test]
    async fn one_page_never_reaches_the_limits() {
        let admission = Admission::new();
        let mut permits = Vec::new();
        for op in [
            Op::Rows,
            Op::Stats,
            Op::Fields,
            Op::Suggest,
            Op::Suggest,
            Op::Record,
        ] {
            permits.push(admission.admit(op).await.expect("admitted"));
        }
    }
}
