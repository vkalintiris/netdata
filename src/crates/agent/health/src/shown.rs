// SPDX-License-Identifier: GPL-3.0-or-later
//! What everybody but the engine sees of the alerts. The engine writes it, under its own lock, which no reader takes. A reader
//! copies the list first, and may then take its time and any lock.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use nd_model::Text;
use netdata_health_engine::engine::{Alert, Engine, Status};

use crate::clock::EngineTime;
use crate::health::lock;
use crate::rules::Config;
use crate::sql::Id;

/// How many alerts have each status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub undefined: u32,
    pub uninitialized: u32,
    pub clear: u32,
    pub warning: u32,
    pub critical: u32,
}

impl Counts {
    pub(crate) fn add(&mut self, status: Status) {
        *match status {
            Status::Removed => return,
            Status::Undefined => &mut self.undefined,
            Status::Uninitialized => &mut self.uninitialized,
            Status::Clear => &mut self.clear,
            Status::Warning => &mut self.warning,
            Status::Critical => &mut self.critical,
        } += 1;
    }

    pub(crate) fn of<S>(engine: &Engine<S>) -> Self {
        let mut counts = Self::default();
        for alert in engine.alerts() {
            counts.add(alert.status);
        }
        counts
    }
}

/// The alerts of a chart, for the instances of a query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChartCounts {
    pub clear: u16,
    pub warning: u16,
    pub critical: u16,
    pub other: u16,
}

/// Numbers that change with the alerts of a node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Versions {
    /// One more for each alert that is made or deleted.
    pub alerts: u64,
    /// One more for each event.
    pub events: u64,
}

/// What a chart keeps for its alerts.
pub(crate) struct Chart {
    /// The engine knows the chart by it.
    pub(crate) number: u64,
    pub(crate) id: Box<[u8]>,
    pub(crate) chart: Weak<nd_model::Chart>,
    /// Where it is in the index of the contexts of its host. Only for `Charts`.
    pub(crate) place: Mutex<Option<(Text, u64)>>,
    /// In the order in which they were made.
    alerts: Mutex<Vec<Arc<Picture>>>,
    /// How many of them are clear, warning, critical and something else: 16 bits each, so that a reader sees an alert once.
    counts: AtomicU64,
    /// How often the clock had been set back at the first look since, and how many samples the chart had then.
    seen: Mutex<(u64, u64)>,
}

impl Chart {
    pub(crate) fn new(number: u64, chart: &Arc<nd_model::Chart>) -> Self {
        Self {
            number,
            id: chart.id.as_bytes().into(),
            chart: Arc::downgrade(chart),
            place: Mutex::default(),
            alerts: Mutex::default(),
            counts: AtomicU64::new(0),
            seen: Mutex::default(),
        }
    }

    /// Whether the last sample is from before the clock was set back for the last time.
    pub(crate) fn has_only_old(&self, steps_back: u64, samples: u64) -> bool {
        let mut seen = lock(&self.seen);
        if seen.0 != steps_back {
            *seen = (steps_back, samples);
        }
        seen.1 == samples
    }

    /// Whether its context is one of these. Not if it is gone already.
    pub(crate) fn has_one_of(&self, contexts: &[&[u8]]) -> bool {
        let chart = self.chart.upgrade();
        chart.is_some_and(|chart| contexts.contains(&chart.info().context.as_bytes()))
    }

    /// Its alerts, in the order in which they were made.
    pub(crate) fn alerts(&self) -> Vec<Arc<Picture>> {
        lock(&self.alerts).clone()
    }

    pub(crate) fn counts(&self) -> ChartCounts {
        let counts = self.counts.load(Ordering::Relaxed);
        let [clear, warning, critical, other] =
            [0, 16, 32, 48].map(|shift| (counts >> shift) as u16);
        ChartCounts {
            clear,
            warning,
            critical,
            other,
        }
    }

    /// An alert with the status `old`, if there was one, now has the status `new`, if there is one.
    fn count(&self, old: Option<Status>, new: Option<Status>) {
        let one = |status: Option<Status>| match status {
            None => 0,
            Some(Status::Clear) => 1,
            Some(Status::Warning) => 1 << 16,
            Some(Status::Critical) => 1 << 32,
            Some(_) => 1_u64 << 48,
        };
        let change = one(new).wrapping_sub(one(old));
        self.counts.fetch_add(change, Ordering::Relaxed);
    }
}

/// An alert as others see it.
pub(crate) struct Picture {
    pub(crate) number: u32,
    /// Among the alerts of the host: a later one has a higher place.
    place: u64,
    pub(crate) config: Arc<Config>,
    pub(crate) chart: Arc<Chart>,
    /// Those of the chart, if the rule has none.
    units: Option<Box<[u8]>>,
    now: Mutex<Now>,
}

/// What changes of an alert.
#[derive(Clone)]
pub(crate) struct Now {
    pub(crate) state: State,
    pub(crate) last: Recorded,
    /// Without labels in them, those of the rule are shown.
    summary: Option<Arc<[u8]>>,
    info: Option<Arc<[u8]>>,
}

/// The numbers of an alert. Times are in seconds since 1970, 0 for never.
#[derive(Clone, Copy, Debug)]
pub struct State {
    pub status: Status,
    /// Those of the engine.
    pub flags: u32,
    pub value: f64,
    /// The last change of the status, and the value then.
    pub changed: i64,
    pub changed_value: f64,
    pub updated: i64,
    pub next: i64,
    /// The time that the last query was about.
    pub after: i64,
    pub before: i64,
    pub delay_until: i64,
    pub last_delay: i32,
    pub last_repeat: i64,
    pub repeats: u32,
}

