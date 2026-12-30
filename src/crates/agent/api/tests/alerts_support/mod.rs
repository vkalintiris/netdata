// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon with alerts: the model, the contexts, the storage engine, both kinds of alerts and the API over them,
//! wired as `netdatad` has to wire them. Lines of the plugin protocol are what it collects.

#![allow(dead_code, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use nd_alerts::{Alerts, Clocks, Daemon, Node, OtherAlerts, Sender};
use nd_api::endpoints::*;
use nd_api::selection::QueryData;
use nd_api::*;
use nd_base::{DbMode, Seconds};
use nd_contexts::{
    Backend, ChartRow, ContextRecord, DimensionRow, Identity, Settings as ContextSettings, Span,
    Stored, Unreadable,
};
use nd_dbengine::{Engine, EngineConfig, TierConfig};
use nd_functions::{Definition, Reply as FunctionReply};
use nd_health::{Child as HealthChild, Health};
use nd_ingest::{Outward, Session};
use nd_model::collect::Now;
use nd_model::{
    Backfill, Chart, Dimension, Hooks, HostData, HostSpec, HostTier, Hosts, LabelSource, Labels,
};
use nd_promql_store::{Contexts, Samples};
use nd_sqlite::{Database, Location};
use nd_system_info::{BuildInfo, BuildInputs, Directories};
use nd_text::JsonWriter;
use uuid::Uuid;

pub mod scenario;

pub type Catalogue = nd_contexts::Catalogue<Chart>;

/// Microseconds since 1970.
pub trait Time: Send + Sync + 'static {
    fn us(&self) -> u64;
}

/// The clock of the computer.
pub struct Real;

impl Time for Real {
    fn us(&self) -> u64 {
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        since.map_or(0, |time| time.as_micros() as u64)
    }
}

/// A clock that a test moves.
pub struct Played(pub AtomicU64);

impl Time for Played {
    fn us(&self) -> u64 {
        self.0.fetch_add(1, Ordering::Relaxed)
    }
}

struct Clock(Arc<dyn Time>);

impl nd_health::Clock for Clock {
    fn realtime_us(&self) -> u64 {
        self.0.us()
    }
    fn monotonic_us(&self) -> u64 {
        self.0.us()
    }
}

/// What would be given to the shell.
#[derive(Default)]
pub struct Told(pub Mutex<Vec<String>>);

struct Ended;

impl nd_health::Script for Ended {
    fn id(&self) -> Option<u32> {
        None
    }
    fn result(&mut self) -> Option<i32> {
        Some(0)
    }
}

impl nd_alerts::Script for Ended {
    fn result(&mut self) -> Option<i32> {
        Some(0)
    }
}

impl nd_health::Scripts for Told {
    fn start(&self, line: &[u8]) -> Option<Box<dyn nd_health::Script>> {
        let line = String::from_utf8_lossy(line).into_owned();
        self.0.lock().unwrap().push(line);
        Some(Box::new(Ended))
    }
}

struct Shell(Arc<Told>);

impl nd_alerts::Scripts for Shell {
    fn start(&self, line: Vec<u8>) -> Option<Box<dyn nd_alerts::Script>> {
        let line = String::from_utf8_lossy(&line).into_owned();
        self.0.0.lock().unwrap().push(line);
        Some(Box::new(Ended))
    }
}

struct NoPage;

impl nd_alerts::page::Page for NoPage {
    fn list(&self, _: &str, _: &str, _: nd_alerts::page::Origin, _: bool) {}
    fn list_place(&self) {}
    fn is_listed(&self, _: &str) -> bool {
        false
    }
    fn unlist(&self, _: &str) {}
    fn show(&self, _: &str, _: bool) {}
    fn can_store(&self, _: &str) -> bool {
        true
    }
}

/// The contexts keep nothing over a restart here.
struct Nothing {
    hosts: Arc<OnceLock<Arc<Hosts>>>,
}

