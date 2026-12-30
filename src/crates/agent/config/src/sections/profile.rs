// SPDX-License-Identifier: GPL-3.0-or-later
//! `[global] profile`: what kind of node this is, and the defaults that follow.

use crate::{Config, Facts, OnDemand};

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
            malloc_trim: 64 * 1024,
            journal_v2_unmount_seconds: 120,
            fast_compression: false,
            ml: OnDemand::Auto,
        };
        match self {
            Self::Standalone => base,
            Self::Parent => ProfileDefaults {
                malloc_arenas: 4,
                malloc_trim: 128 * 1024,
                journal_v2_unmount_seconds: 600,
                fast_compression: true,
                ..base
            },
            Self::Child => ProfileDefaults {
                malloc_trim: 32 * 1024,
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

    let value = config.get("global", "profile", detected.name());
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
        config.set("global", "profile", chosen.name());
        tracing::warn!(
            "The netdata.conf setting [global].profile has been overwritten to '{}'",
            chosen.name()
        );
    }
    chosen
}
