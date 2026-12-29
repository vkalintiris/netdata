// SPDX-License-Identifier: GPL-3.0-or-later
//! The stream path of a host (`stream-path.c`): the agents its data goes through, replicated in both directions.
//!
//! The daemon keeps one [`StreamPath`] per host and decides where to send it:
//!
//! - what a child sends ([`StreamPath::apply`]) goes on to the parent and back to the child, when it changed;
//! - what a parent sends goes down to the child only, when it changed;
//! - a change of retention or node id goes both ways.

use serde_json::{Map, Value};
use uuid::Uuid;

use crate::capabilities::Capabilities;
use crate::number::print_netdata_double;

/// The most entries a received path may have.
const MAX_ENTRIES: usize = u16::MAX as usize;

/// `JSON_TOKENER_DEFAULT_DEPTH`: json-c reads no value nested deeper.
const MAX_DEPTH: usize = 32;

/// Whether `value` and all it holds fit in `levels` levels.
fn fits(value: &Value, levels: usize) -> bool {
    let Some(inner) = levels.checked_sub(1) else {
        return false;
    };
    match value {
        Value::Array(items) => items.iter().all(|v| fits(v, inner)),
        Value::Object(members) => members.values().all(|v| fits(v, inner)),
        _ => true,
    }
}

bitflags::bitflags! {
    /// What an agent of the path does for the host.
    #[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
    pub struct PathFlags: u8 {
        /// It is claimed to the cloud.
        const ACLK = 1 << 0;
        const HEALTH = 1 << 1;
        const ML = 1 << 2;
        const EPHEMERAL = 1 << 3;
        const VIRTUAL = 1 << 4;
    }
}

const FLAG_NAMES: [(PathFlags, &str); 5] = [
    (PathFlags::ACLK, "aclk"),
    (PathFlags::HEALTH, "health"),
    (PathFlags::ML, "ml"),
    (PathFlags::EPHEMERAL, "ephemeral"),
    (PathFlags::VIRTUAL, "virtual"),
];

/// One agent of the path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathEntry {
    pub hostname: String,
    /// The machine GUID of the agent.
    pub host_id: Uuid,
    pub node_id: Uuid,
    pub claim_id: Uuid,
    /// -1 for a stale node, 0 for where the data is collected, else how far the data travelled to get here.
    pub hops: i16,
    /// Seconds since the epoch.
    pub since: i64,
    /// The oldest data of the host in the agent's database, seconds since the epoch.
    pub first_time: i64,
    pub start_time_ms: u32,
    pub shutdown_time_ms: u32,
    pub capabilities: Capabilities,
    pub flags: PathFlags,
}

/// What [`PathEntry::own`] needs about this agent and the host.
#[derive(Clone, Copy, Debug)]
pub struct OwnEntry<'a> {
    /// Of this agent, as are the ids and the times to start and stop.
    pub hostname: &'a str,
    pub host_id: Uuid,
    pub node_id: Uuid,
    pub claim_id: Uuid,
    pub start_time_ms: u32,
    pub shutdown_time_ms: u32,
    /// What this agent offers to a parent.
    pub capabilities: Capabilities,
    /// The hops and connection time of the child streaming the host, when there is one.
    pub receiver: Option<(i16, i64)>,
    /// The host is this agent itself or one of its virtual nodes.
    pub is_local: bool,
    pub agent_start: i64,
    pub ephemeral: bool,
    pub virtual_host: bool,
    pub health: bool,
    pub ml: bool,
    pub first_time: i64,
}

impl PathEntry {
    /// The entry of this agent, made fresh each time the path is sent (`rrdhost_stream_path_self`).
    pub fn own(own: &OwnEntry) -> Self {
        let mut flags = PathFlags::empty();
        flags.set(PathFlags::ACLK, !own.claim_id.is_nil());
        flags.set(PathFlags::EPHEMERAL, own.ephemeral);
        flags.set(PathFlags::VIRTUAL, own.virtual_host);
        flags.set(PathFlags::HEALTH, own.health);
        flags.set(PathFlags::ML, own.ml);
        let (hops, since) = own
            .receiver
            .unwrap_or((if own.is_local { 0 } else { -1 }, own.agent_start));
        Self {
            hostname: own.hostname.to_string(),
            host_id: own.host_id,
            node_id: own.node_id,
            claim_id: own.claim_id,
            hops,
            since,
            first_time: own.first_time,
            start_time_ms: own.start_time_ms,
            shutdown_time_ms: own.shutdown_time_ms,
            capabilities: own.capabilities,
            flags,
        }
    }

