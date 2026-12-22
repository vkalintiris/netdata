// SPDX-License-Identifier: GPL-3.0-or-later

//! The release document: what a release consists of, in the words of its publisher.
//!
//! It is JSON, signed as a file, and the only part of a release that is trusted: everything else is found through the
//! digests in it. The signing key also signs packages and repository metadata, so a file without the right `type` is
//! not a release, whatever its signature says.
//!
//! **Unknown fields are refused**, everywhere. A manager that skipped a field could install a release without
//! honouring a condition the publisher relies on. So that this never leaves an administrator with a puzzle, the
//! document is read twice: first only `type`, `format` and `minimum_manager`, ignoring the rest, then all of it. To add
//! a field, raise `minimum_manager` to the first version that knows it, and older managers ask for an update of their
//! package. To change what a field means, or those three, raise `format`. Facts that no manager acts on go into
//! `annotations`.
//!
//! # How components change
//!
//! Systems skip versions, so each release tells how every component that any earlier one had goes on. A component lists
//! in `replaces` the names that it takes over from: one name for a renamed component, several for a merged one. In a split,
//! several components replace the same name, which may itself go on. `retired` has the names that ended. A name must be
//! listed wherever it went, because nobody follows it from one component to the next. So a component that is renamed or
//! split passes its list on, and nothing is ever taken off either list. Between two components that both releases have, a
//! list that did not grow says that no files moved. [`Release::carry_over`] uses the lists.
//!
//! [`Release::carry_over`]: crate::Release::carry_over

use crate::digest::Digest;
use crate::version::{Build, Channel, Version};
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::{RawValue, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;

pub const TYPE: &str = "netdata-release";
pub const FORMAT: u64 = 1;

/// A document is read into memory, so its size has a limit.
pub const MAX_SIZE: u64 = 1 << 20;

/// More than any release needs, so that a mistake of the publisher cannot fill a disk.
pub const MAX_UNPACKED_SIZE: u64 = 8 << 30;
pub const MAX_ENTRIES: u64 = 1_000_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    /// Always [`TYPE`].
    pub r#type: String,
    /// Always [`FORMAT`].
    pub format: u64,
    pub version: Version,
    pub channel: Channel,
    /// Seconds since 1970. It orders builds of the same version.
    pub created: u64,
    /// The oldest version that can still read the data on disk once this release has run.
    pub oldest_rollback: Version,
    /// The oldest manager that can run this release, as the Netdata version its package was built from.
    pub minimum_manager: Version,
    #[serde(deserialize_with = "unique")]
    pub components: BTreeMap<String, Component>,
    /// Components of earlier releases that ended, and for each a sentence that tells administrators why, or what to use
    /// now.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[serde(deserialize_with = "unique")]
    pub retired: BTreeMap<String, String>,
    /// What the manager may start and with which privileges. Its format belongs to the manager, which `minimum_manager`
    /// keeps recent enough to know it.
    pub policy: Box<RawValue>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[serde(deserialize_with = "unique")]
    pub annotations: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    /// One line for administrators who choose components.
    pub description: String,
    pub install: Install,
    /// Components that this one needs.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub requires: BTreeSet<String>,
    /// Components of earlier releases whose files, or some of them, this one has now.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub replaces: BTreeSet<String>,
    #[serde(deserialize_with = "unique")]
    pub platforms: BTreeMap<Platform, Artifact>,
}

/// When a component is part of a first installation. Later changes need an administrator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Install {
    /// Always, and it cannot be removed.
    Required,
    /// Unless the administrator declines it.
    Default,
    /// If any of these is found on the system.
    Detected(Vec<Probe>),
    /// Only if the administrator asks for it.
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Probe {
    /// An absolute path that exists.
    Path(String),
    /// The name of a program in one of the system's directories for programs.
    Command(String),
}

/// The archive of a component for one platform.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    /// Of the compressed archive.
    pub digest: Digest,
    /// Of the compressed archive, exactly.
    pub size: u64,
    /// The most its files may hold together.
    pub unpacked_size: u64,
    /// The most files, directories and links it may hold.
    pub entries: u64,
}

/// `linux/ARCHITECTURE[/VARIANT]`, as registries name it. A release may list platforms this code has not heard of.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Platform(String);

