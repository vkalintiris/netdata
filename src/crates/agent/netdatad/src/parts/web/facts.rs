// SPDX-License-Identifier: GPL-3.0-or-later
//! What the endpoints ask of the daemon. Streaming answers for itself, see [`Streaming`], and so does the connection to
//! Cloud.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use nd_api::endpoints::{
    AgentFacts, DaemonFacts, Detections, NodeFunctions, RegistryFacts, ScrapeFormat, Scrapes,
    StreamFacts,
};
use nd_api::{Host, Hosts};
use nd_base::Seconds;
use nd_functions::HostFunctions;
use nd_model::Chart;
use nd_streaming::receive::Daemon;
use nd_text::JsonWriter;
use uuid::Uuid;

use crate::parts::ml::Ml;
use crate::parts::model::functions_of;
use crate::parts::streaming::Streaming;
use crate::settings::Settings;

type ModelHost = Arc<nd_model::Host>;

/// The hosts of the model, as the API finds them.
pub struct Nodes(pub Arc<nd_model::Hosts>);

impl Nodes {
    fn known(host: &ModelHost) -> Arc<Host> {
        Arc::new(Host {
            machine_guid: host.machine_guid,
            node_id: host.node_id.load().as_deref().copied(),
            hostname: host.info().hostname.to_string(),
            local: host.is_localhost,
        })
    }
}

impl Hosts for Nodes {
    fn localhost(&self) -> Arc<Host> {
        match self.0.localhost() {
            Some(host) => Self::known(&host),
            None => nd_log::fatal!("the web server started before the local host"),
        }
    }
    fn by_guid(&self, guid: &str) -> Option<Arc<Host>> {
        let host = self.0.by_guid(&Uuid::try_parse(guid).ok()?)?;
        Some(Self::known(&host))
    }
    fn by_node_id(&self, node_id: &str) -> Option<Arc<Host>> {
        let wanted = Uuid::try_parse(node_id).ok()?;
        let hosts = self.0.all();
        let host = hosts
            .iter()
            .find(|host| host.node_id.load().as_deref() == Some(&wanted))?;
        Some(Self::known(host))
    }
    fn by_hostname(&self, hostname: &str) -> Option<Arc<Host>> {
        self.0.by_hostname(hostname).map(|h| Self::known(&h))
    }
    fn all(&self) -> Vec<Arc<Host>> {
        self.0.all().iter().map(Self::known).collect()
    }
}

impl NodeFunctions for Nodes {
    fn of(&self, machine_guid: &Uuid) -> Option<Arc<HostFunctions>> {
        functions_of(&*self.0.by_guid(machine_guid)?)
    }
}

impl Detections for Nodes {
    fn write_detection(&self, host: &Host, json: &mut JsonWriter) {
        if let Some(host) = self.0.by_guid(&host.machine_guid) {
            Ml::write_detection(&host, json);
        }
    }
}

/// How often each was asked for. Only counted when the user allows telemetry.
#[derive(Default)]
pub struct Hits {
    pub prometheus: AtomicU64,
    pub shell: AtomicU64,
    pub json: AtomicU64,
    pub dashboard: AtomicU64,
}

pub struct Facts {
    pub nodes: Arc<Nodes>,
    pub nodes_version: Arc<AtomicU64>,
    pub hits: Arc<Hits>,
    settings: Arc<Settings>,
    streaming: Arc<Streaming>,
    cloud: nd_cloud::Cloud,
    /// The methods of `alarm-notify.sh`, once it told them.
    pub notification_methods: Arc<OnceLock<String>>,
    pub disk_quota_mib: u64,
    pub started: Seconds,
    exporting: Option<String>,
    telemetry: bool,
    page_cache_mib: u64,
    channel: &'static str,
    custom_info: String,
}

/// What [`Facts`] is made of that others know.
pub struct Known {
    pub nodes: Arc<Nodes>,
    pub nodes_version: Arc<AtomicU64>,
    pub notification_methods: Arc<OnceLock<String>>,
    pub disk_quota_mib: u64,
    pub started: Seconds,
    pub streaming: Arc<Streaming>,
    pub cloud: nd_cloud::Cloud,
    /// The connectors that are configured, when exporting is on.
    pub exporting: Option<String>,
}

