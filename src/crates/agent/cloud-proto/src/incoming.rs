//! The messages of Cloud, as the `parse_*` functions of the schema wrappers read them.
//!
//! What a handler then refuses (an empty config hash, say) is for the handler: these accept what C parses.

use prost::Message;

use crate::pb::{agent, alarms, context, nodeinstance};
use crate::wire::{self, DecodeError};
use crate::{Timeval, schema};

fn read<M: Message + Default>(schema: &wire::Message, data: &[u8]) -> Result<M, DecodeError> {
    // prost is stricter than C++ about fields it cannot use, so it gets only the ones C++ would take.
    let data = wire::sanitize(schema, data)?;
    M::decode(data.as_slice()).map_err(|_| DecodeError)
}

/// What `strdupz` of a C++ string keeps.
fn c_string(mut text: String) -> String {
    if let Some(end) = text.find('\0') {
        text.truncate(end);
    }
    text
}

/// `parse_create_node_instance_result`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateNodeInstanceResult {
    pub node_id: String,
    pub machine_guid: String,
}

impl CreateNodeInstanceResult {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let m: nodeinstance::create::v1::CreateNodeInstanceResult = read(
            &schema::NODEINSTANCE_CREATE_V1_CREATE_NODE_INSTANCE_RESULT,
            data,
        )?;
        Ok(Self {
            node_id: c_string(m.node_id),
            machine_guid: c_string(m.machine_guid),
        })
    }
}

/// `parse_start_alarm_streaming`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartAlarmStreaming {
    pub node_id: String,
    pub version: u64,
    pub resets: bool,
}

impl StartAlarmStreaming {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let m: alarms::v1::StartAlarmStreaming =
            read(&schema::ALARMS_V1_START_ALARM_STREAMING, data)?;
        Ok(Self {
            node_id: c_string(m.node_id),
            version: m.version,
            resets: m.resets,
        })
    }
}

/// `parse_send_alarm_checkpoint`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendAlarmCheckpoint {
    pub node_id: String,
    pub claim_id: String,
    pub version: u64,
}

impl SendAlarmCheckpoint {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let m: alarms::v1::SendAlarmCheckpoint =
            read(&schema::ALARMS_V1_SEND_ALARM_CHECKPOINT, data)?;
        Ok(Self {
            node_id: c_string(m.node_id),
            claim_id: c_string(m.claim_id),
            version: m.version,
        })
    }
}

/// `parse_send_alarm_snapshot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendAlarmSnapshot {
    pub node_id: String,
    pub claim_id: String,
    pub(crate) snapshot_uuid: String,
}

impl SendAlarmSnapshot {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let m: alarms::v1::SendAlarmSnapshot = read(&schema::ALARMS_V1_SEND_ALARM_SNAPSHOT, data)?;
        Ok(Self {
            node_id: c_string(m.node_id),
            claim_id: c_string(m.claim_id),
            snapshot_uuid: c_string(m.snapshot_uuid),
        })
    }
}

/// `parse_send_alarm_configuration`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendAlarmConfiguration {
    pub config_hash: String,
}

impl SendAlarmConfiguration {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let m: alarms::v1::SendAlarmConfiguration =
            read(&schema::ALARMS_V1_SEND_ALARM_CONFIGURATION, data)?;
        Ok(Self {
            config_hash: c_string(m.config_hash),
        })
    }
}

/// `parse_disconnect_cmd`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisconnectReq {
    pub reconnect_after_seconds: u64,
    pub permaban: bool,
    pub error_code: u32,
    pub error_description: String,
}

impl DisconnectReq {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let m: agent::v1::DisconnectReq = read(&schema::AGENT_V1_DISCONNECT_REQ, data)?;
        Ok(Self {
            reconnect_after_seconds: m.reconnect_after_seconds,
            permaban: m.permaban,
            error_code: m.error_code,
            error_description: c_string(m.error_description),
        })
    }
}

/// `parse_ctxs_checkpoint`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextsCheckpoint {
    pub claim_id: String,
    pub node_id: String,
    pub version_hash: u64,
}

impl ContextsCheckpoint {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let m: context::v1::ContextsCheckpoint =
            read(&schema::CONTEXT_V1_CONTEXTS_CHECKPOINT, data)?;
        Ok(Self {
            claim_id: c_string(m.claim_id),
            node_id: c_string(m.node_id),
            version_hash: m.version_hash,
        })
    }
}

/// `parse_stop_streaming_ctxs`. The reason is not read: there is only one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopStreamingContexts {
    pub claim_id: String,
    pub node_id: String,
}

impl StopStreamingContexts {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let m: context::v1::StopStreamingContexts =
            read(&schema::CONTEXT_V1_STOP_STREAMING_CONTEXTS, data)?;
        Ok(Self {
            claim_id: c_string(m.claim_id),
            node_id: c_string(m.node_id),
        })
    }
}

/// `parse_cancel_pending_req`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelPendingRequest {
    pub request_id: String,
    /// Zero if the message has none.
    pub(crate) timestamp: Timeval,
    pub trace_id: String,
}

impl CancelPendingRequest {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let m: agent::v1::CancelPendingRequest =
            read(&schema::AGENT_V1_CANCEL_PENDING_REQUEST, data)?;
        let ts = m.timestamp.unwrap_or_default();
        Ok(Self {
            request_id: c_string(m.request_id),
            timestamp: Timeval {
                sec: ts.seconds,
                usec: i64::from(ts.nanos / 1000),
            },
            trace_id: c_string(m.trace_id),
        })
    }
}
