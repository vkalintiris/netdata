// SPDX-License-Identifier: GPL-3.0-or-later
//! The functions as the APIs, a parent and Cloud are shown them.

use std::collections::BTreeMap;
use std::sync::Arc;

use nd_plugin_proto::command::Access;
use nd_plugin_proto::write::{self, FunctionDefinition};
use nd_text::JsonWriter;

use crate::access::access_names;
use crate::registry::{Function, HostFunctions};

/// A function in the node manifest sent to Cloud.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestFunction {
    pub name: String,
    pub help: String,
    pub tags: String,
    pub access: Access,
    pub priority: u32,
    pub version: u32,
}

fn write_access(json: &mut JsonWriter, access: Access) {
    json.member_add_array("access");
    for name in access_names(access) {
        json.add_array_item_string(name);
    }
    json.array_close();
}

impl HostFunctions {
    /// The functions that users see: available, not restricted and not of dynamic configuration.
    pub fn user_functions(&self) -> Vec<Arc<Function>> {
        let mut functions = self.snapshot().unwrap_or_default();
        functions.retain(|f| !f.restricted && !f.dyncfg);
        functions
    }

    /// Adds the `functions` member of a host's object; nothing once the host is closed.
    pub fn write_json(&self, json: &mut JsonWriter) {
        let Some(functions) = self.snapshot() else {
            return;
        };
        json.member_add_object("functions");
        for f in functions.iter().filter(|f| !f.restricted && !f.dyncfg) {
            json.member_add_object(&f.name);
            json.member_add_string("help", &f.help);
            json.member_add_int64("timeout", i64::from(f.timeout_s));
            json.member_add_uint64("version", u64::from(f.version));
            // consumers expect the scope, and every function is host wide
            json.member_add_array("options");
            json.add_array_item_string("GLOBAL");
            json.array_close();
            json.member_add_string("tags", &f.tags);
            write_access(json, f.access);
            json.member_add_int64("priority", i64::from(f.priority));
            json.object_close();
        }
        json.object_close();
    }

    /// The content of the node manifest, sorted by name. Publish it when it differs from the last one sent.
    pub fn manifest(&self) -> Vec<ManifestFunction> {
        self.user_functions()
            .iter()
            .map(|f| ManifestFunction {
                name: f.name.clone(),
                help: f.help.clone(),
                tags: f.tags.clone(),
                access: f.access,
                priority: u32::try_from(f.priority)
                    .ok()
                    .filter(|&p| p > 0)
                    .unwrap_or(100),
                version: f.version,
            })
            .collect()
    }

    /// What to send to a parent after a change: the removals, then every function. Removals are dropped when the
    /// parent does not understand them. `dyncfg` says that it takes the one `config` function.
    ///
    /// The caller renders and queues under one lock, so that an older list never follows a newer one.
    pub fn stream_update(&self, can_delete: bool, dyncfg: bool) -> Vec<u8> {
        let mut out = Vec::new();
        for name in self.take_removed() {
            if can_delete {
                write::function_del(&mut out, name.as_bytes());
            }
        }
        let functions = self.snapshot().unwrap_or_default();
        for f in functions.iter().filter(|f| !f.dyncfg) {
            write::function(
                &mut out,
                &FunctionDefinition {
                    name: f.name.as_bytes(),
                    timeout_s: f.timeout_s,
                    help: quotable(&f.help).as_bytes(),
                    tags: quotable(&f.tags).as_bytes(),
                    access: f.access,
                    priority: f.priority,
                    version: f.version,
                },
            );
        }
        if dyncfg && functions.iter().any(|f| f.dyncfg) {
            write::config_function(&mut out);
        }
        out
    }
}

/// A text that stays one quoted word of a protocol line. If a quote ended it early, the parent would read the wrong tags
/// and access rights.
fn quotable(text: &str) -> String {
    let mut text: String = text
        .chars()
        .map(|c| match c {
            '"' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    text.truncate(text.trim_end_matches('\\').len());
    text
}

/// The `functions` array of the multi node APIs: one item per name and version, with the nodes that have it.
#[derive(Debug, Default)]
pub struct FunctionsAcrossHosts(BTreeMap<(String, u32), (Arc<Function>, Vec<u64>)>);

impl FunctionsAcrossHosts {
    /// `node` is the index of the host in the `nodes` array of the same answer.
    pub fn add(&mut self, node: u64, host: &HostFunctions) {
        for f in host.user_functions() {
            let key = (f.name.clone(), f.version);
            self.0
                .entry(key)
                .or_insert_with(|| (f, Vec::new()))
                .1
                .push(node);
        }
    }

    /// The MCP form has no `ni`, `priority` and `version`.
    pub fn write_json(&self, json: &mut JsonWriter, mcp: bool) {
        json.member_add_array("functions");
        for (f, nodes) in self.0.values() {
            json.add_array_item_object();
            json.member_add_string("name", &f.name);
            json.member_add_string("help", &f.help);
            if !mcp {
                json.member_add_array("ni");
                for &node in nodes {
                    json.add_array_item_uint64(node);
                }
                json.array_close();
                json.member_add_uint64("priority", f.priority.max(0) as u64);
                json.member_add_uint64("version", u64::from(f.version));
            }
            json.member_add_string("tags", &f.tags);
            write_access(json, f.access);
            json.object_close();
        }
        json.array_close();
    }
}
