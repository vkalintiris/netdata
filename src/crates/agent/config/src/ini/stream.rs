// SPDX-License-Identifier: GPL-3.0-or-later
//! Questions about a loaded stream.conf that need the whole file.

use nd_text::uuid;

use super::{Config, Section};
use nd_text::option::boolean;

const STREAM: &str = "stream";

fn value<'a>(section: &'a Section, name: &str) -> Option<&'a str> {
    section.get(name).map(|e| e.value.as_str())
}

fn enabled(section: &Section) -> bool {
    value(section, "enabled").is_some_and(boolean)
}

/// An API key section that is switched on: a missing `type` means `api`.
fn enabled_api_key(section: &Section) -> bool {
    value(section, "type").is_none_or(|t| t == "api") && enabled(section)
}

impl Config {
    /// Whether an enabled section asks for `db = dbengine`.
    pub fn stream_needs_dbengine(&self) -> bool {
        self.lock().sections.iter().any(|(name, options)| {
            name != STREAM && enabled(options) && value(options, "db") == Some("dbengine")
        })
    }

    /// Whether a section named by a UUID accepts children, which makes this agent a parent.
    pub fn stream_has_api_enabled(&self) -> bool {
        self.lock()
            .sections
            .iter()
            .any(|(name, options)| uuid::parse(name).is_some() && enabled_api_key(options))
    }

    /// The count of enabled API keys that are not UUIDs, to warn about without naming them.
    pub fn stream_api_keys_not_uuid(&self) -> usize {
        self.lock()
            .sections
            .iter()
            .filter(|(name, options)| {
                name.as_str() != STREAM && uuid::parse(name).is_none() && enabled_api_key(options)
            })
            .count()
    }
}
