// SPDX-License-Identifier: GPL-3.0-or-later
//! The endpoints, one file each. Each is a struct that holds what it needs and implements [`crate::Operation`], or
//! [`crate::Handler`] when it needs the HTTP request itself.

mod aclk;
mod alerts;
mod allmetrics;
mod allmetrics_source;
mod api_calls;
mod badge;
mod badge_source;
mod bearer;
mod charts;
mod claim;
mod config;
mod context_v1;
mod data;
mod describe;
mod function;
mod functions;
mod info_v1;
mod manage;
mod me;
mod ml_info;
mod progress;
mod promql;
mod registry;
mod settings;
mod stream_info;
mod stream_path;
mod weights;

pub use aclk::Aclk;
pub use alerts::{AlertsQuestion, HealthFacts, ModelAlerts, RuleAnswers, TransitionsQuestion};
pub use allmetrics::{AllMetricsEndpoint, CountedAllMetrics, ScrapeFormat, Scrapes};
pub use api_calls::register_api_calls;
pub use badge::{Badge, BadgeRequest, BadgeSource, BadgeValue, Look, Refresh, render};
pub use bearer::{BearerGetToken, BearerProtection, ChildTokens, TokenRequest};
pub use charts::{ChartV1, ChartsV1};
pub use claim::{ClaimEndpoint, ClaimRequest};
pub use config::{ConfigEndpoint, ConfigRequest};
pub use context_v1::{ContextRequest, ContextV1};
pub use data::Data;
pub use describe::{
    AgentFacts, AgentView, AlertCounts, AlertFacts, DaemonFacts, Describe, DescribeRequest,
    HealthState, Link, MlFacts, MlMetrics, MlState, Sender, StreamFacts, What,
};
pub use function::{FunctionCalls, FunctionEndpoint, FunctionRequest, FunctionsV1, NodeFunctions};
pub use functions::FunctionsEndpoint;
pub use info_v1::InfoV1;
pub use manage::{HealthCommands, Manage, ManagementKey};
pub use me::Me;
pub use ml_info::{Detections, MlInfo};
pub use progress::ProgressEndpoint;
pub use promql::Promql;
pub use registry::{RegistryEndpoint, RegistryFacts};
pub use settings::{Settings, SettingsAction};
pub use stream_info::{ChildStatus, StreamInfo, StreamState};
pub use stream_path::write_streaming_path;
pub use weights::{MetricWeights, WeightsRequest, WeightsShape};

use nd_base::Seconds;
use nd_text::{JsonOptions, JsonWriter};

use crate::host::Host;

/// An answer that people may read.
pub(crate) fn pretty() -> JsonWriter {
    JsonWriter::new(JsonOptions::default())
}

/// The member `agent`: who answers.
fn agent_member(json: &mut JsonWriter, agent: &Host, now: Seconds) {
    json.member_add_object("agent");
    json.member_add_string("mg", agent.machine_guid.to_string());
    json.member_add_uuid("nd", agent.node_id.as_ref().map(|id| id.as_bytes()));
    json.member_add_string("nm", &agent.hostname);
    json.member_add_time_t("now", now);
    json.object_close();
}
