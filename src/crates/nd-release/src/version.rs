// SPDX-License-Identifier: GPL-3.0-or-later

//! Versions and channels, and which release may replace which.

use crate::document::Document;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// `v2.13.1` or `v2.13.0-724-nightly`, the forms of `packaging/version`.
///
/// The number of a nightly counts the commits on master since the tag, so it comes after that release. It also comes
/// after every patch release of the same series, although their numbers are higher: patch releases hold only fixes
/// taken from master, so a nightly may already have changed the databases in ways they cannot read. Moving from such a
/// nightly to a patch release is therefore a rollback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Version {
    // The derived order compares the fields from top to bottom.
    major: u32,
    minor: u32,
    nightly: bool,
    patch: u32,
    commits: u32,
}

#[derive(Debug, thiserror::Error)]
#[error("'{0}' is not a version like v2.13.1 or v2.13.0-724-nightly")]
pub struct BadVersion(String);

impl Version {
    pub fn channel(&self) -> Channel {
        if self.nightly {
            Channel::Nightly
        } else {
            Channel::Stable
        }
    }
}

impl FromStr for Version {
    type Err = BadVersion;

    fn from_str(text: &str) -> Result<Self, BadVersion> {
        parse(text).ok_or_else(|| BadVersion(text.escape_debug().take(100).collect()))
    }
}

fn parse(text: &str) -> Option<Version> {
    let text = text.strip_prefix('v')?;
    let (release, commits) = match text.strip_suffix("-nightly") {
        Some(rest) => {
            let (release, commits) = rest.split_once('-')?;
            (release, Some(number(commits)?))
        }
        None => (text, None),
    };
    let mut parts = release.split('.').map(number);
    let version = Version {
        major: parts.next()??,
        minor: parts.next()??,
        nightly: commits.is_some(),
        patch: parts.next()??,
        commits: commits.unwrap_or(0),
    };
    parts.next().is_none().then_some(version)
}

/// Refuses signs and leading zeros, so that a version has one spelling.
fn number(text: &str) -> Option<u32> {
    let plain = text.bytes().all(|b| b.is_ascii_digit()) && (text == "0" || !text.starts_with('0'));
    text.parse().ok().filter(|_| plain)
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "v{}.{}.{}", self.major, self.minor, self.patch)?;
        if self.nightly {
            write!(f, "-{}-nightly", self.commits)?;
        }
        Ok(())
    }
}

impl TryFrom<String> for Version {
    type Error = BadVersion;

    fn try_from(text: String) -> Result<Self, BadVersion> {
        text.parse()
    }
}

impl From<Version> for String {
    fn from(version: Version) -> String {
        version.to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Stable,
    Nightly,
}

impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Channel::Stable => "stable",
            Channel::Nightly => "nightly",
        })
    }
}

/// What the administrator asked for.
#[derive(Clone, Copy, Debug)]
pub struct Wanted {
    pub channel: Channel,
    /// Accept a release older than the active one. Only on an administrator's explicit request.
    pub rollback: bool,
}

/// Why a valid release may not become the active one.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error(
        "release {version} belongs to the {found} channel, but this system follows {wanted}: change the channel first"
    )]
    OtherChannel {
        version: Version,
        found: Channel,
        wanted: Channel,
    },
    #[error(
        "release {version} is older than the active {active}: ask for a rollback to install it"
    )]
    Older { version: Version, active: Version },
    #[error(
        "release {version} cannot read the data that newer releases left on this system: the oldest it can return to is {floor}"
    )]
    BelowFloor { version: Version, floor: Version },
}

