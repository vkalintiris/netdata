// SPDX-License-Identifier: GPL-3.0-or-later

//! A release whose signature was verified, and the components chosen from it.

use crate::digest::Digest;
use crate::document::{Artifact, Component, Document, DocumentError, Install, Origin, Platform};
use crate::layout::SignedDocument;
use crate::signature::{KeyRing, SignatureError};
use crate::store::Installed;
use crate::version::{Build, Version};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::time::SystemTime;

/// The components of a release, and what each replaces.
type Names<'a> = BTreeMap<&'a String, &'a BTreeSet<String>>;

/// Only [`Release::verify`] makes one, and [`Store::release`](crate::Store::release) from what was verified when it was
/// installed, so whoever has one need not ask again.
#[derive(Clone, Debug)]
pub struct Release {
    pub(crate) signed: SignedDocument,
    document: Document,
}

#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    #[error(transparent)]
    Signature(#[from] SignatureError),
    #[error(transparent)]
    Document(#[from] DocumentError),
}

impl Release {
    /// The signature comes first: nothing looks at a document that nobody vouches for.
    pub fn verify(
        signed: SignedDocument,
        keys: &KeyRing,
        manager: Version,
        now: SystemTime,
    ) -> Result<Self, ReleaseError> {
        keys.verify(&signed.document, &signed.signature, now)?;
        let document = Document::parse(&signed.document, manager)?;
        Ok(Release { signed, document })
    }

    /// For the store, which only holds what was verified.
    pub(crate) fn installed(
        signed: SignedDocument,
        manager: Version,
    ) -> Result<Self, DocumentError> {
        let document = Document::parse(&signed.document, manager)?;
        Ok(Release { signed, document })
    }

    pub fn document(&self) -> &Document {
        &self.document
    }

    /// Completes a choice of components with those they need and those that are always there.
    pub fn select(
        &self,
        chosen: &BTreeSet<String>,
        platforms: &[Platform],
    ) -> Result<Selection, SelectError> {
        self.check_platform(platforms)?;
        let mut selection = BTreeMap::new();
        for (name, component) in complete(&self.document, chosen)? {
            let artifact = component
                .artifact(platforms)
                .ok_or_else(|| SelectError::NotBuilt {
                    component: name.clone(),
                    platform: name_of(platforms),
                })?;
            selection.insert(name.clone(), artifact.clone());
        }
        Ok(Selection {
            document: Digest::of(&self.signed.document),
            components: selection,
        })
    }

    /// Finds the components of this release that continue those that were chosen from the active one, for an update or
    /// for the way back to an older release. See the module documentation of [`document`](crate::document).
    ///
    /// A name that nothing explains is an error, because a component would be lost without a word. Going back it is not:
    /// the older release cannot know what came after it.
    pub fn carry_over(
        &self,
        chosen: &BTreeSet<String>,
        active: &Installed,
        platforms: &[Platform],
    ) -> Result<CarriedOver, SelectError> {
        self.carry_over_from(chosen, active.build, &active.origins, platforms)
    }

    /// The same for a list of components on a system without a release: many systems can share one that was written for
    /// an older release. Every component that the list does not lead to is [`CarriedOver::new`].
    pub fn carry_to_new_system(
        &self,
        list: &BTreeSet<String>,
        platforms: &[Platform],
    ) -> Result<CarriedOver, SelectError> {
        self.carry_over_from(list, self.document.build(), &BTreeMap::new(), platforms)
    }

    fn carry_over_from(
        &self,
        chosen: &BTreeSet<String>,
        build: Build,
        active: &BTreeMap<String, Origin>,
        platforms: &[Platform],
    ) -> Result<CarriedOver, SelectError> {
        self.check_platform(platforms)?;
        let is_older = self.document.build() < build;
        let components = &self.document.components;
        let here: Names = components.iter().map(|(n, c)| (n, &c.replaces)).collect();
        let there: Names = active.iter().map(|(n, o)| (n, &o.replaces)).collect();
        let (older, newer) = if is_older {
            (&here, &there)
        } else {
            (&there, &here)
        };
        // Whether files moved between the two releases. If both have both components and the list is the same, they were
        // chosen apart, so one that an administrator declined must not come back.
        let took_from = |new: &String, old: &String| {
            newer.get(new).is_some_and(|names| {
                let is_known = newer.contains_key(old) && older.get(new) == Some(names);
                names.contains(old) && !is_known
            })
        };

        let mut carried = CarriedOver::default();
        for name in chosen {
            let continues = |other: &String| {
                let moved = if is_older {
                    took_from(name, other)
                } else {
                    took_from(other, name)
                };
                other == name || moved
            };
            let mut is_lost = true;
            for (other, component) in components.iter().filter(|(n, _)| continues(n)) {
                is_lost = false;
                if component.artifact(platforms).is_some() {
                    carried.chosen.insert(other.clone());
                } else {
                    carried.dropped.push(Dropped::NotBuilt {
                        chosen: name.clone(),
                        component: other.clone(),
                        platform: name_of(platforms),
                    });
                }
            }
            if !is_lost {
                continue;
            }
            carried.dropped.push(match self.document.retired.get(name) {
                Some(reason) => Dropped::Retired {
                    chosen: name.clone(),
                    reason: reason.clone(),
                },
                None if is_older && active.contains_key(name) => Dropped::Later {
                    chosen: name.clone(),
                },
                None => return Err(SelectError::Unknown(name.clone())),
            });
        }

        let selected = complete(&self.document, &carried.chosen)?;
        let is_new = |name: &String, component: &Component| {
            component.artifact(platforms).is_some()
                && !selected.contains_key(name)
                && !active.contains_key(name)
                && !component.replaces.iter().any(|r| active.contains_key(r))
                && !active.values().any(|o| o.replaces.contains(name))
        };
        let new = components.iter().filter(|(name, c)| is_new(name, c));
        carried.new = new.map(|(name, _)| name.clone()).collect();
        Ok(carried)
    }

    fn check_platform(&self, platforms: &[Platform]) -> Result<(), SelectError> {
        let mut components = self.document.components.values();
        if components.any(|c| c.install == Install::Required && c.artifact(platforms).is_none()) {
            return Err(SelectError::Unsupported {
                platform: name_of(platforms),
            });
        }
        Ok(())
    }
}

/// The chosen components, those they need, and those that are always there.
pub(crate) fn complete<'a>(
    document: &'a Document,
    chosen: &BTreeSet<String>,
) -> Result<BTreeMap<&'a String, &'a Component>, SelectError> {
    let components = &document.components;
    let required = components
        .iter()
        .filter(|(_, c)| c.install == Install::Required)
        .map(|(name, _)| name);
    let mut pending: Vec<&String> = required.chain(chosen).collect();
    let mut complete = BTreeMap::new();
    while let Some(name) = pending.pop() {
        let (name, component) = components
            .get_key_value(name)
            .ok_or_else(|| SelectError::Unknown(name.clone()))?;
        if complete.insert(name, component).is_none() {
            pending.extend(&component.requires);
        }
    }
    Ok(complete)
}

