// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/nodes.rs at 5e09cda807. Changed: `Node` is public, the daemon gives it.
//! The nodes of the Agent as they are at one run of the rules.
use netdata_alert_rules::query::Labels;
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
pub(crate) struct Nodes(Vec<Node>);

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
        Self(nodes)
    }

    pub(crate) fn own(&self) -> &Node {
        &self.0[0]
    }

    pub(crate) fn in_cloud(&self) -> impl Iterator<Item = Uuid> + '_ {
        let nodes = self.0.iter().filter(|node| node.is_in_cloud);
        nodes.filter_map(|node| Uuid::parse_str(&node.guid).ok())
    }

    pub(crate) fn is_only_one(&self) -> bool {
        self.0.len() == 1
    }

    pub(crate) fn runs(&self, guid: &[u8]) -> bool {
        self.0
            .iter()
            .any(|node| node.runs && node.guid.as_bytes() == guid)
    }

    pub(crate) fn named(&self, labels: &Labels) -> Named<'_> {
        let label = |name: &str| labels.iter().find(|label| label.0 == name);
        if let Some((_, guid)) = label(HOST_ID) {
            let node = self.0.iter().find(|node| node.guid == *guid);
            return node.map_or(Named::Gone, Named::Node);
        }
        let Some((_, name)) = label(HOST_NAME) else {
            return Named::Nobody;
        };
        let mut nodes = self.0.iter().filter(|node| node.name == *name);
        match (nodes.next(), nodes.next()) {
            (None, _) => Named::Gone,
            (Some(node), None) => Named::Node(node),
            _ => Named::Unclear,
        }
    }
}
