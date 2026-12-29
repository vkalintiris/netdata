// SPDX-License-Identifier: GPL-3.0-or-later
//! Actors, links and detail rows from one look at the hosts.

use std::collections::{HashMap, HashSet};

use nd_base::Seconds;
use nd_model::{IngestStatus, IngestType, LabelSource};
use nd_stream_proto::path::PathEntry;
use uuid::Uuid;

use crate::nodes::Node;
use crate::{Stop, Stopped};

/// The most agents of one path that make relations between actors.
const MAX_PATH: usize = 128;

#[derive(Default)]
pub(super) struct Actor {
    pub id: String,
    pub kind: &'static str,
    /// None for an agent that is only known from a stream path.
    pub node: Option<usize>,
    pub machine_guid: String,
    pub node_id: String,
    pub hostname: String,
    pub severity: &'static str,
    pub ephemerality: &'static str,
    pub ingest_status: &'static str,
    pub stream_status: &'static str,
    pub ml_status: &'static str,
    pub agent_name: String,
    pub agent_version: String,
    pub health_status: &'static str,
    pub os_name: String,
    pub architecture: String,
    pub cpu_count: String,
    pub child_count: u64,
    pub retained_node_count: u64,
    pub alerts: crate::Alerts,
}

pub(super) struct Label {
    pub actor: usize,
    pub key: String,
    pub value: String,
    pub source: &'static str,
    pub kind: &'static str,
}

#[derive(Default)]
pub(super) struct Link {
    pub src: usize,
    pub dst: usize,
    pub kind: &'static str,
    pub state: &'static str,
    pub port_name: String,
    /// Microseconds, as all times here.
    pub discovered_at: u64,
    pub last_seen: u64,
    pub hops: i16,
    pub connections: u32,
    pub replication_instances: u32,
    pub replication_completion: f64,
    pub collected_metrics: u64,
    pub collected_instances: u64,
    pub collected_contexts: u64,
}

pub(super) struct PathRow {
    pub actor: usize,
    pub path_actor: usize,
    pub path_index: usize,
    pub entry: PathEntry,
    pub since: u64,
    pub first_time: u64,
}

pub(super) struct Retention {
    pub actor: usize,
    pub observer: usize,
    pub status: &'static str,
    pub from: u64,
    pub to: u64,
    pub metrics: u64,
    pub instances: u64,
    pub contexts: u64,
}

pub(super) struct Inbound {
    pub parent: usize,
    pub child: usize,
    pub source: Option<usize>,
    pub received_type: &'static str,
    pub ingest_status: &'static str,
    pub hops: i16,
    pub collected: [u64; 3],
    pub replication_completion: f64,
    pub ingest_age: u64,
    pub ssl: &'static str,
    pub alerts: crate::Alerts,
}

pub(super) struct Outbound {
    pub sender: usize,
    pub node: usize,
    pub destination: usize,
    pub stream_status: &'static str,
    pub stream_age: u64,
    pub hops: i16,
    pub ssl: &'static str,
    pub compression: &'static str,
    pub collected: [u64; 3],
    pub replication_instances: u32,
    pub replication_completion: f64,
}

/// How an agent came to have the data of a node.
#[derive(Clone, Copy)]
struct Descendant {
    node: usize,
    kind: &'static str,
    /// The node itself sent it, without another agent between.
    direct: bool,
    via: Option<Uuid>,
}

#[derive(Default)]
pub(super) struct Graph {
    pub actors: Vec<Actor>,
    pub labels: Vec<Label>,
    pub links: Vec<Link>,
    pub path: Vec<PathRow>,
    pub retention: Vec<Retention>,
    pub inbound: Vec<Inbound>,
    pub outbound: Vec<Outbound>,
    /// Actors by machine GUID.
    by_guid: HashMap<Uuid, usize>,
    linked: HashSet<(usize, usize, &'static str)>,
}

fn microseconds(seconds: Seconds) -> u64 {
    u64::try_from(seconds)
        .unwrap_or(0)
        .saturating_mul(1_000_000)
}

fn first_of(times: [Seconds; 3]) -> u64 {
    microseconds(times.into_iter().find(|t| *t != 0).unwrap_or(0))
}

/// The agents of the stored path from `from` on, without unknown ones. A whole path that has entries but not us gets us
/// at its end, as it has when this agent sends it.
fn path_ids(node: &Node, from: usize, max: usize, local: Uuid) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = node
        .path
        .iter()
        .skip(from)
        .take(max)
        .map(|entry| entry.host_id)
        .filter(|id| !id.is_nil())
        .collect();
    if from == 0 && !ids.is_empty() && ids.len() < max && !ids.contains(&local) {
        ids.push(local);
    }
    ids
}

