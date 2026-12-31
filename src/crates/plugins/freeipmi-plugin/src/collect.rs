// SPDX-License-Identifier: GPL-3.0-or-later
//! How the controller is asked: by two threads, one for the sensors and one for the events, since each read can take
//! many seconds. They write what they found into a [`Store`], from which the rest of the program reads. No lock is held
//! while the controller is asked, so one that hangs stops nothing but its own thread.

use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use crate::{bmc::Bmc, inventory::Inventory};

/// How often the thread of the events looks whether the sensors have been read.
const LOOK_EVERY: Duration = Duration::from_millis(200);
/// Reads before the start, to see how long one takes.
const PROBES: u32 = 5;
/// A thread gives up after more than this many failures in a row.
const FAILURE_LIMIT: u32 = 10;
/// A read that takes longer hangs. The first read of a controller, which fills the SDR cache, can take minutes.
const PATIENCE: Duration = Duration::from_secs(15 * 60);
/// The data is silent when no read finished for this many times the longer of frequency and last read.
const SILENT_AFTER: u32 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Health {
    /// Not yet known whether the controller answers.
    #[default]
    Starting,
    Running,
    /// No read of the probe succeeded: there is no controller to collect from.
    Unusable,
    /// Too many reads failed in a row.
    Failed,
}

#[derive(Default)]
pub struct Feed {
    pub health: Health,
    /// Seconds between two reads, once running.
    pub every: u32,
    /// Successful reads so far.
    pub reads: u64,
    /// When the last of them finished, and how long it took.
    pub read_at: Duration,
    pub took: Duration,
    /// When the read in progress began.
    pub reading_since: Option<Duration>,
}

impl Feed {
    pub fn finished(&mut self, at: Duration, took: Duration) {
        (self.reads, self.read_at, self.took) = (self.reads + 1, at, took);
    }

    /// How long the read in progress takes, when that is too long.
    pub fn hangs(&self, now: Duration) -> Option<Duration> {
        let taken = now.saturating_sub(self.reading_since?);
        (taken > PATIENCE).then_some(taken)
    }

    /// How long nothing has been read, when that is so long that the program should start again.
    pub fn starved(&self, now: Duration) -> Option<Duration> {
        let age = now.saturating_sub(self.read_at);
        let limit = PATIENCE + Duration::from_secs(self.every.into());
        (self.health == Health::Running && age > limit).then_some(age)
    }
}

/// Says once when a feed goes silent.
#[derive(Default)]
pub struct Silence(bool);

impl Silence {
    /// How long nothing has been read, the first time that this is too long.
    pub fn news(&mut self, feed: &Feed, now: Duration) -> Option<Duration> {
        let usual = Duration::from_secs(feed.every.into()).max(feed.took);
        let age = now.saturating_sub(feed.read_at);
        let silent = feed.health == Health::Running && age > usual.saturating_mul(SILENT_AFTER);
        (!std::mem::replace(&mut self.0, silent) && silent).then_some(age)
    }
}

#[derive(Default)]
pub struct Sensors {
    pub feed: Feed,
    pub inventory: Inventory,
}

#[derive(Default)]
pub struct Events {
    pub feed: Feed,
    pub count: u32,
}

/// What the collection threads found.
#[derive(Default)]
pub struct Store {
    sensors: Mutex<Sensors>,
    events: Mutex<Events>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Store {
    pub fn new(inventory: Inventory) -> Self {
        Self {
            sensors: Mutex::new(Sensors {
                feed: Feed::default(),
                inventory,
            }),
            events: Mutex::default(),
        }
    }
    pub fn sensors(&self) -> MutexGuard<'_, Sensors> {
        lock(&self.sensors)
    }
    pub fn events(&self) -> MutexGuard<'_, Events> {
        lock(&self.events)
    }
}

