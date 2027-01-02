// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

type Lock = Arc<Mutex<()>>;

/// Doubles numbers. Those from 100 on only when the lock is free.
fn doubling(lock: &Lock) -> Aside<u32, u32> {
    let lock = lock.clone();
    Aside::new("test", "a test", move |number| {
        if *number >= 100 {
            drop(lock.lock());
        }
        number * 2
    })
}

#[test]
fn a_silent_one_costs_the_others_nothing() {
    let lock = Lock::default();
    let mut aside = doubling(&lock);
    let guard = lock.lock().unwrap();
    let questions = vec![1, 100, 2, 101, 3];
    let without = [Some(2), None, Some(4), None, Some(6)];
    assert_eq!(aside.ask(questions.clone()), without);
    // they still hold their threads, and nobody waits again
    assert_eq!(aside.ask(questions.clone()), without);
    assert_eq!(aside.held.len(), 2);

    drop(guard);
    let all = [2, 200, 4, 202, 6].map(Some);
    nd_test::wait_until("all answers", || aside.ask(questions.clone()) == all);
    assert!(aside.held.is_empty());
}

/// Answers that come in the moment when the waiting ends.
#[test]
fn a_question_that_was_answered_late_is_asked_again() {
    let patience = Duration::from_millis(10);
    let look = move |number: &u32| {
        std::thread::sleep(patience + Duration::from_micros(u64::from(*number)));
        *number
    };
    let mut aside = Aside::new("test", "a test", look).with_patience(patience);
    for round in 0..300 {
        aside.ask(vec![round % 50 * 20, 10_000]);
    }
    nd_test::wait_until("no thread waits", || {
        aside.forget_answered();
        aside.held.is_empty()
    });
}

#[test]
fn the_limit_is_on_silence_and_not_on_all_the_work() {
    let look = |number: &u32| {
        std::thread::sleep(Duration::from_millis(1));
        *number
    };
    let patience = Duration::from_millis(500);
    let mut aside = Aside::new("test", "a test", look).with_patience(patience);
    let start = Instant::now();
    let answers = aside.ask((0..800).collect());
    assert!(start.elapsed() > patience);
    assert!(answers.into_iter().eq((0..800).map(Some)));
}

#[test]
fn the_number_of_threads_has_a_limit() {
    let lock = Lock::default();
    let mut aside = doubling(&lock);
    let _guard = lock.lock().unwrap();
    assert!(aside.ask((100..150).collect()).iter().all(Option::is_none));
    assert_eq!(aside.held.len(), HELD_MAX);
    assert_eq!(aside.ask(vec![1]), [None]);
}
