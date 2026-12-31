// SPDX-License-Identifier: GPL-3.0-or-later

//! One round: ask the server, count, show.

use nd_plugin::{Cx, Env, Failure, Module, ModuleDef, Start};

use crate::charts::Charts;
use crate::client::{Client, Error};
use crate::model::Snapshot;
use crate::server::{Host, Server};

pub const MODULE: ModuleDef<Shared> = ModuleDef {
    module: "",
    ..ModuleDef::new("cups.plugin", "cups", Start::Module(start))
};

/// What `main` hands to the module.
pub struct Shared {
    pub server: Server,
    pub host: Host,
}

struct Cups {
    client: Client<Host>,
    charts: Charts,
    /// States without a dimension in the last round, so that each set of them is logged once.
    uncounted: Vec<String>,
}

fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let shared = &env.setup.shared;
    Ok(Box::new(Cups {
        client: Client::new(shared.server.clone(), shared.host.clone()),
        charts: Charts::new(env),
        uncounted: Vec::new(),
    }))
}

impl Cups {
    /// A request failed: a gap, unless the server is gone altogether.
    fn failure(&self, error: Error) -> Failure {
        if self.client.server_is_up() {
            Failure::Skip(error.to_string())
        } else {
            // it may come back: the daemon starts the plugin again later
            Failure::End(format!("no CUPS server: {error}"))
        }
    }
}

impl Module for Cups {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let printers = self.client.printers().map_err(|e| self.failure(e))?;
        // a server may show its printers and refuse its jobs: the printers are still shown
        let (jobs, refused) = match self.client.jobs() {
            Ok(jobs) => (Some(jobs), None),
            Err(error) => match self.failure(error) {
                Failure::Skip(why) => (None, Some(why)),
                end => return Err(end),
            },
        };
        let snapshot = Snapshot::new(&printers, jobs.as_deref());
        if snapshot.uncounted != self.uncounted {
            for what in &snapshot.uncounted {
                tracing::warn!("not counted: {what}");
            }
            self.uncounted.clone_from(&snapshot.uncounted);
        }
        self.charts.update(cx, &snapshot);
        refused.map_or(Ok(()), |why| Err(Failure::Skip(format!("no jobs: {why}"))))
    }
}
