// SPDX-License-Identifier: GPL-3.0-or-later

//! What the last looks for a new release found, in `/var/lib/netdata-manager/checks.json`.
//!
//! Whoever uses the downloader writes it at the end, so a record that did not change means that this process died.

use nd_release::{Build, Channel, Version};
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checks {
    /// Counts up.
    pub number: u64,
    pub last: Option<Check>,
    /// When the last one without an error was. All times are seconds since 1970.
    pub success: Option<u64>,
    /// How many have failed since.
    pub failures: u32,
    /// The newest release that a source has ever delivered.
    pub newest: Option<Newest>,
    /// Why the release that the last look found was not installed.
    pub waits: Option<Waits>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub at: u64,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Newest {
    pub version: Version,
    /// From the release.
    pub created: u64,
    pub seen: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Waits {
    /// None if this package is too old to tell.
    pub release: Option<(Version, u64)>,
    /// That of the package that decided.
    pub package: Version,
    pub reason: Reason,
    pub text: String,
}

/// What a release waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    /// For a newer one, because this system left it.
    Held,
    /// For a word of the administrator.
    Major,
    /// For a newer package.
    Package,
    /// There is no build of it for this system, or the choice of components does not fit.
    Components,
    /// For its time.
    Window,
    /// For somebody who installs it, because only a look was asked for.
    Command,
}

/// After so many days without a new release, something may keep them from this system.
pub fn most_days(channel: Channel) -> u64 {
    match channel {
        Channel::Stable => 90,
        Channel::Nightly => 7,
    }
}

impl Newest {
    pub fn build(&self) -> Build {
        Build {
            version: self.version,
            created: self.created,
        }
    }
}

pub fn now() -> u64 {
    let since = SystemTime::UNIX_EPOCH.elapsed();
    since.as_ref().map_or(0, Duration::as_secs)
}

impl Checks {
    pub fn see(&mut self, build: Build) {
        let newest = self.newest.as_ref().map(Newest::build);
        // Of another channel, the order says nothing.
        if newest.is_none_or(|n| n < build || n.version.channel() != build.version.channel()) {
            self.newest = Some(Newest {
                version: build.version,
                created: build.created,
                seen: now(),
            });
        }
    }

    pub fn ended(&mut self, result: Result<Option<Waits>, String>) {
        self.number += 1;
        let at = now();
        let error = match result {
            Ok(waits) => {
                self.success = Some(at);
                self.failures = 0;
                self.waits = waits;
                None
            }
            Err(error) => {
                self.failures = self.failures.saturating_add(1);
                Some(error)
            }
        };
        self.last = Some(Check { at, error });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_release_is_remembered() {
        let build = |version: &str, created| Build {
            version: version.parse().unwrap(),
            created,
        };
        let mut checks = Checks::default();
        for (offered, created, expected) in [
            ("v2.14.1", 5, "v2.14.1"),
            // A mirror that went back.
            ("v2.14.0", 9, "v2.14.1"),
            ("v2.14.1", 6, "v2.14.1"),
            // The administrator chose another channel.
            ("v2.14.0-5-nightly", 7, "v2.14.0-5-nightly"),
            ("v2.14.0-6-nightly", 8, "v2.14.0-6-nightly"),
            ("v2.14.0", 5, "v2.14.0"),
        ] {
            checks.see(build(offered, created));
            let newest = checks.newest.as_ref().unwrap();
            assert_eq!(newest.version.to_string(), expected);
        }
        assert_eq!(checks.newest.unwrap().created, 5);
    }

    #[test]
    fn errors_are_counted_until_a_success() {
        let mut checks = Checks::default();
        let waits = Waits {
            release: None,
            package: "v2.14.0".parse().unwrap(),
            reason: Reason::Package,
            text: "x".into(),
        };
        checks.ended(Ok(Some(waits.clone())));
        checks.ended(Err("a".into()));
        checks.ended(Err("b".into()));
        assert_eq!((checks.number, checks.failures), (3, 2));
        assert_eq!(checks.last.as_ref().unwrap().error.as_deref(), Some("b"));
        // It still waits.
        assert_eq!(checks.waits, Some(waits));
        checks.ended(Ok(None));
        assert_eq!((checks.failures, checks.waits), (0, None));
        assert_eq!(checks.last.unwrap().error, None);
    }
}