/// The time of a thread, as tests can fake it.
pub trait Timer {
    /// A clock that never steps.
    fn now(&self) -> Duration;
    /// Sleeps. False when the thread must end.
    fn sleep(&self, time: Duration) -> bool;
    /// Sleeps until the next moment to read at, for a read each `every` seconds. False when the thread must end.
    fn next_tick(&self, every: u32) -> bool;
}

/// Twice the average time of a read, and a second more: the controller is not to be busy all the time.
fn interval_for(total: Duration, reads: u32) -> u32 {
    let average_twice = total.saturating_mul(2) / reads.max(1);
    u32::try_from(average_twice.as_secs())
        .unwrap_or(u32::MAX)
        .saturating_add(1)
}

/// Reads again and again, and hands each result to `keep`; `feed` changes the feed. The frequency is a multiple of
/// `tick`, the one of the module that sends what is read.
fn run<T>(
    what: &str,
    timer: &impl Timer,
    (configured_every, tick): (u32, u32),
    mut read: impl FnMut() -> Result<T, String>,
    keep: impl Fn(T, Duration, Duration),
    feed: impl Fn(&dyn Fn(&mut Feed)),
) {
    // one read: its result, when it ended and how long it took
    let mut attempt = || {
        let start = timer.now();
        feed(&|feed| feed.reading_since = Some(start));
        let result = read();
        feed(&|feed| feed.reading_since = None);
        let end = timer.now();
        (result, end, end.saturating_sub(start))
    };
    let note = |health, every| {
        feed(&|feed| {
            feed.health = health;
            feed.every = every;
        });
    };

    let mut total = Duration::ZERO;
    let mut successful = 0;
    let mut last_error = String::new();
    for probe in 1..=PROBES {
        match attempt() {
            (Ok(found), end, took) => {
                keep(found, end, took);
                tracing::debug!("probe {probe} of the {what} took {took:?}");
                total += took;
                successful += 1;
                // as long again, to leave the controller alone for half of the time
                if !timer.sleep(took) {
                    return;
                }
            }
            (Err(error), ..) => last_error = error,
        }
    }
    if successful == 0 {
        tracing::error!("cannot collect the {what}: {last_error}");
        note(Health::Unusable, 0);
        return;
    }

    let every = configured_every.max(interval_for(total, successful));
    let every = every.checked_next_multiple_of(tick).unwrap_or(every);
    tracing::info!("collecting the {what} every {every} seconds");
    note(Health::Running, every);
    let mut failures = 0;
    while timer.next_tick(every) {
        match attempt() {
            (Ok(found), end, took) => {
                failures = 0;
                keep(found, end, took);
            }
            (Err(error), ..) => {
                failures += 1;
                tracing::error!("cannot collect the {what}: {error}");
                if failures > FAILURE_LIMIT {
                    tracing::error!("giving up on the {what} after {failures} failures in a row");
                    note(Health::Failed, every);
                    return;
                }
            }
        }
    }
}

/// The body of the sensor thread.
pub fn sensors(bmc: &mut dyn Bmc, store: &Store, timer: &impl Timer, every: u32, tick: u32) {
    run(
        "sensors",
        timer,
        (every, tick),
        || bmc.sensors(),
        |readings, at, took| {
            let mut sensors = store.sensors();
            sensors.feed.finished(at, took);
            sensors.inventory.update(readings, at);
        },
        |change| change(&mut store.sensors().feed),
    );
}

/// The body of the thread of the event log. It begins after the first reads of the sensors: both fill a cache with the
/// controller's records, and two that do so at once disturb each other, so that reads fail or take very long.
pub fn events(bmc: &mut dyn Bmc, store: &Store, timer: &impl Timer, every: u32, tick: u32) {
    while store.sensors().feed.health == Health::Starting {
        if !timer.sleep(LOOK_EVERY) {
            return;
        }
    }
    run(
        "events",
        timer,
        (every, tick),
        || bmc.event_count(),
        |count, at, took| {
            let mut events = store.events();
            events.feed.finished(at, took);
            events.count = count;
        },
        |change| change(&mut store.events().feed),
    );
}

#[cfg(test)]
mod tests;