impl Backend for Nothing {
    fn read_contexts(&self, _: &Uuid, _: &mut dyn FnMut(ContextRecord)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_charts(&self, _: &Uuid, _: &mut dyn FnMut(ChartRow<'_>)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_dimensions(
        &self,
        _: &Uuid,
        _: &mut dyn FnMut(DimensionRow<'_>),
    ) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_labels(&self, _: &Uuid) -> Result<Labels, Unreadable> {
        Ok(Labels::default())
    }
    fn stored(&self, host: &Uuid, metric: &Uuid) -> Option<Stored> {
        let host = self.hosts.get()?.by_guid(host)?;
        nd_contexts::model::stored(&host.tiers, metric)
    }
    fn forget_samples(&self, _: &Uuid, _: &Uuid) {}
    fn store_context(&self, _: &Uuid, _: &ContextRecord) {}
    fn delete_context(&self, _: &Uuid, _: &str) {}
    fn delete_metric(&self, _: &Uuid) {}
    fn send_updates(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn send_snapshot(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn host_surveyed(&self, _: &Uuid) {}
    fn host_retention_changed(&self, _: &Uuid, _: Option<Span>) {}
}

/// Tells the contexts and the alerts what the model does.
struct Wiring {
    contexts: Arc<Catalogue>,
    health: Arc<Health>,
}

impl Hooks for Wiring {
    fn host_changed(&self, host: &Arc<nd_model::Host>) {
        if nd_contexts::model::host(host).is_none() {
            let identity = Identity {
                hostname: host.info().hostname.clone(),
                node_id: None,
            };
            let contexts = self.contexts.add_host(host.machine_guid, identity, false);
            nd_contexts::model::attach_host(host, contexts);
        }
        self.health.host_changed(host);
    }
    fn host_archiving(&self, host: &Arc<nd_model::Host>) {
        self.health.host_archiving(host);
    }
    fn host_revived(&self, host: &Arc<nd_model::Host>) {
        self.health.host_revived(host);
    }
    fn host_data(&self, host: &nd_model::Host) -> HostData {
        nd_contexts::model::host_data(host)
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        nd_contexts::model::chart_changed(chart);
        self.health.chart_changed(chart);
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        nd_contexts::model::chart_removed(chart);
        self.health.chart_removed(chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        nd_contexts::model::dimension_changed(chart, dimension);
    }
    fn dimension_removed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>, _: bool) {
        nd_contexts::model::dimension_removed(chart, dimension);
    }
    fn collect_is_anomalous(
        &self,
        dimension: &Dimension,
        _: Seconds,
        _: f64,
        _: bool,
    ) -> Option<bool> {
        nd_contexts::model::collect_sample(dimension);
        Some(false)
    }
    fn collect_received_anomaly(&self, dimension: &Dimension, _: bool) {
        nd_contexts::model::collect_sample(dimension);
    }
}

/// The daemon as the rules of `alerts.d` see it.
pub struct Rules {
    pub hosts: Arc<Hosts>,
    health: Arc<Health>,
    catalogue: Contexts,
    pages: Samples,
    time: Arc<dyn Time>,
    scripts: Shell,
    started_ms: i64,
}

impl Daemon for Rules {
    type Catalogue = Contexts;
    type Pages = Samples;

    fn catalogue(&self) -> &Contexts {
        &self.catalogue
    }
    fn pages(&self) -> &Samples {
        &self.pages
    }
    fn clocks(&self) -> Clocks {
        let now = self.time.us();
        Clocks {
            time_of_day: now,
            uptime: now,
        }
    }
    fn nodes(&self, _: i64) -> Option<Vec<Node>> {
        let node = |host: &Arc<nd_model::Host>| Node {
            guid: host.machine_guid_text.to_string(),
            name: host.info().hostname.to_string(),
            has_health: self.health.is_host_on(host),
            runs: host.is_online(),
            online_since_ms: host.is_online().then_some(self.started_ms),
            is_in_cloud: false,
        };
        Some(self.hosts.all().iter().map(node).collect())
    }
    fn chart(&self, node: &str, chart: &str) -> Option<nd_alerts::Chart> {
        let host = self.hosts.by_guid(&Uuid::parse_str(node).ok()?)?;
        let chart = host.chart_by_id(chart)?;
        Some(nd_alerts::Chart {
            is_obsolete: !chart.is_discoverable(),
            every_ms: i64::from(chart.update_every()) * 1000,
            last_ms: chart.last_updated() * 1000,
        })
    }
    fn is_taken(&self, name: &str) -> Option<bool> {
        self.health.is_taken(name.as_bytes())
    }
    fn are_all_disabled(&self) -> bool {
        self.health.are_all_disabled()
    }
    fn is_silenced(&self, node: &str, alert: &str, chart: &str, context: &str) -> bool {
        self.health.is_silenced(
            node.as_bytes(),
            alert.as_bytes(),
            chart.as_bytes(),
            context.as_bytes(),
        )
    }
    fn sender(&self, node: &str) -> Sender {
        Sender {
            script: "/bin/true".into(),
            registry_hostname: "agent".into(),
            machine_guid: node.into(),
            own_registry_hostname: "agent".into(),
            user_directory: "/etc/netdata".into(),
        }
    }
    fn scripts(&self) -> &dyn nd_alerts::Scripts {
        &self.scripts
    }
    fn page(&self) -> &dyn nd_alerts::page::Page {
        &NoPage
    }
    fn cloud(&self) -> Option<&dyn nd_alerts::CloudTables> {
        None
    }
}

/// `nd-alerts` under the trait of `nd-health`, as the daemon connects them.
struct Others(Arc<Alerts<Rules>>);

impl nd_health::OtherAlerts for Others {
    fn transitions(
        &self,
        which: &nd_health::Which,
        goes_on: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(netdata_health_engine::answers::history::Transition<'_>),
    ) {
        let which = match which.clone() {
            nd_health::Which::Of {
                nodes,
                after,
                before,
            } => nd_alerts::Which::Of {
                nodes,
                after,
                before,
            },
            nd_health::Which::One(id) => nd_alerts::Which::One(id),
        };
        self.0.transitions(&which, goes_on, visit);
    }
    fn definition(
        &self,
        id: [u8; 16],
    ) -> Option<netdata_health_engine::answers::definition::Definition> {
        self.0.definition(id)
    }
    fn alerts(
        &self,
        node: &[u8; 16],
        visit: &mut dyn FnMut(&netdata_health_engine::answers::list::Alert<'_>),
    ) {
        OtherAlerts::alerts(&*self.0, node, visit);
    }
    fn sums(&self, node: &[u8; 16]) -> nd_health::Sums {
        let of = self.0.sums(node);
        nd_health::Sums {
            clear: of.clear,
            warning: of.warning,
            critical: of.critical,
            alerts: of.alerts,
            transitions: of.transitions,
        }
    }
    fn pause(&self) {
        self.0.pause();
    }
    fn stop(&self) {
        self.0.stop();
    }
}

/// The hosts as the API knows them.
struct Nodes(Arc<Hosts>);

fn node(host: &Arc<nd_model::Host>) -> Arc<Host> {
    Arc::new(Host {
        machine_guid: host.machine_guid,
        node_id: None,
        hostname: host.info().hostname.to_string(),
        local: host.is_localhost,
    })
}

impl nd_api::Hosts for Nodes {
    fn localhost(&self) -> Arc<Host> {
        self.0.localhost().map(|h| node(&h)).unwrap_or_default()
    }
    fn by_guid(&self, guid: &str) -> Option<Arc<Host>> {
        let guid = Uuid::parse_str(guid).ok()?;
        self.0.by_guid(&guid).map(|h| node(&h))
    }
    fn by_node_id(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn by_hostname(&self, hostname: &str) -> Option<Arc<Host>> {
        self.0.by_hostname(hostname).map(|h| node(&h))
    }
    fn all(&self) -> Vec<Arc<Host>> {
        self.0.all().iter().map(node).collect()
    }
}

/// What the description of nodes asks of parts that this daemon does not have.
struct Stubs {
    started: Seconds,
}

impl Cloud for Stubs {
    fn claim_id(&self) -> Option<Uuid> {
        None
    }
    fn is_claim_id_of_any(&self, _: Uuid) -> bool {
        false
    }
    fn write_status(&self, json: &mut JsonWriter, _: i64) {
        json.member_add_object("cloud");
        json.object_close();
    }
}

impl StreamFacts for Stubs {
    fn source(&self, _: &Arc<nd_model::Host>) -> Option<Link> {
        None
    }
    fn offline_reason(&self, _: &Arc<nd_model::Host>) -> Option<&'static str> {
        None
    }
    fn sender(&self, _: &Arc<nd_model::Host>) -> Option<nd_api::endpoints::Sender> {
        None
    }
    fn write_parents(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
    fn write_path(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
}

impl MlFacts for Stubs {
    fn state(&self, _: &Arc<nd_model::Host>) -> MlState {
        MlState {
            status: "disabled",
            kind: "disabled",
        }
    }
    fn metrics(&self, _: &Arc<nd_model::Host>) -> Option<MlMetrics> {
        None
    }
    fn write_info(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
}

impl AgentFacts for Stubs {
    fn started(&self) -> Seconds {
        self.started
    }
    fn nodes_version(&self) -> u64 {
        1
    }
    fn write_functions(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
    fn write_chart_functions(&self, _: &Arc<Chart>, _: &mut JsonWriter) {}
    fn dyncfg_available(&self, _: &Arc<nd_model::Host>) -> bool {
        false
    }
}

impl DaemonFacts for Stubs {
    fn ready(&self) -> bool {
        true
    }
    fn release_channel(&self) -> &str {
        "nightly"
    }
    fn custom_info(&self) -> &str {
        ""
    }
    fn claim_id(&self, _: &Arc<nd_model::Host>) -> Option<Uuid> {
        None
    }
    fn claimed(&self) -> bool {
        false
    }
    fn cloud_online(&self) -> bool {
        false
    }
    fn cloud_state(&self) -> String {
        "{}".into()
    }
    fn disk_quota_mb(&self) -> u64 {
        0
    }
    fn page_cache_mb(&self) -> u64 {
        0
    }
    fn web_enabled(&self) -> bool {
        true
    }
    fn stream_enabled(&self) -> bool {
        false
    }
    fn stream_compression(&self, _: &Arc<nd_model::Host>) -> bool {
        false
    }
    fn notification_methods(&self) -> Option<String> {
        None
    }
    fn exporting_enabled(&self) -> bool {
        false
    }
    fn exporting_connectors(&self) -> String {
        String::new()
    }
    fn prometheus_hits(&self) -> u64 {
        0
    }
    fn shell_hits(&self) -> u64 {
        0
    }
    fn json_hits(&self) -> u64 {
        0
    }
    fn dashboard_hits(&self) -> u64 {
        0
    }
}

/// Nothing of the plugin protocol that is not data is used here.
pub struct Ignored;

impl Outward for Ignored {
    fn function_add(&mut self, _: &Arc<nd_model::Host>, _: Definition<'_>) {}
    fn function_del(&mut self, _: &Arc<nd_model::Host>, _: bool, _: &[u8]) {}
    fn function_result(&mut self, _: nd_functions::Uuid, _: FunctionReply) {}
    fn function_progress(&mut self, _: nd_functions::Uuid, _: u64, _: u64) {}
    fn config(&mut self, _: &nd_plugin_proto::command::Config<'_>) -> bool {
        true
    }
    fn stream_path(&mut self, _: &Arc<nd_model::Host>, _: &[u8]) {}
    fn ml_model(&mut self, _: &Arc<nd_model::Host>, _: &[u8]) {}
    fn claimed_id(&mut self, _: &Arc<nd_model::Host>, _: Option<nd_functions::Uuid>) {}
}

/// Where a daemon has its files.
pub struct Setup {
    /// `health.d`, `alerts.d`, `netdata.conf` and, if wanted, the stock `health.d` below `stock`.
    pub config: PathBuf,
    /// The databases and the silencers, which stay over a restart.
    pub state: PathBuf,
    pub stock: bool,
    pub hostname: String,
    pub guid: String,
}

pub struct Agent {
    pub hosts: Arc<Hosts>,
    pub contexts: Arc<Catalogue>,
    pub health: Arc<Health>,
    pub alerts: Arc<Alerts<Rules>>,
    pub told: Arc<Told>,
    pub site: Site,
    pub model: ModelAlerts,
    pub time: Arc<dyn Time>,
    engine: Arc<Engine>,
}

fn database(state: &Path) -> Arc<Database> {
    nd_sqlite::init_library().unwrap();
    let location = Location::Directory(state.to_path_buf());
    let config = nd_sqlite::Config::new(location, nd_sqlite::Settings::default());
    Arc::new(nd_sqlite::open_meta(&config).unwrap())
}

impl Agent {
    pub fn new(setup: &Setup, time: Arc<dyn Time>) -> Self {
        std::fs::create_dir_all(&setup.state).unwrap();
        let started = (time.us() / 1_000_000) as i64;

        let config = nd_config::Config::new();
        config.load(&setup.config.join("netdata.conf"), true);
        let stock = if setup.stock { "yes" } else { "no" };
        config.set("health", "enable stock health configuration", stock);
        config.set("health", "script to execute on alarm", "/bin/true");
        let silencers = setup.state.join("health.silencers.json");
        config.set("health", "silencers file", &silencers.to_string_lossy());
        let settings = nd_health::Settings::load(
            &config,
            &nd_health::Paths {
                user_config: &setup.config,
                stock_config: &setup.config.join("stock"),
                plugins: &setup.config,
                lib: &setup.state,
            },
        );
        let told = Arc::new(Told::default());
        let health = Health::new(nd_health::Parts {
            settings,
            clock: Arc::new(Clock(time.clone())),
            database: database(&setup.state),
            scripts: told.clone(),
            page: Arc::new(()),
            cloud: Arc::new(()),
        });

        let filled = Arc::new(OnceLock::new());
        let backend = Box::new(Nothing {
            hosts: filled.clone(),
        });
        let contexts = Arc::new(Catalogue::new(ContextSettings::default(), backend, started));
        let hooks = Arc::new(Wiring {
            contexts: contexts.clone(),
            health: health.clone(),
        });
        let model = nd_model::Settings {
            gap_when_lost: 3,
            backfill: Backfill::New,
            cleanup_obsolete_charts_after: 3600,
            cleanup_orphan_hosts_after: 3600,
            cleanup_ephemeral_hosts_after: 0,
        };
        let hosts = Hosts::new(model, hooks);
        let _ = filled.set(hosts.clone());
        health.set_hosts(&hosts);

        let engine_directory = setup.state.join("dbengine");
        std::fs::create_dir_all(&engine_directory).unwrap();
        let mut engine = EngineConfig::new(&engine_directory, vec![TierConfig::default()]);
        engine.direct_io = false;
        engine.reader_threads = 2;
        let engine = Arc::new(Engine::open(engine).unwrap());

        let spec = spec(&engine, &setup.guid, &setup.hostname);
        let localhost = hosts.define_localhost(&spec, started).unwrap();
        // the stock alerts ask for it
        localhost.change_labels(|labels| labels.set("_os", "linux", LabelSource::AUTO));

        let rules = Rules {
            hosts: hosts.clone(),
            health: health.clone(),
            catalogue: Contexts::new(hosts.clone(), contexts.clone()),
            pages: Samples::new(hosts.clone(), engine.clone()),
            time: time.clone(),
            scripts: Shell(told.clone()),
            started_ms: started * 1000,
        };
        let options = nd_alerts::Options {
            user_directory: setup.config.join("alerts.d"),
            stock_directory: None,
            cache_directory: setup.state.clone(),
            default_recipient: "root".into(),
            is_summary_used: true,
            script_time_limit: None,
            log_retention: std::time::Duration::from_secs(5 * 86_400),
            pause_after_sleep: 60,
            promql: nd_promql::Settings {
                lookback_ms: 300_000,
                subquery_step_ms: 60_000,
                experimental_functions: false,
                binary_fill_modifiers: false,
                extended_range_selectors: false,
                start_timestamps: false,
                delayed_name_removal: false,
                pin_window_pages: false,
            },
            sqlite: nd_sqlite::Settings::default(),
            sqlite_counters: Default::default(),
        };
        let alerts = Arc::new(Alerts::new(rules, options));
        health.set_others(Arc::new(Others(alerts.clone())));
        health.load();
        let problems = alerts.load();
        assert!(problems.is_empty(), "{problems:?}");
        alerts.replay_ended();

        let (site, model) = site(setup, &hosts, &contexts, &health, &alerts, started);
        Self {
            hosts,
            contexts,
            health,
            alerts,
            told,
            site,
            model,
            time,
            engine,
        }
    }

    fn now(&self) -> Seconds {
        (self.time.us() / 1_000_000) as Seconds
    }

    fn clock(&self) -> nd_ingest::Clock {
        let time = self.time.clone();
        Arc::new(move || {
            let wall = time.us();
            Now {
                wall,
                since_boot: (wall / 1_000_000) as i64,
            }
        })
    }

    /// The lines of a plugin of the agent itself.
    pub fn plugin(&self) -> Session<Ignored> {
        let localhost = self.hosts.localhost().unwrap();
        let hosts = self.hosts.clone();
        let mut session = Session::plugin(hosts, localhost, "fixture.plugin", 1, Ignored);
        session.set_clock(self.clock());
        session
    }

    /// The lines of a child that connects now.
    pub fn child(&self, guid: &str, hostname: &str) -> Session<Ignored> {
        let spec = spec(&self.engine, guid, hostname);
        let pin = self.hosts.define_host(&spec, self.now()).unwrap();
        let host = Arc::clone(&pin);
        pin.attach(self.now()).unwrap();
        let of_health = HealthChild {
            is_on: true,
            delay: 0,
            log_retention: 5 * 86_400,
        };
        self.health.child_connected(&host, &of_health);
        let child = nd_ingest::Child {
            update_every: 1,
            float_baseline: true,
            ml_models: true,
            replication: nd_ingest::Replication {
                enabled: false,
                ..nd_ingest::Replication::default()
            },
        };
        let mut session = Session::child(self.hosts.clone(), host, child, Ignored);
        session.set_clock(self.clock());
        session
    }

    /// What the threads of the contexts do each second.
    pub fn tick(&self) {
        self.contexts
            .tick(self.now(), nd_contexts::Cloud::Unclaimed);
        while self.contexts.work() {}
    }

    pub fn stop(&self) {
        self.health.stop();
        OtherAlerts::stop(&*self.alerts);
    }

    /// The status and the body of a GET, as an anonymous visitor of a port with every feature, or with a management key.
    pub fn get(&self, url: &str, token: Option<&str>) -> (u16, String) {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let mut req = nd_http::Request::default();
        req.url_as_received = url.as_bytes().to_vec();
        req.path = path.into();
        if !query.is_empty() {
            req.query = format!("?{}", decoded(query));
        }
        req.acl = nd_http::Acl::ALL_FEATURES | nd_http::Acl::API;
        req.auth = nd_http::Auth {
            access: nd_http::access::ANONYMOUS_DATA,
            ..nd_http::Auth::default()
        };
        req.auth_token = token.map(str::to_string);
        req.transaction = Uuid::new_v4();
        let mut resp = nd_http::Response::default();
        self.site
            .serve(&nd_http::StaticFiles::new("/nonexistent"), &req, &mut resp);
        (resp.code, String::from_utf8_lossy(&resp.body).into_owned())
    }

    /// A tool of MCP about alerts, with its arguments as `nd-mcp` reads them.
    pub fn tool(&self, tool: &str, args: &serde_json::Value) -> (u16, String) {
        let text = |name: &str| args[name].as_str().map(str::to_string);
        let number = |name: &str, or: i64| args[name].as_i64().unwrap_or(or);
        let names = |name: &str| {
            let names = args[name].as_array()?;
            let names: Vec<_> = names.iter().filter_map(|n| n.as_str()).collect();
            (!names.is_empty()).then(|| names.join("|"))
        };
        let mut request = nd_http::Request::default();
        request.auth.access = nd_http::access::ALL;
        let caller = Caller::new(
            nd_http::route::ApiVersion::V3,
            self.site.hosts.localhost(),
            &request,
            Control::default(),
            (self.time.us() / 1_000_000) as i64,
        );
        let answer = if tool == "list_alert_transitions" {
            let last = number("cardinality_limit", 100);
            self.model.transitions(
                &caller,
                &TransitionsQuestion {
                    nodes: names("nodes"),
                    after: number("after", -3600),
                    before: number("before", 0),
                    timeout_ms: 60_000,
                    last: usize::try_from(last).unwrap(),
                    cursor: text("cursor"),
                    status: names("status"),
                    classifications: names("classifications"),
                    types: names("types"),
                    components: names("components"),
                    roles: names("roles"),
                    alerts: names("alerts"),
                    instances: names("instances"),
                    contexts: names("metrics"),
                },
            )
        } else {
            let raised = tool == "list_raised_alerts";
            let time = |name, or| if raised { 0 } else { number(name, or) };
            self.model.list(
                &caller,
                &AlertsQuestion {
                    raised,
                    nodes: names("nodes"),
                    contexts: names("metrics"),
                    alerts: text("alerts"),
                    after: time("after", -3600),
                    before: time("before", 0),
                    limit: usize::try_from(number("cardinality_limit", 200)).unwrap(),
                },
            )
        };
        match answer {
            Ok(body) => (200, String::from_utf8(body).unwrap()),
            Err(error) => {
                let mut response = nd_http::Response::default();
                error.write(&mut response);
                let body = String::from_utf8_lossy(&response.body);
                (response.code, body.into_owned())
            }
        }
    }
}

/// `%XX` and `+`, enough for the requests of tests.
fn decoded(query: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = query.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = [bytes.next().unwrap_or(b'0'), bytes.next().unwrap_or(b'0')];
                let hex = String::from_utf8_lossy(&hex);
                out.push(u8::from_str_radix(&hex, 16).unwrap_or(b'?'));
            }
            other => out.push(other),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn spec<'a>(engine: &Arc<Engine>, guid: &'a str, hostname: &'a str) -> HostSpec<'a> {
    HostSpec {
        machine_guid: guid,
        hostname,
        registry_hostname: hostname,
        os: "linux",
        timezone: "UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v2",
        update_every: 1,
        ephemeral: false,
        system: Arc::default(),
        mode: DbMode::DbEngine,
        history: 3600,
        tiers: Box::new([HostTier {
            engine: engine.tier(0).unwrap(),
            grouping: 1,
        }]),
    }
}

fn site(
    setup: &Setup,
    hosts: &Arc<Hosts>,
    contexts: &Arc<Catalogue>,
    health: &Arc<Health>,
    alerts: &Arc<Alerts<Rules>>,
    started: Seconds,
) -> (Site, ModelAlerts) {
    let facts = Arc::new(HealthFacts {
        health: health.clone(),
        hosts: hosts.clone(),
    });
    let nodes = Arc::new(Nodes(hosts.clone()));
    let stubs = Arc::new(Stubs { started });
    let data = Arc::new(QueryData {
        hosts: hosts.clone(),
        contexts: contexts.clone(),
        agents: nodes.clone(),
        health: facts.clone(),
        smoothing: Default::default(),
        max_cells: 20_000_000,
        threads: 2,
        nodes_version: Box::new(|| 1),
        transactions: Transactions::new(),
    });
    let view = Arc::new(AgentView {
        hosts: hosts.clone(),
        contexts: contexts.clone(),
        build: Arc::new(BuildInfo::new(BuildInputs {
            version: "v2".into(),
            configure: String::new(),
            sqlite_version: String::new(),
            directories: Directories::default(),
        })),
        cloud: stubs.clone(),
        bearer: Arc::new(BearerTokens::open(
            &setup.state,
            Uuid::parse_str(&setup.guid).unwrap(),
            false,
        )),
        alerts: facts.clone(),
        streams: stubs.clone(),
        ml: stubs.clone(),
        agent: stubs.clone(),
    });
    let describe = |what| Describe {
        what,
        view: view.clone(),
    };
    let context = |single| ContextV1 {
        view: view.clone(),
        daemon: stubs.clone(),
        single,
    };
    let exporting = nd_exporting::Config::from_sections(&[], &setup.hostname);
    let source = nd_exporting::ModelSource::new(hosts.clone(), facts.exporting());
    let rules: Arc<dyn RuleAnswers> = alerts.clone();
    let router = Router::new()
        .alerts(health, &view)
        .alert_rules(&rules)
        .on(
            Endpoint::Manage,
            Manage {
                key: ManagementKey::open(&setup.state.join("netdata.api.key")),
                health: facts.clone(),
            },
        )
        .on(Endpoint::DataV1, Data(data.clone()))
        .on(Endpoint::Data, Data(data.clone()))
        .on(Endpoint::Badge, Badge(data))
        .on(Endpoint::Nodes, describe(What::Nodes))
        .on(Endpoint::NodeInstances, describe(What::NodeInstances))
        .on(Endpoint::Contexts, describe(What::Contexts))
        .on(Endpoint::ContextsV1, context(false))
        .on(Endpoint::ContextV1, context(true))
        .on(
            Endpoint::Charts,
            ChartsV1 {
                view: view.clone(),
                daemon: stubs.clone(),
            },
        )
        .on(Endpoint::Chart, ChartV1(view.clone()))
        .on(
            Endpoint::InfoV1,
            InfoV1 {
                view: view.clone(),
                daemon: stubs.clone(),
            },
        )
        .on(
            Endpoint::AllMetrics,
            AllMetricsEndpoint {
                metrics: nd_exporting::AllMetrics::new(exporting.prometheus, "/"),
                source: Arc::new(source),
            },
        );
    let model = ModelAlerts::new(health, &view);
    let site = Site {
        hosts: nodes,
        router,
        transactions: Transactions::new(),
        netdata_conf: Box::new(Vec::new),
        mcp: None,
        stopping: Box::new(|| false),
    };
    (site, model)
}
