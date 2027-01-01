// SPDX-License-Identifier: GPL-3.0-or-later
//! `[logs]`, and the log of the Cloud conversation, which `[cloud]` switches on.

use std::path::Path;

use crate::{Config, Facts, system};

const SECTION: &str = "logs";

/// What the logger is to be set up with. Outputs are as written: `[params@]output`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Logs {
    pub facility: String,
    pub flood_protection_period_seconds: i64,
    pub flood_protection_logs: u64,
    pub level: String,
    pub daemon: String,
    pub collector: String,
    pub access: String,
    pub health: String,
    /// The log of the Cloud conversation, when it is on.
    pub cloud_conversation: Option<String>,
}

/// The priority an environment variable names, as netdata.conf spells it.
fn priority(name: &str) -> &'static str {
    match name {
        "emergency" | "emerg" => "emergency",
        "alert" => "alert",
        "critical" | "crit" => "critical",
        "error" | "err" => "error",
        "warning" | "warn" => "warning",
        "notice" => "notice",
        "debug" => "debug",
        _ => "info",
    }
}

pub fn load(config: &Config, facts: &Facts, log_dir: &Path) -> Logs {
    let facility = config.get(SECTION, "facility", "daemon");
    let period = config.get_duration_seconds(SECTION, "logs flood protection period", 60);
    let logs = config.get_number(SECTION, "logs to trigger flood protection", 1000);
    let level = priority(facts.log_level_env.as_deref().unwrap_or_default());
    let level = config.get(SECTION, "level", level);

    let file = |name: &str| log_dir.join(name).to_string_lossy().into_owned();
    let event_log_or = |name: &str| system::EVENT_LOG.map_or_else(|| file(name), str::to_string);
    let journal_or = |name: &str| {
        if facts.stderr_is_journal {
            "journal".to_string()
        } else {
            event_log_or(name)
        }
    };
    let output = |name: &str, default: String| config.get_log_output(SECTION, name, &default);

    let daemon = output("daemon", journal_or("daemon.log"));
    let collector = output("collector", journal_or("collector.log"));
    let access = output("access", event_log_or("access.log"));
    let health = output("health", journal_or("health.log"));

    let cloud_conversation = config
        .get_bool("cloud", "conversation log", false)
        .then(|| {
            let default = event_log_or("aclk.log");
            config.get_log_output("cloud", "conversation log file", &default)
        });

    Logs {
        facility,
        flood_protection_period_seconds: period,
        flood_protection_logs: logs.max(0) as u64,
        level,
        daemon,
        collector,
        access,
        health,
        cloud_conversation,
    }
}
