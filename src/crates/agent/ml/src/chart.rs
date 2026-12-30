// SPDX-License-Identifier: GPL-3.0-or-later
//! The counts of one chart. Its collector adds the dimensions of each point; detection reads the last complete point.
//!
//! C: `ml_chart_t`, `ml_chart_update_dimension()` and `ml_dimension_is_anomalous()`.

use std::sync::atomic::Ordering::Relaxed;

use parking_lot::Mutex;

use crate::{Counters, MlConfig, MlDimension, MlHost};

/// How many dimensions are in each state. A constant dimension counts as trained and normal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub(crate) enabled: u32,
    /// Excluded by `charts to skip from training`.
    pub(crate) disabled: u32,
    pub(crate) constant: u32,
    pub variable: u32,
    pub untrained: u32,
    pub trained: u32,
    pub silenced: u32,
    pub with_model: u32,
    pub anomalous: u32,
    pub normal: u32,
    /// Models asked for the judged samples.
    pub(crate) consulted: u64,
    /// Bytes of ML state.
    pub bytes: u64,
}

impl Counts {
    pub(crate) fn add(&mut self, other: &Counts) {
        self.enabled += other.enabled;
        self.disabled += other.disabled;
        self.constant += other.constant;
        self.variable += other.variable;
        self.untrained += other.untrained;
        self.trained += other.trained;
        self.silenced += other.silenced;
        self.with_model += other.with_model;
        self.anomalous += other.anomalous;
        self.normal += other.normal;
        self.consulted += other.consulted;
        self.bytes += other.bytes;
    }
}

#[derive(Debug, Default)]
struct Points {
    building: Counts,
    complete: Counts,
}

/// The state of a chart, for the ML slot of the model. Its methods are called by whoever collects the chart.
#[derive(Debug, Default)]
pub struct MlChart(Mutex<Points>);

impl MlChart {
    /// Before the dimensions of one point in time.
    pub fn begin(&self) {
        self.0.lock().building = Counts::default();
    }

    /// The anomaly bit of one collected value, or of a gap (`None`). False while the host does not run ML.
    pub fn is_anomalous(
        &self,
        config: &MlConfig,
        host: &MlHost,
        dimension: &MlDimension,
        update_every: u32,
        value: Option<f64>,
    ) -> bool {
        if !host.running() {
            return false;
        }
        let (anomalous, counts) = dimension.predict(config, update_every, value);
        self.0.lock().building.add(&counts);
        anomalous
    }

    /// Instead of [`Self::is_anomalous`], when the child sent the bit and the models.
    pub fn received(&self, host: &MlHost, dimension: &MlDimension, anomalous: bool) {
        if !host.running() {
            return;
        }
        let counts = dimension.received(anomalous);
        self.0.lock().building.add(&counts);
    }

    /// After the dimensions of one point in time.
    pub fn end(&self, counters: &Counters) {
        let mut points = self.0.lock();
        points.complete = points.building;
        counters
            .models_consulted
            .fetch_add(points.building.consulted, Relaxed);
    }

    /// The counts of the last complete point.
    pub fn counts(&self) -> Counts {
        self.0.lock().complete
    }

    pub fn reset(&self) {
        *self.0.lock() = Points::default();
    }
}
