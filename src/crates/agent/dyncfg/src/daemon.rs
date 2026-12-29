// SPDX-License-Identifier: GPL-3.0-or-later
//! The configurations that the daemon itself offers.

use std::time::{SystemTime, UNIX_EPOCH};

use nd_functions::{Access, Reply};
use nd_plugin_proto::dyncfg::{Cmds, ConfigType, SourceType, Status};
use nd_text::{JsonOptions, JsonWriter};

use crate::node::Action;

/// Runs the commands of the configurations it registered with [`crate::DynCfg::add`].
///
/// It is called with no lock held, so it may register, report and remove configurations from inside.
pub trait Configurable: Send + Sync + 'static {
    /// Answers one command. The status says what happened: 200 running, 202 accepted, 298 accepted and disabled,
    /// 299 accepted but needs a restart; anything outside 2xx refuses the change, and nothing is saved.
    fn handle(&self, request: &Request<'_>) -> Reply;
}

/// One command on a configuration of the daemon.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub id: &'a str,
    pub action: Action,
    /// The name of the new job, for `add`, `test` and `userconfig`.
    pub name: Option<&'a str>,
    pub payload: Option<&'a [u8]>,
    pub access: Access,
    /// Who asks, for the logs.
    pub source: &'a str,
    /// The daemon repeats something it has saved, or the enabled state; no user sent this.
    pub saved: bool,
}

/// What the daemon registers.
#[derive(Clone, Copy, Debug)]
pub struct Declaration<'a> {
    pub id: &'a str,
    /// Where the dashboard shows it, such as `/health/alerts/prototypes`.
    pub path: &'a str,
    pub status: Status,
    pub config_type: ConfigType,
    pub source_type: SourceType,
    pub source: &'a str,
    pub cmds: Cmds,
    /// Zero means the default.
    pub view_access: Access,
    /// Zero means the default.
    pub edit_access: Access,
}

/// `{"status": ..., "message": ...}`, the answer of dynamic configuration to a command.
pub fn message(status: u16, text: &str) -> Reply {
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    json.member_add_uint64("status", u64::from(status));
    json.member_add_string("message", text);
    let mut reply = Reply::json(status, json.finalize());
    reply.expires = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    reply
}
