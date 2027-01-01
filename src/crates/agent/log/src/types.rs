// SPDX-License-Identifier: GPL-3.0-or-later
//! Sources, priorities, formats and message ids, with the names users write and filter on.

use crate::system::SYSLOG_FACILITIES;

/// The log a record belongs to. Each has its own output, format and level.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Source {
    Access,
    Aclk,
    Collector,
    Daemon,
    Health,
}

impl Source {
    pub(crate) const ALL: [Self; 5] = [
        Self::Access,
        Self::Aclk,
        Self::Collector,
        Self::Daemon,
        Self::Health,
    ];

    /// The value of the `source` field.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Access => "access",
            Self::Aclk => "aclk",
            Self::Collector => "collector",
            Self::Daemon => "daemon",
            Self::Health => "health",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }

    /// Only these two are fed by code that can repeat without end.
    pub(crate) const fn flood_protected(self) -> bool {
        matches!(self, Self::Daemon | Self::Collector)
    }
}

/// The syslog priorities. A lower number is more urgent.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Priority {
    Emergency,
    Alert,
    Critical,
    Error,
    Warning,
    Notice,
    Info,
    Debug,
}

impl Priority {
    const ALL: [Self; 8] = [
        Self::Emergency,
        Self::Alert,
        Self::Critical,
        Self::Error,
        Self::Warning,
        Self::Notice,
        Self::Info,
        Self::Debug,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Emergency => "emergency",
            Self::Alert => "alert",
            Self::Critical => "critical",
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Notice => "notice",
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }

    /// Accepts the long and the short names. Anything else is `info`.
    pub(crate) fn from_name(name: &str) -> Self {
        match name {
            "emerg" => Self::Emergency,
            "crit" => Self::Critical,
            "err" => Self::Error,
            "warn" => Self::Warning,
            _ => Self::ALL
                .into_iter()
                .find(|p| p.name() == name)
                .unwrap_or(Self::Info),
        }
    }

    /// The number journald and syslog use.
    pub(crate) const fn number(self) -> u8 {
        self as u8
    }

    pub(crate) fn from_number(n: u64) -> Self {
        usize::try_from(n)
            .ok()
            .and_then(|n| Self::ALL.get(n).copied())
            .unwrap_or(Self::Debug)
    }

    pub(crate) fn from_level(level: &tracing::Level) -> Self {
        match *level {
            tracing::Level::ERROR => Self::Error,
            tracing::Level::WARN => Self::Warning,
            tracing::Level::INFO => Self::Info,
            _ => Self::Debug,
        }
    }
}

/// The text of a line. The journal output has its own encoding and uses this only for its fallback.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Format {
    #[default]
    Logfmt,
    Json,
    Journal,
}

impl Format {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Logfmt => "logfmt",
            Self::Json => "json",
            Self::Journal => "journal",
        }
    }
}

const FACILITIES: [&str; 20] = [
    "kern", "user", "mail", "daemon", "auth", "syslog", "lpr", "news", "uucp", "cron", "authpriv",
    "ftp", "local0", "local1", "local2", "local3", "local4", "local5", "local6", "local7",
];

/// A syslog facility.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Facility(u8);

impl Default for Facility {
    fn default() -> Self {
        Self(3) // daemon
    }
}

impl Facility {
    /// Anything unknown is `daemon`.
    pub fn from_name(name: &str) -> Self {
        let mut of_system = SYSLOG_FACILITIES.iter();
        if let Some((_, code)) = of_system.find(|(n, _)| *n == name) {
            return Self(*code);
        }
        let index = FACILITIES.iter().position(|f| *f == name);
        match index {
            // the codes are consecutive up to authpriv and ftp, then jump to local0
            Some(i @ 0..12) => Self(i as u8),
            Some(i) => Self(i as u8 + 4),
            None => Self::default(),
        }
    }

    pub fn name(self) -> &'static str {
        let code = usize::from(self.0);
        let index = match code {
            12..16 | 24.. => {
                let mut of_system = SYSLOG_FACILITIES.iter();
                let found = of_system.find(|(_, code)| *code == self.0);
                return found.map_or("daemon", |(name, _)| name);
            }
            16..24 => code - 4,
            _ => code,
        };
        FACILITIES.get(index).copied().unwrap_or("daemon")
    }

    /// The facility part of a syslog priority value.
    #[cfg_attr(
        not(unix),
        allow(dead_code, reason = "only Unix has syslog, the tests are for all")
    )]
    pub(crate) fn code(self) -> u8 {
        self.0
    }
}

/// The `msg_id` values that users search the journal for.
pub mod msgid {
    pub(crate) const FATAL: &str = "23e93dfccbf64e11aac858b9410d8a82";
    pub const STARTUP: &str = "1e6061a9fbd44501b3ccc368119f2b69";
    pub const EXIT: &str = "02f47d350af5449197bf7a95b605a468";
    pub const STREAMING_FROM_CHILD: &str = "ed4cdb8f1beb4ad3b57cb3cae2d162fa";
    pub const STREAMING_TO_PARENT: &str = "6e2e3839067648968b646045dbf28d66";
    pub const ALERT_TRANSITION: &str = "9ce0cb58ab8b44df82c4bf1ad9ee22de";
    pub(crate) const FLOOD_PROTECTION: &str = "ec87a56120d5431bace51e2fb8bba243";
    pub const ACLK_CONNECTION: &str = "acb33cb95778476baac702eb7e4e151d";
    pub const EXTREME_CARDINALITY: &str = "d1f59606dd4d41e3b217a0cfcae8e632";
    pub const DYNCFG_USER_ACTION: &str = "4fdf40816c124623a032b7fe73beacb8";
}