fn label_source(source: LabelSource) -> &'static str {
    [
        (LabelSource::K8S, "k8s"),
        (LabelSource::ACLK, "aclk"),
        (LabelSource::CONFIG, "config"),
        (LabelSource::AUTO, "auto"),
    ]
    .into_iter()
    .find_map(|(flag, name)| source.contains(flag).then_some(name))
    .unwrap_or("unknown")
}

fn ssl(tls: bool) -> &'static str {
    if tls { "SSL" } else { "PLAIN" }
}

impl Graph {
    pub fn build(
        nodes: &[Node],
        now: u64,
        started: Seconds,
        stop: Stop<'_>,
    ) -> Result<Self, Stopped> {
        let mut graph = Self::default();
        let Some((local_at, local)) = nodes.iter().enumerate().find(|(_, n)| n.host.is_localhost)
        else {
            return Ok(graph);
        };
        let us = local.guid();

        let mut children: HashMap<Uuid, u64> = HashMap::new();
        let mut descendants: HashMap<Uuid, Vec<Descendant>> = HashMap::new();
        for (at, node) in nodes.iter().enumerate() {
            if stop() {
                return Err(Stopped);
            }
            for id in path_ids(node, 1, MAX_PATH, us) {
                *children.entry(id).or_default() += 1;
            }
            if node.is_virtual() {
                continue;
            }
            let ids = path_ids(node, 0, MAX_PATH, us);
            let mut via = None;
            for id in ids {
                if id != us {
                    descendants.entry(id).or_default().push(Descendant {
                        node: at,
                        kind: "streaming",
                        direct: via.is_none(),
                        via,
                    });
                }
                via = Some(id);
            }
        }

        // what this agent has is known better than from the paths
        let mut live = 0;
        let ours = descendants.entry(us).or_default();
        for (at, node) in nodes.iter().enumerate() {
            if node.host.is_localhost {
                continue;
            }
            let kind = if node.is_virtual() {
                "virtual"
            } else if node.status.ingest_type == IngestType::Child
                && matches!(
                    node.status.ingest,
                    IngestStatus::Online | IngestStatus::Replicating
                )
            {
                live += 1;
                "streaming"
            } else {
                "stale"
            };
            ours.push(Descendant {
                node: at,
                kind,
                direct: true,
                via: None,
            });
        }
        if live > 0 || children.contains_key(&us) {
            children.insert(us, live);
        }

        let retained = nodes.iter().filter(|n| n.has_retention()).count() as u64;
        for (at, node) in nodes.iter().enumerate() {
            if stop() {
                return Err(Stopped);
            }
            graph.add_node(at, node, &children, retained);
        }
        for node in nodes {
            for entry in node.path.iter().skip(1) {
                graph.add_stranger(entry, us);
            }
        }

        graph.add_links(nodes, us, now, stop)?;
        graph.add_details(nodes, local, now, started, stop)?;
        graph.add_inbound(nodes, &descendants, now, stop)?;
        graph.add_outbound(nodes, local_at, us, now, stop)?;
        Ok(graph)
    }

