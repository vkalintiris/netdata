// SPDX-License-Identifier: GPL-3.0-or-later
//! `[pulse]`: the charts of the daemon about itself.

use nd_config::Config;

/// `extended`.
pub fn extended(config: &Config) -> bool {
    config.get_bool("pulse", "extended", false)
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

/// `glibc mallinfo update every`, in seconds: a multiple of `of_pulse`, the interval of the other charts.
pub fn glibc_every(config: &Config, of_pulse: u32) -> u32 {
    const SECTION: &str = "pulse";
    const NAME: &str = "glibc mallinfo update every";
    let every = config.get_duration_seconds(SECTION, NAME, 30);
    let every = u32::try_from(every.max(1)).unwrap_or(of_pulse);
    let every = every
        .checked_next_multiple_of(of_pulse.max(1))
        .unwrap_or(of_pulse);
    config.set_duration_seconds(SECTION, NAME, every.into());
    every
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interval_is_a_multiple_of_that_of_the_charts() {
        for (setting, of_pulse, every, shown) in [
            (None, 1, 30, "30s"),
            (Some("5s"), 2, 6, "6s"),
            (Some("1s"), 10, 10, "10s"),
            (Some("off"), 1, 1, "1s"),
        ] {
            let config = Config::new();
            if let Some(setting) = setting {
                config.set("pulse", "glibc mallinfo update every", setting);
            }
            assert_eq!(glibc_every(&config, of_pulse), every, "{setting:?}");
            let now = config.get("pulse", "glibc mallinfo update every", "");
            assert_eq!(now, shown, "{setting:?}");
        }
    }
}
