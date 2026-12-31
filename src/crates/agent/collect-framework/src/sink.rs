// SPDX-License-Identifier: GPL-3.0-or-later
//! Where samples go. The daemon implements [`Sink`] over its data model, external programs over the plugin protocol;
//! [`Recorder`](crate::Recorder) is for tests.
//!
//! A chart is described once and gives a [`ChartSink`]. From then on dimensions are positions, so an update is one call with
//! one slice: an implementation needs no lookup and no memory for it.

use std::sync::Arc;

use nd_base::{Algorithm, ChartType};

/// A label of a chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub name: String,
    pub value: String,
    /// It comes from Kubernetes.
    pub kubernetes: bool,
}

/// All texts are as the module gave them: the sink sanitizes them, except the ids.
#[derive(Clone, Copy, Debug)]
pub struct ChartSpec<'a> {
    pub type_id: &'a str,
    pub id: &'a str,
    /// Without the type; empty when it is the id.
    pub name: &'a str,
    /// Empty: the whole id.
    pub context: &'a str,
    pub family: &'a str,
    pub title: &'a str,
    pub units: &'a str,
    pub plugin: &'a str,
    pub module: &'a str,
    pub priority: i32,
    pub kind: ChartType,
    /// Zero keeps what it is.
    pub update_every: u32,
    pub labels: &'a [Label],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DimensionSpec<'a> {
    pub id: &'a str,
    /// Empty when it is the id.
    pub name: &'a str,
    pub algorithm: Algorithm,
    pub multiplier: i32,
    pub divisor: i32,
    pub hidden: bool,
}

pub trait Sink: Send + Sync {
    /// Creates a chart, or revives the obsolete one with this id.
    fn chart(&self, spec: &ChartSpec<'_>) -> Box<dyn ChartSink>;
    /// A number of the host that alerts read by name.
    fn host_variable(&self, name: &str, value: f64);
    /// A thread gave all that it has for this tick. A sink that gathers what it gets sends it now.
    fn end_of_tick(&self) {}
}

/// The chart was removed behind the back of its collector, which must create it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gone;

/// One chart that is collected. Dropping it leaves the chart as it is, as at the end of the daemon.
pub trait ChartSink: Send {
    /// Changes everything but the id.
    fn describe(&mut self, spec: &ChartSpec<'_>);
    /// It gets the next position.
    fn add_dimension(&mut self, spec: &DimensionSpec<'_>);
    /// Changes everything but the id.
    fn describe_dimension(&mut self, position: usize, spec: &DimensionSpec<'_>);
    /// Makes those obsolete whose position is false in `keep`, which has one for each. The others move down, in their order.
    fn retain_dimensions(&mut self, keep: &[bool]);
    fn set_variable(&mut self, name: &str, value: f64);
    /// One sample for each position, read just now. None is a gap.
    fn update(&mut self, values: &[Option<i64>]) -> Result<(), Gone>;
    /// The counters start again: the next update gives no rates.
    fn restart_rates(&mut self);
    /// Access to the stored values of a dimension that outlives this chart and goes to other threads.
    fn reading(&self, position: usize) -> Reading;
    fn obsolete(self: Box<Self>);
}

pub trait Stored: Send + Sync {
    /// NaN after a gap.
    fn stored(&self) -> f64;
}

/// The last stored value of a dimension, after its algorithm and factors, for Functions and other modules.
#[derive(Clone, Default)]
pub struct Reading(Option<Arc<dyn Stored>>);

impl Reading {
    /// Of a dimension that does not exist.
    pub const NONE: Self = Self(None);
    pub fn new(stored: Arc<dyn Stored>) -> Self {
        Self(Some(stored))
    }
    pub fn is_none(&self) -> bool {
        self.0.is_none()
    }
    /// NaN after a gap, and of a dimension that does not exist.
    pub fn get(&self) -> f64 {
        self.0.as_ref().map_or(f64::NAN, |stored| stored.stored())
    }
}