impl Facts {
    pub fn new(settings: &Arc<Settings>, known: Known) -> Self {
        Self {
            nodes: known.nodes,
            nodes_version: known.nodes_version,
            hits: Arc::default(),
            streaming: known.streaming,
            cloud: known.cloud,
            notification_methods: known.notification_methods,
            disk_quota_mib: known.disk_quota_mib,
            started: known.started,
            exporting: known.exporting,
            telemetry: settings.telemetry(),
            page_cache_mib: settings.db.page_cache_mib,
            channel: settings.release_channel(),
            custom_info: settings.custom_dashboard_info(),
            settings: settings.clone(),
        }
    }

    pub fn hit(&self, counter: &AtomicU64) {
        if self.telemetry {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Scrapes for Facts {
    fn scraped(&self, format: ScrapeFormat) {
        self.hit(match format {
            ScrapeFormat::Shell => &self.hits.shell,
            ScrapeFormat::Json => &self.hits.json,
            ScrapeFormat::Prometheus => &self.hits.prometheus,
        });
    }
}

impl RegistryFacts for Facts {
    fn claim_id(&self, host: &Host) -> Option<String> {
        let host = self.nodes.0.by_guid(&host.machine_guid)?;
        self.streaming.claim_of(&host).map(|id| id.to_string())
    }
    fn cloud_status(&self) -> &'static str {
        self.cloud.status().as_str()
    }
    fn cloud_url(&self) -> String {
        self.cloud.url()
    }
    fn anonymous_statistics(&self) -> bool {
        // the dashboard asks it when it says hello
        self.hit(&self.hits.dashboard);
        self.telemetry
    }
    fn registry_hostname(&self, host: &Host) -> String {
        self.nodes.0.by_guid(&host.machine_guid).map_or_else(
            || host.hostname.clone(),
            |host| host.info().registry_hostname.to_string(),
        )
    }
}

impl AgentFacts for Facts {
    fn started(&self) -> Seconds {
        self.started
    }
    fn nodes_version(&self) -> u64 {
        self.nodes_version.load(Ordering::Relaxed)
    }
    fn write_functions(&self, host: &ModelHost, json: &mut JsonWriter) {
        if let Some(functions) = functions_of(host) {
            functions.write_json(json);
        }
    }
    // no function belongs to one chart any more
    fn write_chart_functions(&self, _: &Arc<Chart>, _: &mut JsonWriter) {}
    fn dyncfg_available(&self, host: &ModelHost) -> bool {
        host.is_localhost || functions_of(host).is_some_and(|f| f.available("config"))
    }
}

impl DaemonFacts for Facts {
    // C answers `info` with 503 until it has started, and children wait for the same
    fn ready(&self) -> bool {
        Daemon::accepts_children(&*self.streaming)
    }
    fn release_channel(&self) -> &str {
        self.channel
    }
    fn custom_info(&self) -> &str {
        &self.custom_info
    }
    fn claim_id(&self, host: &ModelHost) -> Option<Uuid> {
        self.streaming.claim_of(host)
    }
    fn claimed(&self) -> bool {
        self.cloud.claim_id().is_some()
    }
    fn cloud_online(&self) -> bool {
        self.cloud.online()
    }
    fn cloud_state(&self) -> String {
        self.cloud.state_json()
    }
    fn disk_quota_mb(&self) -> u64 {
        self.disk_quota_mib
    }
    fn page_cache_mb(&self) -> u64 {
        self.page_cache_mib
    }
    fn web_enabled(&self) -> bool {
        self.settings.has_web_server()
    }
    fn stream_enabled(&self) -> bool {
        self.settings.facts.stream_child
    }
    fn stream_compression(&self, host: &ModelHost) -> bool {
        let sender = StreamFacts::sender(&*self.streaming, host);
        sender.is_some_and(|sender| sender.compression)
    }
    fn notification_methods(&self) -> Option<String> {
        self.notification_methods.get().cloned()
    }
    fn exporting_enabled(&self) -> bool {
        self.exporting.is_some()
    }
    fn exporting_connectors(&self) -> String {
        self.exporting.clone().unwrap_or_default()
    }
    fn prometheus_hits(&self) -> u64 {
        self.hits.prometheus.load(Ordering::Relaxed)
    }
    fn shell_hits(&self) -> u64 {
        self.hits.shell.load(Ordering::Relaxed)
    }
    fn json_hits(&self) -> u64 {
        self.hits.json.load(Ordering::Relaxed)
    }
    fn dashboard_hits(&self) -> u64 {
        self.hits.dashboard.load(Ordering::Relaxed)
    }
}