impl State {
    pub(crate) fn of<S>(alert: &Alert<S>, time: &EngineTime) -> Self {
        Self {
            status: alert.status,
            flags: alert.flags.0,
            value: alert.value,
            changed: time.time_of_day(alert.changed),
            changed_value: alert.changed_value,
            updated: time.time_of_day(alert.updated),
            next: time.time_of_day(alert.next),
            after: time.time_of_day(alert.after),
            before: time.time_of_day(alert.before),
            delay_until: time.time_of_day(alert.delay_until),
            last_delay: alert.last_delay,
            last_repeat: time.time_of_day(alert.last_repeat),
            repeats: alert.repeats,
        }
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            status: Status::Uninitialized,
            flags: 0,
            value: f64::NAN,
            changed: 0,
            changed_value: f64::NAN,
            updated: 0,
            next: 0,
            after: 0,
            before: 0,
            delay_until: 0,
            last_delay: 0,
            last_repeat: 0,
            repeats: 0,
        }
    }
}

/// The last event of an alert.
#[derive(Clone, Copy, Debug, Default)]
pub struct Recorded {
    /// Microseconds since 1970.
    pub global_id: u64,
    pub transition: Id,
}

impl Picture {
    pub(crate) fn new(
        number: u32,
        place: u64,
        config: Arc<Config>,
        chart: Arc<Chart>,
        units: Option<Box<[u8]>>,
    ) -> Self {
        let now = Now {
            state: State::default(),
            last: Recorded::default(),
            summary: None,
            info: None,
        };
        Self {
            number,
            place,
            config,
            chart,
            units,
            now: Mutex::new(now),
        }
    }

    pub(crate) fn units(&self) -> &[u8] {
        let rule = &self.config.rule.definition;
        self.units.as_deref().unwrap_or(&rule.units)
    }

    /// At one moment.
    pub(crate) fn now(&self) -> Now {
        lock(&self.now).clone()
    }

    /// With the labels of its chart in it.
    pub(crate) fn summary<'a>(&'a self, now: &'a Now) -> &'a [u8] {
        let of_rule = &self.config.rule.definition.rule.summary;
        now.summary.as_deref().unwrap_or(of_rule)
    }

    /// The same.
    pub(crate) fn info<'a>(&'a self, now: &'a Now) -> &'a [u8] {
        let of_rule = &self.config.rule.definition.rule.info;
        now.info.as_deref().unwrap_or(of_rule)
    }

    pub(crate) fn state(&self) -> State {
        lock(&self.now).state
    }

    pub(crate) fn set_texts(&self, summary: Option<&Arc<[u8]>>, info: Option<&Arc<[u8]>>) {
        let mut now = lock(&self.now);
        now.summary = summary.cloned();
        now.info = info.cloned();
    }

    /// `event` is the event of the alert since the last call. Returns the state before.
    fn set(&self, state: State, event: Option<Recorded>) -> State {
        let mut now = lock(&self.now);
        if let Some(event) = event {
            now.last = event;
        }
        std::mem::replace(&mut now.state, state)
    }
}

/// The alerts of a host. Only who has the lock of its engine changes them.
#[derive(Default)]
pub(crate) struct Alerts {
    /// By their places.
    all: Mutex<BTreeMap<u64, Arc<Picture>>>,
    next_place: AtomicU64,
    /// See [`Versions`]. The first one starts again when the host is closed.
    set_version: AtomicU64,
    events: AtomicU64,
}

impl Alerts {
    pub(crate) fn next_place(&self) -> u64 {
        self.next_place.fetch_add(1, Ordering::Relaxed)
    }

    /// Shows a new alert, which is complete.
    pub(crate) fn add(&self, alert: &Arc<Picture>, state: State, event: Option<Recorded>) {
        let status = state.status;
        alert.set(state, event);
        lock(&self.all).insert(alert.place, alert.clone());
        lock(&alert.chart.alerts).push(alert.clone());
        alert.chart.count(None, Some(status));
        self.set_version.fetch_add(1, Ordering::Relaxed);
    }

    /// Returns the state before.
    pub(crate) fn change(alert: &Picture, state: State, event: Option<Recorded>) -> State {
        let status = state.status;
        let old = alert.set(state, event);
        if old.status != status {
            alert.chart.count(Some(old.status), Some(status));
        }
        old
    }

    pub(crate) fn remove(&self, alert: &Arc<Picture>) {
        alert.chart.count(Some(alert.state().status), None);
        {
            let mut of_chart = lock(&alert.chart.alerts);
            of_chart.retain(|other| !Arc::ptr_eq(other, alert));
            of_chart.shrink_to_fit();
        }
        lock(&self.all).remove(&alert.place);
        self.set_version.fetch_add(1, Ordering::Relaxed);
    }

    /// In the order in which they were made.
    pub(crate) fn list(&self) -> Vec<Arc<Picture>> {
        lock(&self.all).values().cloned().collect()
    }

    pub(crate) fn len(&self) -> usize {
        lock(&self.all).len()
    }

    pub(crate) fn note_event(&self) {
        self.events.fetch_add(1, Ordering::Relaxed);
    }

    /// The host is closed. The number of events goes on.
    pub(crate) fn restart_version(&self) {
        self.set_version.store(0, Ordering::Relaxed);
    }

    pub(crate) fn versions(&self) -> Versions {
        Versions {
            alerts: self.set_version.load(Ordering::Relaxed),
            events: self.events.load(Ordering::Relaxed),
        }
    }
}
