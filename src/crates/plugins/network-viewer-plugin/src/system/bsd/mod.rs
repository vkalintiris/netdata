// SPDX-License-Identifier: GPL-3.0-or-later
//! FreeBSD and macOS tell what TCP and UDP do. They have no cgroups, and there is no eBPF plugin for them.

#[cfg_attr(target_os = "freebsd", path = "freebsd.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
mod counters;
mod network_protocols;

use std::{io, sync::Arc, time::Duration};

use local_sockets::Socket;
use nd_plugin::{Answer, Environment, Function, HttpAccess, ModuleDef};

use crate::{
    ebpf::SocketRates,
    functions::{Cgroups, Placements, Sources},
    limits::Limits,
};

pub const MODULES: &[ModuleDef<Arc<Sources>>] = &[];

pub const TESTED: &[&str] = &[network_protocols::NAME];

pub struct Own {
    protocols: network_protocols::Sampler,
}

impl Own {
    pub fn start(_: &Environment, _kept_lookups: usize) -> io::Result<Self> {
        let protocols = network_protocols::Sampler::new();
        Ok(Self { protocols })
    }

    pub fn cgroups(&self, _: &[Socket]) -> Cgroups {
        Cgroups::new()
    }

    pub fn socket_rates(&self) -> SocketRates {
        SocketRates::default()
    }

    /// Nothing here knows of services.
    pub fn name_groups(&self, _: &mut Placements) {}
}

pub fn functions(sources: &Arc<Sources>) -> Vec<Function> {
    let (name, help) = (network_protocols::NAME, network_protocols::HELP);
    let sources = sources.clone();
    let protocols = Function::new(name, help, move |call| {
        network_protocols::answer(&sources.own.protocols, &Limits::of(call))
    });
    // totals of the host tell nothing of anybody
    let access = HttpAccess::SIGNED_ID.union(HttpAccess::SAME_SPACE);
    vec![protocols.access(access).timeout(10)]
}

pub fn test(sources: &Sources, name: &str, limits: &Limits) -> Option<Answer> {
    (name == network_protocols::NAME).then(|| {
        // rates need some time
        std::thread::sleep(Duration::from_secs(1));
        network_protocols::answer(&sources.own.protocols, limits)
    })
}
