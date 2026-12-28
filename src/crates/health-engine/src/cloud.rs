// SPDX-License-Identifier: GPL-3.0-or-later
//! The messages about alerts between the Agent and Netdata Cloud. Their fields and numbers are those of
//! `src/aclk/aclk-schemas/proto/alarm/v1`, and their bytes those that the C++ of Protocol Buffers writes.
//!
//! A text that goes out is bytes, since Cloud is sent what is not UTF-8 as it is. A text that comes in is UTF-8, or its message
//! cannot be read.

use std::ffi::CStr;

use prost::Message;

use crate::engine;

#[cfg(test)]
mod samples;
#[cfg(test)]
mod tests;

/// `AlarmStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub enum Status {
    Null = 0,
    Unknown = 1,
    Removed = 2,
    NotANumber = 3,
    Clear = 4,
    Warning = 5,
    Critical = 6,
}

const REMOVED: i32 = engine::Status::Removed as i32;
const UNDEFINED: i32 = engine::Status::Undefined as i32;
const UNINITIALIZED: i32 = engine::Status::Uninitialized as i32;
const CLEAR: i32 = engine::Status::Clear as i32;
const WARNING: i32 = engine::Status::Warning as i32;
const CRITICAL: i32 = engine::Status::Critical as i32;

impl Status {
    /// Of a status in the database.
    pub fn of(number: i32) -> Self {
        match number {
            REMOVED => Self::Removed,
            UNDEFINED => Self::NotANumber,
            CLEAR => Self::Clear,
            WARNING => Self::Warning,
            CRITICAL => Self::Critical,
            _ => Self::Unknown,
        }
    }
}

/// How many seconds Cloud is not told of a change between two statuses of the database, since another one may follow.
pub fn delay(from: i32, to: i32) -> i64 {
    const SHORT: i64 = 10;
    const LONG: i64 = 600;
    match (from, to) {
        (REMOVED, UNINITIALIZED)
        | (UNDEFINED | UNINITIALIZED | CLEAR, REMOVED | UNDEFINED | UNINITIALIZED)
        | (WARNING | CRITICAL, UNDEFINED | UNINITIALIZED) => LONG,
        (REMOVED | UNDEFINED | UNINITIALIZED, CLEAR) | (WARNING | CRITICAL, REMOVED | CLEAR) => {
            SHORT
        }
        _ => 0,
    }
}

/// Cloud cannot store an infinite number, and loses the message with it. A missing one is 0.
pub fn sendable(value: f64) -> f64 {
    if value.is_nan() {
        return 0.0;
    }
    value.clamp(f64::MIN, f64::MAX)
}

/// `AlarmLogEntry`: an event of an alert.
#[derive(Clone, PartialEq, Message)]
pub struct Entry {
    #[prost(bytes = "vec", tag = "1")]
    pub node_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub claim_id: Vec<u8>,
    /// The id of the chart.
    #[prost(bytes = "vec", tag = "3")]
    pub chart: Vec<u8>,
    #[prost(bytes = "vec", tag = "4")]
    pub name: Vec<u8>,
    #[prost(uint64, tag = "8")]
    pub when: u64,
    #[prost(bytes = "vec", tag = "9")]
    pub config_hash: Vec<u8>,
    #[prost(int32, tag = "10")]
    pub utc_offset: i32,
    #[prost(bytes = "vec", tag = "11")]
    pub timezone: Vec<u8>,
    #[prost(bytes = "vec", tag = "12")]
    pub exec_path: Vec<u8>,
    #[prost(bytes = "vec", tag = "13")]
    pub conf_source: Vec<u8>,
    #[prost(bytes = "vec", tag = "14")]
    pub command: Vec<u8>,
    #[prost(uint32, tag = "15")]
    pub duration: u32,
    #[prost(uint32, tag = "16")]
    pub non_clear_duration: u32,
    #[prost(enumeration = "Status", tag = "17")]
    pub status: i32,
    #[prost(enumeration = "Status", tag = "18")]
    pub old_status: i32,
    /// One below 0 is sent as if it had no sign.
    #[prost(uint64, tag = "19")]
    pub delay: u64,
    #[prost(uint64, tag = "20")]
    pub delay_up_to_timestamp: u64,
    #[prost(uint64, tag = "21")]
    pub last_repeat: u64,
    #[prost(bool, tag = "22")]
    pub silenced: bool,
    #[prost(bytes = "vec", tag = "23")]
    pub value_string: Vec<u8>,
    #[prost(bytes = "vec", tag = "24")]
    pub old_value_string: Vec<u8>,
    /// Not -0.0, which C++ writes and this does not. The database has none.
    #[prost(double, tag = "25")]
    pub value: f64,
    #[prost(double, tag = "26")]
    pub old_value: f64,
    #[prost(bool, tag = "27")]
    pub updated: bool,
    #[prost(bytes = "vec", tag = "28")]
    pub rendered_info: Vec<u8>,
    #[prost(bytes = "vec", tag = "29")]
    pub chart_context: Vec<u8>,
    #[prost(uint64, tag = "30")]
    pub event_id: u64,
    #[prost(bytes = "vec", tag = "31")]
    pub transition_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "32")]
    pub chart_name: Vec<u8>,
    #[prost(bytes = "vec", tag = "33")]
    pub summary: Vec<u8>,
    #[prost(uint64, tag = "34")]
    pub alert_version: u64,
}

