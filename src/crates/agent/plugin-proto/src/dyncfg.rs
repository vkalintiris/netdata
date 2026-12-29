// SPDX-License-Identifier: GPL-3.0-or-later
//! The vocabulary of the `CONFIG` keyword. Unknown names fall back to a default, as in `inicfg/dyncfg.c`.

/// The protocol name that marks the restore generation fields of a `CONFIG` line.
pub const RESTORE_VERSION: &[u8] = b"restore-v1";
/// A restore generation must be shorter than this.
pub const GENERATION_SIZE: usize = 64;

macro_rules! names {
    ($(#[$doc:meta])* $type:ident { $($variant:ident = $name:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
        pub enum $type {
            #[default]
            $($variant),+
        }

        impl $type {
            /// Unknown names give the default.
            pub fn from_name(name: &[u8]) -> Self {
                [$(Self::$variant),+].into_iter().find(|v| v.name().as_bytes() == name).unwrap_or_default()
            }
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name),+
                }
            }
        }
    };
}

names!(
    /// What kind of item a configuration is.
    ConfigType { Single = "single", Template = "template", Job = "job" }
);
names!(
    /// Where a configuration comes from.
    SourceType {
        Internal = "internal",
        Stock = "stock",
        User = "user",
        Dyncfg = "dyncfg",
        Discovered = "discovered",
    }
);
names!(
    /// The state its owner reports.
    Status {
        None = "none",
        Accepted = "accepted",
        Running = "running",
        Failed = "failed",
        Disabled = "disabled",
        Orphan = "orphan",
        Incomplete = "incomplete",
        Standby = "standby",
    }
);

/// The commands a configuration supports, as a bit set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Cmds(pub u32);

impl Cmds {
    pub const NONE: Self = Self(0);
    pub const GET: Self = Self(1 << 0);
    pub const SCHEMA: Self = Self(1 << 1);
    pub const UPDATE: Self = Self(1 << 2);
    pub const ADD: Self = Self(1 << 3);
    pub const TEST: Self = Self(1 << 4);
    pub const REMOVE: Self = Self(1 << 5);
    pub const ENABLE: Self = Self(1 << 6);
    pub const DISABLE: Self = Self(1 << 7);
    pub const RESTART: Self = Self(1 << 8);
    pub const USERCONFIG: Self = Self(1 << 9);

    /// The name of each bit, from the lowest.
    pub const NAMES: [&'static str; 10] = [
        "get",
        "schema",
        "update",
        "add",
        "test",
        "remove",
        "enable",
        "disable",
        "restart",
        "userconfig",
    ];

    /// A list separated by spaces; other words are ignored.
    pub fn from_list(list: &[u8]) -> Self {
        let bits = list
            .split(|&c| c == b' ')
            .filter_map(|word| Self::NAMES.iter().position(|name| name.as_bytes() == word));
        Self(bits.fold(0, |all, bit| all | 1 << bit))
    }

    /// The names of the set bits, lowest first.
    pub fn names(self) -> impl Iterator<Item = &'static str> {
        Self::NAMES
            .into_iter()
            .enumerate()
            .filter(move |(bit, _)| self.0 & (1 << bit) != 0)
            .map(|(_, name)| name)
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}