fn name_of(platforms: &[Platform]) -> String {
    platforms
        .first()
        .map_or("this kind of system".into(), Platform::to_string)
}

/// Components of one release, complete with what they need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub(crate) document: Digest,
    components: BTreeMap<String, Artifact>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SelectError {
    #[error("this release has no component '{0}'")]
    Unknown(String),
    #[error("this release has no build of '{component}' for {platform}")]
    NotBuilt { component: String, platform: String },
    /// A component that every system needs is not built for this one. If an earlier release was, its platform has ended:
    /// the system stays on the version it has, and no other choice of components can help.
    #[error("this release is not built for {platform}")]
    Unsupported { platform: String },
}

/// What [`Release::carry_over`] made of a choice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CarriedOver {
    /// [`Release::select`] takes these names without an error.
    pub chosen: BTreeSet<String>,
    /// What this system loses. The administrator has to be told, and it is no reason to wait with an update.
    pub dropped: Vec<Dropped>,
    /// Components that the active release does not have under any name, and that nothing chosen needs. Only an
    /// administrator adds them.
    pub new: BTreeSet<String>,
}

/// A chosen component, or a part of it, that a release does not have. It displays as a sentence for administrators.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dropped {
    /// Its publisher ended it, and says why.
    Retired { chosen: String, reason: String },
    /// The component that continues it is not built for this system. Often it is the same one.
    NotBuilt {
        chosen: String,
        component: String,
        platform: String,
    },
    /// It came after this older release.
    Later { chosen: String },
}

impl fmt::Display for Dropped {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Dropped::Retired { chosen, reason } => write!(f, "'{chosen}' has ended: {reason}"),
            Dropped::NotBuilt {
                chosen,
                component,
                platform,
            } => {
                write!(f, "'{component}'")?;
                if component != chosen {
                    write!(f, ", which has files of '{chosen}',")?;
                }
                write!(f, " is not built for {platform}")
            }
            Dropped::Later { chosen } => write!(f, "the older release does not have '{chosen}'"),
        }
    }
}

impl Selection {
    pub fn components(&self) -> &BTreeMap<String, Artifact> {
        &self.components
    }
}

/// Names a release with a choice of components, such as `v2.14.0-0123456789abcdef`. The same choice from the same
/// document always has the same name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct ReleaseId(String);

#[derive(Debug, thiserror::Error)]
#[error("'{0}' is not the name of an installed release")]
pub struct BadReleaseId(String);

const ID_DIGITS: usize = 16;

impl ReleaseId {
    pub fn new(release: &Release, selection: &Selection) -> Self {
        let mut text = selection.document.to_string();
        for (name, artifact) in &selection.components {
            text += &format!("\n{name} {}", artifact.digest);
        }
        let digest = Digest::of(text.as_bytes()).hex();
        ReleaseId(format!(
            "{}-{}",
            release.document.version,
            &digest[..ID_DIGITS]
        ))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn version(&self) -> Version {
        let version = self.0.rsplit_once('-').and_then(|(v, _)| v.parse().ok());
        version.expect("both ways to make one start with a version")
    }
}

impl FromStr for ReleaseId {
    type Err = BadReleaseId;

