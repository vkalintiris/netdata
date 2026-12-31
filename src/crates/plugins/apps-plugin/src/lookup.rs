// SPDX-License-Identifier: GPL-3.0-or-later
//! The service `apps-lookup`: which process has an id, and which container it is in. The plugin that shows network
//! connections asks for thousands of processes at once.
//!
//! The threads of the service own nothing. They look into the last scan, and write the answer for the client when they have
//! what they need, so that no scan waits for a client.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use app_groups::Identity;
use netipc::{
    protocol::{
        APPS_CGROUP_HOST_ROOT, APPS_CGROUP_KNOWN, APPS_CGROUP_UNKNOWN_PERMANENT,
        APPS_CGROUP_UNKNOWN_RETRY_LATER, AppsLookupBuilder, AppsLookupRequestView, NIPC_UID_UNSET,
        NipcError, PID_LOOKUP_KNOWN, PID_LOOKUP_UNKNOWN,
    },
    service::apps_lookup::{Handler, ManagedServer, ServerConfig},
};

use crate::{
    caller::Directory,
    cgroups::{self, Cgroups, Container, is_host_root},
    ipc::{Endpoint, Latency, PREFERRED_PROFILE, PROFILES},
    table::Table,
};

const SERVICE: &str = "apps-lookup";
/// Clients that are served at the same time.
const WORKERS: usize = 2;
const PROCESSES_MAX: u32 = 8192;
/// The kernel has no longer names, and the protocol does not take them.
const NAME_MAX: usize = 15;

/// What is known of some processes.
pub struct Answer {
    /// The number of the scan that this is from.
    scan: u64,
    /// One for each id; None for a process that is not there.
    found: Vec<Option<Found>>,
}

struct Found {
    parent: u32,
    user: u32,
    started: u64,
    identity: Arc<Identity>,
    cgroup_status: u16,
    /// None for the processes of the host.
    cgroup: Option<Arc<str>>,
    container: Option<Arc<Container>>,
}

impl Answer {
    pub fn new(ids: &[u32], scan: u64, table: &Table, cgroups: &Cgroups) -> Self {
        let find = |id: &u32| {
            let process = table.get(*id)?;
            let (cgroup_status, container) = match process.cgroup.as_deref() {
                None => (APPS_CGROUP_UNKNOWN_RETRY_LATER, None),
                Some(path) if is_host_root(path) => (APPS_CGROUP_HOST_ROOT, None),
                Some(path) => match cgroups.answer(path) {
                    cgroups::Answer::Known(container) => {
                        (APPS_CGROUP_KNOWN, Some(container.clone()))
                    }
                    cgroups::Answer::Later => (APPS_CGROUP_UNKNOWN_RETRY_LATER, None),
                    cgroups::Answer::Never => (APPS_CGROUP_UNKNOWN_PERMANENT, None),
                },
            };
            Some(Found {
                parent: process.parent_id,
                user: process.user,
                started: process.started,
                identity: process.identity.clone(),
                cgroup_status,
                cgroup: process
                    .cgroup
                    .clone()
                    .filter(|_| cgroup_status != APPS_CGROUP_HOST_ROOT),
                container,
            })
        };
        Self {
            scan,
            found: ids.iter().map(find).collect(),
        }
    }
}

/// Numbers for the charts about the plugin.
#[derive(Debug, Default)]
pub struct Requests {
    pub answered: AtomicU64,
    pub failed: AtomicU64,
    pub latency: Latency,
}

pub struct Server {
    pub requests: Arc<Requests>,
}

impl Server {
    /// `ask` gives what the last scan found of some processes.
    pub fn start(
        endpoint: &Endpoint,
        ask: impl Fn(&[u32]) -> Answer + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let requests = Arc::new(Requests::default());
        let counted = requests.clone();
        let handle = move |request: &AppsLookupRequestView<'_>,
                           response: &mut AppsLookupBuilder<'_>| {
            let start = Instant::now();
            let answered = serve(request, response, &ask);
            counted.latency.observe(start.elapsed());
            let count = if answered.is_some() {
                &counted.answered
            } else {
                &counted.failed
            };
            count.fetch_add(1, Relaxed);
            answered.is_some()
        };
        let config = ServerConfig {
            supported_profiles: PROFILES,
            preferred_profiles: PREFERRED_PROFILE,
            auth_token: endpoint.token,
            ..ServerConfig::default()
        };
        let handler = Handler {
            handle: Some(Arc::new(handle)),
        };
        let directory = endpoint.directory.clone();
        std::thread::Builder::new()
            .name("P[appslookupipc]".into())
            .spawn(move || keep_serving(&directory, &config, &handler))?;
        Ok(Self { requests })
    }
}

/// Another plugin may still have the socket when we start.
fn keep_serving(directory: &Directory, config: &ServerConfig, handler: &Handler) {
    let mut pause = Duration::from_secs(5);
    loop {
        let (config, handler) = (config.clone(), handler.clone());
        let mut server =
            ManagedServer::with_workers(&directory.path, SERVICE, config, handler, WORKERS);
        let error: NipcError = match server.run() {
            Ok(()) => return,
            Err(error) => error,
        };
        tracing::warn!(
            "cannot offer the service {SERVICE} in '{}': {error:?}; trying again in {pause:?}",
            directory.path
        );
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_secs(300));
    }
}

fn serve(
    request: &AppsLookupRequestView<'_>,
    response: &mut AppsLookupBuilder<'_>,
    ask: &impl Fn(&[u32]) -> Answer,
) -> Option<()> {
    if request.item_count > PROCESSES_MAX {
        return None;
    }
    let ids: Vec<u32> = (0..request.item_count)
        .map(|at| request.item(at).ok())
        .collect::<Option<_>>()?;
    let answer = ask(&ids);
    response.set_generation(answer.scan);
    for (id, found) in ids.into_iter().zip(answer.found) {
        write(response, id, found.as_ref()).ok()?;
    }
    Some(())
}

fn write(
    response: &mut AppsLookupBuilder<'_>,
    id: u32,
    found: Option<&Found>,
) -> Result<(), NipcError> {
    let Some(found) = found else {
        return response.add(
            PID_LOOKUP_UNKNOWN,
            0,
            0,
            id,
            0,
            NIPC_UID_UNSET,
            0,
            b"",
            b"",
            b"",
            &[],
        );
    };
    let name = found.identity.name.as_bytes();
    let name = match name.get(..NAME_MAX).unwrap_or(name) {
        b"" => b"-",
        name => name,
    };
    let container = found.container.as_deref();
    let labels: Vec<(&[u8], &[u8])> = container
        .map(|container| container.labels.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|(key, value)| (key.as_bytes(), value.as_bytes()))
        .collect();
    response.add(
        PID_LOOKUP_KNOWN,
        found.cgroup_status,
        container.map_or(0, |container| container.orchestrator),
        id,
        found.parent,
        found.user,
        found.started,
        name,
        found.cgroup.as_deref().unwrap_or_default().as_bytes(),
        container.map_or(b"", |container| container.name.as_bytes()),
        &labels,
    )
}

#[cfg(all(test, target_os = "linux"))]
#[path = "lookup_tests.rs"]
mod tests;
