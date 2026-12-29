// SPDX-License-Identifier: GPL-3.0-or-later
//! The endpoints, one file each. Each is a struct that holds what it needs and implements [`crate::Operation`], or
//! [`crate::Handler`] when it needs the HTTP request itself.

mod badge;
mod bearer;
mod claim;
mod manage;
mod me;
mod ml_info;
mod progress;
mod registry;
mod settings;
mod stream_info;

pub use badge::{Badge, BadgeRequest, BadgeSource, BadgeValue, Look, Refresh, render};
pub use bearer::{BearerGetToken, BearerProtection, ChildTokens, TokenRequest};
pub use claim::{ClaimEndpoint, ClaimRequest};
pub use manage::{HealthCommands, Manage, ManagementKey};
pub use me::Me;
pub use ml_info::{Detection, Detections, MlInfo};
pub use progress::ProgressEndpoint;
pub use registry::{RegistryEndpoint, RegistryFacts};
pub use settings::{Settings, SettingsAction};
pub use stream_info::{ChildStatus, StreamInfo, StreamState};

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