    fn add_node(&mut self, at: usize, node: &Node, children: &HashMap<Uuid, u64>, retained: u64) {
        let child_count = children.get(&node.guid()).copied().unwrap_or(0);
        let kind = if node.is_virtual() {
            "vnode"
        } else if !node.host.is_localhost && node.status.ingest == IngestStatus::Archived {
            "stale"
        } else if child_count > 0 {
            "parent"
        } else {
            "child"
        };
        let labels = node.host.labels();
        let label = |name| labels.get(name).map_or("", |v| &**v).to_owned();
        let actor = Actor {
            id: format!("netdata-machine-guid:{}", node.guid()),
            kind,
            node: Some(at),
            machine_guid: node.guid().to_string(),
            node_id: node.node_id().map_or_else(String::new, |id| id.to_string()),
            hostname: node.info.hostname.to_string(),
            severity: node.severity(),
            ephemerality: if node.info.ephemeral {
                "ephemeral"
            } else {
                "permanent"
            },
            ingest_status: node.status.ingest.name(),
            stream_status: node.outbound.status,
            ml_status: node.ml_status(),
            agent_name: node.info.program_name.to_string(),
            agent_version: node.info.program_version.to_string(),
            health_status: node.health_status(),
            os_name: label("_os_name"),
            architecture: label("_architecture"),
            cpu_count: label("_system_cores"),
            child_count,
            retained_node_count: if node.host.is_localhost { retained } else { 0 },
            alerts: node.alerts(),
        };
        let index = self.add_actor(node.guid(), actor);
        for found in labels.iter() {
            self.add_label(
                index,
                &found.name,
                &found.value,
                label_source(found.source),
                "host_label",
            );
        }
    }

    /// An agent further up, which is only known because a path goes through it.
    fn add_stranger(&mut self, entry: &PathEntry, us: Uuid) {
        let guid = entry.host_id;
        if guid == us || guid.is_nil() || self.by_guid.contains_key(&guid) {
            return;
        }
        let actor = Actor {
            id: format!("netdata-machine-guid:{guid}"),
            kind: "parent",
            machine_guid: guid.to_string(),
            node_id: Some(entry.node_id)
                .filter(|id| !id.is_nil())
                .map_or_else(String::new, |id| id.to_string()),
            hostname: entry.hostname.clone(),
            severity: "normal",
            ephemerality: "permanent",
            ingest_status: "unknown",
            stream_status: "unknown",
            ml_status: "unknown",
            health_status: "unknown",
            ..Actor::default()
        };
        self.add_actor(guid, actor);
    }

    /// Adds the actor with its labels of the columns. Host labels follow from the caller.
    fn add_actor(&mut self, guid: Uuid, actor: Actor) -> usize {
        let index = self.actors.len();
        let texts = [
            ("display_name", actor.hostname.as_str(), "identity"),
            ("hostname", &actor.hostname, "identity"),
            ("machine_guid", &actor.machine_guid, "identity"),
            ("node_id", &actor.node_id, "identity"),
            ("type", actor.kind, "metadata"),
            ("severity", actor.severity, "status"),
            ("ephemerality", actor.ephemerality, "metadata"),
            ("ingest_status", actor.ingest_status, "status"),
            ("stream_status", actor.stream_status, "status"),
            ("ml_status", actor.ml_status, "status"),
            ("agent_name", &actor.agent_name, "metadata"),
            ("agent_version", &actor.agent_version, "metadata"),
            ("health_status", actor.health_status, "status"),
            ("os_name", &actor.os_name, "system"),
            ("architecture", &actor.architecture, "system"),
            ("cpu_count", &actor.cpu_count, "system"),
        ];
        for (key, value, kind) in texts {
            self.add_label(index, key, value, "producer", kind);
        }
        for (key, value) in [
            ("child_count", actor.child_count),
            ("retained_node_count", actor.retained_node_count),
            ("health_critical", actor.alerts.critical),
            ("health_warning", actor.alerts.warning),
            ("health_clear", actor.alerts.clear),
        ] {
            self.add_label(index, key, &value.to_string(), "producer", "metric");
        }
        self.by_guid.insert(guid, index);
        self.actors.push(actor);
        index
    }

    fn add_label(
        &mut self,
        actor: usize,
        key: &str,
        value: &str,
        source: &'static str,
        kind: &'static str,
    ) {
        if key.is_empty() || value.is_empty() {
            return;
        }
        self.labels.push(Label {
            actor,
            key: key.to_owned(),
            value: value.to_owned(),
            source,
            kind,
        });
    }

    fn actor_of(&self, guid: Uuid) -> Option<usize> {
        self.by_guid.get(&guid).copied()
    }

    /// The first link of a kind between two actors wins.
    fn add_link(&mut self, link: Link) {
        if self.linked.insert((link.src, link.dst, link.kind)) {
            self.links.push(link);
        }
    }

