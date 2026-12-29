// SPDX-License-Identifier: GPL-3.0-or-later
//! What cgroups offer to other processes over `netipc`: the services `cgroups-snapshot` (all of them, with the files
//! of their processes) and `cgroups-lookup` (what the cgroups of some paths are).

mod lookup;
mod resolve;
mod snapshot;
mod store;
#[cfg(test)]
mod tests;
mod token;

use std::{sync::Arc, time::Duration};

use netipc::{
    protocol::{PROFILE_BASELINE, PROFILE_SHM_FUTEX, PROFILE_SHM_HYBRID},
    service::raw::{DispatchHandler, ManagedServer},
    transport::posix::ServerConfig,
};

use self::store::Stores;
use crate::{Env, Worker};

/// Both services serve this many clients at once.
const WORKERS: usize = 2;
/// The largest request, and response of a lookup, as the C daemon sets them. A response never grows past it.
const REQUEST_MAX: u32 = 1024;
const LOOKUP_RESPONSE_MAX: u32 = 64 * 1024;
/// A snapshot is all or nothing for its client, and 64 KiB hold only a few hundred cgroups. Clients take the size that
/// the server says at the handshake; this one holds some 10000 cgroups with the long paths of Kubernetes, and more of
/// others. A session over shared memory takes that much of it.
const SNAPSHOT_RESPONSE_MAX: u32 = 8 * 1024 * 1024;

/// Where clients find the services, and what they must know to be served.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// The sockets are made in it.
    pub run_dir: String,
    /// From the invocation id of the run, which plugins inherit.
    pub token: u64,
}

impl Endpoint {
    /// As the daemon tells its plugins: `NETDATA_RUN_DIR` and `NETDATA_INVOCATION_ID`. None without both.
    pub fn from_environment() -> Option<Self> {
        let run_dir = std::env::var("NETDATA_RUN_DIR").ok()?;
        let invocation = std::env::var("NETDATA_INVOCATION_ID").ok()?;
        Self::new(run_dir, &invocation)
    }

    /// None when the invocation id is no UUID.
    pub fn new(run_dir: String, invocation: &str) -> Option<Self> {
        let token = token::of_invocation(invocation)?;
        (!run_dir.is_empty()).then_some(Self { run_dir, token })
    }
}

/// Starts the two servers, each in a thread that ends with the collectors.
pub fn serve(env: &Env, endpoint: &Endpoint) {
    let stores = Arc::new(Stores::default());
    let snapshot = snapshot::handler(env.setup.clone(), stores.clone());
    let lookup = lookup::handler(env.setup.clone(), stores);
    let services = [
        (
            "P[cgroupsipc]",
            "cgroups-snapshot",
            netipc::protocol::METHOD_CGROUPS_SNAPSHOT,
            snapshot,
            SNAPSHOT_RESPONSE_MAX,
        ),
        (
            "P[cglkupipc]",
            "cgroups-lookup",
            netipc::protocol::METHOD_CGROUPS_LOOKUP,
            lookup,
            LOOKUP_RESPONSE_MAX,
        ),
    ];
    for (thread, service, method, handler, response_max) in services {
        let config = config(endpoint.token, response_max);
        let run_dir = endpoint.run_dir.clone();
        env.spawn(thread, move |worker| {
            run(&run_dir, service, config, method, handler, worker);
        });
    }
}

fn config(token: u64, response_max: u32) -> ServerConfig {
    ServerConfig {
        supported_profiles: PROFILE_BASELINE | PROFILE_SHM_HYBRID | PROFILE_SHM_FUTEX,
        preferred_profiles: PROFILE_SHM_FUTEX,
        max_request_payload_bytes: REQUEST_MAX,
        max_response_payload_bytes: response_max,
        auth_token: token,
        ..ServerConfig::default()
    }
}

/// Serves until the collectors stop. The server of `netipc` blocks, so this thread only tells it when to end.
///
/// The raw server is used and not the typed one, because only here a handler can answer that the response is too large.
fn run(
    run_dir: &str,
    service: &str,
    config: ServerConfig,
    method: u16,
    handler: DispatchHandler,
    worker: &Worker,
) {
    let mut server =
        ManagedServer::with_workers(run_dir, service, config, method, Some(handler), WORKERS);
    let listening = server.listening_signal();
    let running = server.running_flag();
    std::thread::scope(|scope| {
        let served = scope.spawn(move || server.run());
        while !listening.wait(Duration::from_millis(100)) && !served.is_finished() {}
        if listening.is_set() {
            tracing::info!("the service {service} is at '{run_dir}/{service}.sock'");
            while !served.is_finished() && worker.stop.sleep(Duration::from_millis(500)) {}
        }
        running.store(false, std::sync::atomic::Ordering::Release);
        match served.join() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::error!(
                    "cannot serve {service} in '{run_dir}': {error:?}; it is not offered"
                );
            }
            Err(_) => tracing::error!("the server of {service} ended by a bug"),
        }
    });
}
