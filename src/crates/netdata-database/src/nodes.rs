// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdata-meta.db`: the nodes, with their system information, their labels, and what Netdata Cloud knows them by.
//!
//! `host` has the nodes. `node_instance` has the claim of this Agent and the id that Cloud gave the node: a trigger makes its row when
//! the node is stored, or the claim does. The start of the Agent deletes what is left of a node without charts.
use crate::{charts::Label, failure::Failure, loose, meta::Meta, told, work::Work};
use rusqlite::{Row, params, types::ValueRef};
use std::ffi::CString;

/// A node as it is stored. The texts are bytes, since children send them. One that is `None` becomes the default of its column, and
/// without a hostname nothing is stored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Node<'a> {
    pub uuid: &'a [u8; 16],
    pub hostname: Option<&'a [u8]>,
    pub registry_hostname: Option<&'a [u8]>,
    pub os: Option<&'a [u8]>,
    pub timezone: Option<&'a [u8]>,
    pub abbrev_timezone: Option<&'a [u8]>,
    pub program_name: Option<&'a [u8]>,
    pub program_version: Option<&'a [u8]>,
    /// In seconds.
    pub update_every: i64,
    /// In seconds.
    pub utc_offset: i64,
    /// How many Agents are between the node and this one: 0 for the own node.
    pub hops: i64,
    pub memory_mode: i64,
    pub entries: i64,
    pub has_health: bool,
    pub last_connected_s: i64,
}

/// A node that was stored by an earlier run. The texts end where C ends them, at the first zero.
#[derive(Debug, Default, PartialEq)]
pub struct ArchivedNode {
    pub uuid: [u8; 16],
    pub hostname: Option<CString>,
    pub registry_hostname: Option<CString>,
    pub os: Option<CString>,
    pub timezone: Option<CString>,
    pub abbrev_timezone: Option<CString>,
    pub program_name: Option<CString>,
    pub program_version: Option<CString>,
    pub update_every: i64,
    pub utc_offset: i64,
    pub hops: i64,
    pub entries: i64,
    pub last_connected_s: i64,
    pub is_ephemeral: bool,
    /// Whether Cloud has given it an id.
    pub is_registered: bool,
    /// Its system information: keys and values.
    pub info: Vec<(CString, CString)>,
    /// Its labels: keys, values and who set them.
    pub labels: Vec<(CString, CString, i64)>,
}

impl ArchivedNode {
    fn read(uuid: [u8; 16], row: &Row<'_>) -> Self {
        let [
            hostname,
            registry_hostname,
            os,
            timezone,
            abbrev_timezone,
            program_name,
            program_version,
        ] = [1, 2, 3, 4, 5, 6, 7].map(|column| text_of_c(row, column));
        Self {
            uuid,
            hostname,
            registry_hostname,
            os,
            timezone,
            abbrev_timezone,
            program_name,
            program_version,
            update_every: loose::integer(row, 8),
            utc_offset: loose::integer(row, 9),
            hops: loose::integer(row, 10),
            entries: loose::integer(row, 11),
            last_connected_s: loose::integer(row, 12),
            is_ephemeral: loose::integer(row, 13) != 0,
            is_registered: loose::integer(row, 14) != 0,
            info: Vec::new(),
            labels: Vec::new(),
        }
    }

    fn read_info_and_labels(&mut self, work: &Work<'_>) -> Result<(), Failure> {
        let pair = |row: &Row<'_>| Some((text_of_c(row, 0)?, text_of_c(row, 1)?));
        work.each(
            "SELECT system_key, system_value FROM host_info WHERE host_id = ? \
             AND system_key IS NOT NULL AND system_value IS NOT NULL",
            [self.uuid],
            |row| {
                self.info.extend(pair(row));
                true
            },
        )?;
        work.each(
            "SELECT label_key, label_value, source_type FROM host_label WHERE host_id = ? \
             AND label_key IS NOT NULL AND label_value IS NOT NULL",
            [self.uuid],
            |row| {
                let label = pair(row).map(|(key, value)| (key, value, loose::integer(row, 2)));
                self.labels.extend(label);
                true
            },
        )
    }
}

fn text(bytes: Option<&[u8]>) -> ValueRef<'_> {
    bytes.map_or(ValueRef::Null, ValueRef::Text)
}

fn text_of_c(row: &Row<'_>, column: usize) -> Option<CString> {
    loose::text_of_c(row, column).and_then(|text| CString::new(text).ok())
}

