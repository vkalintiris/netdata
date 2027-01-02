// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon with alerts: the model, the contexts, the storage engine, both kinds of alerts and the API over them,
//! wired as `netdatad` has to wire them. Lines of the plugin protocol are what it collects.
//! The test runs the steps of the daemon's threads itself, in a time that it moves.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use nd_alerts::{Alerts, OtherAlerts};
use nd_api::endpoints::*;
use nd_api::selection::QueryData;
use nd_api::*;
use nd_base::{DbMode, Seconds};
use nd_dbengine::{Engine, EngineConfig, TierConfig};
use nd_functions::{Definition, Reply as FunctionReply};
use nd_health::{Child as HealthChild, Health};
use nd_ingest::{Outward, Session};
use nd_model::collect::Now;
use nd_model::{Chart, Dimension, Hooks, HostData, HostSpec, HostTier, Hosts, LabelSource};
use nd_model_test::{Contexts as ContextHooks, World, host_spec};
use nd_promql_store::{Contexts, Samples};
use nd_sqlite::{Database, Location};
use nd_system_info::{BuildInfo, BuildInputs, Directories};
use uuid::Uuid;

use super::AGENT;
use super::rules::{Others, Rules, Told};
use crate::support::{self, ModelNodes, Quiet};

type Catalogue = nd_contexts::Catalogue<Chart>;

/// Microseconds since 1970, moved by the test. Each look is a microsecond later than the last.
pub struct Played(AtomicU64);

impl Played {
    pub fn at(us: u64) -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(us)))
    }

    pub fn set(&self, us: u64) {
        self.0.store(us, Ordering::Relaxed);
    }

    pub fn us(&self) -> u64 {
        self.0.fetch_add(1, Ordering::Relaxed)
    }
}

struct Clock(Arc<Played>);

impl nd_health::Clock for Clock {
    fn realtime_us(&self) -> u64 {
        self.0.us()
    }
    fn monotonic_us(&self) -> u64 {
        self.0.us()
    }
}

/// Tells the contexts and the alerts what the model does.
struct Wiring {
    contexts: ContextHooks,
    /// Made after the hosts that it watches.
    health: Arc<OnceLock<Arc<Health>>>,
}

impl Wiring {
    fn health(&self) -> &Health {
        self.health.get().expect("set before the first host")
    }
}

