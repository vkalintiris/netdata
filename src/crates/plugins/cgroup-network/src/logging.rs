// SPDX-License-Identifier: GPL-3.0-or-later
//! Logs where the daemon says. The environment is the caller's, so only known words are taken from it: never a path.

use nd_log::{Logger, Settings};

use crate::environment::Environment;

/// What `NETDATA_LOG_METHOD`, `NETDATA_LOG_FORMAT` and `NETDATA_LOG_LEVEL` say.
#[derive(Debug)]
pub struct Choice {
    pub method: &'static str,
    pub format: Option<&'static str>,
    pub level: Option<&'static str>,
}

impl Choice {
    /// From the values of the three variables. Unknown ones are not passed on.
    pub fn new(method: Option<&str>, format: Option<&str>, level: Option<&str>) -> Self {
        let one_of = |value: Option<&str>, words: &[&'static str]| {
            words.iter().find(|word| Some(**word) == value).copied()
        };
        let level = level.map(|level| match level {
            "emergency" | "emerg" => "emergency",
            "alert" => "alert",
            "critical" | "crit" => "critical",
            "error" | "err" => "error",
            "warning" | "warn" => "warning",
            "notice" => "notice",
            "debug" => "debug",
            _ => "info",
        });
        Self {
            method: one_of(method, &["journal", "syslog"]).unwrap_or("stderr"),
            format: one_of(format, &["journal", "logfmt", "json"]),
            level,
        }
    }
}

/// Without a logger the program still does its work, so a failure is not reported.
pub fn install(environment: &Environment) {
    let logger = Logger::new(
        "cgroup-network",
        nd_log::invocation_id(environment.invocation_id.as_deref(), None),
    );
    if logger.install().is_err() {
        return;
    }
    let choice = &environment.logging;
    let mut settings = Settings::defaults("", false, choice.level);
    let format = choice.format.unwrap_or("logfmt");
    settings.collector = format!("{format}@{}", choice.method);
    // the other sources are not used, and must not create files
    for unused in [
        &mut settings.daemon,
        &mut settings.access,
        &mut settings.health,
        &mut settings.aclk,
    ] {
        *unused = "off".to_owned();
    }
    logger.configure(&settings);
}
