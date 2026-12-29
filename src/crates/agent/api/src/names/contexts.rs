// SPDX-License-Identifier: GPL-3.0-or-later
//! The `options` of the contexts, nodes and alerts endpoints, and the statuses of alerts.

use bitflags::bitflags;

use super::{bits, words};

bitflags! {
    /// The `options` of v2 and v3. C: `contexts_options.c`.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct ContextsOptions: u32 {
        const MINIFY = 1 << 0;
        const DEBUG = 1 << 1;
        const CONFIGURATIONS = 1 << 2;
        const INSTANCES = 1 << 3;
        const VALUES = 1 << 4;
        const SUMMARY = 1 << 5;
        const MCP = 1 << 6;
        const DIMENSIONS = 1 << 7;
        const LABELS = 1 << 8;
        const PRIORITIES = 1 << 9;
        const TITLES = 1 << 10;
        const RETENTION = 1 << 11;
        const LIVENESS = 1 << 12;
        const FAMILY = 1 << 13;
        const UNITS = 1 << 14;
        const RFC3339 = 1 << 15;
        const LONG_JSON_KEYS = 1 << 16;
    }
}

const CONTEXTS: [(&str, u8); 18] = [
    ("minify", 0),
    ("debug", 1),
    ("config", 2),
    ("instances", 3),
    ("values", 4),
    ("summary", 5),
    ("mcp", 6),
    ("dimensions", 7),
    ("labels", 8),
    ("priorities", 9),
    ("titles", 10),
    ("retention", 11),
    ("liveness", 12),
    ("family", 13),
    ("units", 14),
    ("rfc3339", 15),
    ("long-json-keys", 16),
    ("long-keys", 16),
];

pub fn contexts_options(list: &str) -> ContextsOptions {
    ContextsOptions::from_bits_truncate(bits(&CONTEXTS, list) as u32)
}

bitflags! {
    /// The `options` of v1 `context` and `contexts`.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct ContextOptions: u32 {
        const INSTANCES = 1 << 0;
        const DIMENSIONS = 1 << 1;
        const LABELS = 1 << 2;
        const QUEUED = 1 << 3;
        const FLAGS = 1 << 4;
        const DELETED = 1 << 5;
        const UUIDS = 1 << 6;
        const HIDDEN = 1 << 7;
        const RFC3339 = 1 << 8;
        const DEEPSCAN = 1 << 31;
    }
}

const CONTEXT: [(&str, u8); 12] = [
    ("charts", 0),
    ("instances", 0),
    ("dimensions", 1),
    ("metrics", 1),
    ("labels", 2),
    ("queue", 3),
    ("flags", 4),
    ("deleted", 5),
    ("uuids", 6),
    ("hidden", 7),
    ("rfc3339", 8),
    ("deepscan", 31),
];

pub fn context_options(list: &str) -> ContextOptions {
    let everything = words(list).any(|w| matches!(w, "full" | "all"));
    let named = ContextOptions::from_bits_truncate(bits(&CONTEXT, list) as u32);
    if everything {
        named | ALL_OF_CONTEXT
    } else {
        named
    }
}

/// What `full` means: what is seen, not how it is written or how deep the search goes.
const ALL_OF_CONTEXT: ContextOptions = ContextOptions::INSTANCES
    .union(ContextOptions::DIMENSIONS)
    .union(ContextOptions::LABELS)
    .union(ContextOptions::QUEUED)
    .union(ContextOptions::FLAGS)
    .union(ContextOptions::DELETED)
    .union(ContextOptions::UUIDS)
    .union(ContextOptions::HIDDEN);

bitflags! {
    /// The `status` parameter of the alerts endpoints.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct AlertStatuses: u8 {
        const UNINITIALIZED = 1 << 0;
        const UNDEFINED = 1 << 1;
        const CLEAR = 1 << 2;
        /// Warning or critical.
        const RAISED = 1 << 3;
        const WARNING = 1 << 4;
        const CRITICAL = 1 << 5;
    }
}

const STATUSES: [(&str, u8); 7] = [
    ("uninitialized", 0),
    ("undefined", 1),
    ("clear", 2),
    ("raised", 3),
    ("active", 3),
    ("warning", 4),
    ("critical", 5),
];

impl AlertStatuses {
    /// Names in any case.
    pub fn parse(list: &str) -> Self {
        Self::from_bits_truncate(bits(&STATUSES, &list.to_ascii_lowercase()) as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_is_everything_but_formats() {
        let o = context_options("full,rfc3339");
        assert!(o.contains(ContextOptions::HIDDEN | ContextOptions::RFC3339));
        assert!(!o.contains(ContextOptions::DEEPSCAN));
        assert_eq!(context_options("charts"), ContextOptions::INSTANCES);
    }

    #[test]
    fn names_have_their_bit() {
        assert_eq!(
            contexts_options("long-keys,units"),
            ContextsOptions::LONG_JSON_KEYS | ContextsOptions::UNITS
        );
        assert_eq!(
            AlertStatuses::parse("Active,CRITICAL"),
            AlertStatuses::RAISED | AlertStatuses::CRITICAL
        );
    }
}
