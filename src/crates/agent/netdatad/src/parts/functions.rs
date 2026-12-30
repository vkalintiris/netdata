// SPDX-License-Identifier: GPL-3.0-or-later
//! Functions, and dynamic configuration, which is one of them.
//!
//! - Needs: the schemas of the configuration directories, and `config/` in the lib directory for what users saved.
//! - Gives: [`Functions`], which runs the calls of the API, of Cloud and of parents; the [`HostFunctions`] of the local
//!   host, for plugins and collectors; [`DynCfg`], for plugins, collectors and health.
//! - Start: before everything that registers a function. Stop: [`Step::RefuseWork`], which ends the running calls; so
//!   nobody waits for a plugin that is stopped later. Then [`Step::Workers`], after all who change configurations, which
//!   waits for the disk to take what they saved.
//! - The model makes one [`HostFunctions`] for each host. Its [`Announcer`](super::streaming::Announcer) tells the parent and Cloud of changes.

use std::sync::Arc;
use std::time::Duration;

use nd_cloud::Agent as _;
use nd_cloud_nodes::Nodes;
use nd_dyncfg::{Agent, DynCfg};
use nd_functions::{Access, Functions, HostFunctions, Limits, Request, status};

use super::streaming::LocalAnnouncer;
use crate::commands::{Command, Commands};
use crate::frame::Parts;
use crate::protocol::Answer;
use crate::settings::Settings;
use crate::shutdown::Step;
use crate::status::Guid;

/// Less than the limit of its step, so that it can say what is lost.
const SAVE_PATIENCE: Duration = Duration::from_secs(15);

/// The calls of all Functions, and what belongs to those of this daemon.
#[derive(Clone)]
pub struct LocalFunctions {
    pub calls: Arc<Functions>,
    pub localhost: Arc<HostFunctions>,
    /// Tells the parent of them, once there is a local host.
    pub announcer: LocalAnnouncer,
}

pub fn start(parts: &mut Parts) -> LocalFunctions {
    let calls = Arc::new(Functions::new(Limits::default()));
    let announcer = LocalAnnouncer::default();
    let localhost = calls.host(announcer.clone());
    let stopped = calls.clone();
    parts.on_stop(Step::RefuseWork, "functions", move || async move {
        stopped.shutdown();
    });
    LocalFunctions {
        calls,
        localhost,
        announcer,
    }
}

/// The user of the command socket is one of the group of the daemon, which C treats as a signed-in member of the space
/// without the right to see sensitive data.
fn member() -> Access {
    ["signed-in", "same-space", "anonymous-data"]
        .into_iter()
        .map(nd_functions::access_from_name)
        .fold(Access::default(), |all, one| Access(all.0 | one.0))
}

pub fn dyncfg(
    parts: &mut Parts,
    settings: &Settings,
    functions: &LocalFunctions,
    guid: &Guid,
    commands: &Commands,
    cloud: Arc<Nodes>,
) -> Arc<DynCfg> {
    let dirs = &settings.directories;
    let runtime = tokio::runtime::Handle::current();
    let agent = Agent {
        machine_guid: guid.text.clone(),
        node_id: None,
        name: settings.host.hostname.clone(),
    };
    let dyncfg = DynCfg::new(
        nd_dyncfg::Settings {
            varlib_dir: dirs.lib.clone(),
            user_config_dir: dirs.config.clone(),
            stock_config_dir: dirs.stock_config.clone(),
            host: guid.uuid,
        },
        functions.localhost.clone(),
        runtime,
        move || Agent {
            node_id: cloud.local_node_id(),
            ..agent.clone()
        },
    );

    let saving = dyncfg.clone();
    parts.on_stop_blocking(Step::Workers, "saved configurations", move || {
        let lost = saving.wait_for_writes(SAVE_PATIENCE);
        if lost > 0 {
            tracing::error!(
                "DYNCFG: the disk is too slow, {lost} changes of configurations are not saved"
            );
        }
    });

    let calls = functions.calls.clone();
    let localhost = functions.localhost.clone();
    commands.on_waiting(Command::DyncfgTree, move |_| {
        let (calls, localhost) = (calls.clone(), localhost.clone());
        async move {
            let request = Request {
                command: b"config tree '/' ''",
                source: b"netdatacli",
                access: member(),
                timeout_s: 60,
                ..Request::default()
            };
            let reply = calls.call(&localhost, request, &()).await;
            let text = String::from_utf8_lossy(&reply.body);
            if reply.status == status::OK {
                Answer::ok(text)
            } else {
                Answer::failed(text)
            }
        }
    });
    dyncfg
}
