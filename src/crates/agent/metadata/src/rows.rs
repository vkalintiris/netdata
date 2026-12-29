// SPDX-License-Identifier: GPL-3.0-or-later
//! What the tables hold, as plain values.

use nd_base::{Algorithm, ChartType, DbMode, Seconds};
use uuid::Uuid;

/// A row of `host`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    pub id: Uuid,
    pub hostname: String,
    pub registry_hostname: String,
    pub update_every: i32,
    pub os: String,
    /// `unknown` when the host has none.
    pub timezone: String,
    /// 0 for this machine.
    pub hops: i32,
    /// Written for the C daemon; neither daemon uses it for a host that it loads.
    pub memory_mode: DbMode,
    /// `UTC` when the host has none.
    pub abbrev_timezone: String,
    pub utc_offset: i32,
    pub program_name: String,
    pub program_version: String,
    pub history_entries: i64,
    pub health_enabled: bool,
    /// When a child was last connected; 1 marks a node that was unregistered.
    pub last_connected: Seconds,
}

/// A label of a host or a chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub name: String,
    pub value: String,
    /// The bits of the source: 1 auto, 2 configuration, 4 Kubernetes, 8 Cloud.
    pub source: u32,
}

/// A host of the database that is not this machine, with all that belongs to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedHost {
    pub host: Host,
    /// The system information, under its environment names.
    pub system_info: Vec<(String, String)>,
    pub labels: Vec<Label>,
    pub node_id: Option<Uuid>,
    /// It has the label `_is_ephemeral=true`.
    pub ephemeral: bool,
}

/// A row of `chart`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chart {
    pub id: Uuid,
    /// Set when the chart is first stored; a later store does not move the chart.
    pub host: Uuid,
    /// The part of the chart id before the first dot.
    pub type_: String,
    /// The part after it.
    pub name_in_type: String,
    pub name: Option<String>,
    pub family: String,
    pub context: String,
    pub title: String,
    pub units: String,
    pub plugin: String,
    pub module: String,
    pub priority: i64,
    pub update_every: i32,
    pub chart_type: ChartType,
    pub memory_mode: DbMode,
    pub history_entries: i64,
}

/// A row of `dimension`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dimension {
    pub id: Uuid,
    pub chart: Uuid,
    /// The id of the dimension within its chart.
    pub dimension_id: String,
    pub name: String,
    pub multiplier: i32,
    pub divisor: i32,
    pub algorithm: Algorithm,
    pub hidden: bool,
}

/// What the contexts need to know of a stored chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChartSummary {
    pub id: Uuid,
    /// `type.id`.
    pub chart_id: String,
    pub name: Option<String>,
    pub context: String,
    pub title: String,
    pub units: String,
    pub family: String,
    pub priority: i64,
    pub update_every: i32,
    pub chart_type: ChartType,
}

/// What the contexts need to know of a stored dimension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DimensionSummary {
    pub id: Uuid,
    pub chart: Uuid,
    /// `type.id` of the chart.
    pub chart_id: String,
    pub context: String,
    pub dimension_id: String,
    pub name: String,
    pub hidden: bool,
    pub algorithm: Algorithm,
    /// The order of creation. When two charts of one `chart_id` have the same dimension, the higher one is newer.
    pub rowid: i64,
}

/// A row of `context` in `context-meta.db`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub id: String,
    /// Seconds since the epoch. The C daemon ignores a stored context of version 0.
    pub version: u64,
    pub title: String,
    pub chart_type: ChartType,
    pub units: String,
    pub family: Option<String>,
    pub priority: u64,
    pub first_time: Seconds,
    pub last_time: Seconds,
    pub deleted: bool,
}

/// The kinds of `agent_event_log`; the numbers are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentEvent {
    /// How long a start took, in microseconds.
    StartTime = 1,
    /// How long a shutdown took, in microseconds.
    ShutdownTime = 2,
}
