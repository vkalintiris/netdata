// SPDX-License-Identifier: GPL-3.0-or-later
//! The thread that asks.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use netipc::{
    protocol::{
        APPS_CGROUP_HOST_ROOT, APPS_CGROUP_KNOWN, APPS_CGROUP_UNKNOWN_PERMANENT,
        APPS_CGROUP_UNKNOWN_RETRY_LATER, AppsLookupItemView, NipcError, ORCHESTRATOR_DOCKER,
        ORCHESTRATOR_K8S, ORCHESTRATOR_KVM, ORCHESTRATOR_LXC, ORCHESTRATOR_NSPAWN,
        ORCHESTRATOR_PODMAN, ORCHESTRATOR_SYSTEMD, PID_LOOKUP_KNOWN, PID_LOOKUP_OVERSIZED_ITEM,
        PID_LOOKUP_UNKNOWN, PROFILE_BASELINE, StrView,
    },
    service::apps_lookup::{AppsLookupClient, ClientAbortHandle, ClientConfig},
};

use super::{BATCH_MAX, Id, Shared, metrics::Metrics};
use crate::cgroup::{Cgroup, Orchestrator, Status};

const SERVICE: &str = "apps-lookup";
const TIMEOUT_MS: u32 = 5_000;
/// Between two attempts to connect.
const RETRY: Duration = Duration::from_secs(1);

/// The connection to `apps.plugin`.
pub(super) struct Client {
    ipc: AppsLookupClient,
    was_connected: bool,
    next_try: Option<Instant>,
    /// Only the first of several troubles is logged.
    has_complained: bool,
}

/// What the answer says of one process.
enum Item {
    Found(Id, Cgroup),
    Unknown(u32),
    Broken,
}

impl Client {
    /// Uses the plain socket only. The other profiles of netipc go through files in the directory of the sockets, which the
    /// user of the agent may change, and this program has more rights than that user.
    pub fn new(run_dir: &str, auth_token: u64) -> Self {
        let config = ClientConfig {
            supported_profiles: PROFILE_BASELINE,
            preferred_profiles: PROFILE_BASELINE,
            auth_token,
            ..ClientConfig::default()
        };
        let mut ipc = AppsLookupClient::new(run_dir, SERVICE, config);
        ipc.set_call_timeout(TIMEOUT_MS);
        Self {
            ipc,
            was_connected: false,
            next_try: None,
            has_complained: false,
        }
    }

    pub fn abort_handle(&self) -> ClientAbortHandle {
        self.ipc.abort_handle()
    }

    fn connect(&mut self, metrics: &Metrics) -> bool {
        if self.ipc.ready() {
            return true;
        }
        if self.next_try.is_some_and(|next| Instant::now() < next) {
            return false;
        }
        metrics.connects.add(1);
        self.ipc.refresh();
        if self.ipc.ready() {
            tracing::info!("connected to apps.plugin for the cgroups of processes");
            self.was_connected = true;
            return true;
        }
        if self.was_connected {
            metrics.disconnects.add(1);
            tracing::warn!(
                "lost apps.plugin; cgroups of new processes are not known until it is back"
            );
        } else if self.next_try.is_none() {
            tracing::info!(
                "apps.plugin does not answer yet; the cgroups of processes are not known"
            );
        }
        self.was_connected = false;
        self.next_try = Some(Instant::now() + RETRY);
        false
    }

    /// None when there is no answer.
    fn ask(&mut self, pids: &[u32], metrics: &Metrics) -> Option<Vec<Item>> {
        if !self.connect(metrics) {
            return None;
        }
        metrics.sent.add(1);
        let start = Instant::now();
        let answer = self.ipc.call(pids);
        metrics.requests.observe(start.elapsed());
        let trouble = match answer {
            Ok(answer) => {
                metrics.responded.add(1);
                if answer.item_count as usize == pids.len() {
                    self.has_complained = false;
                    let items = (0..answer.item_count).map(|index| match answer.item(index) {
                        Ok(item) => read(&item),
                        Err(_) => Item::Broken,
                    });
                    return Some(items.collect());
                }
                format!("{} answers to {} questions", answer.item_count, pids.len())
            }
            // the end came while it waited
            Err(NipcError::Aborted) => return None,
            Err(error) => {
                if error != NipcError::Timeout {
                    metrics.disconnects.add(1);
                }
                format!("{error:?}")
            }
        };
        metrics.failed.add(1);
        if !self.has_complained {
            tracing::warn!("cannot ask apps.plugin for the cgroups of processes: {trouble}");
            self.has_complained = true;
        }
        None
    }
}

