// SPDX-License-Identifier: GPL-3.0-or-later
//! The report of how the last run ended, and the record of the reports already posted.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::classify::Exit;
use crate::status::{Id, Status};
use crate::store::{Locations, REPORTED_FILENAME};

/// Where reports go.
pub const POST_URL: &str = "https://agent-events.netdata.cloud/agent-events";
pub const POST_TIMEOUT: Duration = Duration::from_secs(10);

/// An event is reported once a day; an hour less, to tolerate cron randomness.
const REPEAT_AFTER_UT: u64 = 23 * 3600 * 1_000_000;
const REMEMBERED: usize = 50;

/// The `[global] crash reports` setting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReportMode {
    Off,
    All,
    Crashes,
}

impl ReportMode {
    /// The value of the setting; an empty one follows `default_enabled`.
    pub fn parse(value: &str, default_enabled: bool) -> Self {
        match value {
            "" if default_enabled => Self::All,
            "all" => Self::All,
            "crashes" => Self::Crashes,
            _ => Self::Off,
        }
    }
}

/// Whether reports are on by default: telemetry is enabled, or the agent has been connected to Netdata Cloud.
pub fn default_reports_enabled(telemetry: bool, current: &Status, last: &Status) -> bool {
    telemetry
        || [current, last]
            .iter()
            .any(|s| !s.agent.node_id.is_zero() || !s.agent.claim_id.is_zero())
}

/// A report to post to [`POST_URL`] as `application/json`.
#[derive(Clone, Debug)]
pub struct Report {
    pub body: Vec<u8>,
    pub(crate) key: [u8; 16],
}

/// The body: the event, then all the members of the status it is about.
#[derive(Serialize)]
struct Body<'a> {
    exit_cause: &'a str,
    message: &'a str,
    priority: u8,
    version_saved: u32,
    agent_version_now: &'a str,
    agent_pid_now: u32,
    host_memory_critical: bool,
    host_memory_free_percent: u64,
    agent_health: &'a str,
    #[serde(flatten)]
    status: &'a Status,
}

fn agent_health(status: &Status) -> &'static str {
    let (restarts, reliability) = (status.agent.restarts, status.agent.reliability);
    if status.has_crashed() {
        match reliability {
            _ if restarts == 1 => "crash-first",
            r if r <= -2 => "crash-loop",
            r if r < 0 => "crash-repeated",
            _ => "crash-entered",
        }
    } else {
        match reliability {
            _ if restarts == 1 => "healthy-first",
            r if r >= 2 => "healthy-loop",
            r if r > 0 => "healthy-repeated",
            _ => "healthy-recovered",
        }
    }
}

/// What makes two events the same one. Addresses in stack traces change between runs, so they do not count.
fn key(status: &Status, exit: &Exit) -> Option<[u8; 16]> {
    let (a, f) = (&status.agent, &status.fatal);
    let trace: Vec<&str> = f
        .stack_trace
        .split("0x")
        .enumerate()
        .map(|(i, part)| {
            if i == 0 {
                part
            } else {
                part.trim_start_matches(|c: char| c.is_ascii_hexdigit())
            }
        })
        .collect();
    let identity = (
        (&a.version, a.status, a.exit_reason, a.id, status.host.id),
        (&f.filename, &f.function, f.line, &f.thread, &f.signal_code),
        (f.worker_job_id, trace, exit.cause),
    );
    Some(nd_text::uuid::from_hash(
        &serde_json::to_vec(&identity).ok()?,
    ))
}

pub(crate) fn build(status: &Status, exit: &Exit, version_now: &str, pid: u32) -> Option<Report> {
    let memory = status.host.memory.value;
    let body = Body {
        exit_cause: exit.cause,
        message: exit.message,
        priority: exit.report_priority as u8,
        version_saved: status.version,
        agent_version_now: version_now,
        agent_pid_now: pid,
        host_memory_critical: memory.is_some_and(|m| m.available <= m.oom_protection),
        host_memory_free_percent: memory
            .filter(|m| m.total > 0)
            .map_or(100.0, |m| 100.0 * m.available as f64 / m.total as f64)
            .round() as u64,
        agent_health: agent_health(status),
        status,
    };
    Some(Report {
        body: serde_json::to_vec(&body).ok()?,
        key: key(status, exit)?,
    })
}

#[derive(Serialize, Deserialize)]
struct Posted {
    key: Id<false>,
    at_ut: u64,
}

/// The reports already posted, newest last.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Reported(Vec<Posted>);

impl Reported {
    pub(crate) fn load(locations: &Locations) -> Self {
        locations
            .read_newest(REPORTED_FILENAME)
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default()
    }

    pub(crate) fn contains(&self, report: &Report, now_ut: u64) -> bool {
        // a time in the future, left by a clock that went back, has expired
        let recent = |at_ut| {
            now_ut
                .checked_sub(at_ut)
                .is_some_and(|age| age < REPEAT_AFTER_UT)
        };
        self.0
            .iter()
            .any(|p| p.key.0 == report.key && recent(p.at_ut))
    }

    pub(crate) fn add(&mut self, report: &Report, now_ut: u64, locations: &Locations) {
        self.0.retain(|p| p.key.0 != report.key);
        self.0.push(Posted {
            key: Id(report.key),
            at_ut: now_ut,
        });
        let excess = self.0.len().saturating_sub(REMEMBERED);
        self.0.drain(..excess);
        if let Ok(text) = serde_json::to_vec(self) {
            // without the record the event is at worst reported twice
            let _ = locations.save(REPORTED_FILENAME, &text, true, None);
        }
    }
}