/// `AlarmSnapshot`: some of the alerts that a node has. Cloud takes them once it has all `chunks`.
#[derive(Clone, PartialEq, Message)]
pub struct Snapshot {
    #[prost(bytes = "vec", tag = "1")]
    pub node_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub claim_id: Vec<u8>,
    #[prost(uint32, tag = "4")]
    pub chunks: u32,
    /// How many alerts this one has.
    #[prost(uint32, tag = "5")]
    pub chunk_size: u32,
    /// Its number, from 1 on.
    #[prost(uint32, tag = "6")]
    pub chunk: u32,
    #[prost(message, repeated, tag = "7")]
    pub alarms: Vec<Entry>,
    #[prost(bytes = "vec", tag = "8")]
    pub snapshot_uuid: Vec<u8>,
}

/// `ProvideAlarmConfiguration`: the definition of an alert.
#[derive(Clone, PartialEq, Message)]
pub struct Provided {
    #[prost(bytes = "vec", tag = "1")]
    pub config_hash: Vec<u8>,
    /// Always there: C++ sends one without any field too.
    #[prost(message, optional, tag = "2")]
    pub config: Option<Definition>,
}

/// `AlarmConfiguration`.
#[derive(Clone, PartialEq, Message)]
pub struct Definition {
    #[prost(bytes = "vec", tag = "1")]
    pub alarm: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub template: Vec<u8>,
    #[prost(bytes = "vec", tag = "3")]
    pub on_chart: Vec<u8>,
    #[prost(bytes = "vec", tag = "4")]
    pub classification: Vec<u8>,
    #[prost(bytes = "vec", tag = "5")]
    pub r#type: Vec<u8>,
    #[prost(bytes = "vec", tag = "6")]
    pub component: Vec<u8>,
    #[prost(bytes = "vec", tag = "7")]
    pub os: Vec<u8>,
    #[prost(bytes = "vec", tag = "8")]
    pub hosts: Vec<u8>,
    #[prost(bytes = "vec", tag = "9")]
    pub plugin: Vec<u8>,
    #[prost(bytes = "vec", tag = "10")]
    pub module: Vec<u8>,
    #[prost(bytes = "vec", tag = "11")]
    pub charts: Vec<u8>,
    #[prost(bytes = "vec", tag = "13")]
    pub lookup: Vec<u8>,
    #[prost(bytes = "vec", tag = "14")]
    pub every: Vec<u8>,
    #[prost(bytes = "vec", tag = "15")]
    pub units: Vec<u8>,
    #[prost(bytes = "vec", tag = "16")]
    pub green: Vec<u8>,
    #[prost(bytes = "vec", tag = "17")]
    pub red: Vec<u8>,
    #[prost(bytes = "vec", tag = "18")]
    pub calculation_expr: Vec<u8>,
    #[prost(bytes = "vec", tag = "19")]
    pub warning_expr: Vec<u8>,
    #[prost(bytes = "vec", tag = "20")]
    pub critical_expr: Vec<u8>,
    #[prost(bytes = "vec", tag = "21")]
    pub recipient: Vec<u8>,
    #[prost(bytes = "vec", tag = "22")]
    pub exec: Vec<u8>,
    #[prost(bytes = "vec", tag = "23")]
    pub delay: Vec<u8>,
    #[prost(bytes = "vec", tag = "24")]
    pub repeat: Vec<u8>,
    #[prost(bytes = "vec", tag = "25")]
    pub info: Vec<u8>,
    #[prost(bytes = "vec", tag = "26")]
    pub options: Vec<u8>,
    #[prost(bytes = "vec", tag = "27")]
    pub host_labels: Vec<u8>,
    #[prost(int32, tag = "28")]
    pub p_db_lookup_after: i32,
    #[prost(int32, tag = "29")]
    pub p_db_lookup_before: i32,
    #[prost(bytes = "vec", tag = "30")]
    pub p_db_lookup_dimensions: Vec<u8>,
    #[prost(bytes = "vec", tag = "31")]
    pub p_db_lookup_method: Vec<u8>,
    #[prost(bytes = "vec", tag = "32")]
    pub p_db_lookup_options: Vec<u8>,
    #[prost(int32, tag = "33")]
    pub p_update_every: i32,
    #[prost(bytes = "vec", tag = "34")]
    pub chart_labels: Vec<u8>,
    #[prost(bytes = "vec", tag = "35")]
    pub summary: Vec<u8>,
}