impl Hooks for Wiring {
    fn host_changed(&self, host: &Arc<nd_model::Host>) {
        self.contexts.host_changed(host);
        self.health().host_changed(host);
    }
    fn host_archiving(&self, host: &Arc<nd_model::Host>) {
        self.health().host_archiving(host);
    }
    fn host_revived(&self, host: &Arc<nd_model::Host>) {
        self.health().host_revived(host);
    }
    fn host_data(&self, host: &nd_model::Host) -> HostData {
        self.contexts.host_data(host)
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        self.contexts.chart_changed(chart);
        self.health().chart_changed(chart);
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        self.contexts.chart_removed(chart);
        self.health().chart_removed(chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        self.contexts.dimension_changed(chart, dimension);
    }
    fn dimension_removed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>, last: bool) {
        self.contexts.dimension_removed(chart, dimension, last);
    }
    fn collect_is_anomalous(&self, _: &Dimension, _: Seconds, _: f64, _: bool) -> Option<bool> {
        Some(false)
    }
    fn collect_stored(&self, chart: &Chart, dimensions: &mut dyn Iterator<Item = &Dimension>) {
        self.contexts.collect_stored(chart, dimensions);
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

pub struct Daemon {
    pub health: Arc<Health>,
    pub alerts: Arc<Alerts<Rules>>,
    hosts: Arc<Hosts>,
    contexts: Arc<Catalogue>,
    site: Site,
    model: ModelAlerts,
    time: Arc<Played>,
    engine: Arc<Engine>,
}

fn database(state: &Path) -> Arc<Database> {
    nd_sqlite::init_library().unwrap();
    let location = Location::Directory(state.to_path_buf());
    let config = nd_sqlite::Config::new(location, nd_sqlite::Settings::default());
    Arc::new(nd_sqlite::open_meta(&config).unwrap())
}

impl Daemon {
    /// A daemon that keeps its files below `state`, with the alerts of `fixtures/alerts/config`.
    pub fn new(state: &Path, time: Arc<Played>) -> Self {
        // with the drive, where the test was built on another system
        let files = std::path::absolute(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/alerts/config"
        ))
        .unwrap();
        std::fs::create_dir_all(state).unwrap();
        let started = (time.us() / 1_000_000) as i64;

        let config = nd_config::Config::new();
        config.load(&files.join("netdata.conf"), true);
        config.set("health", "enable stock health configuration", "no");
        // the extension is for Windows; nothing starts it
        config.set("health", "script to execute on alarm", "/bin/true.exe");
        let silencers = state.join("health.silencers.json");
        config.set("health", "silencers file", &silencers.to_string_lossy());
        let settings = nd_health::Settings::load(
            &config,
            &nd_health::Paths {
                user_config: &files,
                stock_config: &files.join("stock"),
                plugins: &files,
                lib: state,
            },
        );
        let told = Arc::new(Told::default());
        let health = Arc::new(OnceLock::new());
        let world = World::with(started, |contexts| {
            Arc::new(Wiring {
                contexts,
                health: health.clone(),
            })
        });
        let World { hosts, contexts } = world;
        health.get_or_init(|| {
            Health::new(nd_health::Parts {
                settings,
                hosts: hosts.clone(),
                clock: Arc::new(Clock(time.clone())),
                database: database(state),
                scripts: told.clone(),
                page: Arc::new(()),
                cloud: Arc::new(()),
            })
        });
        let health = health.get().unwrap().clone();

        let engine_directory = state.join("dbengine");
        std::fs::create_dir_all(&engine_directory).unwrap();
        let mut engine = EngineConfig::new(&engine_directory, vec![TierConfig::default()]);
        engine.direct_io = false;
        engine.reader_threads = 2;
        let engine = Arc::new(Engine::open(engine).unwrap());

        let spec = spec(&engine, AGENT, "fxagent");
        let localhost = hosts.define_localhost(&spec, started).unwrap();
        // the stock alerts ask for it
        localhost.change_labels(|labels| labels.set("_os", "linux", LabelSource::AUTO));

        let rules = Rules {
            hosts: hosts.clone(),
            health: health.clone(),
            catalogue: Contexts::new(hosts.clone(), contexts.clone()),
            pages: Samples::new(hosts.clone(), engine.clone()),
            time: time.clone(),
            scripts: told.clone(),
            started_ms: started * 1000,
        };
        let options = nd_alerts::Options {
            user_directory: files.join("alerts.d"),
            stock_directory: None,
            cache_directory: state.to_path_buf(),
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

        let (site, model) = site(state, &hosts, &contexts, &health, &alerts, started);
        Self {
            health,
            alerts,
            hosts,
            contexts,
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
        let mut req = support::anonymous(url);
        req.query = support::decoded(&req.query.replace('+', " "));
        req.auth_token = token.map(str::to_string);
        let resp = support::send(&self.site, &req);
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

/// A host whose samples go to the engine on disk.
fn spec<'a>(engine: &Arc<Engine>, guid: &'a str, hostname: &'a str) -> HostSpec<'a> {
    HostSpec {
        mode: DbMode::DbEngine,
        tiers: Box::new([HostTier {
            engine: engine.tier(0).unwrap(),
            grouping: 1,
        }]),
        ..host_spec(guid, hostname)
    }
}

fn site(
    state: &Path,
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
    let nodes = Arc::new(ModelNodes(hosts.clone()));
    let stubs = Arc::new(Quiet { started });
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
            state,
            Uuid::parse_str(AGENT).unwrap(),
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
    let exporting =
        nd_exporting::Config::load("/nonexistent".as_ref(), "/nonexistent".as_ref(), "fxagent");
    let source = nd_exporting::ModelSource::new(hosts.clone(), facts.exporting());
    let rules: Arc<dyn RuleAnswers> = alerts.clone();
    let router = Router::new()
        .alerts(health, &view)
        .alert_rules(&rules)
        .on(
            Endpoint::Manage,
            Manage {
                key: ManagementKey::open(&state.join("netdata.api.key")),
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
        ..support::site(support::Nodes(Vec::new()), router)
    };
    (site, model)
}
