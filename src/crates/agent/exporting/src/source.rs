// SPDX-License-Identifier: GPL-3.0-or-later
//! What exporting reads of the data model. The strings are borrowed, so that an implementation can hold the current
//! description of an object and hand out parts of it.

use nd_base::{Algorithm, Microseconds};
use nd_storage::Metric;

/// All hosts, localhost included.
pub trait Source: Send + Sync + 'static {
    type Host: Host;
    fn hosts(&self) -> Vec<Self::Host>;
}

pub trait Host {
    type Chart: Chart;
    fn info(&self) -> HostInfo<'_>;
    fn labels(&self, visit: &mut dyn FnMut(Label<'_>));
    /// The custom host variables.
    fn variables(&self) -> Vec<(String, f64)>;
    fn charts(&self) -> Vec<Self::Chart>;
    /// The alerts of the host, for the shell format.
    fn alerts(&self) -> Vec<Alert> {
        Vec::new()
    }
}

pub trait Chart {
    type Dimension: Dimension;
    fn info(&self) -> ChartInfo<'_>;
    fn labels(&self, visit: &mut dyn FnMut(Label<'_>));
    /// In the order of creation, obsolete ones included.
    fn dimensions(&self) -> Vec<Self::Dimension>;
}

pub trait Dimension {
    fn info(&self) -> DimensionInfo<'_>;
    fn latest(&self) -> Latest;
    /// The metric of tier 0. Its samples give the averages and sums.
    fn metric(&self) -> Option<&dyn Metric>;
}

#[derive(Clone, Copy, Debug)]
pub struct HostInfo<'a> {
    pub hostname: &'a str,
    pub program_name: &'a str,
    pub program_version: &'a str,
    pub machine_guid: &'a str,
    pub is_localhost: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Label<'a> {
    pub(crate) name: &'a str,
    pub(crate) value: &'a str,
    /// Set by the user's configuration.
    pub(crate) configured: bool,
    /// Found by the daemon (also Kubernetes and Cloud labels).
    pub(crate) automatic: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct ChartInfo<'a> {
    /// `type.id`
    pub id: &'a str,
    /// `type.name`
    pub name: &'a str,
    /// The part of the id before the first dot.
    pub type_id: &'a str,
    pub family: &'a str,
    pub context: &'a str,
    pub units: &'a str,
    pub title: &'a str,
    pub module: &'a str,
    pub update_every: u32,
    pub obsolete: bool,
    pub hidden: bool,
    /// The memory mode is `none`: nothing is stored.
    pub memory_none: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct DimensionInfo<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub algorithm: Algorithm,
    pub multiplier: i32,
    pub divisor: i32,
    /// Values are collected as floating point.
    pub float: bool,
    pub hidden: bool,
    pub obsolete: bool,
}

/// A value as the collector gave it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Collected {
    Integer(i64),
    Float(f64),
}

impl Collected {
    pub(crate) fn as_f64(self) -> f64 {
        match self {
            Self::Integer(v) => v as f64,
            Self::Float(v) => v,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Latest {
    /// The last collected value.
    pub collected: Collected,
    /// When it was collected; zero when nothing ever was.
    pub collected_time: Microseconds,
    /// The last stored value; NaN after a gap.
    pub stored: f64,
}

#[derive(Clone, Debug)]
pub struct Alert {
    pub chart: String,
    pub name: String,
    pub value: f64,
    pub units: String,
    /// `CLEAR`, `WARNING`, `CRITICAL` and so on.
    pub status: String,
}
