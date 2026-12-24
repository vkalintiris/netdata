// SPDX-License-Identifier: GPL-3.0-or-later

//! What the system had before nd-manager, in `/var/lib/netdata-manager/before`.
//!
//! The scripts of the package write it, one `NAME VERSION` in a line. A static installation is `static /opt/netdata`, and
//! the first word changes while its state is copied. `beside /opt/netdata` is one that was not in use. The file exists until
//! the migration is complete.
//!
//! Nothing in it is an error: a system without an Agent is worse than one with other components than before.

use super::dir::Dir;
use super::netdata_conf::Origin;
use super::{IDENTITY, STATE, STATIC};
use crate::files::{self, Places};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CStr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// More packages than anybody has.
const MAX_PACKAGES: usize = 200;

/// The words for how far the copy of the state is.
const TO_COPY: &str = "static";
const COPYING: &str = "copying";
const COPIED: &str = "copied";
const BESIDE: &str = "beside";

/// In a static installation whose state has moved, so that nobody takes it for the one in use. The scripts of the package
/// look for it too.
const MOVED: &CStr = c".moved-to-nd-manager";

/// Where nd-manager came with the archive for systems without a package, this lists its files.
const ARCHIVE: &str = "/usr/share/netdata-manager/installed";

/// Packages of ours whose components have another name.
const RENAMED: [(&str, &str); 4] = [
    // It is a collector of go.d now.
    ("cups", "go"),
    // That of RPM.
    ("ebpf-legacy-code", "ebpf-code-legacy"),
    ("freeipmi", "ipmi"),
    // go.d has its function now.
    ("systemd-units", "go"),
];
/// These have nothing that a component could have.
const PARTS: [&str; 3] = ["netdata", "netdata-user", "netdata-plugin-ibm-libs"];
/// Only distributions have these. Their packages do not tell which plugins were in use.
const FOREIGN: [&str; 7] = [
    "netdata-apache2",
    "netdata-conf",
    "netdata-core",
    "netdata-data",
    "netdata-freeipmi",
    "netdata-plugins-bash",
    "netdata-web",
];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum State {
    /// It is where nd-manager has it too.
    #[default]
    InPlace,
    /// It is in a static installation, and nothing was copied yet.
    ToCopy,
    /// Some of it may have been copied.
    Copying,
    Copied,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Before {
    /// The versions by their names.
    packages: BTreeMap<String, String>,
    pub state: State,
    /// There is a static installation too, but its Agent was not the one in use.
    pub has_unused: bool,
    /// How many lines nobody understands.
    pub strange: usize,
}

impl Before {
    pub fn exists(places: &Places) -> bool {
        places.before().symlink_metadata().is_ok()
    }

    /// None if there is nothing to take over.
    pub fn read(places: &Places) -> Option<Self> {
        let mut before = match files::read(&places.before()) {
            Ok(None) => return None,
            Ok(Some(data)) => Self::parse(&data),
            Err(_) => Before {
                strange: 1,
                ..Before::default()
            },
        };
        if before.strange > 0 && before.state == State::InPlace && before.was_static() {
            before.state = State::ToCopy;
        }
        Some(before)
    }

    fn parse(data: &[u8]) -> Self {
        let mut before = Before::default();
        for line in String::from_utf8_lossy(data).lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match line.split_once(' ') {
                Some((TO_COPY, STATIC)) => before.state = State::ToCopy,
                Some((COPYING, STATIC)) => before.state = State::Copying,
                Some((COPIED, STATIC)) => before.state = State::Copied,
                Some((BESIDE, STATIC)) => before.has_unused = true,
                Some((name, version))
                    if is_name(name)
                        && is_version(version)
                        && before.packages.len() < MAX_PACKAGES =>
                {
                    before.packages.insert(name.into(), version.into());
                }
                _ => before.strange += 1,
            }
        }
        before
    }

    /// Remembers how far the copy of the state is.
    pub fn save(&self, places: &Places) -> Result<(), String> {
        let mut text = "# What this system had before the package of nd-manager\n".to_owned();
        for (name, version) in &self.packages {
            text += &format!("{name} {version}\n");
        }
        let word = match self.state {
            State::InPlace => None,
            State::ToCopy => Some(TO_COPY),
            State::Copying => Some(COPYING),
            State::Copied => Some(COPIED),
        };
        let unused = self.has_unused.then_some(BESIDE);
        let words = word.into_iter().chain(unused);
        text.extend(words.map(|word| format!("{word} {STATIC}\n")));
        let path = places.before();
        files::write(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn origin(&self) -> Origin {
        match self.state {
            State::InPlace => Origin::Package,
            _ => Origin::Static,
        }
    }

    /// What the list does not say any more, in the order of the scripts of the package: the program that runs, the unit, the
    /// packages, and then what is there.
    fn was_static(&self) -> bool {
        let is_there = || is_program(&Path::new(STATIC).join("bin/netdata"));
        if !super::trees::static_agents().is_empty() {
            return true;
        }
        super::systemd::has_kept_unit() && is_there()
            || self.packages.is_empty()
                && is_there()
                && !Path::new(STATE).join(IDENTITY).exists()
                && !Path::new(STATIC).join(text(MOVED)).exists()
    }

    /// The installation that is taken over, for people.
    pub fn source(&self) -> String {
        if self.origin() == Origin::Static {
            return format!("the static installation in {STATIC}");
        }
        match self.packages.get("netdata") {
            Some(version) => format!("the packages of version {version}"),
            None => "an installation without packages".into(),
        }
    }

    /// The one that is not taken over, if there is one.
    pub fn other(&self) -> Option<String> {
        if self.origin() == Origin::Static {
            let version = self.packages.get("netdata")?;
            return Some(format!("packages of version {version}"));
        }
        self.has_unused
            .then(|| format!("a static installation in {STATIC}"))
    }

    /// Until that is done, no Agent of a release may start.
    pub fn has_state_to_copy(&self) -> bool {
        matches!(self.state, State::ToCopy | State::Copying)
    }

    /// The components that the packages had. None if they do not tell, so that the choice is that of a new system.
    pub fn components(&self) -> Option<BTreeSet<String>> {
        if !self.are_ours() {
            return None;
        }
        let names = self.packages.keys().map(String::as_str);
        let names = names.filter(|name| !PARTS.contains(name)).map(|name| {
            let short = name.strip_prefix("netdata-").unwrap_or(name);
            let short = short.strip_prefix("plugin-").unwrap_or(short);
            let renamed = RENAMED.iter().find(|(old, _)| *old == short);
            renamed.map_or(short, |(_, new)| new).to_owned()
        });
        Some(names.collect())
    }

    /// Whether these are packages of Netdata, which has one for each kind of plugin.
    fn are_ours(&self) -> bool {
        let mut names = self.packages.keys();
        let has_plugins = names.any(|name| name.starts_with("netdata-plugin-"));
        let version = self.packages.get("netdata");
        let major = version.and_then(|v| v.split('.').next()?.parse::<u32>().ok());
        self.state == State::InPlace
            && !FOREIGN.iter().any(|name| self.packages.contains_key(*name))
            && (has_plugins || major.is_some_and(|major| major >= 2))
    }

    /// How to return to what was there.
    pub fn way_back(&self) -> Option<String> {
        if self.state != State::InPlace {
            let removal = removal(Path::new(ARCHIVE));
            return Some(format!(
                "{removal}, then install the static Agent again. Its state is still in {STATIC}"
            ));
        }
        let version = self.packages.get("netdata").filter(|_| self.are_ours())?;
        let is_there = |program: &str| Path::new("/usr/bin").join(program).exists();
        if is_there("apt-get") {
            // They want each other in exactly this version, so all go back at once. The list can have a later one for some,
            // because apt unpacks the empty packages before this one.
            let names = self.packages.keys().filter(|name| has_our_version(name));
            let packages: String = names.map(|name| format!(" {name}={version}")).collect();
            return Some(format!("apt-get install --allow-downgrades{packages}"));
        }
        if is_there("zypper") {
            return Some(format!("zypper install --oldpackage netdata={version}"));
        }
        is_there("dnf").then(|| format!("dnf downgrade netdata-{version}"))
    }
}

fn removal(archive: &Path) -> &'static str {
    if archive.exists() {
        "run 'sh /usr/share/netdata-manager/install.sh --remove'"
    } else {
        "remove the package 'netdata'"
    }
}

fn is_program(path: &Path) -> bool {
    let program = path.metadata();
    program.is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Whether a package always has the version of `netdata`. `netdata-dem-runtime` has one of its own.
fn has_our_version(name: &str) -> bool {
    let ours = [
        "netdata",
        "netdata-dashboard",
        "netdata-user",
        "netdata-ebpf-code-legacy",
        "netdata-ebpf-legacy-code",
        "netdata-ip-intel-data",
    ];
    ours.contains(&name) || name.starts_with("netdata-plugin-")
}

/// Marks the static installation as one whose state has moved, or takes the mark away.
pub fn mark_moved(has_moved: bool) -> Result<(), String> {
    // Somebody has deleted it already.
    if !Path::new(STATIC).exists() {
        return Ok(());
    }
    let error = |e: std::io::Error| format!("{STATIC}/{}: {e}", text(MOVED));
    let directory = Dir::open(Path::new(STATIC))?;
    if has_moved {
        directory.create(MOVED).map(drop).map_err(error)
    } else {
        directory.remove(MOVED).map_err(error)
    }
}

fn text(name: &CStr) -> &str {
    name.to_str().expect("it is ASCII")
}

/// It becomes part of a command for administrators.
fn is_name(name: &str) -> bool {
    let is_right = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "+-.".contains(c);
    let rest = name.strip_prefix("netdata").filter(|_| name.len() <= 100);
    rest.is_some_and(|r| r.is_empty() || r.starts_with('-') && r.chars().all(is_right))
}

fn is_version(version: &str) -> bool {
    let is_right = |c: char| c.is_ascii_alphanumeric() || "+-.~:_^".contains(c);
    version.starts_with(|c: char| c.is_ascii_digit())
        && version.len() <= 100
        && version.chars().all(is_right)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn components(text: &str) -> Option<String> {
        let names = Before::parse(text.as_bytes()).components()?;
        Some(names.into_iter().collect::<Vec<_>>().join(" "))
    }

    #[test]
    fn the_archive_has_a_removal_of_its_own() {
        assert!(removal(Path::new("/proc/self/exe")).contains("install.sh --remove"));
        assert!(removal(Path::new("/nonexistent")).contains("the package"));
    }

    #[test]
    fn packages_become_components() {
        for (text, expected) in [
            (
                "# x\nnetdata 2.13.1+debian13\nnetdata-dashboard 2.13.1+debian13\nnetdata-user 2.13.1+debian13\n\
                 netdata-plugin-go 2.13.1+debian13\nnetdata-ebpf-code-legacy 2.13.1+debian13\n",
                Some("dashboard ebpf-code-legacy go"),
            ),
            (
                "netdata 2.13.1\nnetdata-ebpf-legacy-code 2.13.1\nnetdata-plugin-freeipmi 2.13.1\nnetdata-plugin-cups 2.13.1",
                Some("ebpf-code-legacy go ipmi"),
            ),
            (
                "netdata 2.13.1\nnetdata-plugin-systemd-units 2.13.1",
                Some("go"),
            ),
            (
                "netdata 2.13.1\nnetdata-plugin-ibm 2.13.1\nnetdata-plugin-ibm-libs 2.13.1",
                Some("ibm"),
            ),
            // Somebody wanted nothing else.
            ("netdata 2.13.1\nnetdata-user 2.13.1", Some("")),
            ("netdata 1.44.0\nnetdata-plugin-apps 1.44.0", Some("apps")),
            // Of Debian and Ubuntu, of EPEL, and of nobody knows whom.
            ("netdata 1.43.2-1build2", None),
            (
                "netdata 2.2.6\nnetdata-conf 2.2.6\nnetdata-data 2.2.6",
                None,
            ),
            ("static /opt/netdata", None),
            ("netdata 2.13.1\nstatic /opt/netdata", None),
            ("", None),
        ] {
            assert_eq!(components(text).as_deref(), expected, "{text}");
        }
    }

    #[test]
    fn damaged_lines_are_left_out() {
        let text = b"netdata 2.13.1; reboot\nnetdata-plugin-$(x) 1\nnetdata-plugin-go 2.13.1\nnetdatax 1\n../x 1\n\xff\xfe\0\n\
            static /etc\nstatic\nnetdata -1\n\x1b[31m 1\nnetdata-plugin-apps";
        let before = Before::parse(text);
        let names: Vec<_> = before.packages.keys().collect();
        assert_eq!(names, ["netdata-plugin-go"]);
        assert_eq!((before.state, before.strange), (State::InPlace, 10));
        let many = (0..1000).map(|n| format!("netdata-plugin-x{n} 1\n"));
        let many = Before::parse(many.collect::<String>().as_bytes());
        assert_eq!(many.packages.len(), MAX_PACKAGES);
    }

    #[test]
    fn progress_is_kept() {
        let dir = std::env::temp_dir().join(format!("nd-before-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let places = Places {
            config: dir.clone(),
            state: dir.clone(),
            run: dir.clone(),
        };
        assert!(!Before::exists(&places) && Before::read(&places).is_none());
        let mut before = Before::parse(b"netdata 1.0\nstatic /opt/netdata\nbeside /opt/netdata\n");
        assert!(before.has_unused && before.strange == 0);
        for state in [State::ToCopy, State::Copying, State::Copied] {
            before.state = state;
            before.save(&places).unwrap();
            assert_eq!(Before::read(&places), Some(before.clone()));
            assert_eq!(before.has_state_to_copy(), state != State::Copied);
        }
        std::fs::remove_file(places.before()).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", places.before()).unwrap();
        let strange = Before::read(&places).unwrap();
        assert_eq!((strange.packages.len(), strange.strange), (0, 1));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