/// Whether a release may replace the active one. The floor is the highest one of all releases that were ever active,
/// because each may have changed the data on disk; so it holds without an active release too.
pub fn admit(
    candidate: &Document,
    wanted: Wanted,
    active: Option<&Document>,
    floor: Option<Version>,
) -> Result<(), Refused> {
    let version = candidate.version;
    if candidate.channel != wanted.channel {
        return Err(Refused::OtherChannel {
            version,
            found: candidate.channel,
            wanted: wanted.channel,
        });
    }
    if let Some(floor) = floor.filter(|floor| version < *floor) {
        return Err(Refused::BelowFloor { version, floor });
    }
    if let Some(active) = active {
        // A version built twice is ordered by date.
        let older = (version, candidate.created) < (active.version, active.created);
        if older && !wanted.rollback {
            return Err(Refused::Older {
                version,
                active: active.version,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::tests::document;
    use proptest::prelude::*;

    fn v(text: &str) -> Version {
        text.parse().unwrap()
    }

    #[test]
    fn versions_are_ordered() {
        let sorted = [
            "v1.99.99",
            "v2.9.0",
            "v2.13.0",
            "v2.13.1",
            "v2.13.10",
            "v2.13.0-1-nightly",
            "v2.13.0-99-nightly",
            "v2.13.0-724-nightly",
            "v2.13.1-3-nightly",
            "v2.14.0",
            "v2.14.0-1-nightly",
            "v10.0.0",
        ]
        .map(v);
        assert!(sorted.is_sorted_by(|a, b| a < b), "{sorted:?}");
    }

    #[test]
    fn other_spellings_are_refused() {
        for bad in [
            "",
            "v",
            "2.13.0",
            "v2.13",
            "v2.13.0.1",
            "v2.13.0-rc1",
            "v2.13.0-nightly",
            "v2.13.0--1-nightly",
            "v2.13.0-1-nightly-2",
            "v2.13.0-1-2-nightly",
            "v2.13.0-0724-nightly",
            "v02.13.0",
            "v+2.13.0",
            "v2.13.0 ",
            "v2.13.4294967296",
            "v2.13.0-734-g4bca4ae566",
            "0.4bca4ae566b0d8b6c3f7f0a2a7e1a5f7a9c1d2e3",
        ] {
            assert!(bad.parse::<Version>().is_err(), "{bad}");
        }
    }

    proptest! {
        #[test]
        fn text_and_version_agree(major: u32, minor: u32, patch: u32, commits: Option<u32>) {
            let mut text = format!("v{major}.{minor}.{patch}");
            if let Some(commits) = commits {
                text += &format!("-{commits}-nightly");
            }
            prop_assert_eq!(v(&text).to_string(), text);
        }

        #[test]
        fn any_text_is_refused_or_canonical(text in "v?[0-9.+-]{0,12}(-nightly)?") {
            if let Ok(version) = text.parse::<Version>() {
                prop_assert_eq!(version.to_string(), text);
            }
        }
    }

    const STABLE: Wanted = Wanted {
        channel: Channel::Stable,
        rollback: false,
    };
    const ROLLBACK: Wanted = Wanted {
        rollback: true,
        ..STABLE
    };

    #[test]
    fn older_releases_need_a_request() {
        let (old, new) = (document("v2.13.0"), document("v2.14.0"));
        assert_eq!(admit(&old, STABLE, None, None), Ok(()));
        assert_eq!(admit(&new, STABLE, Some(&old), None), Ok(()));
        assert_eq!(
            admit(&old, STABLE, Some(&new), None),
            Err(Refused::Older {
                version: old.version,
                active: new.version
            })
        );
        assert_eq!(admit(&old, ROLLBACK, Some(&new), None), Ok(()));
    }

    #[test]
    fn an_older_build_of_the_same_version_is_older() {
        let new = document("v2.14.0");
        let mut old = new.clone();
        old.created -= 1;
        assert_eq!(admit(&new, STABLE, Some(&old), None), Ok(()));
        assert!(matches!(
            admit(&old, STABLE, Some(&new), None),
            Err(Refused::Older { .. })
        ));
    }

    #[test]
    fn nothing_goes_below_the_floor() {
        let (old, new) = (document("v2.13.0"), document("v2.14.0"));
        let floor = v("v2.13.1");
        let refused = Err(Refused::BelowFloor {
            version: old.version,
            floor,
        });
        for wanted in [STABLE, ROLLBACK] {
            assert_eq!(admit(&old, wanted, Some(&new), Some(floor)), refused);
            assert_eq!(admit(&old, wanted, None, Some(floor)), refused);
        }
        assert_eq!(
            admit(&document("v2.13.1"), ROLLBACK, Some(&new), Some(floor)),
            Ok(())
        );
    }

    #[test]
    fn channels_do_not_mix() {
        let nightly = document("v2.14.0-5-nightly");
        assert_eq!(
            admit(&nightly, STABLE, Some(&document("v2.14.0")), None),
            Err(Refused::OtherChannel {
                version: nightly.version,
                found: Channel::Nightly,
                wanted: Channel::Stable,
            })
        );
        // After a change of channel, the last stable release still counts as older than the nightly.
        assert!(matches!(
            admit(&document("v2.14.1"), STABLE, Some(&nightly), None),
            Err(Refused::Older { .. })
        ));
        assert_eq!(
            admit(&document("v2.15.0"), STABLE, Some(&nightly), None),
            Ok(())
        );
    }
}