    fn write(&self, out: &mut String) {
        out.push_str("{\"version\":1,\"hostname\":");
        write_string(out, &self.hostname);
        for (key, id) in [
            ("host_id", self.host_id),
            ("node_id", self.node_id),
            ("claim_id", self.claim_id),
        ] {
            *out += &format!(",\"{key}\":");
            if id.is_nil() {
                out.push_str("null");
            } else {
                write_string(out, &id.hyphenated().to_string());
            }
        }
        *out += &format!(
            ",\"hops\":{},\"since\":{},\"first_time_t\":{},\"start_time\":{},\"shutdown_time\":{}",
            self.hops,
            self.since as u64,
            self.first_time as u64,
            self.start_time_ms,
            self.shutdown_time_ms
        );
        out.push_str(",\"capabilities\":");
        write_strings(out, self.capabilities.names());
        out.push_str(",\"flags\":");
        write_strings(
            out,
            FLAG_NAMES
                .iter()
                .filter(|(f, _)| self.flags.contains(*f))
                .map(|(_, n)| *n),
        );
        out.push('}');
    }
}

/// `buffer_json_strcat()` between quotes.
fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c < ' ' => *out += &format!("\\u{:04X}", u32::from(c)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_strings<'a>(out: &mut String, items: impl Iterator<Item = &'a str>) {
    out.push('[');
    for (i, item) in items.enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_string(out, item);
    }
    out.push(']');
}

/// The command that carries a path, in either direction.
pub fn command(json: &str) -> String {
    format!("JSON STREAM_PATH\n{json}\nJSON_PAYLOAD_END\n")
}

/// A received text that is not JSON. The stored path stays as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("cannot parse the stream path JSON")]
pub struct NotJson;

/// The result of taking a received path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The stored path is different now, so it has to be sent on.
    pub changed: bool,
    /// The entries left out, with the reason, for the log.
    pub rejected: Vec<String>,
}

/// The path of one host, ordered by hops.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamPath {
    entries: Vec<PathEntry>,
}

impl StreamPath {
    pub fn entries(&self) -> &[PathEntry] {
        &self.entries
    }

    /// Replaces the path with a received one (`stream_path_set_from_json`). Bad entries are left out.
    pub fn apply(&mut self, json: &str) -> Result<Applied, NotJson> {
        // as json-c, take the first value and ignore what follows
        let value: Value = serde_json::Deserializer::from_str(json)
            .into_iter()
            .next()
            .and_then(Result::ok)
            .filter(|v: &Value| !v.is_null() && fits(v, MAX_DEPTH))
            .ok_or(NotJson)?;

        let mut applied = Applied::default();
        let mut entries = Vec::new();
        if let Some(items) = value.get("streaming_path").and_then(Value::as_array) {
            if items.len() > MAX_ENTRIES {
                applied.rejected.push(format!(
                    "array has {} items, the maximum is {MAX_ENTRIES}",
                    items.len()
                ));
            } else {
                for (i, item) in items.iter().enumerate() {
                    let entry = item
                        .as_object()
                        .ok_or_else(|| "not an object".to_string())
                        .and_then(parse_entry);
                    match entry {
                        Ok(entry) => entries.push(entry),
                        Err(why) => applied.rejected.push(format!("array item {i}: {why}")),
                    }
                }
            }
        }
        entries.sort_by_key(|e| e.hops);
        applied.changed = entries != self.entries;
        self.entries = entries;
        Ok(applied)
    }

