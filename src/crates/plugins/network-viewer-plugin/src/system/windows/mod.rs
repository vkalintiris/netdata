// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows has no cgroups and no eBPF. It tells what TCP, UDP and the shares of its SMB server do, and which services a
//! process runs.

mod counters;

use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use local_sockets::Socket;
use nd_plugin::{Answer, Environment, Function, HttpAccess, ModuleDef};
use nd_sys::windows::{ServiceState, registry, services};

use crate::{
    ebpf::SocketRates,
    functions::{Cgroups, Placements, Sources},
    limits::Limits,
    network_protocols,
    words::UNKNOWN,
};
use counters::Counters;

pub const MODULES: &[ModuleDef<Arc<Sources>>] = &[];

pub const TESTED: &[&str] = &[network_protocols::NAME];

pub struct Own {
    counters: Mutex<Counters>,
}

impl Own {
    pub fn start(_: &Environment, _kept_lookups: usize) -> io::Result<Self> {
        Ok(Self {
            counters: Mutex::new(Counters::new()),
        })
    }

    pub fn cgroups(&self, _: &[Socket]) -> Cgroups {
        Cgroups::new()
    }

    pub fn socket_rates(&self) -> SocketRates {
        SocketRates::default()
    }

    /// A process that runs services is called by them, where other systems have the container or the unit.
    pub fn name_groups(&self, placements: &mut Placements) {
        let Ok(services) = services() else {
            return;
        };
        let mut running: HashMap<u32, Vec<&str>> = HashMap::new();
        for service in &services {
            if service.state == ServiceState::Running && service.process != 0 {
                let names = running.entry(service.process).or_default();
                names.push(&service.display_name);
            }
        }
        for (key, placement) in placements {
            // an ended process may have left its id to a service
            if placement.container_name != UNKNOWN
                && let Some(names) = running.get(&key.pid)
            {
                placement.container_name = names.join(", ");
            }
        }
    }

    fn protocols(&self) -> Vec<network_protocols::Row> {
        let mut counters = self.counters.lock().unwrap_or_else(PoisonError::into_inner);
        counters.rows()
    }
}

pub fn functions(sources: &Arc<Sources>) -> Vec<Function> {
    let (name, help) = (network_protocols::NAME, network_protocols::HELP);
    let sources = sources.clone();
    let protocols = Function::new(name, help, move |call| {
        network_protocols::answer(sources.own.protocols(), &Limits::of(call))
    });
    // totals of the host tell nothing of anybody
    let access = HttpAccess::SIGNED_ID.union(HttpAccess::SAME_SPACE);
    vec![protocols.access(access).timeout(10)]
}

pub fn test(sources: &Sources, name: &str, limits: &Limits) -> Option<Answer> {
    (name == network_protocols::NAME).then(|| {
        // rates need some time
        std::thread::sleep(Duration::from_secs(1));
        network_protocols::answer(sources.own.protocols(), limits)
    })
}

/// The file with the names of the ports.
pub fn services_file() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join(r"System32\drivers\etc\services")
}

pub fn host_name() -> Option<Vec<u8>> {
    let key = r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters";
    Some(registry::text(key, "Hostname").ok()?.into_bytes())
}

/// None: the numbers of users are our own, and mean nothing.
pub fn shown_uid(_: Option<u32>) -> Option<u32> {
    None
}