fn read(item: &AppsLookupItemView<'_>) -> Item {
    match item.status {
        PID_LOOKUP_KNOWN => {}
        // too large is as good as unknown: it will not be smaller next time
        PID_LOOKUP_UNKNOWN | PID_LOOKUP_OVERSIZED_ITEM => return Item::Unknown(item.pid),
        _ => return Item::Broken,
    }
    let status = match item.cgroup_status {
        APPS_CGROUP_KNOWN => Status::Known,
        APPS_CGROUP_HOST_ROOT => Status::HostRoot,
        APPS_CGROUP_UNKNOWN_PERMANENT => Status::UnknownPermanent,
        APPS_CGROUP_UNKNOWN_RETRY_LATER => Status::RetryLater,
        _ => return Item::Broken,
    };
    let labels = (0..item.label_count.into())
        .map_while(|index| item.label(index).ok())
        .map(|label| (text(&label.key), text(&label.value)))
        .collect();
    let cgroup = Cgroup {
        status,
        orchestrator: orchestrator(item.orchestrator),
        path: text(&item.cgroup_path),
        name: text(&item.cgroup_name),
        labels,
    };
    Item::Found((item.pid, item.starttime), cgroup)
}

fn orchestrator(number: u16) -> Orchestrator {
    match number {
        ORCHESTRATOR_SYSTEMD => Orchestrator::Systemd,
        ORCHESTRATOR_DOCKER => Orchestrator::Docker,
        ORCHESTRATOR_K8S => Orchestrator::Kubernetes,
        ORCHESTRATOR_KVM => Orchestrator::Kvm,
        ORCHESTRATOR_LXC => Orchestrator::Lxc,
        ORCHESTRATOR_PODMAN => Orchestrator::Podman,
        ORCHESTRATOR_NSPAWN => Orchestrator::Nspawn,
        _ => Orchestrator::Unknown,
    }
}

fn text(view: &StrView<'_>) -> String {
    String::from_utf8_lossy(view.as_bytes()).into_owned()
}

pub(super) struct Worker {
    shared: Arc<Shared>,
    client: Client,
}

impl Worker {
    pub fn new(shared: Arc<Shared>, client: Client) -> Self {
        Self { shared, client }
    }

    pub fn run(mut self) {
        while let Some(batch) = self.next_batch() {
            let answer = self.client.ask(&batch, &self.shared.metrics);
            self.settle(answer.unwrap_or_default());
        }
    }

    /// Waits for questions. None at the end.
    fn next_batch(&self) -> Option<Vec<u32>> {
        let mut state = self
            .shared
            .work
            .wait_while(self.shared.state(), |state| {
                !state.end && state.queue.is_empty()
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.end {
            return None;
        }
        let count = state.queue.len().min(BATCH_MAX);
        let batch: Vec<u32> = state.queue.drain(..count).collect();
        state.asked.extend(&batch);
        self.shared.metrics.waiting.set(state.queue.len());
        Some(batch)
    }

    /// Keeps the answers, and wakes those who wait. Questions without an answer are over too: who still wants to know asks
    /// again.
    fn settle(&self, items: Vec<Item>) {
        let metrics = &self.shared.metrics;
        let mut state = self.shared.state();
        for item in items {
            match item {
                Item::Found(id, cgroup) => {
                    if cgroup.status == Status::RetryLater {
                        metrics.unknown.add(1);
                    }
                    state.cache.put(id, cgroup, metrics);
                }
                Item::Unknown(pid) => {
                    metrics.unknown.add(1);
                    state.cache.remove(pid);
                }
                Item::Broken => metrics.failed.add(1),
            }
        }
        state.trim(metrics);
        state.asked.clear();
        self.shared.settled.notify_all();
    }
}
