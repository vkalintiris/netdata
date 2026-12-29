// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdatacli mark-stale-nodes-ephemeral` and `remove-stale-node` (`commands.c`): a node that does not come back is
//! made ephemeral, and the second command takes it away too.

use std::sync::Arc;

use nd_metadata::{Label, Write};
use nd_model::{Host, HostError, HostFlags, Hosts, LabelSource};
use uuid::Uuid;

use super::super::cloud::Cloud;
use super::super::metadata::Metadata;
use crate::commands::{Command, Commands};
use crate::protocol::Answer;

const ALL: &str = "ALL_NODES";

/// What became of one node, with what the user is told about it.
enum Outcome {
    Done(String),
    /// Left as it is. The reason is told only when the user named the node.
    Kept(String),
    /// Somebody has it just now.
    Busy(String),
}

struct Removal {
    hosts: Arc<Hosts>,
    metadata: Arc<Metadata>,
    cloud: Cloud,
}

impl Removal {
    fn node(&self, host: &Arc<Host>, unregister: bool) -> Outcome {
        let name = format!(
            "Node '{}' (machine guid: {})",
            host.info().hostname,
            host.machine_guid_text
        );
        let online = || Outcome::Kept(format!("{name} is online - not changing it"));
        let busy = || Outcome::Busy(format!("{name} is busy - try again"));
        if host.is_localhost {
            return Outcome::Kept(format!("{name} is our localhost - not changing it"));
        }
        if unregister && host.flags().contains(HostFlags::PENDING_CONTEXT_LOAD) {
            return Outcome::Busy(format!("{name} is busy loading contexts - try again"));
        }
        if host.is_online() {
            return online();
        }
        let changed = host.set_ephemeral(true);
        // nothing stores what changes on an archived host, and a removed one is stored no more
        self.metadata.submit_or_log(vec![Write::HostLabel {
            host: host.machine_guid,
            label: Label {
                name: "_is_ephemeral".into(),
                value: "true".into(),
                source: LabelSource::CONFIG.bits(),
            },
        }]);
        if changed {
            self.cloud.nodes.host_changed_by_user(host);
        }
        if !unregister {
            return if changed {
                Outcome::Done(format!("{name} has been marked ephemeral"))
            } else {
                Outcome::Kept(format!("{name} is already ephemeral - not changing it"))
            };
        }
        // the hook of the removal unregisters it in the database
        match self.hosts.remove_host(host) {
            Ok(()) => {
                host.node_id.store(None);
                Outcome::Done(format!("{name} has been unregistered"))
            }
            Err(HostError::Online) => online(),
            Err(_) => busy(),
        }
    }

    /// The node of this machine or node id, else those of this host name.
    fn run(&self, wanted: &str, unregister: bool) -> String {
        if wanted.is_empty() {
            return "Please specify a machine or node UUID or hostname".into();
        }
        let by_id = self
            .hosts
            .all()
            .into_iter()
            .find(|host| &*host.machine_guid_text == wanted)
            .or_else(|| self.hosts.by_node_id(&Uuid::try_parse(wanted).ok()?));
        if let Some(host) = by_id {
            return match self.node(&host, unregister) {
                Outcome::Done(text) | Outcome::Kept(text) | Outcome::Busy(text) => text,
            };
        }

        let all = wanted == ALL;
        let (mut lines, mut done, mut busy) = (Vec::new(), 0, 0);
        for host in self.hosts.all() {
            if !all && &*host.info().hostname != wanted {
                continue;
            }
            match self.node(&host, unregister) {
                Outcome::Done(text) => {
                    done += 1;
                    lines.push(text);
                }
                Outcome::Busy(text) => {
                    busy += 1;
                    if !all {
                        lines.push(text);
                    }
                }
                Outcome::Kept(text) if !all => lines.push(text),
                Outcome::Kept(_) => {}
            }
        }
        let mut text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        if done == 0 && busy == 0 && text.is_empty() {
            text = if all {
                "No stale nodes found".into()
            } else {
                format!("No match for \"{wanted}\"")
            };
        } else if busy > 0 && all {
            let (s, are) = if busy == 1 { ("", "is") } else { ("s", "are") };
            text.push_str(&format!("{busy} node{s} {are} busy - try again"));
        }
        text
    }
}

pub fn start(commands: &Commands, hosts: &Arc<Hosts>, metadata: &Arc<Metadata>, cloud: &Cloud) {
    for (command, unregister) in [
        (Command::MarkStaleNodesEphemeral, false),
        (Command::RemoveStaleNode, true),
    ] {
        let removal = Removal {
            hosts: hosts.clone(),
            metadata: metadata.clone(),
            cloud: cloud.clone(),
        };
        commands.on(command, move |wanted| {
            Answer::ok(removal.run(wanted, unregister))
        });
    }
}
