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

use crate::{
    cgroup::{Cgroup, Placement},
    connections,
    ebpf::SocketRates,
    host::Host,
    limits::Limits,
    services::Services,
    system, topology,
    words::process_name,
};

/// Calls that are answered at the same time.
const WORKERS: usize = 5;

/// Where the answers come from.
pub struct Sources {
    host_prefix: PathBuf,
    /// The id of the agent, if one started the plugin.
    machine_guid: Option<String>,
    pub users: Names,
    pub services: Services,
    /// What only this system has.
    pub own: system::Own,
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
        kept_lookups: usize,
    ) -> io::Result<Self> {
        Ok(Self {
            machine_guid: environment
                .get("NETDATA_REGISTRY_UNIQUE_ID")
                .map(str::to_owned),
            users: Names::of_users(&host_prefix),
            services: Services::new(),
            own: system::Own::start(environment, kept_lookups)?,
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
    pub fn cgroups(&self, sockets: &[Socket]) -> Cgroups {
        self.own.cgroups(sockets)
    }

    pub fn socket_rates(&self) -> SocketRates {
        self.own.socket_rates()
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
        let mut all = vec![topology, table];
        all.extend(system::functions(self));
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

/// Seconds since the epoch.
pub fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}
