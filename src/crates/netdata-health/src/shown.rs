// SPDX-License-Identifier: GPL-3.0-or-later
//! What everybody but the engine sees of the alerts. The engine writes it, under its own lock, which no reader takes.
//!
//! No function of C runs under a lock of this file: a reader copies the list first, and may then take its time and any lock.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use netdata_health_engine::engine::Status;

use crate::entry::{Config, lock};
use crate::interface as c;

/// The bytes of all pictures and charts, without their texts.
static MEMORY: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn memory() -> usize {
    MEMORY.load(Ordering::Relaxed)
}

/// The bytes of the value that has it as a field, counted for as long as the value lives.
struct Counted(usize);

impl Counted {
    fn of<T>() -> Self {
        MEMORY.fetch_add(size_of::<T>(), Ordering::Relaxed);
        Self(size_of::<T>())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        MEMORY.fetch_sub(self.0, Ordering::Relaxed);
    }
}

/// A chart that has, or had, alerts. `RRDSET.health` owns one count of it, and each of its alerts another one.
pub(crate) struct Chart {
    _memory: Counted,
    pub(crate) id: Box<[u8]>,
    chart: *mut c::RRDSET,
    /// How many use `chart`, and `GONE`.
    users: AtomicU32,
    /// In the order in which they were made.
    alerts: Mutex<Vec<Arc<Picture>>>,
    /// How many of them are clear, warning, critical and something else: 16 bits each, so that a reader sees an alert once.
    counts: AtomicU64,
}

const GONE: u32 = 1 << 31;

// SAFETY: `chart` is used only between `hold` and `let_go`.
unsafe impl Send for Chart {}
// SAFETY: as above.
unsafe impl Sync for Chart {}

impl Chart {
    pub(crate) fn new(id: &[u8], chart: *mut c::RRDSET) -> Self {
        Self {
            _memory: Counted::of::<Self>(),
            id: id.into(),
            chart,
            users: AtomicU32::new(0),
            alerts: Mutex::default(),
            counts: AtomicU64::new(0),
        }
    }

    /// The chart, which is not freed before `let_go`. `None` if it is freed already.
    pub(crate) fn hold(&self) -> Option<*mut c::RRDSET> {
        if self.users.fetch_add(1, Ordering::Acquire) & GONE == 0 {
            return Some(self.chart);
        }
        self.let_go();
        None
    }

    pub(crate) fn has_alerts(&self) -> bool {
        !lock(&self.alerts).is_empty()
    }

    pub(crate) fn let_go(&self) {
        self.users.fetch_sub(1, Ordering::Release);
    }

    /// Waits until nobody uses the chart, which is freed after it. `self` is the count that `RRDSET.health` owned.
    pub(crate) fn go(self: Arc<Self>) {
        self.users.fetch_or(GONE, Ordering::AcqRel);
        while self.users.load(Ordering::Acquire) != GONE {
            std::thread::sleep(Duration::from_micros(10));
        }
    }

    pub(crate) fn counts(&self) -> c::ChartCounts {
        let counts = self.counts.load(Ordering::Relaxed);
        let [clear, warning, critical, other] =
            [0, 16, 32, 48].map(|shift| (counts >> shift) as u16);
        c::ChartCounts {
            clear,
            warning,
            critical,
            other,
        }
    }

    /// An alert with the status `old`, if there was one, now has the status `new`, if there is one.
    fn count(&self, old: Option<i32>, new: Option<i32>) {
        let one = |status: Option<i32>| match status {
            None => 0,
            Some(status) if status == Status::Clear as i32 => 1,
            Some(status) if status == Status::Warning as i32 => 1 << 16,
            Some(status) if status == Status::Critical as i32 => 1 << 32,
            Some(_) => 1_u64 << 48,
        };
        let change = one(new).wrapping_sub(one(old));
        self.counts.fetch_add(change, Ordering::Relaxed);
    }
}

/// An alert as others see it.
pub(crate) struct Picture {
    _memory: Counted,
    pub(crate) number: u32,
    /// Among the alerts of the host: a later one has a higher place.
    place: u64,
    pub(crate) config: Arc<Config>,
    chart: Arc<Chart>,
    /// Those of the chart, if the rule has none.
    units: Option<Box<[u8]>>,
    now: Mutex<Now>,
}

#[derive(Clone, Default)]
struct Now {
    state: c::AlertState,
    last: c::Recorded,
    /// Without labels in them, those of the rule are shown.
    summary: Option<Arc<[u8]>>,
    info: Option<Arc<[u8]>>,
}

impl Picture {
    pub(crate) fn new(
        number: u32,
        place: u64,
        config: Arc<Config>,
        chart: Arc<Chart>,
        units: Option<Box<[u8]>>,
    ) -> Self {
        Self {
            _memory: Counted::of::<Self>(),
            number,
            place,
            config,
            chart,
            units,
            now: Mutex::default(),
        }
    }

    pub(crate) fn units(&self) -> &[u8] {
        let rule = &self.config.rule.definition;
        self.units.as_deref().unwrap_or(&rule.units)
    }

    pub(crate) fn state(&self) -> c::AlertState {
        lock(&self.now).state
    }

    pub(crate) fn set_texts(&self, summary: Option<&Arc<[u8]>>, info: Option<&Arc<[u8]>>) {
        let mut now = lock(&self.now);
        now.summary = summary.cloned();
        now.info = info.cloned();
    }

