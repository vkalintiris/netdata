// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs with threads of their own. All queries of a process share the threads, and one that gets none proves nothing here, so
//! each test has a process of its own.

use std::sync::atomic::{AtomicUsize, Ordering};

use nd_query::{Control, MetricInput, Options};
use nd_weights::{Method, run};

use crate::{fixture::fixture, request, scores};

fn many() -> Vec<MetricInput> {
    let one = fixture();
    let count = one.len() * 30;
    one.into_iter().cycle().take(count).collect()
}

fn control(threads: usize) -> Control<'static> {
    Control {
        threads,
        ..Control::default()
    }
}

#[test]
fn threads_do_not_change_the_answer() {
    nd_test::alone!(|| {
        let metrics = many();
        for method in [Method::Ks2, Method::Volume, Method::AnomalyRate] {
            let one = run(&request(method), &metrics, &control(1), None).unwrap();
            let progress = AtomicUsize::new(0);
            let eight = run(&request(method), &metrics, &control(8), Some(&progress)).unwrap();
            assert_eq!(scores(&one), scores(&eight), "{method:?}");
            assert_eq!(one.statistics, eight.statistics);
            assert!(!one.results.is_empty());
            assert_eq!(one.examined, metrics.len());
            assert_eq!(progress.load(Ordering::Relaxed), metrics.len());
        }
    });
}

#[test]
fn a_percentage_of_one_query_is_of_all_of_it_whatever_the_threads() {
    nd_test::alone!(|| {
        let metrics = many();
        let mut request = request(Method::Value);
        request.as_one_query = true;
        request.options |= Options::PERCENTAGE | Options::ABSOLUTE;
        let one = run(&request, &metrics, &control(1), None).unwrap();
        let eight = run(&request, &metrics, &control(8), None).unwrap();
        assert_eq!(scores(&one), scores(&eight));
        let total: f64 = one.results.iter().map(|w| w.value).sum();
        assert!((total - 100.0).abs() < 1e-9, "{total}");

        // each metric alone is all of itself
        request.as_one_query = false;
        let alone = run(&request, &metrics, &control(8), None).unwrap();
        assert!(alone.results.iter().all(|w| w.value == 100.0));
    });
}