    /// Names come from the disk and from administrators, and become parts of paths.
    fn from_str(text: &str) -> Result<Self, BadReleaseId> {
        let valid = text.rsplit_once('-').is_some_and(|(version, digits)| {
            version.parse::<Version>().is_ok()
                && digits.len() == ID_DIGITS
                && digits
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        });
        if valid {
            Ok(ReleaseId(text.to_owned()))
        } else {
            Err(BadReleaseId(text.escape_debug().take(200).collect()))
        }
    }
}

impl TryFrom<String> for ReleaseId {
    type Error = BadReleaseId;

    fn try_from(text: String) -> Result<Self, BadReleaseId> {
        text.parse()
    }
}

impl From<ReleaseId> for String {
    fn from(id: ReleaseId) -> String {
        id.0
    }
}

impl fmt::Display for ReleaseId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::builder;
    use crate::document::tests::{MANAGER, document};
    use crate::signature::tests::{KEY, ring};

    pub fn verify(document: &[u8], signature: Vec<u8>) -> Result<Release, ReleaseError> {
        let signed = SignedDocument {
            document: document.to_vec(),
            signature,
        };
        Release::verify(signed, &ring(), MANAGER.parse().unwrap(), SystemTime::now())
    }

    pub fn release(document: &Document) -> Release {
        let data = serde_json::to_vec(document).unwrap();
        verify(&data, builder::sign(&KEY, &data).unwrap()).unwrap()
    }

    #[test]
    fn a_signature_does_not_make_a_release() {
        // The same key signs these. The first is how repository metadata starts.
        for (data, name) in [
            (
                &b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<repomd/>"[..],
                None,
            ),
            (
                b"{\"type\":\"netdata-other\",\"format\":1}",
                Some("netdata-other"),
            ),
        ] {
            match verify(data, builder::sign(&KEY, data).unwrap()) {
                Err(ReleaseError::Document(DocumentError::WrongType { found })) => {
                    assert_eq!(found.as_deref(), name);
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn the_signature_is_checked_first() {
        let signature = builder::sign(&KEY, b"other").unwrap();
        assert!(matches!(
            verify(b"not even JSON", signature),
            Err(ReleaseError::Signature(SignatureError::Mismatch))
        ));
    }

    fn select(names: &[&str], platforms: &[&str]) -> Result<Vec<String>, SelectError> {
        let platforms: Vec<Platform> = platforms
            .iter()
            .map(|p| p.to_string().try_into().unwrap())
            .collect();
        let chosen = names.iter().map(|n| n.to_string()).collect();
        release(&document("v2.14.0"))
            .select(&chosen, &platforms)
            .map(|s| s.components.into_keys().collect())
    }

    #[test]
    fn a_selection_is_complete() {
        let amd64 = &["linux/amd64"][..];
        assert_eq!(select(&[], amd64).unwrap(), ["agent"]);
        assert_eq!(
            select(&["containers"], amd64).unwrap(),
            ["agent", "containers", "go-plugins"]
        );
        assert_eq!(select(&["x"], amd64), Err(SelectError::Unknown("x".into())));
        // An ARMv7 system runs ARMv6 builds.
        assert!(select(&[], &["linux/arm/v7", "linux/arm/v6"]).is_ok());
        assert_eq!(
            select(&[], &["linux/riscv64"]),
            Err(SelectError::Unsupported {
                platform: "linux/riscv64".into()
            })
        );
        assert!(matches!(
            select(&[], &[]),
            Err(SelectError::Unsupported { platform }) if platform == "this kind of system"
        ));
    }

    #[test]
    fn names_tell_selections_apart() {
        let platforms = ["linux/amd64".to_string().try_into().unwrap()];
        let id = |document: &Document, names: &[&str]| {
            let release = release(document);
            let chosen = names.iter().map(|n| n.to_string()).collect();
            let selection = release.select(&chosen, &platforms).unwrap();
            ReleaseId::new(&release, &selection)
        };
        let first = document("v2.14.0");
        let mut second = first.clone();
        second.created += 1;
        assert_eq!(id(&first, &[]), id(&first, &["agent"]));
        assert_ne!(id(&first, &[]), id(&first, &["go-plugins"]));
        assert_ne!(id(&first, &[]), id(&second, &[]));
        let id = id(&first, &[]);
        assert_eq!(id.as_str().parse::<ReleaseId>().unwrap(), id);
        assert_eq!(id.version(), first.version);
        for bad in [
            "",
            "..",
            "v2.14.0",
            "v2.14.0-",
            "../v2.14.0-0123456789abcdef",
            "v2.14.0-0123456789abcdeF",
            "v2.14.0-0123456789abcdef/",
            "x-0123456789abcdef",
        ] {
            assert!(bad.parse::<ReleaseId>().is_err(), "{bad}");
        }
    }

    mod changes;
}
