// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Functions share: where their data comes from.

use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use local_sockets::{Query, Snapshot, Socket};
use nd_plugin::{Environment, Function, Functions, HttpAccess};
use user_names::Names;

#[cfg(target_os = "freebsd")]
use crate::network_protocols::{self, Sampler};
use crate::{
    cgroup::{Cgroup, Placement},
    connections,
    ebpf::SocketRates,
    host::Host,
    limits::Limits,
    services::Services,
    topology,
    words::process_name,
};
#[cfg(target_os = "linux")]
use crate::{dns_queries, ebpf, lookup::Lookup};

/// How long an answer waits for the cgroups of processes that were not seen before.
#[cfg(target_os = "linux")]
const PATIENCE: std::time::Duration = std::time::Duration::from_millis(500);
/// Calls that are answered at the same time.
const WORKERS: usize = 5;

/// Where the answers come from.
pub struct Sources {
    host_prefix: PathBuf,
    /// The id of the agent, if one started the plugin.
    machine_guid: Option<String>,
    pub users: Names,
    pub services: Services,
    #[cfg(target_os = "linux")]
    pub lookup: Lookup,
    #[cfg(target_os = "freebsd")]
    pub protocols: Sampler,
}

/// A process as far as its cgroup is concerned. Zero is the PID of sockets without a known process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProcessKey {
    pub pid: u32,
    pub uid: Option<u32>,
}

/// By PID.
pub type Cgroups = HashMap<u32, Arc<Cgroup>>;
pub type Placements = HashMap<ProcessKey, Placement>;

impl ProcessKey {
    pub fn of(socket: &Socket) -> Self {
        Self {
            pid: socket.process.as_ref().map_or(0, |process| process.pid),
            uid: socket.entry.uid,
        }
    }
}

impl Sources {
    /// `kept_lookups` is how many cgroups of processes are remembered.
    pub fn new(
        host_prefix: PathBuf,
        environment: &Environment,
        #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] kept_lookups: usize,
    ) -> io::Result<Self> {
        Ok(Self {
            machine_guid: environment
                .get("NETDATA_REGISTRY_UNIQUE_ID")
                .map(str::to_owned),
            users: Names::of_users(&host_prefix),
            services: Services::new(),
            #[cfg(target_os = "linux")]
            lookup: Lookup::start(
                &run_dir(environment),
                environment.service_token().unwrap_or_default(),
                kept_lookups,
            )?,
            #[cfg(target_os = "freebsd")]
            protocols: Sampler::new(),
            host_prefix,
        })
    }

    /// This host as it is now: somebody may give it another name at any time.
    pub fn host(&self) -> Host {
        Host::new(&self.host_prefix, self.machine_guid.as_deref())
    }

    /// The sockets that `query` asks for.
    pub fn scan(&self, query: &Query) -> Result<Snapshot, local_sockets::Error> {
        let query = Query {
            host_prefix: self.host_prefix.clone(),
            ..query.clone()
        };
        let snapshot = query.run()?;
        for warning in &snapshot.report.warnings {
            tracing::warn!("{warning}");
        }
        Ok(snapshot)
    }

    /// The cgroups of the processes of these sockets, by PID, as far as they are known.
    #[cfg(target_os = "linux")]
    pub fn cgroups(&self, sockets: &[Socket]) -> Cgroups {
        let id = |socket: &Socket| {
            let started = socket.identity()?.start_time;
            Some((ProcessKey::of(socket).pid, started))
        };
        self.lookup.cgroups(sockets.iter().filter_map(id), PATIENCE)
    }
    #[cfg(not(target_os = "linux"))]
    pub fn cgroups(&self, _: &[Socket]) -> Cgroups {
        Cgroups::new()
    }

    pub fn socket_rates(&self) -> SocketRates {
        #[cfg(target_os = "linux")]
        return SocketRates::read();
        #[cfg(not(target_os = "linux"))]
        SocketRates::default()
    }

    /// The Functions that the plugin offers.
    pub fn functions(self: &Arc<Self>) -> Functions {
        let (of_topology, of_table) = (self.clone(), self.clone());
        let topology = Function::new(topology::NAME, topology::HELP, move |call| {
            topology::answer(&of_topology, call)
        })
        // a part of the paid plans, unlike the table
        .access(
            HttpAccess::SIGNED_ID
                .union(HttpAccess::SAME_SPACE)
                .union(HttpAccess::COMMERCIAL_SPACE)
                .union(HttpAccess::SENSITIVE_DATA),
        );
        let table = Function::new(connections::NAME, connections::HELP, move |call| {
            connections::answer(&of_table, &call.arguments, &Limits::of(call))
        });
        #[allow(unused_mut)]
        let mut all = vec![topology, table];
        #[cfg(target_os = "linux")]
        all.push(
            Function::new(dns_queries::NAME, dns_queries::HELP, |call| {
                dns_queries::answer(ebpf::dns_queries(), &Limits::of(call))
            })
            .timeout(10),
        );
        #[cfg(target_os = "freebsd")]
        {
            let sources = self.clone();
            let protocols = Function::new(
                network_protocols::NAME,
                network_protocols::HELP,
                move |call| network_protocols::answer(&sources.protocols, &Limits::of(call)),
            );
            // totals of the host tell nothing of anybody
            let access = HttpAccess::SIGNED_ID.union(HttpAccess::SAME_SPACE);
            all.push(protocols.access(access).timeout(10));
        }
        Functions {
            all,
            workers: WORKERS,
        }
    }
}

/// Where the processes of these sockets run.
pub fn placements(sockets: &[Socket], cgroups: &Cgroups, users: &Names) -> Placements {
    let mut placements = Placements::new();
    for socket in sockets {
        let key = ProcessKey::of(socket);
        placements.entry(key).or_insert_with(|| {
            let cgroup = cgroups.get(&key.pid).map(Arc::as_ref);
            Placement::of(process_name(socket), key.uid, cgroup, users)
        });
    }
    placements
}

/// Where the plugins have their sockets.
#[cfg(target_os = "linux")]
fn run_dir(environment: &Environment) -> String {
    let usual = ["/run/netdata", "/var/run/netdata", "/tmp/netdata"];
    let is_dir = |path: &&str| std::path::Path::new(path).is_dir();
    environment
        .get("NETDATA_RUN_DIR")
        .into_iter()
        .chain(usual)
        .find(is_dir)
        .unwrap_or("/run/netdata")
        .to_owned()
}

/// Seconds since the epoch.
pub fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}