    /// `event` is the event of the alert since the last call. Returns the state before.
    fn set(&self, state: &c::AlertState, event: Option<c::Recorded>) -> c::AlertState {
        let mut now = lock(&self.now);
        if let Some(event) = event {
            now.last = event;
        }
        std::mem::replace(&mut now.state, *state)
    }
}

/// The alerts of a host. Only who has the lock of its engine changes them.
#[derive(Default)]
pub(crate) struct Alerts {
    /// By their places.
    all: Mutex<BTreeMap<u64, Arc<Picture>>>,
    next_place: AtomicU64,
    /// One more for each alert that is made or deleted, since the host was opened.
    set_version: AtomicU64,
    /// How often an alert was made, was deleted or changed its status.
    events: AtomicU64,
}

impl Alerts {
    pub(crate) fn next_place(&self) -> u64 {
        self.next_place.fetch_add(1, Ordering::Relaxed)
    }

    /// Shows a new alert, which is complete.
    pub(crate) fn add(
        &self,
        alert: &Arc<Picture>,
        state: &c::AlertState,
        event: Option<c::Recorded>,
    ) {
        alert.set(state, event);
        lock(&self.all).insert(alert.place, alert.clone());
        lock(&alert.chart.alerts).push(alert.clone());
        alert.chart.count(None, Some(state.status));
        self.set_version.fetch_add(1, Ordering::Relaxed);
    }

    /// Returns the state before.
    pub(crate) fn change(
        alert: &Picture,
        state: &c::AlertState,
        event: Option<c::Recorded>,
    ) -> c::AlertState {
        let old = alert.set(state, event);
        if old.status != state.status {
            alert.chart.count(Some(old.status), Some(state.status));
        }
        old
    }

    pub(crate) fn remove(&self, alert: &Arc<Picture>) {
        alert.chart.count(Some(alert.state().status), None);
        lock(&alert.chart.alerts).retain(|other| !Arc::ptr_eq(other, alert));
        lock(&self.all).remove(&alert.place);
        self.set_version.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn note_event(&self) {
        self.events.fetch_add(1, Ordering::Relaxed);
    }

    /// The host is closed. The number of events goes on.
    pub(crate) fn restart_version(&self) {
        self.set_version.store(0, Ordering::Relaxed);
    }

    pub(crate) fn versions(&self) -> c::Versions {
        c::Versions {
            alerts: self.set_version.load(Ordering::Relaxed),
            events: self.events.load(Ordering::Relaxed),
        }
    }
}

/// The alerts that there were when the walk began, one after the other.
pub(crate) struct Walk {
    alerts: std::vec::IntoIter<Arc<Picture>>,
    at: Option<At>,
}

/// The alert that a walk is at.
struct At {
    /// Points into the other members.
    alert: c::Alert,
    _picture: Arc<Picture>,
    _summary: Option<Arc<[u8]>>,
    _info: Option<Arc<[u8]>>,
}

impl Walk {
    /// `None` if there is none.
    fn new(alerts: Vec<Arc<Picture>>) -> Option<Self> {
        let is_any = !alerts.is_empty();
        is_any.then(|| Self {
            alerts: alerts.into_iter(),
            at: None,
        })
    }

    /// In the order in which they were made.
    pub(crate) fn of_host(alerts: &Alerts) -> Option<Self> {
        Self::new(lock(&alerts.all).values().cloned().collect())
    }

    /// The same.
    pub(crate) fn of_chart(chart: &Chart) -> Option<Self> {
        Self::new(lock(&chart.alerts).clone())
    }

    /// Valid until the next call.
    pub(crate) fn next(&mut self) -> Option<&c::Alert> {
        let picture = self.alerts.next()?;
        let Now {
            state,
            last,
            summary,
            info,
        } = lock(&picture.now).clone();
        let rule = &picture.config.rule.definition.rule;
        let alert = c::Alert {
            number: picture.number,
            rule: picture.config.pointer(),
            chart: Arc::as_ptr(&picture.chart).cast(),
            chart_id: c::Bytes::of(&picture.chart.id),
            units: c::Bytes::of(picture.units()),
            summary: c::Bytes::of(summary.as_deref().unwrap_or(&rule.summary)),
            info: c::Bytes::of(info.as_deref().unwrap_or(&rule.info)),
            state,
            last,
        };
        let at = self.at.insert(At {
            alert,
            _picture: picture,
            _summary: summary,
            _info: info,
        });
        Some(&at.alert)
    }
}

/// For `-W healthconfigtest` of the Agent: whoever frees a chart waits for who uses it. A scenario has only one thread.
#[cfg(feature = "agent-tests")]
pub(crate) fn does_who_frees_wait() -> bool {
    let before = memory();
    let chart = Arc::new(Chart::new(b"a.chart", std::ptr::dangling_mut()));
    let is_counted = memory() == before + size_of::<Chart>();
    let is_left = Arc::downgrade(&chart);
    let of_an_alert = chart.clone();
    let is_held = chart.hold().is_some() && chart.hold().is_some();

    let who_frees = std::thread::spawn(move || chart.go());
    while of_an_alert.users.load(Ordering::Acquire) & GONE == 0 {
        std::thread::yield_now();
    }
    let is_refused = of_an_alert.hold().is_none();
    if !is_refused {
        of_an_alert.let_go();
    }
    of_an_alert.let_go();
    std::thread::sleep(Duration::from_millis(50));
    let is_waiting = !who_frees.is_finished();
    of_an_alert.let_go();
    let has_ended = who_frees.join().is_ok();

    drop(of_an_alert);
    let is_freed = is_left.upgrade().is_none() && memory() == before;
    is_held && is_counted && is_refused && is_waiting && has_ended && is_freed
}