#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    #[error("this is not a Netdata release{}", .found.as_ref().map(|t| format!(", but a file of type {t:?}")).unwrap_or_default())]
    WrongType { found: Option<String> },
    #[error(
        "this release uses document format {found}, and this manager knows only format {FORMAT}: update the 'netdata' package with the system's package manager, then try again"
    )]
    UnknownFormat { found: u64 },
    #[error(
        "this release needs version {needed} of the 'netdata' package, and this system has {installed}: update the package with the system's package manager, then try again"
    )]
    ManagerTooOld { needed: String, installed: Version },
    #[error("the release document is larger than {MAX_SIZE} bytes")]
    TooLarge,
    #[error("the release document is not valid: {0}")]
    Invalid(String),
}

/// What decides whether the rest can be read. Values of a wrong type are left for the full reading to report.
#[derive(Deserialize)]
struct Header {
    r#type: Value,
    #[serde(default)]
    format: Value,
    #[serde(default)]
    minimum_manager: Value,
}

/// What starting and leaving an installed release takes. It ignores all other fields, so it can be read from every
/// document of this format, and a release still starts after the 'netdata' package was replaced by an older one.
#[derive(Debug, Deserialize)]
pub(crate) struct Essentials {
    pub version: Version,
    pub created: u64,
    pub oldest_rollback: Version,
    pub minimum_manager: String,
    pub policy: Box<RawValue>,
    pub components: BTreeMap<String, Origin>,
}

/// See [`Component::replaces`].
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Origin {
    #[serde(default)]
    pub replaces: BTreeSet<String>,
}

impl Essentials {
    pub fn parse(data: &[u8]) -> Result<Self, DocumentError> {
        Header::parse(data)?;
        serde_json::from_slice(data).map_err(|e| DocumentError::Invalid(e.to_string()))
    }
}

/// A version this code cannot read is of a kind that came later.
pub(crate) fn needs_newer(needed: &str, manager: Version) -> bool {
    needed.parse().map_or(true, |v: Version| v > manager)
}

impl Header {
    fn parse(data: &[u8]) -> Result<Self, DocumentError> {
        if data.len() as u64 > MAX_SIZE {
            return Err(DocumentError::TooLarge);
        }
        // The derived code would also take an array of the values.
        let is_object = data.trim_ascii_start().starts_with(b"{");
        let header = is_object
            .then(|| serde_json::from_slice::<Header>(data).ok())
            .flatten();
        let found = header.as_ref().and_then(|h| h.r#type.as_str());
        let found = found.map(|t| t.chars().take(100).collect::<String>());
        let Some(header) = header.filter(|_| found.as_deref() == Some(TYPE)) else {
            return Err(DocumentError::WrongType { found });
        };
        if let Some(found) = header.format.as_u64().filter(|f| *f != FORMAT) {
            return Err(DocumentError::UnknownFormat { found });
        }
        Ok(header)
    }
}

impl Document {
    /// Reads a document and checks that this manager can honour it. The caller must have verified its signature.
    pub(crate) fn parse(data: &[u8], manager: Version) -> Result<Self, DocumentError> {
        let header = Header::parse(data)?;
        if let Some(needed) = header.minimum_manager.as_str()
            && needs_newer(needed, manager)
        {
            return Err(DocumentError::ManagerTooOld {
                needed: needed.escape_debug().take(100).collect(),
                installed: manager,
            });
        }
        let document: Document =
            serde_json::from_slice(data).map_err(|e| DocumentError::Invalid(e.to_string()))?;
        document.check().map_err(DocumentError::Invalid)?;
        Ok(document)
    }

    pub fn build(&self) -> Build {
        Build {
            version: self.version,
            created: self.created,
        }
    }

