// SPDX-License-Identifier: GPL-3.0-or-later
//! The permission bits of a user (`HTTP_ACCESS`) and their names in files and answers.

pub const NONE: u32 = 0;
pub const SIGNED_ID: u32 = 1 << 0;
pub const SAME_SPACE: u32 = 1 << 1;
pub const COMMERCIAL_SPACE: u32 = 1 << 2;
pub const ANONYMOUS_DATA: u32 = 1 << 3;
pub const SENSITIVE_DATA: u32 = 1 << 4;
pub const VIEW_AGENT_CONFIG: u32 = 1 << 5;
pub const EDIT_AGENT_CONFIG: u32 = 1 << 6;
pub const VIEW_NOTIFICATIONS_CONFIG: u32 = 1 << 7;
pub const EDIT_NOTIFICATIONS_CONFIG: u32 = 1 << 8;
pub const VIEW_ALERTS_SILENCING: u32 = 1 << 9;
pub const EDIT_ALERTS_SILENCING: u32 = 1 << 10;

const NAMES: [(&str, u32); 11] = [
    ("signed-in", SIGNED_ID),
    ("same-space", SAME_SPACE),
    ("commercial", COMMERCIAL_SPACE),
    ("anonymous-data", ANONYMOUS_DATA),
    ("sensitive-data", SENSITIVE_DATA),
    ("view-config", VIEW_AGENT_CONFIG),
    ("edit-config", EDIT_AGENT_CONFIG),
    ("view-notifications-config", VIEW_NOTIFICATIONS_CONFIG),
    ("edit-notifications-config", EDIT_NOTIFICATIONS_CONFIG),
    ("view-alerts-silencing", VIEW_ALERTS_SILENCING),
    ("edit-alerts-silencing", EDIT_ALERTS_SILENCING),
];

pub fn names(access: u32) -> impl Iterator<Item = &'static str> {
    NAMES
        .iter()
        .filter(move |(_, bit)| access & bit != 0)
        .map(|(name, _)| *name)
}

/// The bit of one name; an unknown name gives nothing.
pub fn from_name(name: &str) -> u32 {
    NAMES
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(NONE, |(_, bit)| *bit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_bits_agree() {
        let all: u32 = NAMES.iter().map(|(_, bit)| bit).sum();
        assert_eq!(all, nd_http::access::ALL);
        assert_eq!(names(all).map(from_name).sum::<u32>(), all);
        assert_eq!(from_name("none"), NONE);
    }
}
