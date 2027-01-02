// SPDX-License-Identifier: GPL-3.0-or-later
//! What `netdata.conf` says about alerts.

use std::path::Path;
use std::time::Duration;

use nd_config::Config;
use nd_sys::memory;
use netdata_health_engine::rule::Repeat;

use crate::messages::scripts_at_once;
use crate::system::{self, bytes};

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
    /// Without it nobody is told of the alerts that use this script.
    pub is_script_supported: bool,
    pub recipient: Vec<u8>,
    /// The command that edits a file of the user, without its name.
    pub editor: Vec<u8>,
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

        let default = paths.plugins.join("alarm-notify.sh");
        let script = config.get_filename(SECTION, "script to execute on alarm", &default);
        let is_script_supported = system::is_supported(&script);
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
            is_script_supported,
            recipient: b"root".into(),
            editor: system::editor(paths.user_config),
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
        let of = |scripts: u64| scripts_at_once(Some(4 * scripts * system::OF_ONE_SCRIPT));
        assert_eq!(
            [0, 32, 64, 128, 1024, 9999].map(of),
            [64, 64, 64, 128, 1024, 1024]
        );
        assert_eq!(scripts_at_once(None), 64);
    }

    #[test]
    fn an_empty_file_gives_the_defaults() {
        let (settings, _) = load("[global]\n");
        let expected = Settings {
            is_on: true,
            user_files: joined("etc", "health.d"),
            stock_files: Some(joined("conf.d", "health.d")),
            enabled_alerts: b"*".into(),
            script: joined("plugins.d", "alarm-notify.sh"),
            // Windows runs no such script, macOS only with a newer Bash
            is_script_supported: cfg!(unix) && nd_process::can_start(Path::new("alarm-notify.sh")),
            recipient: b"root".into(),
            editor: settings.editor.clone(),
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
