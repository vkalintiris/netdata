// SPDX-License-Identifier: GPL-3.0-or-later
//! `[global]`: what `nd_config::sections::global` does not read before the logger runs.

use nd_config::sections::profile::Profile;
use nd_config::{Config, Facts};

const SECTION: &str = "global";

/// C has as few arenas for the daemon as for the plugins, one or four: its queries take their memory in large pieces. Ours take
/// it from the allocator, and with one arena the threads of the web server mostly wait for each other. Unused memory goes
/// back in any case, see [`memory`](crate::memory). Small devices keep what C has.
pub(super) fn default_arenas(config: &Config, facts: &Facts, profile: Profile) {
    const MOST: usize = 16;
    if matches!(profile, Profile::Standalone | Profile::Parent) {
        let arenas = i64::try_from(facts.system_cpus.min(MOST)).unwrap_or(1);
        // the first who asks gives the default
        config.get_number(SECTION, "glibc malloc arena max for netdata", arenas.max(1));
    }
}

/// `timezone`, when the file has one: it overrides what is found.
pub fn timezone(config: &Config, found: &str) -> Option<String> {
    let configured = config.exists(SECTION, "timezone");
    let name = config.get(SECTION, "timezone", found);
    configured.then_some(name)
}

/// Whether the file says that this is the host's own filesystem. The prefix in [`super::Settings::host`] is also empty
/// when the configured one was wrong.
pub fn is_on_the_host(config: &Config) -> bool {
    config.get(SECTION, "host access prefix", "").is_empty()
}

pub fn is_ephemeral(config: &Config) -> bool {
    config.get_bool(SECTION, "is ephemeral node", false)
}

pub fn has_unstable_connection(config: &Config) -> bool {
    config.get_bool(SECTION, "has unstable connection", false)
}

/// `OOM score`: a number, or `keep`.
pub fn oom_score(config: &Config, usual: &str) -> String {
    config.get(SECTION, "OOM score", usual)
}

pub fn scheduling_policy(config: &Config) -> String {
    config.get(SECTION, "process scheduling policy", "keep")
}

/// Read only for a policy that has priorities.
pub fn scheduling_priority(config: &Config) -> i64 {
    config.get_number(SECTION, "process scheduling priority", 0)
}

/// Read only when the nice level has to do.
pub fn nice_level(config: &Config) -> i64 {
    config.get_number(SECTION, "process nice level", 0)
}

pub fn crash_reports(config: &Config, on_by_default: bool) -> String {
    let usual = if on_by_default { "all" } else { "off" };
    config.get(SECTION, "crash reports", usual)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::built;
    use nd_config::sections::global;

    #[test]
    fn the_daemon_has_an_arena_for_each_thread_that_works() {
        let arenas = |setting: Option<&str>, profile: Profile| {
            let config = Config::new();
            if let Some(setting) = setting {
                config.set("global", "glibc malloc arena max for netdata", setting);
            }
            let facts = Facts {
                system_cpus: 8,
                ..nd_config::linux::gather(built::paths())
            };
            default_arenas(&config, &facts, profile);
            let malloc = global::malloc(&config, &facts, &profile.defaults());
            (malloc.arena_max, malloc.arena_max_for_plugins)
        };
        assert_eq!(arenas(None, Profile::Standalone), (8, 1));
        assert_eq!(arenas(None, Profile::Parent), (8, 4));
        assert_eq!(arenas(None, Profile::Iot), (1, 1));
        assert_eq!(arenas(Some("2"), Profile::Parent), (2, 4));
    }
}