    fn check(&self) -> Result<(), String> {
        if self.version.channel() != self.channel {
            return Err(format!(
                "{} is not a version of the {} channel",
                self.version, self.channel
            ));
        }
        if self.oldest_rollback > self.version {
            return Err("oldest_rollback is newer than the release".into());
        }
        if !self.policy.get().starts_with('{') {
            return Err("the policy is not an object".into());
        }
        if !self
            .components
            .values()
            .any(|c| c.install == Install::Required)
        {
            return Err("no component is required".into());
        }
        for (name, component) in &self.components {
            if !is_name(name) {
                return Err(format!("{name:?} is not a component name"));
            }
            component
                .check(name, self)
                .map_err(|e| format!("component {name}: {e}"))?;
        }
        for (name, reason) in &self.retired {
            if !is_name(name) {
                return Err(format!("{name:?} is not a component name"));
            }
            let mut components = self.components.iter();
            if components.any(|(other, c)| other == name || c.replaces.contains(name)) {
                return Err(format!("{name} is retired, but goes on"));
            }
            if reason.trim().is_empty() || reason.contains(char::is_control) {
                return Err(format!("{name} is retired without a plain sentence"));
            }
        }
        Ok(())
    }
}

impl Component {
    fn check(&self, name: &str, document: &Document) -> Result<(), String> {
        if let Some(other) = self
            .requires
            .iter()
            .find(|r| *r == name || !document.components.contains_key(*r))
        {
            return Err(format!("it cannot require {other:?}"));
        }
        // Otherwise a system could get neither, and nobody would notice before it asks.
        for platform in self.platforms.keys() {
            let built = |other: &&String| {
                let other = &document.components[*other];
                other.platforms.contains_key(platform)
            };
            if let Some(other) = self.requires.iter().find(|r| !built(r)) {
                return Err(format!(
                    "it requires {other}, which is not built for {platform}"
                ));
            }
        }
        if let Some(other) = self.replaces.iter().find(|r| *r == name || !is_name(r)) {
            return Err(format!("it cannot replace {other:?}"));
        }
        if let Install::Detected(probes) = &self.install {
            if probes.is_empty() {
                return Err("nothing to detect it by".into());
            }
            if let Some(bad) = probes.iter().find(|p| !p.is_plain()) {
                return Err(format!("it cannot be detected by {bad:?}"));
            }
        }
        if self.platforms.is_empty() {
            return Err("it is built for no platform".into());
        }
        for (platform, artifact) in &self.platforms {
            let limits = [
                ("size", artifact.size, MAX_UNPACKED_SIZE),
                ("unpacked_size", artifact.unpacked_size, MAX_UNPACKED_SIZE),
                ("entries", artifact.entries, MAX_ENTRIES),
            ];
            for (field, value, most) in limits {
                if value == 0 || value > most {
                    return Err(format!("{platform}: {field} is not between 1 and {most}"));
                }
            }
        }
        Ok(())
    }

    /// The build for a system, given what it can run, the best first.
    pub fn artifact(&self, platforms: &[Platform]) -> Option<&Artifact> {
        platforms.iter().find_map(|p| self.platforms.get(p))
    }
}

impl Probe {
    fn is_plain(&self) -> bool {
        let plain = |part: &str| {
            !matches!(part, "" | "." | "..")
                && !part.contains('/')
                && !part.contains(char::is_control)
        };
        match self {
            Probe::Path(path) => path
                .strip_prefix('/')
                .is_some_and(|rest| rest.split('/').all(plain)),
            Probe::Command(name) => plain(name),
        }
    }
}

pub(crate) fn is_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Platform {
    /// What this system can run, the best first. Empty if Netdata has no name for it.
    pub fn of_this_system() -> Vec<Platform> {
        Self::of(
            std::env::consts::ARCH,
            &rustix::system::uname().machine().to_string_lossy(),
        )
    }

    /// The family is that of this program, which runs here, so that a 32-bit system on a 64-bit kernel gets 32-bit
    /// builds. Only the kernel knows the ARM version.
    fn of(family: &str, machine: &str) -> Vec<Platform> {
        let names: &[&str] = match family {
            "x86_64" => &["linux/amd64"],
            "aarch64" => &["linux/arm64"],
            "x86" => &["linux/386"],
            "arm" if machine.starts_with("armv7") || machine.starts_with("armv8") => {
                &["linux/arm/v7", "linux/arm/v6"]
            }
            "arm" if machine.starts_with("aarch64") => &["linux/arm/v7", "linux/arm/v6"],
            "arm" if machine.starts_with("armv6") => &["linux/arm/v6"],
            _ => &[],
        };
        names.iter().map(|n| Platform(n.to_string())).collect()
    }
}

impl TryFrom<String> for Platform {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let part = |p: &str| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        };
        let parts: Vec<&str> = text.split('/').collect();
        if parts[0] != "linux" || !matches!(parts.len(), 2 | 3) || !parts.iter().all(|p| part(p)) {
            return Err(format!("{text:?} is not a platform like linux/arm/v7"));
        }
        Ok(Platform(text))
    }
}