    fn add_links(
        &mut self,
        nodes: &[Node],
        us: Uuid,
        now: u64,
        stop: Stop<'_>,
    ) -> Result<(), Stopped> {
        // what brings each node here
        for node in nodes.iter().filter(|n| !n.host.is_localhost) {
            if stop() {
                return Err(Stopped);
            }
            let next = path_ids(node, 0, 2, us);
            let (target, kind) = match next.get(1) {
                _ if node.is_virtual() => (us, "virtual"),
                Some(next) => (*next, "streaming"),
                None => (us, "stale"),
            };
            let (Some(src), Some(dst)) = (self.actor_of(node.guid()), self.actor_of(target)) else {
                continue;
            };
            let mut link = Link {
                src,
                dst,
                kind,
                state: node.status.ingest.name(),
                port_name: node.info.hostname.to_string(),
                discovered_at: microseconds(node.status.since),
                last_seen: now,
                hops: node.status.hops,
                ..Link::default()
            };
            if kind != "virtual" {
                let data = &node.status.data;
                link.connections = node.inbound.connections;
                link.replication_instances = node.inbound.replicating;
                link.replication_completion = node.inbound.completion;
                link.collected_metrics = data.collected_metrics;
                link.collected_instances = data.collected_instances;
                link.collected_contexts = data.collected_contexts;
            }
            self.add_link(link);
        }
        // and what the paths say about the agents above
        for node in nodes {
            if stop() {
                return Err(Stopped);
            }
            let mut before: Option<(usize, &PathEntry)> = None;
            for entry in &node.path {
                let actor = self.actor_of(entry.host_id);
                if let (Some((src, from)), Some(dst)) = (before, actor) {
                    let discovered = [from.first_time, from.since];
                    self.add_link(Link {
                        src,
                        dst,
                        kind: "streaming",
                        state: "online",
                        port_name: from.hostname.clone(),
                        discovered_at: microseconds(
                            discovered.into_iter().find(|t| *t != 0).unwrap_or(0),
                        ),
                        last_seen: microseconds(if entry.since != 0 {
                            entry.since
                        } else {
                            from.since
                        }),
                        ..Link::default()
                    });
                }
                before = actor.map(|actor| (actor, entry));
            }
        }
        Ok(())
    }

    /// The stream path and the retention of every node.
    fn add_details(
        &mut self,
        nodes: &[Node],
        local: &Node,
        now: u64,
        started: Seconds,
        stop: Stop<'_>,
    ) -> Result<(), Stopped> {
        let us = local.guid();
        let observer = self.actor_of(us).unwrap_or(0);
        for index in 0..self.actors.len() {
            if stop() {
                return Err(Stopped);
            }
            let Some(node) = self
                .actors
                .get(index)
                .and_then(|a| a.node)
                .and_then(|at| nodes.get(at))
            else {
                continue;
            };
            let status = &node.status;
            let since = first_of([status.since, node.outbound.since, status.first_time]);
            let since = if since == 0 {
                microseconds(started)
            } else {
                since
            };
            let first = first_of([status.first_time, status.since, node.outbound.since]);
            let first = if first == 0 {
                microseconds(started)
            } else {
                first
            };

            let mut seen_us = false;
            for (path_index, entry) in node.path.iter().enumerate() {
                seen_us |= entry.host_id == us;
                let own = |time: Seconds, otherwise: u64| match microseconds(time) {
                    0 => otherwise,
                    time => time,
                };
                self.path.push(PathRow {
                    actor: index,
                    path_actor: self.actor_of(entry.host_id).unwrap_or(index),
                    path_index,
                    since: own(entry.since, since),
                    first_time: own(entry.first_time, first),
                    entry: entry.clone(),
                });
            }
            // a path always ends here, or is only the node itself
            let added = if node.path.is_empty() {
                Some((
                    index,
                    node,
                    self.actors.get(index).map(|a| a.hostname.clone()),
                ))
            } else if seen_us {
                None
            } else {
                Some((observer, local, Some(local.info.hostname.to_string())))
            };
            if let Some((path_actor, of, hostname)) = added {
                let entry = PathEntry {
                    hostname: hostname.unwrap_or_default(),
                    host_id: of.guid(),
                    node_id: of.node_id().unwrap_or_default(),
                    hops: status.hops,
                    ..PathEntry::default()
                };
                self.path.push(PathRow {
                    actor: index,
                    path_actor,
                    path_index: node.path.len(),
                    entry,
                    since,
                    first_time: first,
                });
            }

            if node.has_retention() {
                let from = match microseconds(status.first_time) {
                    0 if node.has_counts() => first,
                    from => from,
                };
                let to = match microseconds(status.last_time) {
                    0 if node.has_counts() => now - now % 1_000_000,
                    to => to,
                };
                self.retention.push(Retention {
                    actor: index,
                    observer,
                    status: if status.is_database_online {
                        "online"
                    } else {
                        "initializing"
                    },
                    from,
                    to,
                    metrics: status.data.metrics,
                    instances: status.data.instances,
                    contexts: status.data.contexts,
                });
            }
        }
        Ok(())
    }