    /// The JSON to send or to show, with the current entry of this agent in place of a stored one, or after the others
    /// (`rrdhost_stream_path_to_json`).
    pub fn to_json(&self, own: &PathEntry) -> String {
        let mut out = String::from("{\"version\":1,\"streaming_path\":[");
        let mut found = false;
        for (i, entry) in self.entries.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let is_own = entry.host_id == own.host_id;
            found |= is_own;
            if is_own { own } else { entry }.write(&mut out);
        }
        if !found {
            if !self.entries.is_empty() {
                out.push(',');
            }
            own.write(&mut out);
        }
        out.push_str("]}");
        out
    }

    /// The child of the host disconnected.
    pub fn clear(&mut self) {
        self.entries = Vec::new();
    }

    /// The parent disconnected: drops what is after the entry of this agent. `local_host` says the host is this agent,
    /// where a path without that entry is all upstream. Returns whether the child has to be told.
    pub fn parent_disconnected(&mut self, own_id: Uuid, local_host: bool) -> bool {
        let keep = match self.entries.iter().position(|e| e.host_id == own_id) {
            Some(at) => at + 1,
            None if local_host => 0,
            None => self.entries.len(),
        };
        let cleared = keep < self.entries.len();
        self.entries.truncate(keep);
        cleared
    }

    /// Whether data sent to `remote_id` would loop: it is this agent, or it is in the path with fewer hops than ours
    /// (`rrdhost_is_host_in_stream_path_before_us`).
    pub fn is_before_us(&self, remote_id: Uuid, own_id: Uuid, our_hops: i16) -> bool {
        !remote_id.is_nil()
            && (remote_id == own_id
                || self
                    .entries
                    .iter()
                    .any(|e| e.host_id == remote_id && e.hops < our_hops))
    }

    /// The time the agent `host_id` needs to stop and start, 0 when it is not in the path.
    pub fn reboot_time_ms(&self, host_id: Uuid) -> u64 {
        self.entries
            .iter()
            .find(|e| e.host_id == host_id)
            .map_or(0, |e| {
                // C adds the two uint32_t before widening
                u64::from(e.start_time_ms.wrapping_add(e.shutdown_time_ms))
            })
    }
}

/// `JSONC_PARSE_UINT64_OR_ERROR_AND_RETURN`. `None` for values it leaves alone.
fn to_u64(value: &Value, key: &str) -> Result<Option<u64>, String> {
    let bad = || format!("cannot convert to uint64 '{key}'");
    Ok(match value {
        Value::Null => Some(0),
        Value::Bool(b) => Some(u64::from(*b)),
        // a negative integer reads as 0 in json-c
        Value::Number(n) if n.is_u64() => n.as_u64(),
        Value::Number(n) if n.is_i64() => Some(0),
        Value::Number(n) => {
            let d = n.as_f64().ok_or_else(bad)?;
            if !(0.0..18_446_744_073_709_551_616.0).contains(&d) {
                return Err(bad());
            }
            Some(d as u64)
        }
        Value::String(s) => {
            let n = crate::number::scan_integer(s, 10);
            if s.starts_with('-') || n.used != s.len() || n.used == 0 || n.overflow {
                return Err(bad());
            }
            Some(if n.negative {
                n.magnitude.wrapping_neg()
            } else {
                n.magnitude
            })
        }
        _ => None,
    })
}

/// `JSONC_PARSE_INT64_OR_ERROR_AND_RETURN`.
fn to_i64(value: &Value, key: &str) -> Result<Option<i64>, String> {
    let bad = || format!("cannot convert to int64 '{key}'");
    Ok(match value {
        Value::Null => Some(0),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) if n.is_i64() => n.as_i64(),
        Value::Number(n) if n.is_u64() => Some(i64::MAX),
        Value::Number(n) => {
            let d = n.as_f64().ok_or_else(bad)?;
            if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&d) {
                return Err(bad());
            }
            Some(d as i64)
        }
        Value::String(s) => {
            let n = crate::number::scan_integer(s, 10);
            let limit = i64::MAX as u64 + u64::from(n.negative);
            if n.used != s.len() || n.used == 0 || n.overflow || n.magnitude > limit {
                return Err(bad());
            }
            Some(if n.negative {
                n.magnitude.wrapping_neg() as i64
            } else {
                n.magnitude as i64
            })
        }
        _ => None,
    })
}