impl From<Platform> for String {
    fn from(platform: Platform) -> String {
        platform.0
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Maps keep the last of several equal keys, and another reader may keep the first. Refuses them instead, as derived
/// code does for fields.
pub(crate) fn unique<'de, D, K, V>(deserializer: D) -> Result<BTreeMap<K, V>, D::Error>
where
    D: Deserializer<'de>,
    K: Deserialize<'de> + Ord + fmt::Display,
    V: Deserialize<'de>,
{
    struct Unique<K, V>(PhantomData<(K, V)>);

    impl<'de, K, V> Visitor<'de> for Unique<K, V>
    where
        K: Deserialize<'de> + Ord + fmt::Display,
        V: Deserialize<'de>,
    {
        type Value = BTreeMap<K, V>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
            let mut map = BTreeMap::new();
            while let Some(key) = access.next_key::<K>()? {
                if map.contains_key(&key) {
                    return Err(A::Error::custom(format_args!("'{key}' appears twice")));
                }
                map.insert(key, access.next_value()?);
            }
            Ok(map)
        }
    }

    deserializer.deserialize_map(Unique(PhantomData))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    pub const MANAGER: &str = "v2.14.0";

    /// A small valid document.
    pub fn document(version: &str) -> Document {
        let artifact = Artifact {
            digest: Digest::of(b"x"),
            size: 1,
            unpacked_size: 1,
            entries: 1,
        };
        let platforms = ["linux/amd64", "linux/arm/v6"]
            .map(|p| (Platform(p.into()), artifact.clone()))
            .into();
        let component = |install, requires: &[&str]| Component {
            description: "a component".into(),
            install,
            requires: requires.iter().map(|r| r.to_string()).collect(),
            replaces: BTreeSet::new(),
            platforms: BTreeMap::clone(&platforms),
        };
        let version: Version = version.parse().unwrap();
        let docker = Install::Detected(vec![
            Probe::Path("/run/docker.sock".into()),
            Probe::Command("docker".into()),
        ]);
        Document {
            r#type: TYPE.into(),
            format: FORMAT,
            version,
            channel: version.channel(),
            created: 1_798_000_000,
            oldest_rollback: "v1.0.0".parse().unwrap(),
            minimum_manager: "v2.13.0".parse().unwrap(),
            components: [
                ("agent".into(), component(Install::Required, &[])),
                ("go-plugins".into(), component(Install::Default, &["agent"])),
                ("containers".into(), component(docker, &["go-plugins"])),
            ]
            .into(),
            retired: BTreeMap::new(),
            policy: RawValue::from_string(r#"{"programs":{}}"#.into()).unwrap(),
            annotations: BTreeMap::new(),
        }
    }

    fn parse(value: &Value) -> Result<Document, DocumentError> {
        Document::parse(
            &serde_json::to_vec(value).unwrap(),
            MANAGER.parse().unwrap(),
        )
    }

    fn valid() -> Value {
        serde_json::to_value(document("v2.14.0")).unwrap()
    }

    /// With the names that `containers` replaces, and those that ended.
    fn changed(replaces: Value, retired: Value) -> Value {
        let mut document = valid();
        document["components"]["containers"]["replaces"] = replaces;
        document["retired"] = retired;
        document
    }

    fn with(pointer: &str, value: Value) -> Value {
        let mut document = valid();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        let parent = document.pointer_mut(parent).unwrap().as_object_mut();
        parent.unwrap().insert(key.replace("~1", "/"), value);
        document
    }

    #[test]
    fn a_valid_document_is_read() {
        let document = parse(&valid()).unwrap();
        assert_eq!(serde_json::to_value(&document).unwrap(), valid());
        assert_eq!(document.policy.get(), r#"{"programs":{}}"#);
    }

    #[test]
    fn components_that_changed_are_read() {
        // The name that is replaced may go on, and several components may replace it.
        let mut value = changed(json!(["agent", "old"]), json!({"perl": "Use 'agent'."}));
        value["components"]["go-plugins"]["replaces"] = json!(["old"]);
        let document = parse(&value).unwrap();
        assert_eq!(serde_json::to_value(&document).unwrap(), value);
        assert_eq!(document.retired["perl"], "Use 'agent'.");
        let replaces = &document.components["containers"].replaces;
        assert!(replaces.iter().eq(["agent", "old"]));

        // Also by whoever cannot read the rest.
        value["components"]["containers"]["later"] = json!(1);
        let essentials = Essentials::parse(value.to_string().as_bytes()).unwrap();
        assert_eq!(&essentials.components["containers"].replaces, replaces);
        assert!(essentials.components["agent"].replaces.is_empty());
    }

    #[test]
    fn other_signed_files_are_not_releases() {
        let manager = MANAGER.parse().unwrap();
        for (data, expected) in [
            (&b"<?xml version=\"1.0\"?><repomd/>"[..], None),
            (b"Origin: Netdata\nSHA256:\n", None),
            (b"", None),
            (b"{}", None),
            (b"[\"netdata-release\"]", None),
            (b"{\"type\":1}", None),
            (b"{\"type\":\"sbom\",\"format\":1}", Some("sbom")),
            (
                b"{\"type\":\"netdata-release\",\"type\":\"netdata-release\"}",
                None,
            ),
        ] {
            match Document::parse(data, manager) {
                Err(DocumentError::WrongType { found }) => assert_eq!(found.as_deref(), expected),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn later_formats_ask_for_an_update() {
        let mut later = with("/format", json!(2));
        later["components"] = json!("something else");
        let error = parse(&later).unwrap_err();
        assert!(matches!(error, DocumentError::UnknownFormat { found: 2 }));
        assert!(error.to_string().contains("update the 'netdata' package"));
        // The requirement is honoured even if the rest of the document is not understood.
        for needed in ["v2.14.1", "v3.0.0", "v3.0.0-rc01"] {
            let mut later = with("/minimum_manager", json!(needed));
            later["new_field"] = json!(1);
            match parse(&later).unwrap_err() {
                DocumentError::ManagerTooOld {
                    needed: found,
                    installed,
                } => {
                    assert_eq!(
                        (found.as_str(), installed.to_string().as_str()),
                        (needed, MANAGER)
                    );
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn invalid_documents_are_refused() {
        let amd64 = "/components/agent/platforms/linux~1amd64";
        for (document, reason) in [
            (with("/new", json!(1)), "unknown field `new`"),
            (
                with("/components/agent/new", json!(1)),
                "unknown field `new`",
            ),
            (
                with(&format!("{amd64}/new"), json!(1)),
                "unknown field `new`",
            ),
            (
                with("/channel", json!("nightly")),
                "not a version of the nightly channel",
            ),
            (
                with("/channel", json!("preview")),
                "unknown variant `preview`",
            ),
            (with("/version", json!("2.14")), "is not a version like"),
            (
                with("/oldest_rollback", json!("v2.14.1")),
                "oldest_rollback is newer",
            ),
            (with("/created", json!(-1)), "invalid value: integer `-1`"),
            (with("/policy", json!([])), "the policy is not an object"),
            (with("/components", json!({})), "no component is required"),
            (
                with("/components/agent/install", json!("manual")),
                "no component is required",
            ),
            (
                with("/components/agent/install", json!("sometimes")),
                "unknown variant `sometimes`",
            ),
            (
                with("/components/agent/requires", json!(["agent"])),
                "component agent: it cannot require \"agent\"",
            ),
            (
                with("/components/agent/requires", json!(["x"])),
                "it cannot require \"x\"",
            ),
            (
                with("/components/agent/platforms", json!({})),
                "it is built for no platform",
            ),
            (
                with("/components/agent/platforms/windows~1amd64", json!({})),
                "is not a platform like",
            ),
            (
                with("/components/agent/platforms/linux~1arm~1v7~1x", json!({})),
                "is not a platform like",
            ),
            (
                with("/components/go-plugins/install", json!({"detected": []})),
                "nothing to detect it by",
            ),
            (
                with(
                    "/components/go-plugins/install",
                    json!({"detected": [{"path": "/a/../b"}]}),
                ),
                "cannot be detected by",
            ),
            (
                with(
                    "/components/go-plugins/install",
                    json!({"detected": [{"command": "a/b"}]}),
                ),
                "cannot be detected by",
            ),
            (
                with(
                    "/components/go-plugins/install",
                    json!({"detected": [{"module": "x"}]}),
                ),
                "unknown variant `module`",
            ),
            (
                with("/components/..~1x", valid()["components"]["agent"].clone()),
                "is not a component name",
            ),
            (
                changed(json!(["containers"]), json!({})),
                "component containers: it cannot replace \"containers\"",
            ),
            (
                changed(json!(["A"]), json!({})),
                "component containers: it cannot replace \"A\"",
            ),
            (
                changed(json!([]), json!({"A": "Gone."})),
                "\"A\" is not a component name",
            ),
            (
                changed(json!([]), json!({"agent": "Gone."})),
                "agent is retired, but goes on",
            ),
            (
                changed(json!(["old"]), json!({"old": "Gone."})),
                "old is retired, but goes on",
            ),
            (
                changed(json!([]), json!({"old": " "})),
                "old is retired without a plain sentence",
            ),
            (
                changed(json!([]), json!({"old": "Gone.\u{1b}[2J"})),
                "old is retired without a plain sentence",
            ),
            (
                with(
                    "/components/go-plugins/platforms/linux~1arm64",
                    valid().pointer(amd64).unwrap().clone(),
                ),
                "component go-plugins: it requires agent, which is not built for linux/arm64",
            ),
            (
                with(&format!("{amd64}/size"), json!(0)),
                "size is not between",
            ),
            (
                with(
                    &format!("{amd64}/unpacked_size"),
                    json!(MAX_UNPACKED_SIZE + 1),
                ),
                "unpacked_size is not between",
            ),
            (
                with(&format!("{amd64}/entries"), json!(MAX_ENTRIES + 1)),
                "entries is not between",
            ),
            (
                with(&format!("{amd64}/digest"), json!("sha1:00")),
                "is not a SHA-256 digest",
            ),
        ] {
            match parse(&document) {
                Err(DocumentError::Invalid(e)) => {
                    assert!(e.contains(reason), "{e} is not: {reason}")
                }
                other => panic!("{reason}: {other:?}"),
            }
        }
    }

    #[test]
    fn every_field_is_mandatory() {
        for field in valid().as_object().unwrap().keys() {
            let mut document = valid();
            document.as_object_mut().unwrap().remove(field);
            assert!(parse(&document).is_err(), "{field}");
        }
    }

    #[test]
    fn repeated_keys_are_refused() {
        let value = changed(json!([]), json!({"perl": "Gone."}));
        let agent = &value["components"]["agent"];
        let build = &agent["platforms"]["linux/amd64"];
        for (once, repeated) in [
            (r#""created":"#, r#""created":1,"#.to_owned()),
            (r#""components":{"#, format!(r#""agent":{agent},"#)),
            (r#""platforms":{"#, format!(r#""linux/amd64":{build},"#)),
            (r#""retired":{"#, r#""perl":"Gone.","#.to_owned()),
        ] {
            let twice = if once.ends_with('{') {
                format!("{once}{repeated}")
            } else {
                format!("{repeated}{once}")
            };
            let text = value.to_string().replacen(once, &twice, 1);
            match Document::parse(text.as_bytes(), MANAGER.parse().unwrap()) {
                Err(DocumentError::Invalid(e)) => {
                    assert!(
                        e.contains("appears twice") || e.contains("duplicate field"),
                        "{e}"
                    );
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_large_document_is_not_read() {
        let data = vec![b' '; MAX_SIZE as usize + 1];
        assert!(matches!(
            Document::parse(&data, MANAGER.parse().unwrap()),
            Err(DocumentError::TooLarge)
        ));
    }

    #[test]
    fn platforms_of_systems() {
        let names = |family, machine| {
            let platforms = Platform::of(family, machine);
            platforms.into_iter().map(|p| p.0).collect::<Vec<_>>()
        };
        assert_eq!(names("x86_64", "x86_64"), ["linux/amd64"]);
        assert_eq!(names("x86", "x86_64"), ["linux/386"]);
        assert_eq!(names("aarch64", "aarch64"), ["linux/arm64"]);
        assert_eq!(names("arm", "aarch64"), ["linux/arm/v7", "linux/arm/v6"]);
        assert_eq!(names("arm", "armv7l"), ["linux/arm/v7", "linux/arm/v6"]);
        assert_eq!(names("arm", "armv6l"), ["linux/arm/v6"]);
        assert!(names("arm", "armv5tel").is_empty());
        assert!(names("riscv64", "riscv64").is_empty());
        assert!(!Platform::of_this_system().is_empty());
    }

    proptest! {
        /// Whatever happens to a document, reading it ends with a verdict, and an accepted one is unchanged by a round
        /// trip.
        #[test]
        fn damaged_documents_do_not_break_the_reader(
            edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>(), 0..3u8), 1..8),
        ) {
            let mut data = valid().to_string().into_bytes();
            for (at, byte, how) in edits {
                let at = at.index(data.len());
                match how {
                    0 => data[at] = byte,
                    1 => data.insert(at, byte),
                    _ => _ = data.remove(at),
                }
            }
            if let Ok(document) = Document::parse(&data, MANAGER.parse().unwrap()) {
                let again = serde_json::to_vec(&document).unwrap();
                prop_assert!(Document::parse(&again, MANAGER.parse().unwrap()).is_ok());
            }
        }
    }
}
