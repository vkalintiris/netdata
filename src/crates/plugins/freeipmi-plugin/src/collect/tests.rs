// SPDX-License-Identifier: GPL-3.0-or-later
use std::{cell::Cell, collections::VecDeque};

use super::*;
use crate::bmc::Reading;

/// Answers as scripted, each read taking `takes`; then fails.
struct Fake<'a> {
    clock: &'a Clock,
    takes: Duration,
    answers: VecDeque<Result<u32, String>>,
}

impl Bmc for Fake<'_> {
    fn sensors(&mut self) -> Result<Vec<Reading>, String> {
        self.event_count().map(|_| Vec::new())
    }
    fn event_count(&mut self) -> Result<u32, String> {
        self.clock.now.set(self.clock.now.get() + self.takes);
        self.answers.pop_front().unwrap_or(Err("gone".into()))
    }
}

/// The sensors have been read.
fn store() -> Store {
    let store = Store::default();
    store.sensors().feed.health = Health::Running;
    store
}

#[derive(Default)]
struct Clock {
    now: Cell<Duration>,
    /// Ticks before the thread is told to end.
    ticks: Cell<u32>,
}

impl Timer for Clock {
    fn now(&self) -> Duration {
        self.now.get()
    }
    fn sleep(&self, time: Duration) -> bool {
        self.now.set(self.now.get() + time);
        true
    }
    fn next_tick(&self, every: u32) -> bool {
        let Some(left) = self.ticks.get().checked_sub(1) else {
            return false;
        };
        self.ticks.set(left);
        self.sleep(Duration::from_secs(every.into()))
    }
}

fn collect(answers: Vec<Result<u32, String>>, takes_ms: u64, ticks: u32) -> (Health, u32, u32) {
    let clock = Clock::default();
    clock.ticks.set(ticks);
    let mut bmc = Fake {
        clock: &clock,
        takes: Duration::from_millis(takes_ms),
        answers: answers.into(),
    };
    let store = store();
    events(&mut bmc, &store, &clock, 30, 5);
    let events = store.events();
    (events.feed.health, events.feed.every, events.count)
}

fn ok(n: usize) -> Vec<Result<u32, String>> {
    (1..).take(n).map(Ok).collect()
}

#[test]
fn no_answer_to_any_probe() {
    assert_eq!(collect(Vec::new(), 100, 3), (Health::Unusable, 0, 0));
}

#[test]
fn a_fast_controller_is_read_as_configured_and_a_slow_one_less_often() {
    assert_eq!(collect(ok(8), 100, 3), (Health::Running, 30, 8));
    // 20 seconds a read: twice that and one more, up to a multiple of the tick of 5
    assert_eq!(collect(ok(5), 20_000, 0), (Health::Running, 45, 5));
    assert_eq!(interval_for(Duration::from_millis(1600), 4), 1);
}

#[test]
fn one_probe_that_answers_is_enough() {
    let mut answers = vec![Err("busy".into()); 4];
    answers.push(Ok(9));
    assert_eq!(collect(answers, 10, 0), (Health::Running, 30, 9));
}

#[test]
fn it_gives_up_after_eleven_failures_in_a_row() {
    assert_eq!(collect(ok(5), 10, 10).0, Health::Running);
    assert_eq!(collect(ok(5), 10, 11), (Health::Failed, 30, 5));
    // a success starts the count again
    let mut answers = ok(5);
    answers.extend(vec![Err("busy".to_owned()); 10]);
    answers.push(Ok(7));
    answers.extend(vec![Err("busy".to_owned()); 10]);
    assert_eq!(collect(answers, 10, 21), (Health::Running, 30, 7));
}

#[test]
fn silence_is_told_once_and_a_hung_read_is_found() {
    let at = Duration::from_secs;
    let mut feed = Feed {
        health: Health::Running,
        every: 10,
        ..Feed::default()
    };
    // reads of 11 seconds: silent after three times that
    feed.finished(at(100), at(11));
    let mut silence = Silence::default();
    assert_eq!(silence.news(&feed, at(133)), None);
    assert_eq!(silence.news(&feed, at(134)), Some(at(34)));
    assert_eq!(silence.news(&feed, at(200)), None);
    feed.finished(at(201), at(11));
    assert_eq!(silence.news(&feed, at(202)), None);
    assert_eq!(silence.news(&feed, at(300)), Some(at(99)));

    assert_eq!(feed.hangs(at(5000)), None);
    feed.reading_since = Some(at(210));
    assert_eq!(feed.hangs(at(1110)), None);
    assert_eq!(feed.hangs(at(1111)), Some(at(901)));
    assert_eq!(feed.starved(at(1111)), None);
    assert_eq!(feed.starved(at(1112)), Some(at(911)));
}

#[test]
fn a_read_is_dated_when_it_finishes() {
    let clock = Clock::default();
    clock.ticks.set(1);
    let mut bmc = Fake {
        clock: &clock,
        takes: Duration::from_secs(11),
        answers: ok(6).into(),
    };
    let store = store();
    events(&mut bmc, &store, &clock, 30, 5);
    let feed = &store.events().feed;
    assert_eq!((feed.reads, feed.read_at), (6, clock.now.get()));
    assert_eq!(
        (feed.took, feed.reading_since),
        (Duration::from_secs(11), None)
    );
}

/// Its sensors have been read after ten seconds.
struct SensorsFirst<'a> {
    clock: &'a Clock,
    store: &'a Store,
}

impl Timer for SensorsFirst<'_> {
    fn now(&self) -> Duration {
        self.clock.now()
    }
    fn sleep(&self, time: Duration) -> bool {
        if self.now() >= Duration::from_secs(10) {
            self.store.sensors().feed.health = Health::Running;
        }
        self.clock.sleep(time)
    }
    fn next_tick(&self, every: u32) -> bool {
        self.clock.next_tick(every)
    }
}

#[test]
fn the_events_wait_for_the_first_reads_of_the_sensors() {
    let clock = Clock::default();
    let store = Store::default();
    let mut bmc = Fake {
        clock: &clock,
        takes: Duration::ZERO,
        answers: ok(1).into(),
    };
    let timer = SensorsFirst {
        clock: &clock,
        store: &store,
    };
    events(&mut bmc, &store, &timer, 30, 5);
    let feed = &store.events().feed;
    assert_eq!((feed.reads, feed.health), (1, Health::Running));
    assert!(feed.read_at >= Duration::from_secs(10));
}
