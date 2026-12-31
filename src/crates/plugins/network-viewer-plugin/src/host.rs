// SPDX-License-Identifier: GPL-3.0-or-later
//! What the answers say about this host itself.

use std::{fs, path::Path};

/// The longest name of a host that is shown.
const NAME_MAX: usize = 1024;

pub struct Host {
    pub name: String,
    /// The id of the agent, by which the Cloud knows this node. Empty when the plugin does not run below an agent.
    pub machine_guid: String,
}

impl Host {
    pub fn new(host_prefix: &Path, machine_guid: Option<&str>) -> Self {
        Self {
            name: name(host_prefix),
            machine_guid: machine_guid.unwrap_or_default().to_owned(),
        }
    }

    /// What stands for this node in the ids of actors.
    pub fn node(&self) -> &str {
        [&self.machine_guid, &self.name]
            .into_iter()
            .find(|id| !id.is_empty())
            .map_or("unknown", String::as_str)
    }
}

/// The name in the file of the host, if its `/` is elsewhere, or else that of this system.
fn name(host_prefix: &Path) -> String {
    let of_file = || {
        let file = fs::read(host_prefix.join("etc/hostname")).ok()?;
        let name = file.trim_ascii();
        (!name.is_empty()).then(|| name.to_vec())
    };
    let given = match host_prefix.as_os_str().is_empty() {
        true => None,
        false => of_file(),
    };
    let given = given
        .or_else(|| Some(nix::unistd::gethostname().ok()?.into_encoded_bytes()))
        .unwrap_or_default();
    // as the labels of hosts, so that it is the same name everywhere
    let clean = nd_text::sanitize::label_value(given.trim_ascii(), NAME_MAX);
    match String::from_utf8(clean) {
        Ok(name) if !name.is_empty() => name,
        _ => "localhost".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_of_the_host_is_that_below_its_prefix() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("etc")).unwrap();
        fs::write(dir.path().join("etc/hostname"), " outer.example \n").unwrap();
        assert_eq!(Host::new(dir.path(), None).name, "outer.example");
        assert!(!Host::new(Path::new(""), None).name.is_empty());
    }

    #[test]
    fn the_machine_guid_is_better_than_the_name() {
        let host = |name: &str, machine_guid: &str| Host {
            name: name.into(),
            machine_guid: machine_guid.into(),
        };
        assert_eq!(host("name", "guid").node(), "guid");
        assert_eq!(host("name", "").node(), "name");
        assert_eq!(host("", "").node(), "unknown");
    }
}
