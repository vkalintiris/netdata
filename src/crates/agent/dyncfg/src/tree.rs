// SPDX-License-Identifier: GPL-3.0-or-later
//! `config tree`: all configurations, by path.

use nd_functions::{Access, Reply, access_names, status};
use nd_plugin_proto::dyncfg::{Cmds, ConfigType, SourceType, Status};
use nd_text::{JsonOptions, JsonWriter};
use uuid::Uuid;

use crate::node::{Node, now_ut, template_of};
use crate::service::State;

const SENSITIVE_DATA: u32 = 1 << 4;
const HIDDEN_SOURCE: &str =
    "User details hidden in anonymous mode. Sign in to access configuration details.";

/// This agent, as the tree names it.
#[derive(Clone, Debug, Default)]
pub struct Agent {
    pub machine_guid: String,
    /// `None` until the agent is claimed.
    pub node_id: Option<Uuid>,
    pub name: String,
}

fn access(json: &mut JsonWriter, key: &str, access: Access) {
    json.member_add_array(key);
    for name in access_names(access) {
        json.add_array_item_string(name);
    }
    json.array_close();
}

fn source(source_type: SourceType, source: &str, anonymous: bool) -> &str {
    if anonymous && source_type == SourceType::Dyncfg {
        HIDDEN_SOURCE
    } else {
        source
    }
}

fn item(json: &mut JsonWriter, id: &str, node: &Node, shown: Status, anonymous: bool) {
    json.member_add_object(id);
    json.member_add_string("type", node.kind.name());
    if node.kind == ConfigType::Job {
        json.member_add_string("template", template_of(id).unwrap_or(""));
    }
    json.member_add_string("status", shown.name());
    let cmds = if shown == Status::Orphan {
        Cmds::REMOVE
    } else {
        node.cmds
    };
    json.member_add_array("cmds");
    for cmd in cmds.names() {
        json.add_array_item_string(cmd);
    }
    json.array_close();
    json.member_add_object("access");
    access(json, "view", node.view_access);
    access(json, "edit", node.edit_access);
    json.object_close();

    let current = &node.current;
    json.member_add_string("source_type", current.source_type.name());
    json.member_add_string(
        "source",
        source(current.source_type, &current.source, anonymous),
    );
    json.member_add_boolean("sync", node.sync);
    json.member_add_boolean("user_disabled", node.saved.user_disabled);
    json.member_add_boolean("restart_required", node.restart_required);
    json.member_add_boolean("plugin_rejected", node.plugin_rejected);

    let saved = &node.saved;
    let length = saved.payload.as_ref().map_or(0, |p| p.len());
    json.member_add_object("payload");
    json.member_add_boolean("available", length != 0);
    if length != 0 {
        json.member_add_string("status", saved.status.name());
        json.member_add_string("source_type", saved.source_type.name());
        json.member_add_string(
            "source",
            source(saved.source_type, &saved.source, anonymous),
        );
        json.member_add_uint64("created_ut", saved.created_ut);
        json.member_add_uint64("modified_ut", saved.modified_ut);
        json.member_add_string("content_type", &saved.content_type);
        json.member_add_uint64("content_length", length as u64);
    }
    json.object_close();
    json.member_add_uint64("saves", u64::from(saved.saves));
    json.member_add_uint64("created_ut", current.created_ut);
    json.member_add_uint64("modified_ut", current.modified_ut);
    json.object_close();
}

impl State {
    /// The configurations under `path`; with an `id`, that one and, for a template, its jobs.
    pub(crate) fn tree(&mut self, path: &str, id: Option<&str>, user: Access) -> JsonWriter {
        let anonymous = user.0 & SENSITIVE_DATA == 0;
        let host = self.host;
        let mut ids: Vec<(String, String)> = self
            .nodes
            .iter()
            .filter(|(name, n)| {
                !n.restore.hidden
                    && n.host == host
                    && n.path.starts_with(path)
                    && id.is_none_or(|id| {
                        *name == id || n.kind == ConfigType::Job && template_of(name) == Some(id)
                    })
            })
            .map(|(name, n)| (n.path.clone(), name.clone()))
            .collect();
        ids.sort();

        let mut json = JsonWriter::new(JsonOptions::MINIFY);
        json.member_add_uint64("version", 1);
        json.member_add_object("tree");
        let (mut restart, mut rejected, mut failed, mut incomplete) = (0u64, 0u64, 0u64, 0u64);
        let mut open: Option<&str> = None;
        for (path, id) in &ids {
            let orphan = self.is_orphan(id);
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            let shown = match node.current.status {
                _ if orphan => Status::Orphan,
                Status::Orphan => Status::Incomplete,
                status => status,
            };
            if open != Some(path) {
                if open.is_some() {
                    json.object_close();
                }
                json.member_add_object(path);
                open = Some(path);
            }
            item(&mut json, id, node, shown, anonymous);

            rejected += u64::from(node.plugin_rejected);
            if shown != Status::Orphan {
                restart += u64::from(node.restart_required);
                failed += u64::from(shown == Status::Failed);
                incomplete += u64::from(shown == Status::Incomplete);
            }
        }
        if open.is_some() {
            json.object_close();
        }
        json.object_close();

        json.member_add_object("attention");
        json.member_add_boolean("degraded", restart + rejected + failed + incomplete > 0);
        json.member_add_uint64("restart_required", restart);
        json.member_add_uint64("plugin_rejected", rejected);
        json.member_add_uint64("status_failed", failed);
        json.member_add_uint64("status_incomplete", incomplete);
        json.object_close();

        json
    }
}

/// The reply of a tree, closed with who this agent is.
pub(crate) fn reply(mut json: JsonWriter, agent: &Agent) -> Reply {
    let now = now_ut() / 1_000_000;
    json.member_add_object("agent");
    json.member_add_string("mg", &agent.machine_guid);
    json.member_add_uuid("nd", agent.node_id.as_ref().map(Uuid::as_bytes));
    json.member_add_string("nm", &agent.name);
    json.member_add_time_t_formatted("now", now as i64, false);
    json.object_close();

    let mut reply = Reply::json(status::OK, json.finalize());
    reply.expires = now as i64;
    reply
}
