// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::atomic::AtomicBool;

use super::*;

struct Bench {
    shop: Arc<Shop>,
    gave_up: Arc<AtomicBool>,
}

impl Bench {
    fn new() -> Self {
        let gave_up = Arc::new(AtomicBool::new(false));
        let to = gave_up.clone();
        Self {
            shop: Arc::new(Shop {
                workers: Arc::new(Semaphore::new(1)),
                hanging: AtomicUsize::new(0),
                give_up: Box::new(move |_| to.store(true, Relaxed)),
            }),
            gave_up,
        }
    }
    /// A function begins, and its call is over. It waits for the place of the one before.
    async fn abandoned(&self) -> SharedWork {
        let permit = self.shop.workers.clone().acquire_owned().await.unwrap();
        let work = Arc::new(Mutex::new(Work::Runs { _place: permit }));
        tokio::spawn(self.shop.clone().look_after("test".into(), work.clone()));
        work
    }
}

const MINUTE: Duration = Duration::from_secs(61);

#[tokio::test(start_paused = true)]
async fn functions_that_return_late_do_not_end_the_program() {
    let bench = Bench::new();
    let start = tokio::time::Instant::now();
    let mut late = Vec::new();
    for _ in 0..4 {
        late.push(bench.abandoned().await);
    }
    // each took the place of the one before after the grace
    assert_eq!(start.elapsed().as_secs(), 3 * GRACE.as_secs());
    for work in &late {
        bench.shop.returned(work);
    }
    tokio::time::sleep(MINUTE).await;
    assert_eq!(bench.shop.hanging.load(Relaxed), 0);
    assert!(!bench.gave_up.load(Relaxed));
    assert_eq!(bench.shop.workers.available_permits(), 1);
}

#[tokio::test(start_paused = true)]
async fn functions_that_hang_end_the_program() {
    let bench = Bench::new();
    let first = bench.abandoned().await;
    bench.abandoned().await;
    tokio::time::sleep(MINUTE).await;
    assert_eq!(bench.shop.hanging.load(Relaxed), 2);
    // one returned after all
    bench.shop.returned(&first);
    bench.abandoned().await;
    tokio::time::sleep(MINUTE).await;
    assert!(!bench.gave_up.load(Relaxed));
    bench.abandoned().await;
    tokio::time::sleep(MINUTE).await;
    assert!(bench.gave_up.load(Relaxed));
}

#[test]
fn a_table_says_until_when_it_is_good() {
    let answer = Answer::table(JsonWriter::new(JsonOptions::MINIFY), 5);
    let body = String::from_utf8(answer.body).unwrap();
    assert!(
        body.contains(&format!("\"expires\":{}", answer.expires)),
        "{body}"
    );
    assert!(answer.expires >= now() + 4);
}
