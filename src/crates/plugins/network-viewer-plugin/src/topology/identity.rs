// SPDX-License-Identifier: GPL-3.0-or-later
//! The ids of actors.
//!
//! The Cloud puts the topologies of many hosts together, and dashboards remember what a person moved or opened, both by
//! these ids. So the same thing has the same id in each answer, and nothing here may change.
//!
//! | Actor | Id |
//! |---|---|
//! | this host | `netdata-machine-guid:<guid>`, or `hostname:<name>` |
//! | process by name | `process:<node>\|comm=<name>` |
//! | process by PID | `process:<node>\|pid=<pid>\|uid=<uid>\|ns=<inode>` |
//! | container, service, user | `container:<node>\|name=<name>` |
//! | address of another host | `ip:<address>` |
//!
//! `<node>` is the GUID or else the name of this host. `<name>`s are percent-encoded.

use std::{fmt::Write, net::IpAddr};

use super::options::Grouping;
use crate::{functions::ProcessKey, host::Host, system};

/// What stands for a user that is not known.
const NO_USER: u32 = u32::MAX;

pub struct Ids<'a> {
    host: &'a Host,
    grouping: Grouping,
}

impl<'a> Ids<'a> {
    pub fn new(host: &'a Host, grouping: Grouping) -> Self {
        Self { host, grouping }
    }

    pub fn host(&self) -> String {
        let Host { name, machine_guid } = self.host;
        if !machine_guid.is_empty() {
            format!("netdata-machine-guid:{machine_guid}")
        } else if !name.is_empty() {
            format!("hostname:{name}")
        } else {
            "host:unknown".into()
        }
    }

    /// The actor of a process, which many processes may share. `container` is the name of the group that it belongs to.
    pub fn process(
        &self,
        process: ProcessKey,
        namespace: u64,
        name: &str,
        container: &str,
    ) -> String {
        let node = self.host.node();
        match self.grouping {
            Grouping::Name => format!("process:{node}|comm={}", encode(name)),
            Grouping::Container => format!("container:{node}|name={}", encode(container)),
            Grouping::Pid => {
                let ProcessKey { pid, uid } = process;
                let uid = system::shown_uid(uid).unwrap_or(NO_USER);
                format!("process:{node}|pid={pid}|uid={uid}|ns={namespace}")
            }
        }
    }

    pub fn endpoint(ip: IpAddr) -> String {
        format!("ip:{ip}")
    }
}

/// Percent-encoding with small digits. Letters and digits of ASCII and `-_.~` stay.
fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            encoded.push(byte.into());
        } else {
            let _ = write!(encoded, "%{byte:02x}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_these() {
        let host = |name: &str, guid: &str| Host {
            name: name.into(),
            machine_guid: guid.into(),
        };
        let guid = host("box", "aa-bb");
        let id = |grouping, uid| {
            let key = ProcessKey { pid: 7, uid };
            Ids::new(&guid, grouping).process(key, 42, "Web Content|é", "a/b.c")
        };
        assert_eq!(
            id(Grouping::Name, None),
            "process:aa-bb|comm=Web%20Content%7c%c3%a9"
        );
        assert_eq!(
            id(Grouping::Container, None),
            "container:aa-bb|name=a%2fb.c"
        );
        // Windows shows no number of a user
        let shown = system::shown_uid(Some(1000)).unwrap_or(NO_USER);
        assert_eq!(
            id(Grouping::Pid, Some(1000)),
            format!("process:aa-bb|pid=7|uid={shown}|ns=42")
        );
        assert_eq!(
            id(Grouping::Pid, None),
            "process:aa-bb|pid=7|uid=4294967295|ns=42"
        );
        assert_eq!(
            Ids::new(&guid, Grouping::Pid).host(),
            "netdata-machine-guid:aa-bb"
        );
        for (name, expected) in [("box", "hostname:box"), ("", "host:unknown")] {
            assert_eq!(Ids::new(&host(name, ""), Grouping::Pid).host(), expected);
        }
        assert_eq!(Ids::endpoint([192, 0, 2, 1].into()), "ip:192.0.2.1");
    }
}