fn store_label(
    work: &Work<'_>,
    node: &[u8; 16],
    label: &Label<'_>,
    now_s: i64,
) -> Result<(), Failure> {
    work.run(
        "INSERT INTO host_label (host_id, source_type, label_key, label_value, date_created) VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT (host_id, label_key) DO UPDATE SET source_type = excluded.source_type, \
         label_value = excluded.label_value, date_created = excluded.date_created",
        params![
            node,
            label.source,
            text(label.key),
            text(label.value),
            now_s
        ],
    )
}

impl Meta {
    /// Stores a node in place of its earlier row.
    pub fn store_node(&self, node: &Node<'_>) -> Result<(), Failure> {
        self.write(|work| {
            // REPLACE is also what puts the default of a column in place of NULL
            work.run(
                "INSERT OR REPLACE INTO host (host_id, hostname, registry_hostname, update_every, os, timezone, tags, hops, \
                 memory_mode, abbrev_timezone, utc_offset, program_name, program_version, entries, health_enabled, \
                 last_connected) VALUES (?, ?, ?, ?, ?, ?, '', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    node.uuid,
                    text(node.hostname),
                    text(node.registry_hostname),
                    node.update_every,
                    text(node.os),
                    text(node.timezone),
                    node.hops,
                    node.memory_mode,
                    text(node.abbrev_timezone),
                    node.utc_offset,
                    text(node.program_name),
                    text(node.program_version),
                    node.entries,
                    node.has_health,
                    node.last_connected_s,
                ],
            )
        })
    }

    /// Stores the system information of a node: keys and values. Other keys that it has stay.
    pub fn store_node_info(
        &self,
        node: &[u8; 16],
        info: &[(&[u8], &[u8])],
        now_s: i64,
    ) -> Result<(), Failure> {
        self.write(|work| {
            info.iter().try_for_each(|&(key, value)| {
                work.run(
                    "INSERT OR REPLACE INTO host_info (host_id, system_key, system_value, date_created) VALUES (?, ?, ?, ?)",
                    params![node, ValueRef::Text(key), ValueRef::Text(value), now_s],
                )
            })
        })
    }

    /// Stores these labels of a node in place of all that it has.
    pub fn store_node_labels(
        &self,
        node: &[u8; 16],
        labels: &[Label<'_>],
        now_s: i64,
    ) -> Result<(), Failure> {
        self.write(|work| {
            work.run("DELETE FROM host_label WHERE host_id = ?", [node])?;
            let mut labels = labels.iter();
            labels.try_for_each(|label| store_label(work, node, label, now_s))
        })
    }

    /// Stores one label of a node. The others stay.
    pub fn store_node_label(
        &self,
        node: &[u8; 16],
        label: &Label<'_>,
        now_s: i64,
    ) -> Result<(), Failure> {
        self.write(|work| store_label(work, node, label, now_s))
    }

    /// Stores with a node the claim of this Agent, `None` if it has none.
    pub fn store_claim(
        &self,
        node: &[u8; 16],
        claim: Option<&[u8; 16]>,
        now_s: i64,
    ) -> Result<(), Failure> {
        self.write(|work| {
            work.run(
                "INSERT INTO node_instance (host_id, claim_id, date_created) VALUES (?, ?, ?) \
                 ON CONFLICT(host_id) DO UPDATE SET claim_id = excluded.claim_id",
                params![node, claim, now_s],
            )
        })
    }

    /// Stores the id that Cloud gave a node. Nothing is stored for a node that has no row yet.
    pub fn set_node_id(&self, node: &[u8; 16], id: &[u8; 16]) -> Result<(), Failure> {
        let sql = "UPDATE node_instance SET node_id = ? WHERE host_id = ?";
        self.write(|work| work.run(sql, [id, node]))
    }

    /// Takes the ids of Cloud away from **all** nodes, when the own node was stored with another claim than this one, or when there is
    /// no claim any more. So it comes before [`Meta::store_claim`].
    pub fn forget_node_ids(&self, own: &[u8; 16], claim: Option<&[u8; 16]>) -> Result<(), Failure> {
        self.write(|work| {
            work.run(
                "UPDATE node_instance SET node_id = NULL WHERE EXISTS \
                 (SELECT host_id FROM node_instance WHERE host_id = ?1 AND (?2 IS NULL OR claim_id <> ?2))",
                params![own, claim],
            )
        })
    }

    /// Takes the id of Cloud away from a node, and has it look as one that was here long ago: if it is ephemeral, the next start leaves
    /// it out.
    pub fn unregister_node(&self, node: &[u8; 16]) -> Result<(), Failure> {
        self.write(|work| {
            work.run(
                "UPDATE node_instance SET node_id = NULL WHERE host_id = ?",
                [node],
            )?;
            work.run(
                "UPDATE host SET last_connected = 1 WHERE host_id = ?",
                [node],
            )
        })
    }

    /// Makes this the only own node. Another one is that of an earlier machine GUID, and becomes a child.
    pub fn own_node(&self, node: &[u8; 16]) -> Result<(), Failure> {
        self.write(|work| {
            work.run(
                "UPDATE host SET hops = 1 WHERE hops = 0 AND host_id <> ?",
                [node],
            )?;
            work.run(
                "DELETE FROM node_instance WHERE host_id NOT IN (SELECT host_id FROM host)",
                [],
            )
        })
    }

    /// The id that Cloud gave a node, if there is one.
    pub fn node_id(&self, node: &[u8; 16]) -> Result<Option<[u8; 16]>, Failure> {
        let mut id = None;
        let sql = "SELECT node_id FROM node_instance WHERE host_id = ?";
        self.read(|work| {
            work.each(sql, [node], |row| {
                id = loose::uuid(row, 0);
                true
            })
        })?;
        Ok(id)
    }

    /// Gives all nodes but the own one to `visit`. A failure ends this early or leaves out information or labels of a node, but the
    /// nodes that could be read come.
    ///
    /// Nothing is held while `visit` runs: C makes the node there, and asks for its id.
    pub fn archived_nodes(&self, mut visit: impl FnMut(&ArchivedNode)) -> Result<(), Failure> {
        let mut nodes = Vec::new();
        let mut result = self.read(|work| {
            work.each(
                "SELECT h.host_id, h.hostname, h.registry_hostname, h.os, h.timezone, h.abbrev_timezone, h.program_name, \
                 h.program_version, IFNULL(h.update_every, 1), h.utc_offset, h.hops, h.entries, h.last_connected, \
                 CASE WHEN hl.label_value = 'true' THEN 1 ELSE 0 END, CASE WHEN ni.node_id IS NULL THEN 0 ELSE 1 END \
                 FROM host h LEFT JOIN host_label hl ON hl.host_id = h.host_id AND hl.label_key = '_is_ephemeral' \
                 LEFT JOIN node_instance ni ON ni.host_id = h.host_id WHERE h.hops > 0",
                [],
                |row| {
                    match loose::uuid(row, 0) {
                        Some(uuid) => nodes.push(ArchivedNode::read(uuid, row)),
                        None => told::error(
                            "Skipping archived host: host_id column is not a valid 16-byte UUID blob. Possible DB corruption.",
                        ),
                    }
                    true
                },
            )
        });
        for mut node in nodes {
            result = result.and(self.read(|work| node.read_info_and_labels(work)));
            visit(&node);
        }
        result
    }

    /// Gives all nodes that have an id of Cloud to `visit`, first the node and then its id. As [`Meta::archived_nodes`], also when it
    /// fails.
    pub fn node_ids(&self, mut visit: impl FnMut(&[u8; 16], &[u8; 16])) -> Result<(), Failure> {
        let mut ids = Vec::new();
        let result = self.read(|work| {
            work.each(
                "SELECT ni.host_id, ni.node_id FROM host h, node_instance ni \
                 WHERE h.host_id = ni.host_id AND ni.node_id IS NOT NULL",
                [],
                |row| {
                    match (loose::uuid(row, 0), loose::uuid(row, 1)) {
                        (Some(node), Some(id)) => ids.push((node, id)),
                        (node, _) => {
                            let column = if node.is_none() { "host_id" } else { "node_id" };
                            told::error(&format!(
                                "Skipping node_instance row: {column} is not a valid 16-byte UUID blob. \
                                 ACLK config not configured for this host."
                            ));
                        }
                    }
                    true
                },
            )
        });
        ids.iter().for_each(|(node, id)| visit(node, id));
        result
    }

    /// Gives all nodes with this hostname to `visit`, or without one all nodes. As [`Meta::archived_nodes`], also when it fails.
    pub fn nodes_named(
        &self,
        hostname: Option<&[u8]>,
        visit: impl FnMut(&[u8; 16]),
    ) -> Result<(), Failure> {
        let mut nodes = Vec::new();
        let result = self.read(|work| {
            work.each(
                "SELECT host_id FROM host WHERE ?1 IS NULL OR hostname = ?1",
                [text(hostname)],
                |row| {
                    nodes.extend(loose::uuid(row, 0));
                    true
                },
            )
        });
        nodes.iter().for_each(visit);
        result
    }
}

#[cfg(test)]
mod tests;