    /// What each parent received.
    fn add_inbound(
        &mut self,
        nodes: &[Node],
        descendants: &HashMap<Uuid, Vec<Descendant>>,
        now: u64,
        stop: Stop<'_>,
    ) -> Result<(), Stopped> {
        let now = i64::try_from(now / 1_000_000).unwrap_or(i64::MAX);
        for (parent, actor) in self.actors.iter().enumerate() {
            let Some(own) = actor.node.and_then(|at| nodes.get(at)) else {
                continue;
            };
            if actor.child_count == 0 {
                continue;
            }
            for found in descendants.get(&own.guid()).into_iter().flatten() {
                if stop() {
                    return Err(Stopped);
                }
                let Some(node) = nodes.get(found.node) else {
                    continue;
                };
                let Some(child) = self.actor_of(node.guid()).filter(|child| *child != parent)
                else {
                    continue;
                };
                let data = &node.status.data;
                self.inbound.push(Inbound {
                    parent,
                    child,
                    source: if found.direct {
                        Some(child)
                    } else {
                        found.via.and_then(|via| self.by_guid.get(&via).copied())
                    },
                    received_type: found.kind,
                    ingest_status: node.status.ingest.name(),
                    hops: node.status.hops,
                    collected: [
                        data.collected_metrics,
                        data.collected_instances,
                        data.collected_contexts,
                    ],
                    replication_completion: node.inbound.completion,
                    ingest_age: u64::try_from(now.saturating_sub(node.status.since)).unwrap_or(0),
                    ssl: ssl(node.inbound.tls),
                    alerts: node.alerts(),
                });
            }
        }
        Ok(())
    }

    /// The nodes that this agent sends on, by their paths.
    fn add_outbound(
        &mut self,
        nodes: &[Node],
        local_at: usize,
        us: Uuid,
        now: u64,
        stop: Stop<'_>,
    ) -> Result<(), Stopped> {
        let now = i64::try_from(now / 1_000_000).unwrap_or(i64::MAX);
        let Some(sender) = self.actor_of(us) else {
            return Ok(());
        };
        for (index, actor) in self.actors.iter().enumerate() {
            if stop() {
                return Err(Stopped);
            }
            let Some(node) = actor.node.and_then(|at| nodes.get(at)) else {
                continue;
            };
            // a virtual node goes where we go
            let path_of = if node.is_virtual() {
                nodes.get(local_at).unwrap_or(node)
            } else {
                node
            };
            let ids = path_ids(path_of, 0, MAX_PATH, us);
            let next = ids.iter().skip_while(|id| **id != us).nth(1);
            let Some(destination) = next.and_then(|id| self.actor_of(*id)) else {
                continue;
            };
            let sent = &node.outbound;
            let data = &node.status.data;
            let or = |collected: u64, stored: u64| {
                if collected != 0 { collected } else { stored }
            };
            self.outbound.push(Outbound {
                sender,
                node: index,
                destination,
                stream_status: sent.status,
                stream_age: u64::try_from(now.saturating_sub(sent.since)).unwrap_or(0),
                hops: sent.hops,
                ssl: ssl(sent.tls),
                compression: if sent.compression {
                    "COMPRESSED"
                } else {
                    "UNCOMPRESSED"
                },
                collected: [
                    or(data.collected_metrics, data.metrics),
                    or(data.collected_instances, data.instances),
                    or(data.collected_contexts, data.contexts),
                ],
                replication_instances: node.inbound.replicating,
                replication_completion: node.inbound.completion,
            });
        }
        Ok(())
    }
}
