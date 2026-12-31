// SPDX-License-Identifier: GPL-3.0-or-later
//! The options of the module, and what they say for one disk.

use nd_text::{PrefixMode, SimplePattern, pattern::Separators as PatternSeparators};

use crate::{Env, Section, Toggle};

use super::discover::Kind;

/// The charts that one disk has. `auto` is `yes` here: a disk is charted from its first sample.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Wants {
    pub io: bool,
    pub operations: bool,
    pub merged: bool,
    pub io_time: bool,
    pub queued: bool,
    pub utilization: bool,
    pub extended: bool,
    pub backlog: bool,
    pub bcache: bool,
}

/// The names of the options, in the order of [`Wants`].
const NAMES: [&str; 9] = [
    "bandwidth",
    "operations",
    "merged operations",
    "i/o time",
    "queued operations",
    "utilization percentage",
    "extended operations",
    "backlog",
    "bcache",
];

/// What the options say about one disk.
pub(super) struct Decision {
    /// Its section, to read what the user set for it.
    pub section: Section,
    /// The user wants nothing of it.
    pub enabled: bool,
    /// Without it only the charts that are asked for one by one.
    pub performance: bool,
    /// Not in the Function.
    pub excluded: bool,
    pub wants: Wants,
}

pub(super) struct Config {
    options: Section,
    new_disks: bool,
    physical: Toggle,
    virtual_disks: Toggle,
    partitions: Toggle,
    for_all: [Toggle; 9],
    excluded: SimplePattern,
    pub bcache_priority_every: u32,
    pub remove_charts: bool,
}

pub(super) fn pattern(list: &str) -> SimplePattern {
    SimplePattern::new(list, PatternSeparators::Whitespace, PrefixMode::Exact, true)
}

impl Config {
    pub fn read(env: &Env) -> Self {
        let options = env.options();
        let new_disks = options.boolean("enable new disks detected at runtime", true);
        let kind =
            |of: &str, default| options.toggle(&format!("performance metrics for {of}"), default);
        let physical = kind("physical disks", Toggle::Auto);
        let virtual_disks = kind("virtual disks", Toggle::Auto);
        let partitions = kind("partitions", Toggle::No);
        let for_all =
            NAMES.map(|name| options.toggle(&format!("{name} for all disks"), Toggle::Auto));
        let every = options.seconds("bcache priority stats update every", 0);
        Self {
            new_disks,
            physical,
            virtual_disks,
            partitions,
            for_all,
            bcache_priority_every: u32::try_from(every).unwrap_or(0),
            remove_charts: options.boolean("remove charts of removed disks", true),
            excluded: pattern(&options.text("exclude disks", "loop* ram*")),
            options,
        }
    }

    /// Whether `system.io` is charted.
    pub fn system_io(&self) -> bool {
        self.for_all[0] != Toggle::No
    }

    pub fn decide(
        &self,
        name: &str,
        device: &str,
        major: u64,
        kind: Kind,
        is_bcache: bool,
    ) -> Decision {
        let section = self.options.device(name).only_if_set();
        let excluded =
            self.new_disks && (self.excluded.matches(device) || self.excluded.matches(name));
        let default = Toggle::from(self.new_disks && !excluded);
        let enabled = section.toggle("enable", default) != Toggle::No;

        let mut performance = false;
        if enabled {
            let mut toggle = match kind {
                _ if is_bcache => Toggle::Auto,
                Kind::Unknown => Toggle::Auto,
                Kind::Physical => self.physical,
                Kind::Partition => self.partitions,
                Kind::Virtual => self.virtual_disks,
            };
            if toggle != Toggle::No {
                let option = format!("performance metrics for disks with major {major}");
                toggle = self.options.boolean(&option, true).into();
            }
            performance = section.toggle("enable performance metrics", toggle) != Toggle::No;
        }

        let mut wants = [false; 9];
        if enabled {
            for (at, (want, (name, all))) in wants
                .iter_mut()
                .zip(NAMES.iter().zip(self.for_all))
                .enumerate()
            {
                let default = if performance { all } else { Toggle::No };
                // the last one is the option of bcache disks only
                let toggle = if at == 8 && !is_bcache {
                    Toggle::No
                } else {
                    section.toggle(name, default)
                };
                *want = toggle != Toggle::No;
            }
        }
        let [
            io,
            operations,
            merged,
            io_time,
            queued,
            utilization,
            extended,
            backlog,
            bcache,
        ] = wants;
        Decision {
            excluded: excluded || (enabled && !performance),
            section,
            enabled,
            performance,
            wants: Wants {
                io,
                operations,
                merged,
                io_time,
                queued,
                utilization,
                extended,
                backlog,
                bcache,
            },
        }
    }
}
