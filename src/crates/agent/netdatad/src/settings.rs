// SPDX-License-Identifier: GPL-3.0-or-later
//! The options of netdata.conf: where each is read.
//!
//! - An engine that can be used alone reads its own section: `[ml]` in `nd-ml`, `[health]` in `nd-health`, `[promql]` in
//!   `nd-promql`, `[statsd]` in `nd-statsd`, exporting.conf in `nd-exporting`, the `[plugin:…]` sections of the modules and
//!   plugins in `nd-collect` and `nd-process`.
//! - All else is read here, in the module that has the name of the section: `settings/<section>.rs`. The parts of the
//!   daemon read no option: they call these modules.
//! - What is needed before the logger runs is in `nd_config::sections`: `[directories]`, `[logs]`, and of `[global]` the
//!   user, the threads and the host.
//!
//! An option is read at one place. The first read decides the default that `/netdata.conf` shows, and the order of the
//! first reads is the order of the options there: so to move a call changes that file, which a test of the daemon keeps.

pub mod cloud;
pub mod db;
pub mod directories;
pub mod environment;
pub mod global;
pub mod host_labels;
pub mod plugins;
pub mod pulse;
mod registry;
pub mod sqlite;
pub mod stream;
pub mod web;

use std::path::Path;
use std::sync::Arc;

use nd_config::host::ThisHost;
use nd_config::sections::directories::Directories;
use nd_config::sections::global::{Host, Threads};
use nd_config::sections::logs::Logs;
use nd_config::sections::{global as host_options, logs};
use nd_config::{Config, Facts, NetdataConf, Startup};

use self::db::Db;
use self::global::{Malloc, Profile, ProfileDefaults};
use self::plugins::Plugins;
use crate::{built, system};

/// Everything read before the daemon starts its parts. Only `config` and `cloud` can change while it runs, by `netdatacli
/// write-config`. The typed fields do not follow, so a new value counts only for what reads the option after that.
pub struct Settings {
    pub config: Arc<Config>,
    pub facts: Facts,
    pub files: NetdataConf,
    pub directories: Directories,
    pub run_as_user: String,
    pub threads: Threads,
    pub logs: Logs,
    pub license_manager_only: bool,
    pub profile: Profile,
    pub defaults: ProfileDefaults,
    pub host: Host,
    /// `None` where the allocator has no options.
    pub malloc: Option<Malloc>,
    pub db: Db,
    pub plugins: Plugins,
    pub extended_pulse: bool,
    /// The file has a size limit of old versions for the database.
    pub legacy_disk_space: bool,
    pub stream: Config,
    pub cloud: Arc<Config>,
}

impl Settings {
    /// `cloud` has what the command line set for cloud.conf.
    pub fn load(config: Arc<Config>, cloud: Arc<Config>, facts: Facts, startup: Startup) -> Self {
        let directories = startup.directories;
        let stream = stream::load(&directories);
        let facts = stream::with_role(facts, &stream);
        let logs = logs::load(&config, &facts, &directories.log);
        let license_manager_only = cloud::license_manager_only(&config);
        let profile = global::detect(&config, &facts);
        let defaults = profile.defaults();
        let host = host_options::host(&config, &facts, &ThisHost);
        let malloc = system::HAS_MALLOC_OPTIONS.then(|| global::malloc(&config, &facts, profile));
        let db = db::load(&config, &defaults);
        let extended_pulse = pulse::extended(&config);
        let plugins = plugins::load(&config);
        cloud::load_cloud(&cloud, &directories);
        Self {
            config,
            facts,
            files: startup.files,
            directories,
            run_as_user: startup.run_as_user,
            threads: startup.threads,
            logs,
            license_manager_only,
            profile,
            defaults,
            host,
            malloc,
            db,
            plugins,
            extended_pulse,
            legacy_disk_space: startup.legacy_disk_space,
            stream,
            cloud,
        }
    }

    /// `stable` or `nightly`: what the installer noted, or else what the version looks like.
    pub fn release_channel(&self) -> &'static str {
        release_channel(&self.directories.config)
    }

    pub fn log_settings(&self) -> nd_log::Settings {
        let logs = &self.logs;
        let log_dir = self.directories.log.display().to_string();
        let defaults = nd_log::Settings::defaults(&log_dir, self.facts.stderr_is_journal, None);
        let number = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
        nd_log::Settings {
            facility: logs.facility.clone(),
            level: logs.level.clone(),
            flood_period: number(logs.flood_protection_period_seconds.max(0).unsigned_abs()),
            flood_logs: number(logs.flood_protection_logs),
            daemon: logs.daemon.clone(),
            collector: logs.collector.clone(),
            access: logs.access.clone(),
            health: logs.health.clone(),
            aclk: logs
                .cloud_conversation
                .clone()
                .unwrap_or_else(|| "off".to_owned()),
            host_prefix: self.host.access_prefix.clone(),
            redirect_stderr: true,
            ..defaults
        }
    }

    /// Whether anonymous telemetry is on: no opt-out file, and no `DISABLE_TELEMETRY`.
    pub fn telemetry(&self) -> bool {
        telemetry(
            &self.directories.config,
            std::env::var_os("DISABLE_TELEMETRY").as_deref(),
        )
    }

    /// The text of `/netdata.conf`.
    pub fn generated(&self) -> String {
        self.config.generate(true)
    }
}

fn release_channel(config_dir: &Path) -> &'static str {
    let noted =
        nd_files::read_text(&config_dir.join(".environment"), 1024 * 1024).unwrap_or_default();
    let channel = noted
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(name, _)| name.trim() == "RELEASE_CHANNEL")
        .map(|(_, value)| value.trim().trim_matches(['"', '\'']));
    match channel {
        Some("stable") => "stable",
        Some("nightly") => "nightly",
        _ if built::VERSION.contains('-') => "nightly",
        _ => "stable",
    }
}

fn telemetry(config_dir: &Path, variable: Option<&std::ffi::OsStr>) -> bool {
    let opted_out = config_dir
        .join(".opt-out-from-anonymous-statistics")
        .exists();
    !opted_out && variable.is_none_or(|v| v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_has_two_switches() {
        let dir = tempfile::tempdir().unwrap();
        assert!(telemetry(dir.path(), None));
        assert!(telemetry(dir.path(), Some("".as_ref())));
        assert!(!telemetry(dir.path(), Some("1".as_ref())));
        std::fs::write(dir.path().join(".opt-out-from-anonymous-statistics"), "").unwrap();
        assert!(!telemetry(dir.path(), None));
    }

    #[test]
    fn the_installer_notes_the_channel() {
        let dir = tempfile::tempdir().unwrap();
        let by_version = release_channel(dir.path());
        assert!(["stable", "nightly"].contains(&by_version));
        for (line, channel) in [
            ("RELEASE_CHANNEL=\"stable\"", "stable"),
            ("PREFIX=\"/x\"\nRELEASE_CHANNEL='nightly'\n", "nightly"),
            ("RELEASE_CHANNEL=other", by_version),
        ] {
            std::fs::write(dir.path().join(".environment"), line).unwrap();
            assert_eq!(release_channel(dir.path()), channel, "{line}");
        }
    }
}
