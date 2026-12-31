// SPDX-License-Identifier: GPL-3.0-or-later
//! `[plugins]`: the switches that the daemon asks, and the `[plugin:…]` sections that it reads itself. The modules of
//! `nd-collect` and the plugins of `nd-process` read theirs. `[statsd]` is read by `nd-statsd`.

use nd_config::Config;

use super::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plugins {
    /// The daemon's own charts.
    pub pulse: bool,
    pub profile: bool,
}

/// The switches of the parts and of the modules that are built in.
pub fn load(config: &Config) -> Plugins {
    let get = |name: &str, default: bool| config.get_bool("plugins", name, default);
    // all are read for /netdata.conf, in the order of C; the collectors take their own switches
    get("idlejitter", true);
    let pulse = get("netdata pulse", true);
    let profile = get("profile", false);
    for name in nd_collect::modules::SWITCHES {
        get(name, true);
    }
    get("timex", true);
    Plugins { pulse, profile }
}

/// `check for new plugins every`, in seconds.
pub fn check_every(config: &Config) -> i64 {
    config.get_duration_seconds("plugins", "check for new plugins every", 60)
}

/// `[plugin:apps] jvm`.
pub fn apps_jvm(config: &Config, usual: bool) -> bool {
    config.get_bool("plugin:apps", "jvm", usual)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProfileLoad {
    pub update_every: u32,
    pub threads: usize,
    pub charts: usize,
    pub dimensions: usize,
    /// How many seconds of the past are stored first.
    pub backfill: u64,
}

/// `[plugin:profile]`. `least` is the update every of the host.
pub fn profile(config: &Config, least: u32) -> ProfileLoad {
    const SECTION: &str = "plugin:profile";
    let mut update_every = config.get_duration_seconds(SECTION, "update every", 1);
    if update_every < least.into() {
        update_every = least.into();
        config.set_duration_seconds(SECTION, "update every", update_every);
    }
    let number = |name, default| config.get_number(SECTION, name, default).max(0);
    let count = |name| usize::try_from(number(name, 2)).unwrap_or(0);
    ProfileLoad {
        update_every: u32::try_from(update_every).unwrap_or(least).max(1),
        threads: count("number of threads"),
        charts: count("number of charts"),
        dimensions: count("number of dimensions per chart"),
        backfill: number("seconds to backfill", 600).unsigned_abs(),
    }
}

impl Settings {
    /// What StatsD starts with, or `None` when `[plugins] statsd` is off.
    pub fn statsd(&self) -> Option<nd_statsd::Options> {
        // `[statsd]` is read also when it is off: `/netdata.conf` shows what was read
        let enabled = self.config.get_bool("plugins", "statsd", true);
        let least = u32::try_from(self.db.update_every).unwrap_or(1);
        let options = nd_statsd::Options::load(&self.config, least, self.plugins.pulse);
        enabled.then_some(options)
    }
}
