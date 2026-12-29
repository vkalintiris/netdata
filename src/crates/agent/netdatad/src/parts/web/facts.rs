// SPDX-License-Identifier: GPL-3.0-or-later
//! What the endpoints ask of the daemon. The engines that are not joined yet answer here as they are: health, machine
//! learning and streaming are off, and the agent is not claimed.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use nd_api::data::AlertInfo;
use nd_api::endpoints::{
    AgentFacts, AlertFacts, DaemonFacts, HealthState, Link, MlFacts, MlMetrics, MlState,
    NodeFunctions, RegistryFacts, Sender, StreamFacts, write_streaming_path,
};
use nd_api::selection::{AlertValue, Health};
use nd_api::{Cloud, Host, Hosts};
use nd_base::Seconds;
use nd_functions::HostFunctions;
use nd_model::{Chart, HostFlags};
use nd_stream_proto::Capabilities;
use nd_stream_proto::path::{OwnEntry, PathEntry, StreamPath};
use nd_text::JsonWriter;
use uuid::Uuid;

use crate::built;
use crate::parts::model::functions_of;
use crate::settings::Settings;

type ModelHost = Arc<nd_model::Host>;

/// The hosts of the model, as the API finds them.
pub struct Nodes(pub Arc<nd_model::Hosts>);

