// SPDX-License-Identifier: GPL-3.0-or-later

//! Which components a system gets.

use nd_release::document::{Component, Document, Install, Probe};
use nd_release::{CarriedOver, Installed, Platform, Release, SelectError};
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Where systems have programs. Not the PATH of whoever runs the command.
const PROGRAMS: [&str; 6] = [
    "/usr/local/sbin",
    "/usr/local/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
];

pub fn is_present(probe: &Probe) -> bool {
    let is_program = |path: &Path| {
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    match probe {
        Probe::Path(path) => Path::new(path).exists(),
        Probe::Command(name) => PROGRAMS
            .iter()
            .any(|dir| is_program(&Path::new(dir).join(name))),
    }
}

pub fn is_detected(component: &Component, present: impl Fn(&Probe) -> bool) -> bool {
    matches!(&component.install, Install::Detected(probes) if probes.iter().any(present))
}

/// The choice for a first installation.
pub fn detect(
    document: &Document,
    platforms: &[Platform],
    present: impl Fn(&Probe) -> bool,
) -> BTreeSet<String> {
    let components = document.components.iter();
    components
        .filter(|(_, c)| c.artifact(platforms).is_some())
        .filter(|(_, c)| c.install == Install::Default || is_detected(c, &present))
        .map(|(name, _)| name.clone())
        .collect()
}

/// The choice for an update or a first installation, if the configuration has a list. It holds for each name that the
/// release has. Of the others, their successors are chosen, until an administrator corrects the list.
///
/// The parts that a release splits off are not in the list, so they stay out: [`CarriedOver::new`] has them.
pub fn pinned(
    release: &Release,
    list: &BTreeSet<String>,
    active: Option<&Installed>,
    platforms: &[Platform],
) -> Result<CarriedOver, SelectError> {
    let carry = |list: &BTreeSet<String>| match active {
        Some(active) => release.carry_over(list, active, platforms),
        None => release.carry_to_new_system(list, platforms),
    };
    let mut all = carry(list)?;
    let components = &release.document().components;
    let mut chosen = BTreeSet::new();
    for name in list {
        if components.contains_key(name) {
            chosen.extend(all.chosen.get(name).cloned());
        } else {
            chosen.extend(carry(&[name.clone()].into())?.chosen);
        }
    }
    let split_off: Vec<_> = all.chosen.difference(&chosen).cloned().collect();
    all.new.extend(split_off);
    all.chosen = chosen;
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nd_release::document::{Artifact, FORMAT, TYPE};
    use nd_release::{Channel, Digest};
    use serde_json::value::RawValue;

    #[test]
    fn a_first_installation_takes_defaults_and_what_is_found() {
        let here: Platform = "linux/amd64".to_owned().try_into().unwrap();
        let other: Platform = "linux/arm64".to_owned().try_into().unwrap();
        let component = |install: Install, platform: &Platform| {
            let artifact = Artifact {
                digest: Digest::of(b""),
                size: 1,
                unpacked_size: 1,
                entries: 1,
            };
            Component {
                description: "x".into(),
                install,
                requires: BTreeSet::new(),
                replaces: BTreeSet::new(),
                platforms: [(platform.clone(), artifact)].into(),
            }
        };
        let probe = |name: &str| Probe::Command(name.into());
        let document = Document {
            r#type: TYPE.into(),
            format: FORMAT,
            version: "v2.14.0".parse().unwrap(),
            channel: Channel::Stable,
            created: 1,
            oldest_rollback: "v2.14.0".parse().unwrap(),
            minimum_manager: "v2.14.0".parse().unwrap(),
            components: [
                ("base", component(Install::Required, &here)),
                ("usual", component(Install::Default, &here)),
                ("elsewhere", component(Install::Default, &other)),
                ("asked", component(Install::Manual, &here)),
                (
                    "found",
                    component(Install::Detected(vec![probe("no"), probe("yes")]), &here),
                ),
                (
                    "missing",
                    component(Install::Detected(vec![probe("no")]), &here),
                ),
            ]
            .map(|(name, c)| (name.to_owned(), c))
            .into(),
            retired: Default::default(),
            policy: RawValue::from_string("{}".into()).unwrap(),
            annotations: Default::default(),
        };
        let present = |p: &Probe| *p == probe("yes");
        let chosen = detect(&document, &[here], present);
        // The required ones come along by themselves.
        assert_eq!(chosen, ["found", "usual"].map(String::from).into());
    }

    #[test]
    fn probes_look_at_the_system() {
        assert!(is_present(&Probe::Path("/proc/self".into())));
        assert!(!is_present(&Probe::Path("/proc/none".into())));
        assert!(is_present(&Probe::Command("sh".into())));
        // A directory, and a name nothing has.
        assert!(!is_present(&Probe::Command(".".into())));
        assert!(!is_present(&Probe::Command("no-such-program".into())));
    }
}
