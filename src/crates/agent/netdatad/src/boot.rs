// SPDX-License-Identifier: GPL-3.0-or-later
//! The start: which engines there are, in which order they are made, and in which order they begin to work.
//!
//! - [`open`] makes them, each after those that it needs, and connects them. Then it loads the hosts. Nothing collects yet,
//!   and children are refused.
//! - [`start`] lets each part work, first what others wait for, last what brings work.
//!
//! What an engine is, and how it is stopped, is in its module in [`crate::parts`]. A step of the stop ends its parts in the
//! reverse order of the calls here, so moving a call can change the stop too.
//!
//! To add an engine: make its module, call its `open` in [`open`] after what it needs, add a field to [`Agent`], and call its
//! `start` in [`start`]. If it hears of hosts and charts, it is also in [`ModelHooks`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize};

use nd_base::{Seconds, now_s};
use nd_dyncfg::DynCfg;
use nd_health::Health;
use nd_log::{Logger, fatal};
use nd_model::{Host, Hosts};
use nd_process::{Spawner, StderrLimits, TracingLog};
use nd_registry::Registry;
use nd_system_info::timezone::Timezone;

use crate::commands::Commands;
use crate::environment::Found;
use crate::frame::Parts;
use crate::parts::alerts::Rules;
use crate::parts::cloud::CloudHandles;
use crate::parts::contexts::Contexts;
use crate::parts::metadata::Metadata;
use crate::parts::ml::Ml;
use crate::parts::model::ModelHooks;
use crate::parts::model::local::{self, About};
use crate::parts::streaming::Streaming;
use crate::parts::{
    alerts, cloud, collectors, contexts, exporting, functions, health, metadata, ml, model,
    profile, pulse, registry, statsd, storage, streaming, web,
};
use crate::scripts::Scripts;
use crate::settings::Settings;
use crate::start::{Ground, StartupSteps};
use crate::status::{Guid, StatusFile};
use crate::{machine, memory, status};

/// The daemon with all its engines. Parts get it when they start, and keep of it what they use; the engines know each other
/// only by what `open` gave them.
pub struct Agent {
    pub settings: Arc<Settings>,
    pub logger: Logger,
    pub status: Arc<StatusFile>,
    pub guid: Guid,
    /// `TZ` of the children.
    pub tz: String,
    /// As the start found it: it knows whether the user chose the name.
    pub timezone: Timezone,
    pub started: Seconds,
    pub commands: Arc<Commands>,
    pub scripts: Scripts,
    /// Queries of users that run now.
    pub queries: Arc<AtomicUsize>,

    // in the order in which they are made
    pub storage: Arc<storage::Storage>,
    pub metadata: Arc<Metadata>,
    pub hosts: Arc<Hosts>,
    pub functions: functions::LocalFunctions,
    pub cloud: CloudHandles,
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
    steps: StartupSteps,
    web: web::Bound,
    cloud: cloud::Unjoined,
}

/// Makes all engines and connects them. The hosts come last.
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
        channel,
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
        channel: &channel,
        log: logger.child_env(),
    };
    let (scripts, info) = machine::describe(&settings, found, &spawner, &status).await;

    // the stores: recovery takes long, and needs nobody
    steps.next("dbengine");
    let storage = Arc::new(storage::start(parts, &settings, &status).await);

    steps.next("sqlite");
    let retained = storage.retained(&settings.directories.cache);
    let metadata = metadata::start(parts, &settings, &status, guid.uuid, retained.clone()).await;

    // the engines keep it from here on. Its first host comes when all of them are there: `model::open`.
    let hosts = model::hosts(&settings, &storage);

    // what others register with, and Cloud, which hears of all that follows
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

    // the engines: only their state
    steps.next("health");
    let health = health::open(&settings, &scripts, &metadata, &hosts, &cloud, &dyncfg);

    // the side of streaming that sends is made before machine learning, which gives it models
    steps.next("ML");
    let queries: Arc<AtomicUsize> = Arc::default();
    let ml_options = ml::options(&settings);
    let hostname = &settings.host.hostname;
    let is_trained = ml_options
        .as_ref()
        .is_some_and(|ml| ml.host_enabled(hostname));
    let info = machine::for_others(&info, &settings, is_trained);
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

    // no host is ever without them: the model makes none before it has these
    let nodes_version: Arc<AtomicU64> = Arc::default();
    let hooks = ModelHooks {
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
        timezone: timezone.clone(),
        system: info,
    };
    let localhost = model::open(&hosts, hooks, &settings, &storage, about).await;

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
        timezone,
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
        cloud,
    } = unstarted;
    model::start(parts, agent);
    contexts::start(parts, agent);
    model::removal::start(agent);

    steps.next("localhost labels");
    local::start(parts, agent).await;
    metadata::pending::start(parts, agent);
    // health first: the rules must not have the name of one of its alerts
    health::start(parts, agent).await;
    alerts::start(parts, agent).await;
    let pulse = pulse::open(agent, &web);

    steps.next("claiming info");
    let cloud = cloud::join(agent, cloud).await;
    let exporting = exporting::open(agent);

    steps.next("web server api");
    // before the web server: children wait in its sockets since these were bound, and one that is refused stays away for
    // minutes
    streaming::start(parts, agent);
    web::start(parts, agent, web, &exporting).await;

    // what brings work, and last what looks at all others
    steps.next("static threads");
    let statsd = statsd::start(parts, agent).await;
    collectors::start(parts, agent);
    profile::start(parts, agent);
    // after the collectors, so that it stops before them
    streaming::stop_first(parts, agent);
    ml::start(parts, agent);
    exporting::start(parts, agent, exporting);
    cloud::start(parts, agent, cloud);
    pulse::start(parts, agent, pulse, statsd);
    memory::start(parts);
    status::watch::start(parts, &agent.status);
    agent.logger.set_flood_protection_enabled(true);

    steps.next("agent start timings");
    let took = steps.started.elapsed();
    let median = agent.metadata.start_time_median(took).await;
    tracing::info!(
        "NETDATA STARTUP: version '{}', sqlite '{}', completed in {} ms (median start up time is {} ms). Netdata, \
         full-stack observability: the AI SRE that learns your stack!",
        crate::built::VERSION,
        nd_sqlite::rusqlite::version(),
        took.as_millis(),
        median.unwrap_or(took).as_millis(),
    );
    steps.next("done");
    agent.status.running();
}
