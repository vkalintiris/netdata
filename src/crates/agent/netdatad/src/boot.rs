// SPDX-License-Identifier: GPL-3.0-or-later
//! The start of the engines, and [`Agent`], which has them all.
//!
//! - [`open`] makes them, each after those that it needs, and then the hosts, which connect them. Nothing collects yet, and
//!   nobody is let in.
//! - [`start`] lets each part work: first what only looks at the hosts, last what brings work.
//!
//! The order of the calls is the order in which parts start. Within a step of the stop it is the reverse of the order in which
//! they end. The reasons are at the head of [`crate::parts`].
//!
//! To add an engine: a module in [`crate::parts`], a call and a field here, and a call in [`start`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize};

use nd_api::endpoints::AllMetricsEndpoint;
use nd_base::Seconds;
use nd_dyncfg::DynCfg;
use nd_exporting::AllMetrics;
use nd_health::Health;
use nd_log::{Logger, fatal};
use nd_model::{Host, Hosts};
use nd_process::{Spawner, StderrLimits, TracingLog};
use nd_registry::Registry;

use crate::commands::Commands;
use crate::environment::Found;
use crate::frame::Parts;
use crate::parts::alerts::Rules;
use crate::parts::cloud::Cloud;
use crate::parts::contexts::Contexts;
use crate::parts::metadata::Metadata;
use crate::parts::ml::Ml;
use crate::parts::model::Engines;
use crate::parts::model::local::{self, About};
use crate::parts::streaming::Streaming;
use crate::parts::{
    alerts, cloud, collectors, contexts, exporting, functions, health, metadata, ml, model,
    profile, pulse, registry, statsd, storage, streaming, web,
};
use crate::scripts::Scripts;
use crate::settings::Settings;
use crate::start::{Ground, Steps};
use crate::status::{Guid, StatusFile, now_s};
use crate::{memory, status, system, tools};

/// The daemon with all its engines. Parts get it when they start, and keep of it what they use; the engines know each other
/// only by what `open` gave them.
pub struct Agent {
    pub settings: Arc<Settings>,
    pub logger: Logger,
    pub status: Arc<StatusFile>,
    pub guid: Guid,
    /// `TZ` of the children.
    pub tz: String,
    pub started: Seconds,
    pub commands: Arc<Commands>,
    pub scripts: Scripts,
    /// Queries of users that run now.
    pub queries: Arc<AtomicUsize>,

    // in the order in which they are made
    pub storage: Arc<storage::Joined>,
    pub metadata: Arc<Metadata>,
    pub hosts: Arc<Hosts>,
    pub functions: functions::Joined,
    pub cloud: Cloud,
    pub dyncfg: Arc<DynCfg>,
    pub registry: Arc<Registry>,
    pub health: Arc<Health>,
    /// `None` when it is switched off.
    pub ml: Option<Arc<Ml>>,
    pub contexts: Contexts,
    pub streaming: Arc<Streaming>,
    pub localhost: Arc<Host>,
    /// Changes when a host comes or goes.
    pub nodes_version: Arc<AtomicU64>,
    pub rules: Arc<Rules>,
}

/// What [`start`] uses up.
pub struct Unstarted {
    steps: Steps,
    web: web::Bound,
    cloud: cloud::Unjoined,
}

