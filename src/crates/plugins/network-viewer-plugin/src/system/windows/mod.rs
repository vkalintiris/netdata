// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows has no cgroups and no eBPF. It tells what TCP, UDP and the shares of its SMB server do, and which services a
//! process runs.

mod counters;

use std::{collections::HashMap, io, path::PathBuf, sync::Arc, time::Duration};

use local_sockets::Socket;
use nd_plugin::{Answer, Environment, Function, HttpAccess, ModuleDef};
use nd_sys::windows::{ServiceState, registry, services};
use nd_text::fields::FieldOptions;

use crate::{
    aside::Aside,
    ebpf::SocketRates,
    functions::{Cgroups, Placements, Sources},
    limits::Limits,
    network_protocols,
    table::HIDDEN,
    words::UNKNOWN,
};
use counters::Counters;

pub const MODULES: &[ModuleDef<Arc<Sources>>] = &[];

pub const TESTED: &[&str] = &[network_protocols::NAME];

/// How long an answer waits for the counters. Less than the time of the call, so that it can say what is missing.
const PATIENCE_FOR_COUNTERS: Duration = Duration::from_secs(8);
/// The same for the services, without which an answer has less to say, but is still good.
const PATIENCE_FOR_SERVICES: Duration = Duration::from_secs(2);

/// The columns with what other kernels measure on a socket are there, but empty, so they are not shown at first.
pub const MEASURED: FieldOptions = HIDDEN;

/// By what else the rows of `network-connections` can be put together. C has it on Windows only.
pub const MORE_GROUPS: &[(&str, &str)] = &[("State", "State")];

/// The counters come from libraries that others bring, and the services from another program: both may take their time.
pub struct Own {
    protocols: Aside<Vec<network_protocols::Row>>,
    /// By process, the names of the services that it runs.
    services: Aside<HashMap<u32, String>>,
}

impl Own {
    pub fn start(_: &Environment, _kept_lookups: usize) -> io::Result<Self> {
        let mut counters = Counters::default();
        let protocols = Aside::new(PATIENCE_FOR_COUNTERS, move || counters.rows());
        // so that the first answer has rates since now
        protocols.start();
        Ok(Self {
            protocols,
            services: Aside::new(PATIENCE_FOR_SERVICES, running_services),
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
        let Some(services) = self.services.ask() else {
            tracing::debug!("the services are not known in time");
            return;
        };
        for (key, placement) in placements {
            // an ended process may have left its id to a service
            if placement.container_name != UNKNOWN
                && let Some(names) = services.get(&key.pid)
            {
                placement.container_name.clone_from(names);
            }
        }
    }

    fn protocols(&self, limits: &Limits<'_>) -> Answer {
        match self.protocols.ask() {
            Some(rows) => network_protocols::answer(rows, limits),
            None => Answer::error(504, "Windows does not tell its counters in time"),
        }
    }
}

fn running_services() -> HashMap<u32, String> {
    let all = services().unwrap_or_else(|error| {
        tracing::debug!("cannot list the services: {error}");
        Vec::new()
    });
    let mut running: HashMap<u32, String> = HashMap::new();
    for service in all {
        if service.state == ServiceState::Running && service.process != 0 {
            let names = running.entry(service.process).or_default();
            if !names.is_empty() {
                names.push_str(", ");
            }
            names.push_str(&service.display_name);
        }
    }
    running
}

pub fn functions(sources: &Arc<Sources>) -> Vec<Function> {
    let (name, help) = (network_protocols::NAME, network_protocols::HELP);
    let sources = sources.clone();
    let protocols = Function::new(name, help, move |call| {
        sources.own.protocols(&Limits::of(call))
    });
    // totals of the host tell nothing of anybody
    let access = HttpAccess::SIGNED_ID.union(HttpAccess::SAME_SPACE);
    vec![protocols.access(access).timeout(10)]
}

pub fn test(sources: &Sources, name: &str, limits: &Limits) -> Option<Answer> {
    (name == network_protocols::NAME).then(|| {
        // rates need two readings with some time between them
        sources.own.protocols.ask();
        std::thread::sleep(network_protocols::SHORTEST);
        sources.own.protocols(limits)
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
