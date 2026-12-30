// SPDX-License-Identifier: GPL-3.0-or-later
//! The hosts, charts and dimensions of `nd-model`, and the hooks that connect all engines.
//!
//! - Needs: tiers from [`storage`](super::storage), the archived hosts of [`metadata`](super::metadata), the system
//!   information for the labels of the local host, [`contexts`](super::contexts), and [`functions`](super::functions).
//! - Gives: `Arc<nd_model::Hosts>`, to nearly every part.
//! - Runs: a task that removes obsolete charts and hosts that are gone (C: the service thread), until
//!   [`Step::Maintenance`]; [`local`] looks at what changes on this machine.
//! - Stop: [`Step::HostCollection`] closes the metrics of all hosts in the engine, before [`Step::Storage`] closes that. It
//!   waits for charts that are locked, up to the limit of the step.
//! - [`removal`]: the commands of `netdatacli` for nodes that do not come back.
//!
//! `Engines` below gives the hooks of the model to the engines. What an engine hears of, and why in that order, is said at
//! each of its methods.

pub mod local;
pub mod removal;

use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nd_base::{DbMode, Microseconds, Seconds};
use nd_config::sections::db::{Backfill, Db};
use nd_contexts::Identity;
use nd_functions::{Functions, HostFunctions};
use nd_health::Health;
use nd_log::fatal;
use nd_metadata::{ArchivedHost, LoadPolicy, Write};
use nd_model::{
    Chart, Counts, Dimension, Hooks, Host, HostData, HostFlags, HostSpec, Hosts, Settings, SlotId,
    UpdateStream,
};
use nd_status_file::{Metrics, NodeCounts, Pair};
use nd_stream_proto::handshake::HandshakeReason;
use nd_system_info::SystemInfo;
use uuid::Uuid;

use super::cloud::Cloud;
use super::contexts::{Contexts, Late};
use super::metadata::{Metadata, pending};
use super::ml::Ml;
use super::storage;
use super::streaming::{Announcer, Streaming};
use crate::built;
use crate::frame::Parts;
use crate::settings::Settings as Options;
use crate::shutdown::Step;
use crate::status::{StatusFile, now_s};

/// C looks as often (`SERVICE_HEARTBEAT`).
const CLEAN_UP_EVERY: Duration = Duration::from_secs(10);

/// The functions of a host, if it has some.
pub fn functions_of(host: &Host) -> Option<Arc<HostFunctions>> {
    host.slots.get(SlotId::Functions)
}

/// The one implementation of the hooks. [`Hooks`] says which of them run with a chart locked: an engine that is called there
/// must not wait and must not lock a chart.
///
/// An engine that is not called has another way to learn of the change, or does not need it:
///
/// - Metadata: the model marks what changed, and [`pending`] looks for the marks every second. It is told only of rows that
///   have to go.
/// - What an engine keeps of an object is in the slots of that object, and goes with it.
/// - Children that connect and leave are told by [`streaming`](super::streaming), in `connected` and `disconnected`. This
///   starts and stops their machine learning and switches their alerts.
struct Engines {
    contexts: Contexts,
    metadata: Arc<Metadata>,
    functions: Arc<Functions>,
    health: Arc<Health>,
    ml: Option<Arc<Ml>>,
    streaming: Arc<Streaming>,
    cloud: Cloud,
    /// Those of the local host exist before it.
    local_functions: Arc<HostFunctions>,
    local_announcer: Announcer,
    /// Changes when a host comes or goes.
    nodes_version: Arc<AtomicU64>,
}

fn identity(host: &Host) -> Identity {
    Identity {
        hostname: host.info().hostname.clone(),
        node_id: host.node_id.load().as_deref().copied(),
    }
}

/// Whether the catalogue has to look for samples of an earlier run. Those of a memory engine went with it, but a host
/// in memory may have higher tiers on disk.
fn is_stored(host: &Host) -> bool {
    let on_disk = |tier: &nd_model::HostTier| tier.engine.mode() == DbMode::DbEngine;
    host.mode == DbMode::DbEngine || host.tiers.iter().any(on_disk)
}