impl Nodes {
    fn known(host: &ModelHost) -> Arc<Host> {
        Arc::new(Host {
            machine_guid: host.machine_guid,
            node_id: host.node_id.load().as_deref().copied(),
            hostname: host.info().registry_hostname.to_string(),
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

/// How often each was asked for. Only counted when the user allows telemetry.
#[derive(Default)]
pub struct Hits {
    pub prometheus: AtomicU64,
    pub shell: AtomicU64,
    pub json: AtomicU64,
    pub dashboard: AtomicU64,
}

/// `stable` or `nightly`: what the installer noted, or else what the version looks like.
fn release_channel(config: &Path) -> &'static str {
    let noted = std::fs::read_to_string(config.join(".environment")).unwrap_or_default();
    let channel = noted
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(name, _)| name.trim() == "RELEASE_CHANNEL")
        .map(|(_, value)| value.trim().trim_matches(['"', '\'']));
    match channel {
        Some("stable") => "stable",
        Some("nightly") => "nightly",
        _ if built::VERSION.contains('-') => "nightly",
        _ => "stable",
    }
}

pub struct Facts {
    pub nodes: Arc<Nodes>,
    pub nodes_version: Arc<AtomicU64>,
    pub hits: Arc<Hits>,
    pub cloud_url: String,
    /// The methods of `alarm-notify.sh`, once it told them.
    pub notification_methods: Arc<OnceLock<String>>,
    pub disk_quota_mib: u64,
    pub started: Seconds,
    /// The medians of the last starts and stops, in milliseconds.
    pub start_time_ms: u32,
    pub shutdown_time_ms: u32,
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
    pub start_time_ms: u32,
    pub shutdown_time_ms: u32,
}

impl Facts {
    pub fn new(settings: &Settings, known: Known) -> Self {
        let config = &settings.config;
        Self {
            nodes: known.nodes,
            nodes_version: known.nodes_version,
            hits: Arc::default(),
            cloud_url: settings.cloud_url.clone(),
            notification_methods: known.notification_methods,
            disk_quota_mib: known.disk_quota_mib,
            started: known.started,
            start_time_ms: known.start_time_ms,
            shutdown_time_ms: known.shutdown_time_ms,
            telemetry: settings.telemetry(),
            page_cache_mib: settings.db.page_cache_mib,
            channel: release_channel(&settings.directories.config),
            custom_info: config.get("web", "custom dashboard_info.js", ""),
        }
    }

    pub fn hit(&self, counter: &AtomicU64) {
        if self.telemetry {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl RegistryFacts for Facts {
    fn claim_id(&self, _: &Host) -> Option<String> {
        None
    }
    fn cloud_status(&self) -> &'static str {
        "available"
    }
    fn cloud_url(&self) -> String {
        self.cloud_url.clone()
    }
    fn anonymous_statistics(&self) -> bool {
        // the dashboard asks it when it says hello
        self.hit(&self.hits.dashboard);
        self.telemetry
    }
}

impl Cloud for Facts {
    fn claim_id(&self) -> Option<Uuid> {
        None
    }
    fn is_claim_id_of_any(&self, _: Uuid) -> bool {
        false
    }
    fn write_status(&self, json: &mut JsonWriter, now: Seconds) {
        json.member_add_object("cloud");
        json.member_add_uint64("id", 0);
        json.member_add_string("status", "available");
        json.member_add_time_t("since", self.started);
        json.member_add_time_t("age", now.saturating_sub(self.started));
        json.member_add_string("url", &self.cloud_url);
        json.member_add_string("reason", "Agent is not claimed yet");
        json.object_close();
    }
}

impl AlertFacts for Facts {
    fn health(&self, _: &ModelHost) -> HealthState {
        HealthState::Disabled
    }
    fn versions(&self, _: &ModelHost) -> (u64, u64) {
        (0, 0)
    }
    fn write_chart_alarms(&self, _: &Arc<Chart>, json: &mut JsonWriter) {
        json.member_add_object("alarms");
        json.object_close();
    }
}

impl Health for Facts {
    fn alerts(&self, _: &Arc<Chart>) -> Vec<AlertInfo> {
        Vec::new()
    }
    fn alert(&self, _: &Arc<Chart>, _: &str) -> Option<AlertValue> {
        None
    }
    fn versions(&self) -> (u64, u64) {
        (0, 0)
    }
}

impl StreamFacts for Facts {
    fn source(&self, _: &ModelHost) -> Option<Link> {
        None
    }
    fn offline_reason(&self, _: &ModelHost) -> Option<&'static str> {
        None
    }
    fn sender(&self, _: &ModelHost) -> Option<Sender> {
        None
    }
    fn write_parents(&self, _: &ModelHost, _: &mut JsonWriter) {}
    fn write_path(&self, host: &ModelHost, json: &mut JsonWriter) {
        let own = self.nodes.localhost();
        let flags = host.flags();
        let entry = PathEntry::own(&OwnEntry {
            hostname: &own.hostname,
            host_id: own.machine_guid,
            node_id: own.node_id.unwrap_or_default(),
            claim_id: Uuid::nil(),
            start_time_ms: self.start_time_ms,
            shutdown_time_ms: self.shutdown_time_ms,
            capabilities: Capabilities::ours(Capabilities::empty()),
            receiver: None,
            is_local: host.is_localhost || flags.contains(HostFlags::VIRTUAL),
            agent_start: self.started,
            ephemeral: host.info().ephemeral,
            virtual_host: flags.contains(HostFlags::VIRTUAL),
            health: false,
            ml: false,
            first_time: nd_contexts::model::host_data(host)
                .retention
                .map_or(0, |known| known.first),
        });
        write_streaming_path(json, &StreamPath::default(), &entry);
    }
}

impl MlFacts for Facts {
    fn state(&self, _: &ModelHost) -> MlState {
        MlState {
            status: "disabled",
            kind: "disabled",
        }
    }
    fn metrics(&self, _: &ModelHost) -> Option<MlMetrics> {
        None
    }
    fn write_info(&self, _: &ModelHost, json: &mut JsonWriter) {
        json.member_add_boolean("enabled", false);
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
    fn ready(&self) -> bool {
        true
    }
    fn release_channel(&self) -> &str {
        self.channel
    }
    fn custom_info(&self) -> &str {
        &self.custom_info
    }
    fn claim_id(&self, _: &ModelHost) -> Option<Uuid> {
        None
    }
    fn claimed(&self) -> bool {
        false
    }
    fn cloud_online(&self) -> bool {
        false
    }
    // for the endpoint `aclk`, which comes with Cloud
    fn cloud_state(&self) -> String {
        r#"{"agent-claimed":false,"online":false}"#.into()
    }
    fn disk_quota_mb(&self) -> u64 {
        self.disk_quota_mib
    }
    fn page_cache_mb(&self) -> u64 {
        self.page_cache_mib
    }
    // who asks came through it
    fn web_enabled(&self) -> bool {
        true
    }
    fn stream_enabled(&self) -> bool {
        false
    }
    fn stream_compression(&self, _: &ModelHost) -> bool {
        false
    }
    fn notification_methods(&self) -> Option<String> {
        self.notification_methods.get().cloned()
    }
    fn exporting_enabled(&self) -> bool {
        false
    }
    fn exporting_connectors(&self) -> String {
        String::new()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_installer_notes_the_channel() {
        let dir = tempfile::tempdir().unwrap();
        let by_version = release_channel(dir.path());
        assert!(["stable", "nightly"].contains(&by_version));
        for (line, channel) in [
            ("RELEASE_CHANNEL=\"stable\"", "stable"),
            ("PREFIX=\"/x\"\nRELEASE_CHANNEL='nightly'\n", "nightly"),
            ("RELEASE_CHANNEL=other", by_version),
        ] {
            std::fs::write(dir.path().join(".environment"), line).unwrap();
            assert_eq!(release_channel(dir.path()), channel, "{line}");
        }
    }
}
