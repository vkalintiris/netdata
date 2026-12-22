// SPDX-License-Identifier: GPL-3.0-or-later

//! A release whose signature was verified, and the components chosen from it.

use crate::digest::Digest;
use crate::document::{Artifact, Document, DocumentError, Install, Platform};
use crate::layout::SignedDocument;
use crate::signature::{KeyRing, SignatureError};
use crate::version::Version;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::time::SystemTime;

/// Only [`Release::verify`] makes one, so whoever has one need not ask again.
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

    pub fn document(&self) -> &Document {
        &self.document
    }

    /// Completes a choice of components with those they need and those that are always there.
    pub fn select(
        &self,
        chosen: &BTreeSet<String>,
        platforms: &[Platform],
    ) -> Result<Selection, SelectError> {
        let components = &self.document.components;
        let required = components
            .iter()
            .filter(|(_, c)| c.install == Install::Required)
            .map(|(name, _)| name);
        let mut pending: Vec<&String> = required.chain(chosen).collect();
        let mut selection = BTreeMap::new();
        while let Some(name) = pending.pop() {
            if selection.contains_key(name) {
                continue;
            }
            let component = components
                .get(name)
                .ok_or_else(|| SelectError::Unknown(name.clone()))?;
            let artifact = component
                .artifact(platforms)
                .ok_or_else(|| SelectError::NotBuilt {
                    component: name.clone(),
                    platform: platforms
                        .first()
                        .map_or("this kind of system".into(), Platform::to_string),
                })?;
            selection.insert(name.clone(), artifact.clone());
            pending.extend(&component.requires);
        }
        Ok(Selection {
            document: Digest::of(&self.signed.document),
            components: selection,
        })
    }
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
            Err(SelectError::NotBuilt {
                component: "agent".into(),
                platform: "linux/riscv64".into()
            })
        );
        assert!(matches!(
            select(&[], &[]),
            Err(SelectError::NotBuilt { .. })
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
}