/// Makes all engines and connects them.
pub async fn open(
    parts: &mut Parts,
    ground: Ground,
    commands: Arc<Commands>,
) -> (Arc<Agent>, Unstarted) {
    let Ground {
        settings,
        logger,
        status,
        guid,
        run_dir,
        home,
        tz,
        timezone,
        socket,
        web,
        mut steps,
        leftovers: _,
    } = ground;
    let settings = Arc::new(settings);
    let started = now_s();

    steps.next("plugins spawn server");
    let raw = logger.clone();
    let log = TracingLog::new(move |line| raw.collector_line(line.to_vec()));
    let spawner = match Spawner::new(Arc::new(log), StderrLimits::default()) {
        Ok(spawner) => spawner,
        Err(e) => fatal!("Cannot start child processes: {e}"),
    };

    steps.next("system info");
    let found = Found {
        guid: &guid.text,
        run_dir: &run_dir,
        home,
        tz: tz.clone(),
        socket: &socket,
        log: logger.child_env(),
    };
    let (scripts, info) = system::describe(&settings, found, &spawner, &status).await;

    steps.next("dbengine");
    let storage = Arc::new(storage::start(parts, &settings, &status).await);

    steps.next("sqlite");
    let retained = storage.retained(&settings.directories.cache);
    let metadata = metadata::start(parts, &settings, &status, guid.uuid, retained.clone()).await;

    // the engines keep it from here on. Its first host comes when all of them are there: `model::open`.
    let hosts = model::hosts(&settings, &storage);

    steps.next("inflight functions");
    let functions = functions::start(parts);

    steps.next("cloud configuration");
    let opened = cloud::open(&settings, &hosts, &guid, &metadata, web.front(), started);
    let cloud = opened.cloud.clone();

    steps.next("dyncfg");
    let dyncfg = functions::dyncfg(
        parts,
        &settings,
        &functions,
        &guid,
        &commands,
        cloud.nodes.clone(),
    );

    steps.next("registry");
    let registry = registry::start(&settings).await;

    steps.next("health");
    let health = health::open(&settings, &scripts, &metadata, &hosts, &cloud, &dyncfg);

    steps.next("ML");
    let queries: Arc<AtomicUsize> = Arc::default();
    let ml_options = ml::options(&settings);
    let hostname = &settings.host.hostname;
    let is_trained = ml_options
        .as_ref()
        .is_some_and(|ml| ml.host_enabled(hostname));
    let info = system::for_others(&info, &settings, is_trained);
    let sending = streaming::open(
        parts,
        streaming::Needs {
            settings: settings.clone(),
            functions: functions.calls.clone(),
            health: health.clone(),
            metadata: metadata.clone(),
            cloud: cloud.clone(),
            queries: Arc::clone(&queries),
            started,
            anomaly_charts: ml_options
                .as_ref()
                .is_some_and(|ml| ml.stream_anomaly_charts),
        },
    );
    let ml = match ml_options {
        Some(options) => Some(ml::open(parts, &settings, options, &queries, &sending).await),
        None => None,
    };

    steps.next("RRD structures");
    let contexts = contexts::open(
        &settings.config,
        &storage,
        &retained,
        &metadata,
        &hosts,
        &sending,
        &cloud.nodes,
    );
    let streaming = streaming::receive(&settings, sending, &hosts, &storage, ml.as_ref());
    let unjoined = opened.connect(&streaming);
    let nodes_version: Arc<AtomicU64> = Arc::default();
    let engines = Engines {
        contexts: contexts.clone(),
        metadata: metadata.clone(),
        functions: functions.clone(),
        health: health.clone(),
        ml: ml.clone(),
        streaming: streaming.clone(),
        cloud: cloud.clone(),
        nodes_version: Arc::clone(&nodes_version),
    };
    let about = About {
        guid: guid.text.clone(),
        timezone,
        system: info,
    };
    let localhost = model::open(&hosts, engines, &settings, &storage, about).await;
    let rules = alerts::open(&alerts::Needs {
        settings: &settings,
        hosts: &hosts,
        contexts: &contexts,
        storage: &storage,
        metadata: &metadata,
        health: &health,
        streaming: &streaming,
        cloud: &cloud,
        dyncfg: &dyncfg,
        scripts: &scripts,
        queries: &queries,
        started,
    });
    let agent = Agent {
        settings,
        logger,
        status,
        guid,
        tz,
        started,
        commands,
        scripts,
        queries,
        storage,
        metadata,
        hosts,
        functions,
        cloud,
        dyncfg,
        registry,
        health,
        ml,
        contexts,
        streaming,
        localhost,
        nodes_version,
        rules,
    };
    let unstarted = Unstarted {
        steps,
        web,
        cloud: unjoined,
    };
    (Arc::new(agent), unstarted)
}

