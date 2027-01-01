// SPDX-License-Identifier: GPL-3.0-or-later
//! What `netdata.conf` says about alerts.

use std::path::{Path, PathBuf};
use std::time::Duration;

use nd_config::Config;
use nd_sys::memory;
use netdata_health_engine::rule::Repeat;

use crate::messages::scripts_at_once;

const SECTION: &str = "health";
const DIRECTORIES: &str = "directories";
const DAY: u32 = 86_400;
const FEWEST_ENTRIES: i64 = 10;
const MOST_ENTRIES: i64 = 100_000;

/// Paths are bytes: the configuration, the scripts and Netdata Cloud get them as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Without it no node of this Agent has alerts.
    pub is_on: bool,
    /// The alert files of the user.
    pub user_files: Vec<u8>,
    /// Those of the package, if they are used.
    pub stock_files: Option<Vec<u8>>,
    /// The names that may have alerts.
    pub enabled_alerts: Vec<u8>,
    /// The program that sends the messages, and to whom, for the rules that name none.
    pub script: Vec<u8>,
    pub recipient: Vec<u8>,
    /// Where users edit their configuration.
    pub user_directory: Vec<u8>,
    pub silencers_file: Vec<u8>,
    /// In seconds; 0 for no repetition.
    pub repeat_warning: u32,
    pub repeat_critical: u32,
    pub is_summary_used: bool,
    /// In seconds; 0 for no limit.
    pub script_time_limit: u32,
    /// The messages of more alerts wait. It depends on the memory of the computer.
    pub scripts_at_once: usize,
    pub round_every: u32,
    pub pause_after_sleep: u32,
    pub log_retention: u32,
    /// The most entries of the log in one answer.
    pub log_entries: u32,
}

/// The directories of the daemon that the defaults are made of.
#[derive(Clone, Copy, Debug)]
pub struct Paths<'a> {
    pub user_config: &'a Path,
    pub stock_config: &'a Path,
    /// The first plugins directory.
    pub plugins: &'a Path,
    pub lib: &'a Path,
}

fn bytes(path: PathBuf) -> Vec<u8> {
    path.into_os_string().into_encoded_bytes()
}

fn seconds(config: &Config, name: &str, default: u32) -> u32 {
    let read = config.get_duration_seconds(SECTION, name, default.into());
    u32::try_from(read.max(0)).unwrap_or(u32::MAX)
}

impl Settings {
    /// Reads the section `[health]`, and writes back the values that it corrects.
    pub fn load(config: &Config, paths: &Paths<'_>) -> Self {
        let is_on = config.get_bool(SECTION, "enabled", true);
        let is_stock_used = config.get_bool(SECTION, "enable stock health configuration", true);
        let is_summary_used = config.get_bool(SECTION, "use summary for notifications", true);
        let repeat_warning = seconds(config, "default repeat warning", 0);
        let repeat_critical = seconds(config, "default repeat critical", 0);

        let entries = "in memory max health log entries";
        let asked = config.get_number(SECTION, entries, 1000);
        let log_entries = asked.clamp(FEWEST_ENTRIES, MOST_ENTRIES);
        if asked != log_entries {
            tracing::warn!(
                "Health configuration has invalid max log entries {asked}, using {log_entries}"
            );
            config.set_number(SECTION, entries, log_entries);
        }

        let retention = "health log retention";
        let asked = seconds(config, retention, 5 * DAY);
        let log_retention = asked.max(DAY);
        if asked != log_retention {
            tracing::warn!(
                "Health configuration has invalid health log retention {asked}. Using minimum {DAY}"
            );
            config.set_duration_seconds(SECTION, retention, log_retention.into());
        }

        let script = config.get_filename(
            SECTION,
            "script to execute on alarm",
            &paths.plugins.join("alarm-notify.sh"),
        );
        let enabled_alerts = config.get(SECTION, "enabled alarms", "*").into_bytes();
        let round_every = seconds(config, "run at least every", 10).max(1);
        let pause_after_sleep = seconds(config, "postpone alarms during hibernation for", 60);
        let script_time_limit =
            seconds(config, "notification execution timeout", 120).min(i32::MAX as u32);
        let silencers_file = config.get_filename(
            SECTION,
            "silencers file",
            &paths.lib.join("health.silencers.json"),
        );

        let user = paths.user_config.join("health.d");
        let user_files = bytes(config.get_path(DIRECTORIES, "health config", &user));
        let stock = paths.stock_config.join("health.d");
        let stock_files = is_stock_used
            .then(|| bytes(config.get_path(DIRECTORIES, "stock health config", &stock)));

        Self {
            is_on,
            user_files,
            stock_files,
            enabled_alerts,
            script: bytes(script),
            recipient: b"root".into(),
            user_directory: bytes(paths.user_config.to_owned()),
            silencers_file: bytes(silencers_file),
            repeat_warning,
            repeat_critical,
            is_summary_used,
            script_time_limit,
            scripts_at_once: scripts_at_once(memory().map(|memory| memory.total)),
            round_every,
            pause_after_sleep,
            log_retention,
            log_entries: log_entries as u32,
        }
    }

