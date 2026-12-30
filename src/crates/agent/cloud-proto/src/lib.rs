//! The protobuf messages between the daemon and Netdata Cloud, as `src/aclk/schema-wrappers` writes and reads
//! them, their JSON form for the conversation log, and the names of topics and messages.
//!
//! - Outgoing messages: plain structs with an `encode` method, and builders for the three that grow one item at
//!   a time. A text is the bytes a C string would hold: it goes out as it is, UTF-8 or not, and an empty one is
//!   the same as an absent one.
//! - Incoming messages: structs with a `decode` method. A text ends at its first NUL, as the C code sees it.
//! - [`to_json`]: the JSON form of a message.
//! - [`Topic`] and [`RxMessage`], [`TxMessage`]: the names Cloud uses.
//!
//! Nothing here logs: the caller reports a [`DecodeError`].

mod alarm;
mod context;
mod incoming;
mod json;
mod names;
mod node;
mod wire;

#[rustfmt::skip]
mod pb {
    #![allow(clippy::all, dead_code)]
    include!("generated/mod.rs");
}
#[rustfmt::skip]
#[path = "generated/schema.rs"]
#[allow(dead_code)]
mod schema;

#[cfg(test)]
mod tests;

use nd_base::Microseconds;

pub use alarm::{
    AlarmConfiguration, AlarmLogEntry, AlarmSnapshot, AlarmStatus, ProvideAlarmConfiguration,
};
pub use context::{ContextUpdated, ContextsSnapshot, ContextsUpdated};
pub use incoming::{
    CancelPendingRequest, ContextsCheckpoint, CreateNodeInstanceResult, DisconnectReq,
    SendAlarmCheckpoint, SendAlarmConfiguration, SendAlarmSnapshot, StartAlarmStreaming,
    StopStreamingContexts,
};
pub use json::to_json;
pub use names::{RxMessage, Topic, TxMessage};
pub use node::{
    AgentConnectionUpdate, Capability, Collector, CreateNodeInstance, Function,
    MachineLearningInfo, NodeInfo, NodeInstanceConnection, UpdateNodeCollectors, UpdateNodeInfo,
    UpdateNodeInstanceManifest,
};
pub use wire::DecodeError;

/// A `struct timeval`, the form in which C fills and reads a `google.protobuf.Timestamp`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timeval {
    pub sec: i64,
    pub usec: i64,
}

impl From<Microseconds> for Timeval {
    fn from(ut: Microseconds) -> Self {
        Self {
            sec: (ut / 1_000_000) as i64,
            usec: (ut % 1_000_000) as i64,
        }
    }
}

impl Timeval {
    /// `set_google_timestamp_from_timeval`.
    fn timestamp(self) -> prost_types::Timestamp {
        prost_types::Timestamp {
            seconds: self.sec,
            nanos: self.usec.wrapping_mul(1000) as i32,
        }
    }
}