impl Engines {
    /// The host is in the catalogue, with its present name.
    fn catalogue(&self, host: &Arc<Host>) {
        if host.flags().contains(HostFlags::REMOVED) {
            return;
        }
        let contexts = self
            .contexts
            .add_host(host.machine_guid, identity(host), is_stored(host));
        if !is_stored(host) {
            // there is nothing to load, and nobody else says so
            host.clear_flags(HostFlags::PENDING_CONTEXT_LOAD);
        }
        if nd_contexts::model::host(host).is_none() {
            nd_contexts::model::attach_host(host, contexts);
            self.nodes_version.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn offer_functions(&self, host: &Arc<Host>) {
        if functions_of(host).is_none() {
            let functions = if host.is_localhost {
                self.local_announcer.connect(host, &self.streaming);
                self.local_functions.clone()
            } else {
                let announcer = Announcer::default();
                announcer.connect(host, &self.streaming);
                self.functions.host(announcer)
            };
            host.slots.set(SlotId::Functions, functions);
        }
    }
}

impl Hooks for Engines {
    // Contexts know every identity that is stored, also of what has no samples. The database is not asked.
    fn known_chart(&self, host: &Host, id: &str, context: &str) -> Option<Uuid> {
        nd_contexts::model::known_chart(host, context, id)
    }
    fn known_dimension(&self, chart: &Chart, id: &str) -> Option<Uuid> {
        nd_contexts::model::known_dimension(chart, id)
    }

    // No engine looks at what another one did here. An archived host has no functions, they come back with `host_revived`.
    fn host_changed(&self, host: &Arc<Host>) {
        self.catalogue(host);
        if let Some(ml) = &self.ml {
            ml.host_changed(host);
        }
        self.health.host_changed(host);
        if !host.flags().contains(HostFlags::ARCHIVED) {
            self.offer_functions(host);
        }
        if let Some(sender) = self.streaming.sender() {
            sender.host_changed(host);
        }
        self.cloud.nodes.host_changed(host);
    }
    // Only contexts keep how far the history goes back.
    fn chart_replicated(&self, chart: &Arc<Chart>) {
        nd_contexts::model::chart_replicated(chart);
    }
    // The receiver first: it still collects, so nothing of the host can be taken apart before it is gone. The sender after
    // machine learning, which sends models through it. Cloud last: it looks at which functions the host has then.
    fn host_archiving(&self, host: &Arc<Host>) {
        let reason = HandshakeReason::HOST_CLEANUP;
        self.streaming.disconnect(host, reason);
        self.health.host_archiving(host);
        if let Some(ml) = &self.ml {
            ml.stop_host(host);
        }
        if let Some(sender) = self.streaming.sender() {
            sender.stop(host, reason);
        }
        if let Some(functions) = functions_of(host) {
            functions.close();
            host.slots.clear(SlotId::Functions);
        }
        self.cloud.nodes.host_archiving(host);
    }
    // If the description is new, `host_changed` follows. The sender starts when somebody collects the host again, and machine
    // learning when the child is connected or when it finds that a plugin collects the host.
    fn host_revived(&self, host: &Arc<Host>) {
        self.offer_functions(host);
        self.health.host_revived(host);
        self.catalogue(host);
    }
    // `host_archiving` was called before, so health, machine learning and streaming have nothing left of it. Cloud first: it has to
    // say goodbye with the node id. The stored alerts of the host go with the clean-up of the metadata.
    fn host_removed(&self, host: &Arc<Host>, replaced: bool) {
        self.cloud.nodes.host_removed(host, replaced);
        self.contexts.remove_host(&host.machine_guid);
        self.nodes_version.fetch_add(1, Ordering::Relaxed);
        if replaced {
            // its successor finds what is stored of it
            self.contexts
                .add_host(host.machine_guid, identity(host), is_stored(host));
        } else {
            // or the next start restores it again
            self.metadata
                .submit_or_log(vec![Write::UnregisterNode(host.machine_guid)]);
        }
    }
    // Alerts read the variables when they are evaluated.
    fn host_variable_changed(&self, host: &Host, name: &str, value: f64) {
        if let Some(sender) = self.streaming.sender() {
            sender.host_variable_changed(host, name, value);
        }
    }
    fn disconnect_child(&self, host: &Arc<Host>) {
        let reason = HandshakeReason::LOCAL_VNODE_CLAIMED;
        self.streaming.disconnect(host, reason);
    }
    // Only contexts and streaming know something of it that [`HostData`] has.
    fn host_data(&self, host: &Host) -> HostData {
        let mut data = nd_contexts::model::host_data(host);
        self.streaming.complete(host, &mut data);
        data
    }
    #[inline]
    fn update_stream(
        &self,
        chart: &Arc<Chart>,
        now: Microseconds,
    ) -> Option<Box<dyn UpdateStream>> {
        self.streaming.sender()?.update_stream(chart, now)
    }

    // No engine looks at what another one did here.
    fn chart_changed(&self, chart: &Arc<Chart>) {
        nd_contexts::model::chart_changed(chart);
        self.health.chart_changed(chart);
        if let Some(ml) = &self.ml {
            ml.chart_changed(chart);
        }
        if let Some(sender) = self.streaming.sender() {
            sender.chart_changed(chart);
        }
    }
    // With the chart locked. What machine learning has of it goes with its slot. Its row goes with that of its last dimension.
    fn chart_removed(&self, chart: &Arc<Chart>) {
        if let Some(sender) = self.streaming.sender() {
            sender.chart_removed(chart);
        }
        self.health.chart_removed(chart);
        nd_contexts::model::chart_removed(chart);
    }
    // Machine learning looks for the state of the chart that `chart_changed` made. Health finds the dimensions of a chart when it
    // evaluates, and the sender when it sends.
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        nd_contexts::model::dimension_changed(chart, dimension);
        if let Some(ml) = &self.ml {
            ml.dimension_changed(chart, dimension);
        }
    }
    // With the chart locked. While there are samples the row stays, as a dimension that comes back continues them.
    fn dimension_removed(
        &self,
        chart: &Arc<Chart>,
        dimension: &Arc<Dimension>,
        has_retention: bool,
    ) {
        nd_contexts::model::dimension_removed(chart, dimension);
        // the ring of a memory engine goes with the dimension
        if !has_retention || chart.mode != DbMode::DbEngine {
            self.metadata
                .submit_or_log(vec![Write::DeleteDimension(dimension.uuid)]);
        }
    }

    fn collect_point_begin(&self, chart: &Chart) {
        if let Some(ml) = &self.ml {
            ml.point_begins(chart);
        }
    }
    fn collect_is_anomalous(
        &self,
        dimension: &Dimension,
        _: Seconds,
        value: f64,
        exists: bool,
    ) -> Option<bool> {
        nd_contexts::model::collect_sample(dimension);
        let value = exists.then_some(value);
        self.ml.as_ref()?.is_anomalous(dimension, value)
    }
    fn collect_received_anomaly(&self, dimension: &Dimension, is_anomalous: bool) {
        nd_contexts::model::collect_sample(dimension);
        if let Some(ml) = &self.ml {
            ml.received(dimension, is_anomalous);
        }
    }
    fn collect_point_end(&self, chart: &Chart) {
        if let Some(ml) = &self.ml {
            ml.point_ends(chart);
        }
    }
}

fn settings(db: &Db, backfill: Backfill) -> Settings {
    Settings {
        gap_when_lost: u32::try_from(db.gap_when_lost_iterations_above).unwrap_or(u32::MAX),
        backfill: match backfill {
            Backfill::New => nd_model::Backfill::New,
            Backfill::Full => nd_model::Backfill::Full,
            Backfill::None => nd_model::Backfill::None,
        },
        cleanup_obsolete_charts_after: db.cleanup_obsolete_charts_seconds,
        cleanup_orphan_hosts_after: db.cleanup_orphan_hosts_seconds,
        cleanup_ephemeral_hosts_after: db.cleanup_ephemeral_hosts_seconds,
    }
}

/// What the model is made of.
pub struct Needs {
    pub settings: Arc<Options>,
    pub storage: Arc<storage::Joined>,
    pub metadata: Arc<Metadata>,
    pub contexts: Contexts,
    pub functions: Arc<Functions>,
    pub health: Arc<Health>,
    pub ml: Option<Arc<Ml>>,
    pub streaming: Arc<Streaming>,
    pub cloud: Cloud,
    pub local_functions: Arc<HostFunctions>,
    pub local_announcer: Announcer,
    /// Filled here.
    pub late: Late,
    pub about: local::About,
}

pub struct Joined {
    pub hosts: Arc<Hosts>,
    pub localhost: Arc<Host>,
    pub nodes_version: Arc<AtomicU64>,
}

/// A host that the last run knew. It is there for queries, and waits for somebody to collect it.
fn restore(hosts: &Arc<Hosts>, storage: &storage::Joined, stored: ArchivedHost, now: Seconds) {
    let row = &stored.host;
    let mut system = SystemInfo::default();
    system.hops = i16::try_from(row.hops).unwrap_or(1);
    for (name, value) in &stored.system_info {
        system.set_by_name(name, value);
    }
    let guid = row.id.to_string();
    let spec = HostSpec {
        machine_guid: &guid,
        hostname: &row.hostname,
        registry_hostname: &row.registry_hostname,
        os: &row.os,
        timezone: &row.timezone,
        abbreviated_timezone: &row.abbrev_timezone,
        utc_offset: row.utc_offset,
        program_name: &row.program_name,
        program_version: &row.program_version,
        update_every: u32::try_from(row.update_every).unwrap_or(1),
        ephemeral: stored.ephemeral,
        system: Arc::new(system),
        mode: storage.mode,
        history: storage.history,
        tiers: storage.tiers.clone(),
    };
    let labels = pending::labels(stored.labels);
    match hosts.define_archived_host(&spec, labels, row.last_connected, now) {
        Ok(host) => {
            if let Some(id) = stored.node_id {
                host.node_id.store(Some(Arc::new(id)));
            }
            hosts.hooks.host_changed(&host);
        }
        Err(e) => tracing::error!("METADATA: cannot restore the host '{}': {e}", row.hostname),
    }
}

fn restore_all(hosts: &Arc<Hosts>, needs: &Needs) {
    let now = now_s();
    let policy = LoadPolicy {
        now,
        cleanup_ephemeral_after: needs.settings.db.cleanup_ephemeral_hosts_seconds,
    };
    let loaded = needs.metadata.read(|reader| {
        reader.for_each_archived_host(policy, |stored| {
            restore(hosts, &needs.storage, stored, now);
            ControlFlow::Continue(())
        })
    });
    match loaded {
        None | Some(Ok(_)) => {}
        Some(Err(e)) => tracing::error!("METADATA: cannot read the stored hosts: {e}"),
    }
}

/// Makes the local host and the archived ones. It reads the databases.
pub fn open(needs: &Needs) -> Joined {
    let Needs {
        settings: options,
        storage,
        about,
        ..
    } = needs;
    let nodes_version = Arc::new(AtomicU64::new(0));
    let engines = Engines {
        contexts: needs.contexts.clone(),
        metadata: needs.metadata.clone(),
        functions: needs.functions.clone(),
        health: needs.health.clone(),
        ml: needs.ml.clone(),
        streaming: needs.streaming.clone(),
        cloud: needs.cloud.clone(),
        local_functions: needs.local_functions.clone(),
        local_announcer: needs.local_announcer.clone(),
        nodes_version: nodes_version.clone(),
    };
    let hosts = Hosts::new(settings(&options.db, storage.backfill), Arc::new(engines));
    // there is one model
    let _ = needs.late.set(hosts.clone());

    let registry_hostname = options.registry_hostname();
    let spec = HostSpec {
        machine_guid: &about.guid,
        hostname: &options.host.hostname,
        registry_hostname: &registry_hostname,
        os: std::env::consts::OS,
        timezone: &about.timezone.name,
        abbreviated_timezone: &about.timezone.abbreviation,
        utc_offset: about.timezone.offset,
        program_name: "netdata",
        program_version: built::VERSION,
        update_every: u32::try_from(options.db.update_every).unwrap_or(1),
        ephemeral: options
            .config
            .get_bool("global", "is ephemeral node", false),
        system: about.system.clone(),
        mode: storage.mode,
        history: storage.history,
        tiers: storage.tiers.clone(),
    };
    let localhost = match hosts.define_localhost(&spec, now_s()) {
        Ok(host) => host,
        Err(e) => fatal!("Cannot create the local host: {e}"),
    };
    let node_id = needs
        .metadata
        .read(|reader| reader.node_id(localhost.machine_guid));
    match node_id {
        Some(Ok(Some(id))) => {
            localhost.node_id.store(Some(Arc::new(id)));
            // the catalogue has it without
            hosts.hooks.host_changed(&localhost);
        }
        Some(Err(e)) => tracing::error!("METADATA: cannot read the node id of this host: {e}"),
        _ => {}
    }
    restore_all(&hosts, needs);
    Joined {
        hosts,
        localhost,
        nodes_version,
    }
}

/// What the status file tells of the hosts.
fn metrics(counts: &Counts) -> Metrics {
    let pair = |collected, available| Pair {
        collected,
        available,
    };
    Metrics {
        nodes: NodeCounts {
            total: counts.hosts as u64,
            receiving: counts.receiving as u64,
            sending: counts.sending as u64,
            archived: counts.archived as u64,
        },
        metrics: pair(counts.collected_metrics, counts.metrics),
        instances: pair(counts.collected_instances, counts.instances),
        contexts: pair(counts.collected_contexts, counts.contexts),
    }
}

/// Starts what the model needs regularly, and tells how it ends.
pub fn start(parts: &mut Parts, joined: &Joined, status: &Arc<StatusFile>) {
    let ending = joined.hosts.clone();
    parts.on_stop_blocking(Step::HostCollection, "collection of the hosts", move || {
        ending.end_collection();
    });
    let (hosts, status) = (joined.hosts.clone(), status.clone());
    parts.every_blocking(
        Step::Maintenance,
        "obsolete charts",
        CLEAN_UP_EVERY,
        move || {
            hosts.clean_up(now_s());
            let now = metrics(&hosts.counts());
            status.tell(|moment| moment.metrics = now);
        },
    );
}

#[cfg(test)]
mod tests {
    use nd_dbengine::{Engine, EngineConfig, TierConfig};
    use nd_memdb::{MemTier, MemoryMode};
    use nd_model::HostTier;