fn required<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a Value, String> {
    object.get(key).ok_or_else(|| format!("missing '{key}'"))
}

fn parse_uuid(object: &Map<String, Value>, key: &str) -> Result<Uuid, String> {
    match required(object, key)? {
        Value::Null => Ok(Uuid::nil()),
        // uuid_parse() takes the hyphenated form only
        Value::String(s) if s.len() == 36 => {
            Uuid::try_parse(s).map_err(|_| format!("invalid UUID '{key}'"))
        }
        Value::String(_) => Err(format!("invalid UUID '{key}'")),
        _ => Err(format!("invalid type for UUID '{key}'")),
    }
}

/// The bits of the known names in an optional array of strings; `None` when there is no such array.
fn parse_names<T: std::ops::BitOr<Output = T> + Default>(
    object: &Map<String, Value>,
    key: &str,
    bit: impl Fn(&str) -> T,
) -> Result<Option<T>, String> {
    let Some(items) = object.get(key).and_then(Value::as_array) else {
        return Ok(None);
    };
    items
        .iter()
        .try_fold(T::default(), |all, item| {
            let name = item
                .as_str()
                .ok_or_else(|| format!("invalid type in '{key}'"))?;
            Ok(all | bit(name))
        })
        .map(Some)
}

/// `parse_single_path()`.
fn parse_entry(object: &Map<String, Value>) -> Result<PathEntry, String> {
    if let Some(version) = object.get("version") {
        to_u64(version, "version")?;
    }

    let hostname = match required(object, "hostname")? {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_f64() => {
            let mut out = String::new();
            print_netdata_double(&mut out, n.as_f64().unwrap_or_default());
            out
        }
        Value::Number(n) => n.as_i64().unwrap_or(i64::MAX).to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        _ => return Err("cannot convert to string 'hostname'".to_string()),
    };
    let host_id = parse_uuid(object, "host_id")?;
    let node_id = parse_uuid(object, "node_id")?;
    let claim_id = parse_uuid(object, "claim_id")?;

    let signed = |key: &str| {
        to_i64(required(object, key)?, key)?
            .ok_or_else(|| format!("cannot convert to int64 '{key}'"))
    };
    let unsigned = |key: &str| {
        to_u64(required(object, key)?, key)?
            .ok_or_else(|| format!("cannot convert to uint64 '{key}'"))
    };
    let hops = signed("hops")?;
    let since = unsigned("since")?;
    let first_time = unsigned("first_time_t")?;
    let start_time = signed("start_time")?;
    let shutdown_time = signed("shutdown_time")?;
    let flags = parse_names(object, "flags", |name| {
        FLAG_NAMES
            .iter()
            .find(|(_, n)| *n == name)
            .map_or(PathFlags::empty(), |(f, _)| *f)
    })?;
    let capabilities = parse_names(object, "capabilities", Capabilities::from_cap_name)?;

    if hostname.is_empty() {
        return Err("hostname cannot be empty".into());
    }
    if host_id.is_nil() {
        return Err("host_id cannot be zero".into());
    }
    let hops = i16::try_from(hops)
        .ok()
        .filter(|h| *h >= 0)
        .ok_or("hops must be from 0 to 32767")?;
    let capabilities = capabilities
        .filter(|c| !c.is_empty())
        .ok_or("capabilities cannot be empty")?;
    let since = i64::try_from(since)
        .ok()
        .filter(|s| *s != 0)
        .ok_or("since is out of range")?;
    let first_time = i64::try_from(first_time).map_err(|_| "first_time_t is out of range")?;
    let start_time_ms = u32::try_from(start_time).map_err(|_| "start_time is out of range")?;
    let shutdown_time_ms =
        u32::try_from(shutdown_time).map_err(|_| "shutdown_time is out of range")?;

    Ok(PathEntry {
        hostname,
        host_id,
        node_id,
        claim_id,
        hops,
        since,
        first_time,
        start_time_ms,
        shutdown_time_ms,
        capabilities,
        flags: flags.unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests;