    pub(crate) fn repeat(&self) -> Repeat {
        Repeat {
            warning: self.repeat_warning,
            critical: self.repeat_critical,
        }
    }

    /// After this time a script is stopped, if there is a limit.
    pub fn time_limit(&self) -> Option<Duration> {
        let seconds = self.script_time_limit;
        (seconds > 0).then(|| Duration::from_secs(seconds.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(text: &str) -> (Settings, Config) {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("netdata.conf");
        std::fs::write(&file, text).unwrap();
        let config = Config::new();
        assert!(config.load(&file, true));
        // relative, which no system translates
        let paths = Paths {
            user_config: Path::new("etc"),
            stock_config: Path::new("conf.d"),
            plugins: Path::new("plugins.d"),
            lib: Path::new("lib"),
        };
        (Settings::load(&config, &paths), config)
    }

    /// With the separator of the system.
    fn joined(directory: &str, name: &str) -> Vec<u8> {
        bytes(Path::new(directory).join(name))
    }

    #[test]
    fn scripts_have_a_quarter_of_the_memory() {
        let of = |gib: u64| scripts_at_once(Some(gib << 30));
        assert_eq!(
            [0, 1, 2, 4, 16, 32, 1000].map(of),
            [64, 64, 64, 128, 512, 1024, 1024]
        );
        assert_eq!(scripts_at_once(None), 64);
    }

    #[test]
    fn defaults() {
        let (settings, _) = load("[global]\n");
        let expected = Settings {
            is_on: true,
            user_files: joined("etc", "health.d"),
            stock_files: Some(joined("conf.d", "health.d")),
            enabled_alerts: b"*".into(),
            script: joined("plugins.d", "alarm-notify.sh"),
            recipient: b"root".into(),
            user_directory: b"etc".into(),
            silencers_file: joined("lib", "health.silencers.json"),
            repeat_warning: 0,
            repeat_critical: 0,
            is_summary_used: true,
            script_time_limit: 120,
            scripts_at_once: settings.scripts_at_once,
            round_every: 10,
            pause_after_sleep: 60,
            log_retention: 5 * DAY,
            log_entries: 1000,
        };
        assert_eq!(settings, expected);
    }

    #[test]
    fn wrong_values_are_corrected_and_written_back() {
        let (settings, config) = load(
            "[health]\nenabled = no\nenable stock health configuration = no\n\
             in memory max health log entries = 3\nhealth log retention = 1h\nrun at least every = 0\n\
             notification execution timeout = 0\ndefault repeat critical = 2m\n",
        );
        assert!(!settings.is_on);
        assert_eq!(settings.stock_files, None);
        assert_eq!(settings.log_entries, 10);
        assert_eq!(settings.log_retention, DAY);
        assert_eq!(settings.round_every, 1);
        assert_eq!(settings.time_limit(), None);
        assert_eq!(settings.repeat_critical, 120);
        let entries = config.get_number(SECTION, "in memory max health log entries", 0);
        assert_eq!(entries, 10);
        assert_eq!(
            config.get_duration_seconds(SECTION, "health log retention", 0),
            i64::from(DAY)
        );
    }
}
