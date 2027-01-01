// SPDX-License-Identifier: GPL-3.0-or-later
//! Linux has cgroups, which `apps.plugin` knows, and eBPF.

mod dns_queries;
mod ebpf;
mod lookup;

use std::{io, path::Path, sync::Arc, time::Duration};

use local_sockets::Socket;
use nd_plugin::{Answer, Environment, Function, ModuleDef};

use crate::{
    ebpf::SocketRates,
    functions::{Cgroups, Placements, ProcessKey, Sources},
    limits::Limits,
};

/// How long an answer waits for the cgroups of processes that were not seen before.
const PATIENCE: Duration = Duration::from_millis(500);

pub const MODULES: &[ModuleDef<Arc<Sources>>] = &[lookup::charts::MODULE];

/// None: it needs the eBPF plugin, and so a daemon.
pub const TESTED: &[&str] = &[];

pub struct Own {
    lookup: lookup::Lookup,
}

impl Own {
    /// `kept_lookups` is how many cgroups of processes are remembered.
    pub fn start(environment: &Environment, kept_lookups: usize) -> io::Result<Self> {
        let token = environment.service_token().unwrap_or_default();
        let lookup = lookup::Lookup::start(&run_dir(environment), token, kept_lookups)?;
        Ok(Self { lookup })
    }

    pub fn cgroups(&self, sockets: &[Socket]) -> Cgroups {
        let id = |socket: &Socket| {
            let started = socket.identity()?.start_time;
            Some((ProcessKey::of(socket).pid, started))
        };
        self.lookup.cgroups(sockets.iter().filter_map(id), PATIENCE)
    }

    pub fn socket_rates(&self) -> SocketRates {
        ebpf::socket_rates()
    }

    /// Cgroups say it already.
    pub fn name_groups(&self, _: &mut Placements) {}
}

pub fn functions(_: &Arc<Sources>) -> Vec<Function> {
    let queries = Function::new(dns_queries::NAME, dns_queries::HELP, |call| {
        dns_queries::answer(ebpf::dns_queries(), &Limits::of(call))
    });
    vec![queries.timeout(10)]
}

pub fn test(_: &Sources, _name: &str, _: &Limits) -> Option<Answer> {
    None
}

/// Where the plugins have their sockets.
fn run_dir(environment: &Environment) -> String {
    let usual = ["/run/netdata", "/var/run/netdata", "/tmp/netdata"];
    let is_dir = |path: &&str| Path::new(path).is_dir();
    environment
        .get("NETDATA_RUN_DIR")
        .into_iter()
        .chain(usual)
        .find(is_dir)
        .unwrap_or("/run/netdata")
        .to_owned()
}
