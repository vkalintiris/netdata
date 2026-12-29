// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/nodes.rs at 5e09cda807. Changed: `Node` is public, the daemon gives it; a node is found without a look at all of them.
//! The nodes of the Agent as they are at one run of the rules.
use netdata_alert_rules::query::Labels;
use std::collections::HashMap;
use uuid::Uuid;

pub(crate) const HOST_ID: &str = "netdata_host_id";
pub(crate) const HOST_NAME: &str = "netdata_host_name";

#[derive(Clone, Debug, Default)]
pub struct Node {
    /// The machine GUID, as it is in the label `netdata_host_id`.
    pub guid: String,
    pub name: String,
    /// Alerts are not switched off for it.
    pub has_health: bool,
    /// Its alerts are evaluated now: it is online and its data is complete.
    pub runs: bool,
    /// None while it is offline.
    pub online_since_ms: Option<i64>,
    /// Netdata Cloud knows it.
    pub is_in_cloud: bool,
}

/// The first one is the Agent's own.
pub(crate) struct Nodes {
    nodes: Vec<Node>,
    by_guid: HashMap<String, usize>,
    /// None for a name that several nodes have.
    by_name: HashMap<String, Option<usize>>,
}

/// Whom the labels of an alert name.
#[derive(Debug)]
pub(crate) enum Named<'a> {
    Node(&'a Node),
    /// One that is not there any more.
    Gone,
    /// Several nodes have this name.
    Unclear,
    Nobody,
}

impl Nodes {
    pub(crate) fn new(nodes: Vec<Node>) -> Self {
        let mut by_guid = HashMap::new();
        let mut by_name = HashMap::new();
        for (at, node) in nodes.iter().enumerate() {
            by_guid.entry(node.guid.clone()).or_insert(at);
            by_name
                .entry(node.name.clone())
                .and_modify(|one| *one = None)
                .or_insert(Some(at));
        }
        Self {
            nodes,
            by_guid,
            by_name,
        }
    }

    pub(crate) fn own(&self) -> &Node {
        &self.nodes[0]
    }

    fn at(&self, at: usize) -> Option<&Node> {
        self.nodes.get(at)
    }

    pub(crate) fn in_cloud(&self) -> impl Iterator<Item = Uuid> + '_ {
        let nodes = self.nodes.iter().filter(|node| node.is_in_cloud);
        nodes.filter_map(|node| Uuid::parse_str(&node.guid).ok())
    }

    pub(crate) fn is_only_one(&self) -> bool {
        self.nodes.len() == 1
    }

    pub(crate) fn runs(&self, guid: &[u8]) -> bool {
        let guid = std::str::from_utf8(guid).ok();
        let at = guid.and_then(|guid| self.by_guid.get(guid));
        at.and_then(|&at| self.at(at)).is_some_and(|node| node.runs)
    }

    pub(crate) fn named(&self, labels: &Labels) -> Named<'_> {
        let label = |name: &str| labels.iter().find(|label| label.0 == name);
        if let Some((_, guid)) = label(HOST_ID) {
            let node = self.by_guid.get(guid).and_then(|&at| self.at(at));
            return node.map_or(Named::Gone, Named::Node);
        }
        let Some((_, name)) = label(HOST_NAME) else {
            return Named::Nobody;
        };
        match self.by_name.get(name) {
            None => Named::Gone,
            Some(&at) => at
                .and_then(|at| self.at(at))
                .map_or(Named::Unclear, Named::Node),
        }
    }
}
