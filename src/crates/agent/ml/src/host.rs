// SPDX-License-Identifier: GPL-3.0-or-later
//! The state of one host: whether it runs ML, and the rates of the detection step.
//!
//! C: `ml_host_t`, `ml_host_start()`, `ml_host_stop()`, `ml_host_detect_once()` in `ml/`, and the detector events of
//! `ml_update_host_and_detection_rate_charts()` in `ml/ad_charts.cc`.

use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

use indexmap::IndexMap;
use nd_base::Seconds;
use nd_text::JsonWriter;
use nd_timegroup::{Aggregator, RowShape, Smoothing};
use parking_lot::Mutex;

use crate::{Counts, MlChart, MlConfig};

/// The dimensions of a host, as the APIs report them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostCounts {
    pub anomalous: u64,
    pub normal: u64,
    pub trained: u64,
    pub pending: u64,
    pub silenced: u64,
}

/// The results of one detection step, from which [`crate::charts`] makes the charts of a host.
#[derive(Clone, Debug, PartialEq)]
pub struct Detection {
    /// False when the host stopped during the step: all is zero then.
    pub running: bool,
    pub counts: Counts,
    /// The percentage of anomalous dimensions, times 100.
    pub anomaly_rate: i64,
    /// The same for each context seen since the host started.
    pub contexts: Vec<(String, i64)>,
    /// Whether the rate of the last minutes is above the threshold, and whether it has just risen above it. None
    /// while there is no rate to judge yet.
    pub events: Option<(bool, bool)>,
}

#[derive(Debug, Default)]
struct State {
    /// Changes on each stop, so that a detection step that spans one publishes nothing.
    stops: u64,
    counts: Counts,
    contexts: IndexMap<String, (u64, u64)>,
    /// The anomaly rates of the last `grouping duration`, in percent.
    history: VecDeque<(Seconds, f64)>,
    above: bool,
}

/// The state of a host, for the ML slot of the model.
#[derive(Debug, Default)]
pub struct MlHost {
    running: AtomicBool,
    /// Start and stop do not overlap.
    lifecycle: Mutex<()>,
    state: Mutex<State>,
}

/// `part` of `whole` as a percentage times 100.
fn rate(part: u64, whole: u64) -> i64 {
    if whole == 0 {
        0
    } else {
        (part as f64 / whole as f64 * 10000.0) as i64
    }
}

impl MlHost {
    pub fn running(&self) -> bool {
        self.running.load(Relaxed)
    }

    /// Starts ML, for localhost, a connected child or a virtual node. `enqueue` calls
    /// [`crate::Trainer::enqueue`] for every dimension of the host.
    pub fn start(&self, enqueue: impl FnOnce()) {
        let _lifecycle = self.lifecycle.lock();
        if !self.running.swap(true, Relaxed) {
            enqueue();
        }
    }

    /// Stops ML, when a child disconnects. `reset` calls [`crate::MlDimension::reset`] and [`MlChart::reset`] for
    /// every dimension and chart of the host.
    pub fn stop(&self, reset: impl FnOnce()) {
        let _lifecycle = self.lifecycle.lock();
        if !self.running.swap(false, Relaxed) {
            return;
        }
        {
            let mut state = self.state.lock();
            state.counts = Counts::default();
            state.contexts.clear();
            state.history.clear();
        }
        reset();
        self.state.lock().stops += 1;
    }

    /// Adds up the charts: all that have ML state, are not obsolete and have dimensions, each with its context.
    /// Call it once a second. None while the host does not run ML: no chart is updated then.
    pub fn detect<'a>(
        &self,
        config: &MlConfig,
        now: Seconds,
        update_every: u32,
        charts: impl IntoIterator<Item = (&'a str, &'a MlChart)>,
    ) -> Option<Detection> {
        if !self.running() {
            return None;
        }
        let stops = self.state.lock().stops;

        let mut counts = Counts::default();
        let mut by_context: IndexMap<&str, (u64, u64)> = IndexMap::new();
        for (context, chart) in charts {
            let chart = chart.counts();
            counts.add(&chart);
            let sums = by_context.entry(context).or_default();
            sums.0 += u64::from(chart.anomalous);
            sums.1 += u64::from(chart.normal);
        }

        let mut state = self.state.lock();
        let running = self.running();
        if !running || state.stops != stops {
            counts = Counts::default();
            by_context.clear();
        }
        state.counts = counts;
        for sums in state.contexts.values_mut() {
            *sums = (0, 0);
        }
        for (context, sums) in by_context {
            match state.contexts.get_mut(context) {
                Some(known) => *known = sums,
                None => {
                    state.contexts.insert(context.to_owned(), sums);
                }
            }
        }

        let anomaly_rate = rate(
            counts.anomalous.into(),
            u64::from(counts.anomalous) + u64::from(counts.normal),
        );
        let contexts = state
            .contexts
            .iter()
            .map(|(context, &(anomalous, normal))| {
                (context.clone(), rate(anomalous, anomalous + normal))
            })
            .collect();

        // the window ends before the sample of this step
        let before = now - Seconds::from(update_every);
        let after = before - Seconds::from(config.grouping_duration);
        while state.history.front().is_some_and(|&(t, _)| t <= after) {
            state.history.pop_front();
        }
        let window = RowShape {
            group: state.history.len().max(1),
            ..RowShape::default()
        };
        let mut grouping = Aggregator::new(config.grouping, "", &window, &Smoothing::default());
        for &(t, value) in &state.history {
            if t <= before {
                grouping.add(value);
            }
        }
        let events = grouping.flush().map(|value| {
            let above = value >= config.host_anomaly_rate_threshold;
            let new = above && !state.above;
            state.above = above;
            (above, new)
        });
        state.history.push_back((now, anomaly_rate as f64 / 100.0));

        Some(Detection {
            running,
            counts,
            anomaly_rate,
            contexts,
            events,
        })
    }

    /// As of the last detection step. C: `ml_host_get_host_status()`.
    pub fn counts(&self) -> HostCounts {
        let c = self.state.lock().counts;
        HostCounts {
            anomalous: c.anomalous.into(),
            normal: c.normal.into(),
            trained: c.trained.into(),
            pending: c.untrained.into(),
            silenced: c.silenced.into(),
        }
    }
}

/// The members of `/api/v1/ml_info`; none for a host without ML state. C: `ml_host_get_detection_info()`.
pub fn write_detection_info(host: Option<&MlHost>, json: &mut JsonWriter) {
    let Some(host) = host else { return };
    let c = host.counts();
    for (key, value) in [
        ("version", 2),
        ("ml-running", u64::from(host.running())),
        ("anomalous-dimensions", c.anomalous),
        ("normal-dimensions", c.normal),
        ("total-dimensions", c.anomalous + c.normal),
        ("trained-dimensions", c.trained),
    ] {
        json.member_add_uint64(key, value);
    }
}
