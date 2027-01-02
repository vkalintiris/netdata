// SPDX-License-Identifier: GPL-3.0-or-later
//! `[global]`: what `nd_config::sections::global` does not read before the logger runs. `profile` says what kind of node
//! this is, and many defaults follow from it.

use nd_config::{Config, Facts, OnDemand};

use crate::system;

const SECTION: &str = "global";

/// Free memory at the end of an arena goes back from this size on. With the values of C, 32 to 128 KiB, each answer of
/// some 100 KB went back and was asked for again, page by page, with the next request. More than this saves little more.
const TRIM_THRESHOLD: usize = 1 << 20;

/// Listed in the order of precedence when the file names several.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Profile {
    Parent,
    Standalone,
    Child,
    /// A small machine.
    Iot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileDefaults {
    pub storage_tiers: usize,
    pub(crate) update_every: i64,
    pub(crate) malloc_arenas: usize,
    pub(crate) malloc_trim: usize,
    pub(crate) journal_v2_unmount_seconds: i64,
    /// Stream senders compress for speed rather than size.
    pub fast_compression: bool,
    pub ml: OnDemand,
}

impl Profile {
    const ALL: [Self; 4] = [Self::Parent, Self::Standalone, Self::Child, Self::Iot];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Parent => "parent",
            Self::Standalone => "standalone",
            Self::Child => "child",
            Self::Iot => "iot",
        }
    }

    pub const fn defaults(self) -> ProfileDefaults {
        let base = ProfileDefaults {
            storage_tiers: 3,
            update_every: 1,
            malloc_arenas: 1,
            malloc_trim: TRIM_THRESHOLD,
            journal_v2_unmount_seconds: 120,
            fast_compression: false,
            ml: OnDemand::Auto,
        };
        match self {
            Self::Standalone | Self::Child => base,
            Self::Parent => ProfileDefaults {
                malloc_arenas: 4,
                journal_v2_unmount_seconds: 600,
                fast_compression: true,
                ..base
            },
            Self::Iot => ProfileDefaults {
                malloc_trim: 16 * 1024,
                fast_compression: true,
                ml: OnDemand::No,
                ..base
            },
        }
    }
}

/// The profile of the file, or of the machine when the file names none. A value that names several profiles, or
/// none, is written back as the one chosen.
pub fn detect(config: &Config, facts: &Facts) -> Profile {
    let small =
        facts.system_cpus <= 1 || facts.memory.is_some_and(|m| m.total < 1024 * 1024 * 1024);
    let detected = if small {
        Profile::Iot
    } else if facts.stream_parent {
        Profile::Parent
    } else if facts.stream_child {
        Profile::Child
    } else {
        Profile::Standalone
    };

    let value = config.get(SECTION, "profile", detected.name());
    // the names may be quoted, together or one by one
    let mut listed: Vec<Profile> = value
        .split(|c: char| c.is_whitespace() || c == '\'' || c == '"')
        .filter(|word| !word.is_empty())
        .filter_map(|word| {
            let profile = Profile::ALL.into_iter().find(|p| p.name() == word);
            if profile.is_none() {
                tracing::error!("Cannot understand netdata.conf [global].profile = {word}");
            }
            profile
        })
        .collect();
    listed.sort();
    listed.dedup();

    let chosen = listed.first().copied().unwrap_or(detected);
    if listed.len() != 1 {
        config.set(SECTION, "profile", chosen.name());
        tracing::warn!(
            "The netdata.conf setting [global].profile has been overwritten to '{}'",
            chosen.name()
        );
    }
    chosen
}

/// The allocator settings of the profile. C sets `MALLOC_ARENA_MAX` for the plugins and calls `mallopt()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malloc {
    pub arena_max_for_plugins: usize,
    pub arena_max: usize,
    pub trim_threshold: usize,
}

/// The glibc arena options.
///
/// C has as few arenas for the daemon as for the plugins, one or four: its queries take their memory in large pieces.
/// Ours take it from the allocator, and with one arena the threads of the web server mostly wait for each other. Unused
/// memory goes back in any case, see [`memory`](crate::memory). Small devices keep what C has.
pub fn malloc(config: &Config, facts: &Facts, profile: Profile) -> Malloc {
    const OF_THE_DAEMON: &str = "glibc malloc arena max for netdata";
    const MOST: i64 = 16;
    let defaults = profile.defaults();
    let cpus = facts.system_cpus.max(1) as i64;
    // the first who asks gives the default, and the place in /netdata.conf
    if system::HAS_MALLOPT && matches!(profile, Profile::Standalone | Profile::Parent) {
        config.get_number(SECTION, OF_THE_DAEMON, cpus.min(MOST));
    }
    let arenas = |name: &str, wanted: i64| {
        let value = config.get_number(SECTION, name, wanted);
        let fitted = value.clamp(1, cpus);
        if fitted != value {
            config.set_number(SECTION, name, fitted);
            tracing::info!("malloc arenas can be from 1 to {cpus}. Setting it to {fitted}");
        }
        fitted
    };
    let for_plugins = arenas(
        "glibc malloc arena max for plugins",
        defaults.malloc_arenas as i64,
    );
    let of_the_daemon = match system::HAS_MALLOPT {
        true => arenas(OF_THE_DAEMON, for_plugins),
        false => for_plugins,
    };
    Malloc {
        arena_max_for_plugins: for_plugins as usize,
        arena_max: of_the_daemon as usize,
        trim_threshold: defaults.malloc_trim,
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

    // only where the daemon has arenas of its own
    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn the_daemon_has_an_arena_for_each_thread_that_works() {
        let arenas = |setting: Option<&str>, profile: Profile| {
            let config = Config::new();
            if let Some(setting) = setting {
                config.set("global", "glibc malloc arena max for netdata", setting);
            }
            let facts = Facts {
                system_cpus: 8,
                ..nd_config::host::gather(built::paths())
            };
            let malloc = malloc(&config, &facts, profile);
            (malloc.arena_max, malloc.arena_max_for_plugins)
        };
        assert_eq!(arenas(None, Profile::Standalone), (8, 1));
        assert_eq!(arenas(None, Profile::Parent), (8, 4));
        assert_eq!(arenas(None, Profile::Iot), (1, 1));
        assert_eq!(arenas(Some("2"), Profile::Parent), (2, 4));
    }

    #[test]
    fn a_profile_may_be_quoted() {
        let facts = nd_config::host::gather(built::paths());
        for (text, expected) in [
            ("\"parent\"", Profile::Parent),
            ("'child' 'child'", Profile::Child),
            ("iot", Profile::Iot),
        ] {
            let config = Config::new();
            config.set("global", "profile", text);
            assert_eq!(detect(&config, &facts), expected, "{text}");
        }
    }
}
