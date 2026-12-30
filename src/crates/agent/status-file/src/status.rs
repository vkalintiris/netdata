// SPDX-License-Identifier: GPL-3.0-or-later
//! The status, shaped as the JSON of the status file. Members that older versions did not write are left at their
//! defaults.

use std::fmt;

use nd_text::datetime::{parse_rfc3339, rfc3339};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::exit::ExitReason;
use crate::hardware::Dmi;

/// The version of the status files written.
pub(crate) const VERSION: u32 = 30;

/// The longest texts kept, as in C: they bound the size of the file.
pub(crate) const TRACE_MAX: usize = 4095;
pub(crate) const SHORT_MAX: usize = 255;

/// The longest prefix of `text` that fits in `max` bytes.
pub(crate) fn cut(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max)]
}

/// A UUID, `null` when zero; with hyphens or not.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Id<const HYPHENS: bool>(pub [u8; 16]);

impl<const H: bool> Id<H> {
    pub fn is_zero(&self) -> bool {
        self.0 == [0; 16]
    }
}

impl<const H: bool> Serialize for Id<H> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.is_zero() {
            s.serialize_none()
        } else if H {
            s.serialize_str(&nd_text::uuid::unparse_lower(&self.0))
        } else {
            s.serialize_str(&nd_text::uuid::unparse_lower_compact(&self.0))
        }
    }
}

impl<'de, const H: bool> Deserialize<'de> for Id<H> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = Option::<String>::deserialize(d)?;
        Ok(Id(text.and_then(nd_text::uuid::parse).unwrap_or_default()))
    }
}

/// Microseconds since the epoch, written as RFC 3339, or an empty string for zero.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) struct Timestamp(pub u64);

impl Timestamp {
    pub(crate) fn is_zero(&self) -> bool {
        self.0 == 0
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.is_zero() {
            s.serialize_str("")
        } else {
            s.serialize_str(&rfc3339(self.0, 2, true))
        }
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Ok(Timestamp(parse_rfc3339(text).map_or(0, |(usec, _)| usec)))
    }
}

/// An enum written as a name; unknown names give the default.
macro_rules! named_enum {
    ($(#[$doc:meta])* $type:ident: $default:ident = $default_name:literal; $($variant:ident = $name:literal),* $(,)?) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
        #[serde(from = "String", into = "&'static str")]
        pub enum $type {
            #[default]
            $default,
            $($variant,)*
        }

        impl $type {
            pub fn name(self) -> &'static str {
                match self {
                    Self::$default => $default_name,
                    $(Self::$variant => $name,)*
                }
            }
        }

        impl From<String> for $type {
            fn from(name: String) -> Self {
                match name.as_str() {
                    $($name => Self::$variant,)*
                    _ => Self::$default,
                }
            }
        }

        impl From<$type> for &'static str {
            fn from(value: $type) -> Self {
                value.name()
            }
        }
    };
}

named_enum! {
    /// Where in its life the daemon was.
    DaemonStatus: None = "none";
    Initializing = "initializing", Running = "running", Exiting = "exiting", Exited = "exited",
}

named_enum! {
    /// The connection to Netdata Cloud.
    CloudStatus: Available = "available";
    Banned = "banned", Offline = "offline", Indirect = "indirect", Online = "online",
}

impl CloudStatus {
    /// The highest state reached is kept, to tell how the agent gets connected.
    pub(crate) fn update(&mut self, now: CloudStatus) {
        if matches!(self, Self::Available | Self::Offline)
            || matches!(now, Self::Banned | Self::Online | Self::Indirect)
        {
            *self = now;
        }
    }
}

/// The profile of the agent, a set of names.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Profile {
    pub standalone: bool,
    pub parent: bool,
    pub child: bool,
    pub iot: bool,
}

impl Serialize for Profile {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(
            [
                (self.standalone, "standalone"),
                (self.parent, "parent"),
                (self.child, "child"),
                (self.iot, "iot"),
            ]
            .iter()
            .filter_map(|(on, name)| on.then_some(name)),
        )
    }
}

