// SPDX-License-Identifier: GPL-3.0-or-later
//! What the description of nodes asks of subsystems that this crate does not depend on: one method for each fact.

use std::sync::Arc;

use nd_base::Seconds;
use nd_contexts::Catalogue;
use nd_model::{Chart, Host, Hosts};
use nd_system_info::BuildInfo;
use nd_text::JsonWriter;
use uuid::Uuid;

use crate::bearer::BearerTokens;
use crate::cloud::Cloud;

/// How many alerts of a node are in each state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AlertCounts {
    pub critical: u64,
    pub warning: u64,
    pub clear: u64,
    pub undefined: u64,
    pub uninitialized: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HealthState {
    #[default]
    Disabled,
    Initializing(AlertCounts),
    Online(AlertCounts),
}

pub trait AlertFacts: Send + Sync + 'static {
    fn health(&self, host: &Arc<Host>) -> HealthState;
    /// Those of `health.d` alone, which `info` and `charts` count. [`health`](Self::health) has both kinds.
    fn of_health_d(&self, host: &Arc<Host>) -> AlertCounts {
        match self.health(host) {
            HealthState::Disabled => AlertCounts::default(),
            HealthState::Initializing(counts) | HealthState::Online(counts) => counts,
        }
    }
    /// The hard and the soft hash of the alerts of a node.
    fn versions(&self, host: &Arc<Host>) -> (u64, u64);
    /// Writes the member `alarms` of a chart, in the form of `/api/v1/charts`.
    fn write_chart_alarms(&self, chart: &Arc<Chart>, json: &mut JsonWriter);
}

/// The two ends of a streaming connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Link {
    /// `[ip]:port`, with `:SSL` when it is encrypted.
    pub local: String,
    pub remote: String,
    pub capabilities: Vec<&'static str>,
}

/// The connection that sends a node to a parent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sender {
    pub id: u32,
    pub hops: i16,
    /// `initializing`, `replicating`, `online` or `offline`.
    pub status: &'static str,
    pub since: Seconds,
    /// Why it is offline.
    pub reason: Option<&'static str>,
    pub link: Link,
    pub compression: bool,
    /// Bytes sent on this connection.
    pub data: u64,
    pub metadata: u64,
    pub functions: u64,
    pub replication: u64,
}

pub trait StreamFacts: Send + Sync + 'static {
    /// The connection a child sends over.
    fn source(&self, host: &Arc<Host>) -> Option<Link>;
    /// Why a child is away.
    fn offline_reason(&self, host: &Arc<Host>) -> Option<&'static str>;
    /// `None` when the node is not sent anywhere.
    fn sender(&self, host: &Arc<Host>) -> Option<Sender>;
    /// Writes the items of the array of the parents a node can be sent to.
    fn write_parents(&self, host: &Arc<Host>, json: &mut JsonWriter);
    /// Writes the member `streaming_path`: the daemons the data of a node passes through.
    fn write_path(&self, host: &Arc<Host>, json: &mut JsonWriter);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MlMetrics {
    pub anomalous: u64,
    pub normal: u64,
    pub trained: u64,
    pub pending: u64,
    pub silenced: u64,
}

/// Anomaly detection of a node: `disabled`, `offline` or `online`, of type `disabled`, `self` or `received`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MlState {
    pub status: &'static str,
    pub kind: &'static str,
}

pub trait MlFacts: Send + Sync + 'static {
    fn state(&self, host: &Arc<Host>) -> MlState;
    /// Only for a node whose status is `online`.
    fn metrics(&self, host: &Arc<Host>) -> Option<MlMetrics>;
    /// Writes the members of `ml-info` of `/api/v1/info`.
    fn write_info(&self, host: &Arc<Host>, json: &mut JsonWriter);
}

pub trait AgentFacts: Send + Sync + 'static {
    /// When the daemon started.
    fn started(&self) -> Seconds;
    /// A version of the list of nodes.
    fn nodes_version(&self) -> u64;
    /// Writes the member `functions` of a node, or nothing when it has none.
    fn write_functions(&self, host: &Arc<Host>, json: &mut JsonWriter);
    /// The same for the functions of one chart.
    fn write_chart_functions(&self, chart: &Arc<Chart>, json: &mut JsonWriter);
    /// Its configuration can be read and changed now.
    fn dyncfg_available(&self, host: &Arc<Host>) -> bool;
}

/// Everything that nodes, contexts and charts are described from.
pub struct AgentView {
    pub hosts: Arc<Hosts>,
    pub contexts: Arc<Catalogue<Chart>>,
    pub build: Arc<BuildInfo>,
    pub cloud: Arc<dyn Cloud>,
    pub bearer: Arc<BearerTokens>,
    pub alerts: Arc<dyn AlertFacts>,
    pub streams: Arc<dyn StreamFacts>,
    pub ml: Arc<dyn MlFacts>,
    pub agent: Arc<dyn AgentFacts>,
}

/// What `info` and `charts` of v1 say about the daemon.
pub trait DaemonFacts: Send + Sync + 'static {
    /// `false` while the daemon starts.
    fn ready(&self) -> bool;
    /// `stable` or `nightly`.
    fn release_channel(&self) -> &str;
    /// The file of the user that adds texts to the dashboard, or empty.
    fn custom_info(&self) -> &str;
    fn claim_id(&self, host: &Arc<Host>) -> Option<Uuid>;
    fn claimed(&self) -> bool;
    fn cloud_online(&self) -> bool;
    /// The connection to Cloud, as a JSON document.
    fn cloud_state(&self) -> String;
    fn disk_quota_mb(&self) -> u64;
    fn page_cache_mb(&self) -> u64;
    fn web_enabled(&self) -> bool;
    fn stream_enabled(&self) -> bool;
    fn stream_compression(&self, host: &Arc<Host>) -> bool;
    /// Joined with `|`; `None` while they are not known.
    fn notification_methods(&self) -> Option<String>;
    fn exporting_enabled(&self) -> bool;
    fn exporting_connectors(&self) -> String;
    /// How often each was asked for, for anonymous statistics.
    fn prometheus_hits(&self) -> u64;
    fn shell_hits(&self) -> u64;
    fn json_hits(&self) -> u64;
    fn dashboard_hits(&self) -> u64;
}
