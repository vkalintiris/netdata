// SPDX-License-Identifier: GPL-3.0-or-later
//! `[pulse]`, and the switches of the built-in collectors in `[plugins]`.

use crate::Config;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plugins {
    /// The daemon's own charts.
    pub pulse: bool,
    pub profile: bool,
    pub proc: bool,
}

pub fn extended(config: &Config) -> bool {
    config.get_bool("pulse", "extended", false)
}

pub fn plugins(config: &Config) -> Plugins {
    let get = |name: &str, default: bool| config.get_bool("plugins", name, default);
    // all are read for /netdata.conf, in the order of C; the collectors take their own switches
    get("idlejitter", true);
    let pulse = get("netdata pulse", true);
    let profile = get("profile", false);
    get("tc", true);
    get("diskspace", true);
    let proc = get("proc", true);
    get("cgroups", true);
    get("timex", true);
    Plugins {
        pulse,
        profile,
        proc,
    }
}

/// How often the daemon's own charts are collected, never more often than the host.
pub fn update_every(config: &Config, host_update_every: i64) -> i64 {
    let value = config.get_duration_seconds("pulse", "update every", host_update_every);
    if value >= host_update_every {
        return value;
    }
    config.set_duration_seconds("pulse", "update every", host_update_every);
    host_update_every
}