impl<'de> Deserialize<'de> for Profile {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let names = Vec::<String>::deserialize(d)?;
        let has = |name| names.iter().any(|n| n == name);
        Ok(Profile {
            standalone: has("standalone"),
            parent: has("parent"),
            child: has("child"),
            iot: has("iot"),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Timings {
    /// Seconds spent initializing.
    pub init: i64,
    /// Seconds spent exiting.
    pub exit: i64,
    /// Microseconds of a completed shutdown.
    pub(crate) exit_ut: u64,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Shutdown {
    /// What the shutdown gave up waiting for.
    pub abandoned: String,
    /// The first reason the SQLite teardown was suppressed.
    pub sqlite_unsafe: String,
}

/// The GUID of the agent.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct HostId {
    pub id: [u8; 16],
    /// When it was last changed, or zero.
    pub since_ut: u64,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Agent {
    pub id: Id<true>,
    #[serde(skip_serializing_if = "Timestamp::is_zero")]
    pub(crate) since: Timestamp,
    /// The invocation id of the run.
    pub(crate) ephemeral_id: Id<false>,
    pub version: String,
    pub(crate) uptime: i64,
    #[serde(alias = "ND_node_id")]
    pub node_id: Id<true>,
    #[serde(alias = "ND_claim_id")]
    pub claim_id: Id<true>,
    #[serde(alias = "ND_restarts")]
    pub restarts: u64,
    pub crashes: u64,
    pub(crate) pid: u64,
    pub posts: u64,
    pub(crate) aclk: CloudStatus,
    #[serde(alias = "ND_profile")]
    pub profile: Profile,
    #[serde(alias = "ND_status")]
    pub status: DaemonStatus,
    #[serde(alias = "ND_exit_reason")]
    pub exit_reason: ExitReason,
    #[serde(alias = "ND_install_type")]
    pub install_type: String,
    #[serde(alias = "ND_db_mode")]
    pub(crate) db_mode: String,
    #[serde(alias = "ND_db_tiers")]
    pub db_tiers: u64,
    #[serde(alias = "ND_kubernetes")]
    pub kubernetes: bool,
    #[serde(alias = "ND_sentry_available", alias = "ND_sentry")]
    pub sentry_available: bool,
    /// Consecutive runs that ended well (positive) or in a crash (negative).
    pub reliability: i64,
    pub(crate) stack_traces: String,
    #[serde(alias = "ND_timings")]
    pub timings: Timings,
    pub shutdown: Shutdown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeCounts {
    pub total: u64,
    pub receiving: u64,
    pub sending: u64,
    pub archived: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Pair {
    pub collected: u64,
    pub available: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Metrics {
    pub nodes: NodeCounts,
    pub metrics: Pair,
    pub instances: Pair,
    pub contexts: Pair,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Memory {
    pub total: u64,
    #[serde(rename = "free")]
    pub available: u64,
    /// The largest memory the daemon has used.
    #[serde(default)]
    pub netdata: u64,
    /// Memory below which the daemon protects itself from running out.
    #[serde(default)]
    pub oom_protection: u64,
}

/// The filesystem of the database.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct DiskSpace {
    pub total: u64,
    pub free: u64,
    pub inodes_total: u64,
    pub inodes_free: u64,
    pub read_only: bool,
}

/// Bytes used by the files under the lib and cache directories.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Footprint {
    /// Files matching `*dbengine*/*.ndf` and `*dbengine*/*.njf*`.
    pub dbengine: u64,
    /// Files matching `*.db`, `*.wal` and `*.shm`.
    pub sqlite: u64,
    pub other: u64,
    pub(crate) last_updated: Timestamp,
}

/// An object that is empty when nothing is known.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Known<T> {
    #[serde(flatten)]
    pub value: Option<T>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Disk {
    pub(crate) db: Known<DiskSpace>,
    pub(crate) netdata: Footprint,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Boot {
    pub id: Id<false>,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Host {
    /// The machine id of the system.
    pub id: Id<false>,
    pub(crate) architecture: String,
    pub(crate) virtualization: String,
    pub(crate) container: String,
    /// Seconds since the system booted.
    pub(crate) uptime: i64,
    pub(crate) timezone: String,
    pub(crate) cloud_provider: String,
    pub(crate) cloud_instance: String,
    pub(crate) cloud_region: String,
    pub(crate) system_cpus: u64,
    pub boot: Boot,
    pub memory: Known<Memory>,
    pub(crate) disk: Disk,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Os {
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) kernel: String,
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) family: String,
    pub(crate) platform: String,
}

/// The product, normalized from the hardware and cloud information.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Product {
    pub vendor: String,
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
}

/// The `fatal` object: the last error, or the step the daemon was in.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Fault {
    pub(crate) line: u64,
    pub(crate) filename: String,
    pub function: String,
    pub message: String,
    pub(crate) errno: String,
    pub thread: String,
    pub thread_id: u64,
    pub stack_trace: String,
    /// Such as `SIGSEGV/SEGV_MAPERR`.
    pub signal_code: String,
    pub(crate) sentry: bool,
    /// Hexadecimal, or empty.
    pub fault_address: String,
    pub worker_job_id: u64,
}

/// A status file.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    #[serde(rename = "@timestamp")]
    pub(crate) timestamp: Timestamp,
    pub version: u32,
    pub agent: Agent,
    pub(crate) metrics: Metrics,
    pub host: Host,
    pub(crate) os: Os,
    pub hw: Dmi,
    pub product: Product,
    pub fatal: Fault,
}

/// A `null` member is the same as a missing one.
fn drop_nulls(value: &mut serde_json::Value) {
    if let serde_json::Value::Object(members) = value {
        members.retain(|_, v| !v.is_null());
        members.values_mut().for_each(drop_nulls);
    }
}

impl Status {
    /// Reads a status file; `version` is required. C copies bytes that are not UTF-8 as they are.
    pub fn parse(text: &[u8]) -> Option<Status> {
        let mut value: serde_json::Value =
            serde_json::from_str(&String::from_utf8_lossy(text)).ok()?;
        value.get("version")?;
        drop_nulls(&mut value);
        serde_json::from_value(value).ok()
    }

    /// Whether the run it describes ended in a crash.
    pub(crate) fn has_crashed(&self) -> bool {
        !matches!(self.agent.status, DaemonStatus::None | DaemonStatus::Exited)
            || !self.agent.exit_reason.is_normal()
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&serde_json::to_string_pretty(self).map_err(|_| fmt::Error)?)
    }
}