    use super::*;

    /// A host in memory: what it has on disk decides whether contexts look at the database.
    #[test]
    fn higher_tiers_on_disk_make_a_host_stored() {
        let dir = tempfile::tempdir().unwrap();
        let config = EngineConfig {
            direct_io: false,
            ..EngineConfig::new(dir.path(), vec![TierConfig::default(); 2])
        };
        let engine = Engine::open(config).unwrap();
        let memory = HostTier {
            engine: Arc::new(MemTier::new(MemoryMode::Ram, 1024, 1)),
            grouping: 1,
        };
        let disk = HostTier {
            engine: engine.tier(1).unwrap(),
            grouping: 60,
        };
        let options = Settings {
            gap_when_lost: 3,
            backfill: nd_model::Backfill::New,
            cleanup_obsolete_charts_after: 3600,
            cleanup_orphan_hosts_after: 3600,
            cleanup_ephemeral_hosts_after: 0,
        };
        let hosts = Hosts::new(options, Arc::new(NoHooks));
        let host = |tiers: Vec<HostTier>| {
            let spec = HostSpec {
                machine_guid: "11111111-2222-3333-4444-555555555555",
                hostname: "child",
                registry_hostname: "child",
                os: "linux",
                timezone: "UTC",
                abbreviated_timezone: "UTC",
                utc_offset: 0,
                program_name: "netdata",
                program_version: "v0",
                update_every: 1,
                ephemeral: false,
                system: Default::default(),
                mode: DbMode::Ram,
                history: 1024,
                tiers: tiers.into(),
            };
            let labels = Default::default();
            hosts.define_archived_host(&spec, labels, 0, 1).unwrap()
        };
        let mixed = host(vec![memory.clone(), disk]);
        assert!(is_stored(&mixed));
        hosts.remove_host(&mixed).unwrap();
        assert!(!is_stored(&host(vec![memory])));
    }

    struct NoHooks;
    impl Hooks for NoHooks {}
}
