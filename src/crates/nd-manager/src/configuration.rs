// SPDX-License-Identifier: GPL-3.0-or-later

//! What the administrator decides, in `/etc/netdata-manager/config.yaml`.
//!
//! ```yaml
//! # stable or nightly. Without it, the channel that the 'netdata' package came from.
//! channel: stable
//! # Exactly these components, and those they need. Without it, nd-manager detects them once and keeps the choice.
//! components: [apps, go]
//! ```

use crate::files::{read, trusted};
use nd_release::Channel;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Configuration {
    pub channel: Option<Channel>,
    /// Then no command changes the choice, and updates apply it.
    pub components: Option<BTreeSet<String>>,
}

impl Configuration {
    /// A missing file is an empty one. One that others than root can change is refused, because it decides what root
    /// installs.
    pub fn load(path: &Path) -> Result<Self, String> {
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            _ => {}
        }
        let real = trusted(path)?;
        let data = read(&real)?.unwrap_or_default();
        let text = str::from_utf8(&data).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn parse(text: &str) -> Result<Self, String> {
        // A file with nothing but comments is null.
        let parsed: Option<Self> = serde_yaml::from_str(text).map_err(|e| e.to_string())?;
        Ok(parsed.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_missing_is_not_decided() {
        for text in ["", "# channel: stable\n", "---\n", "{}"] {
            assert_eq!(Configuration::parse(text), Ok(Configuration::default()));
        }
        let full = Configuration::parse("channel: nightly\ncomponents:\n  - go\n  - apps\n");
        let components = ["apps", "go"].map(String::from).into();
        assert_eq!(
            full,
            Ok(Configuration {
                channel: Some(Channel::Nightly),
                components: Some(components),
            })
        );
        // Only what every system has.
        let none = Configuration::parse("components: []").unwrap();
        assert_eq!(none.components, Some(BTreeSet::new()));
        let missing = Path::new("/nonexistent/config.yaml");
        assert_eq!(Configuration::load(missing), Ok(Configuration::default()));
    }

    #[test]
    fn mistakes_are_explained() {
        for (text, expected) in [
            ("chanel: stable", "unknown field `chanel`"),
            ("channel: stabel", "unknown variant `stabel`"),
            ("channel: stable\nchannel: nightly", "duplicate"),
            ("components: go", "expected a sequence"),
            ("components: [[go]]", "expected a string"),
            ("channel: stable\ncomponents: [go", "line 2"),
            ("stable", "invalid type"),
        ] {
            let error = Configuration::parse(text).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
    }
}