// Of the messages that come in, only the fields that the Agent looks at.

#[derive(Clone, PartialEq, Message)]
struct StartAlarmStreaming {
    #[prost(string, tag = "1")]
    node_id: String,
    #[prost(uint64, tag = "5")]
    version: u64,
}

#[derive(Clone, PartialEq, Message)]
struct SendAlarmCheckpoint {
    #[prost(string, tag = "1")]
    node_id: String,
    #[prost(string, tag = "2")]
    claim_id: String,
    #[prost(uint64, tag = "3")]
    version: u64,
}

#[derive(Clone, PartialEq, Message)]
struct SendAlarmSnapshot {
    #[prost(string, tag = "1")]
    node_id: String,
    #[prost(string, tag = "2")]
    claim_id: String,
    /// Nobody uses it, but a message in which it is not UTF-8 cannot be read.
    #[prost(string, tag = "5")]
    snapshot_uuid: String,
}

#[derive(Clone, PartialEq, Message)]
struct SendAlarmConfiguration {
    #[prost(string, tag = "1")]
    config_hash: String,
}

/// The messages of Cloud.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    StartAlarmStreaming,
    SendAlarmCheckpoint,
    SendAlarmSnapshot,
    SendAlarmConfiguration,
}

impl Kind {
    const ALL: [Self; 4] = [
        Self::StartAlarmStreaming,
        Self::SendAlarmCheckpoint,
        Self::SendAlarmSnapshot,
        Self::SendAlarmConfiguration,
    ];

    pub const fn name(self) -> &'static CStr {
        match self {
            Self::StartAlarmStreaming => c"StartAlarmStreaming",
            Self::SendAlarmCheckpoint => c"SendAlarmCheckpoint",
            Self::SendAlarmSnapshot => c"SendAlarmSnapshot",
            Self::SendAlarmConfiguration => c"SendAlarmConfiguration",
        }
    }

    pub fn named(name: &[u8]) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.name().to_bytes() == name)
    }
}

/// What Cloud asks for. The ids are as it wrote them: see `read_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// The alerts of a node from now on, and all of them if the sum of their versions is not this one.
    Stream {
        node: String,
        version: u64,
    },
    /// All alerts of a node if the sum of their versions is not this one.
    Check {
        node: String,
        claim: String,
        version: u64,
    },
    Definition {
        hash: String,
    },
}

impl Request {
    /// `None` if the message cannot be read.
    pub fn read(kind: Kind, message: &[u8]) -> Option<Self> {
        match kind {
            Kind::StartAlarmStreaming => {
                let message = StartAlarmStreaming::decode(message).ok()?;
                Some(Self::Stream {
                    node: until_nul(message.node_id),
                    version: message.version,
                })
            }
            Kind::SendAlarmCheckpoint => {
                let message = SendAlarmCheckpoint::decode(message).ok()?;
                Some(Self::Check {
                    node: until_nul(message.node_id),
                    claim: until_nul(message.claim_id),
                    version: message.version,
                })
            }
            Kind::SendAlarmSnapshot => {
                let message = SendAlarmSnapshot::decode(message).ok()?;
                Some(Self::Check {
                    node: until_nul(message.node_id),
                    claim: until_nul(message.claim_id),
                    version: 0,
                })
            }
            Kind::SendAlarmConfiguration => {
                let message = SendAlarmConfiguration::decode(message).ok()?;
                let hash = until_nul(message.config_hash);
                (!hash.is_empty()).then_some(Self::Definition { hash })
            }
        }
    }

    /// A message that asks for a definition, as Cloud would write it.
    pub fn for_definition(hash: String) -> Vec<u8> {
        SendAlarmConfiguration { config_hash: hash }.encode_to_vec()
    }
}

/// A text ends there for the rest of the Agent.
fn until_nul(mut text: String) -> String {
    if let Some(end) = text.find('\0') {
        text.truncate(end);
    }
    text
}

/// Reads an id as the rest of the Agent does: with four hyphens or none, wherever they are, and whatever follows the last digit.
pub fn read_id(text: &[u8]) -> Option<[u8; 16]> {
    let mut id = [0; 16];
    let (mut rest, mut hyphens) = (text, 0);
    for byte in &mut id {
        if let Some(after) = rest.strip_prefix(b"-") {
            hyphens += 1;
            rest = after;
        }
        let ([high, low], after) = rest.split_first_chunk()?;
        *byte = digit(*high)? << 4 | digit(*low)?;
        rest = after;
    }
    matches!(hyphens, 0 | 4).then_some(id)
}

fn digit(letter: u8) -> Option<u8> {
    char::from(letter)
        .to_digit(16)
        .and_then(|digit| digit.try_into().ok())
}