/// Lets the parts work, one after the other.
pub async fn start(parts: &mut Parts, agent: &Arc<Agent>, unstarted: Unstarted) {
    let Unstarted {
        mut steps,
        web,
        cloud: unjoined,
    } = unstarted;
    let Agent {
        settings,
        logger,
        status,
        guid,
        started,
        scripts,
        queries,
        storage,
        metadata,
        hosts,
        functions,
        cloud,
        registry,
        health,
        ml,
        contexts,
        streaming,
        localhost,
        nodes_version,
        rules,
        ..
    } = &**agent;
    model::start(parts, agent);
    contexts::start(parts, agent);
    model::removal::start(agent);

    steps.next("localhost labels");
    local::start(parts, agent).await;
    metadata::pending::start(parts, agent);
    health::start(parts, agent).await;
    alerts::start(parts, agent).await;
    let pulse = pulse::open(settings, hosts, web.front().counters());

    steps.next("claiming info");
    let ready = cloud::join(agent, unjoined).await;
    let exporting = exporting::open(agent);

    steps.next("web server api");
    let web_load = web.load();
    let notification_methods = Arc::default();
    web::ask_notification_methods(parts, scripts.clone(), Arc::clone(&notification_methods));
    let build = tools::describe_build(&settings.config, &settings.facts, &settings.directories);
    let disk_quota_mib = storage.disk_quota;
    let needs = web::Needs {
        settings: settings.clone(),
        guid: guid.uuid,
        status: status.clone(),
        functions: functions.calls.clone(),
        registry: registry.clone(),
        hosts: hosts.clone(),
        contexts: contexts.clone(),
        storage: storage.clone(),
        build: Arc::new(build),
        ml: ml.clone(),
        health: health.clone(),
        rules: rules.clone(),
        queries: queries.clone(),
        counters: web.front().counters().clone(),
        all_metrics: AllMetricsEndpoint {
            metrics: AllMetrics::new(
                exporting.config.prometheus.clone(),
                &settings.host.access_prefix,
            ),
            source: exporting.source.clone(),
        },
        known: web::Known {
            nodes: web::nodes(hosts),
            nodes_version: nodes_version.clone(),
            notification_methods,
            disk_quota_mib,
            started: *started,
            streaming: streaming.clone(),
            cloud: cloud.line.clone(),
            exporting: exporting.connectors(),
        },
    };
    // before the web server: children wait in its sockets since these were bound, and one that is refused stays away for minutes
    streaming::start(parts, agent);
    web::start(parts, web, needs).await;

    steps.next("static threads");
    statsd::start(parts, agent).await;
    collectors::start(parts, agent);
    profile::start(parts, agent);
    streaming::stop_first(parts, agent);
    ml::start(parts, agent);
    exporting::start(parts, agent, exporting);
    cloud::start(parts, agent, ready);
    let sources = pulse::Sources {
        hosts: hosts.clone(),
        cloud: cloud.clone(),
        memory: storage.leaves_memory.then(|| status.clone()),
        storage: storage.clone(),
        metadata: metadata.clone(),
        registry: registry.clone(),
        functions: functions.calls.clone(),
        health: health.clone(),
        rules: rules.clone(),
        ml: ml.clone(),
        streaming: streaming.clone(),
        web: web_load,
        runtime: tokio::runtime::Handle::current(),
    };
    pulse::start(parts, settings, pulse, localhost, sources);
    memory::start(parts);
    status::watch::start(parts, status);
    logger.set_flood_protection_enabled(true);

    steps.next("agent start timings");
    let took = steps.started.elapsed();
    let median = metadata.start_time_median(took).await;
    tracing::info!(
        "NETDATA STARTUP: version '{}', sqlite '{}', completed in {} ms (median start up time is {} ms). Netdata, \
         full-stack observability: the AI SRE that learns your stack!",
        crate::built::VERSION,
        nd_sqlite::rusqlite::version(),
        took.as_millis(),
        median.unwrap_or(took).as_millis(),
    );
    steps.next("done");
    status.running();
}
