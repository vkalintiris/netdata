// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon once it has threads: the order in which the parts start, and what it does until it stops.

use std::sync::Arc;

use nd_api::endpoints::{AllMetricsEndpoint, HealthFacts};
use nd_exporting::{AllMetrics, ModelSource};
use nd_log::{Logger, fatal};
use nd_process::{Spawner, StderrLimits, TracingLog};
use nd_status_file::ExitReason;
use nd_system_info::{InstallType, SystemInfo};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc;

use crate::commands::{Command, Commands, Socket};
use crate::environment::Found;
use crate::frame::Parts;
use crate::parts::model::local::{self, About, Local};
use crate::parts::{
    alerts, cloud, collectors, contexts, exporting, functions, health, metadata, ml, model,
    profile, pulse, registry, statsd, storage, streaming, web,
};
use crate::protocol::Answer;
use crate::settings::Settings;
use crate::shutdown::{Step, Timeline};
use crate::start::Ground;
use crate::status::now_s;
use crate::{logind, memory, status, sys, system, tools};

fn listen(kind: SignalKind) -> Signal {
    match signal(kind) {
        Ok(signal) => signal,
        Err(e) => fatal!("Cannot wait for signals: {e}"),
    }
}

struct Signals {
    interrupt: Signal,
    quit: Signal,
    terminate: Signal,
    hangup: Signal,
    user2: Signal,
}

enum Event {
    Exit(ExitReason, &'static str),
    ReopenLogs,
    ReloadHealth,
}

impl Signals {
    fn new() -> Self {
        Self {
            interrupt: listen(SignalKind::interrupt()),
            quit: listen(SignalKind::quit()),
            terminate: listen(SignalKind::terminate()),
            hangup: listen(SignalKind::hangup()),
            user2: listen(SignalKind::user_defined2()),
        }
    }

    async fn next(&mut self) -> Event {
        tokio::select! {
            _ = self.interrupt.recv() => Event::Exit(ExitReason::SIGINT, "SIGINT"),
            _ = self.quit.recv() => Event::Exit(ExitReason::SIGQUIT, "SIGQUIT"),
            _ = self.terminate.recv() => Event::Exit(ExitReason::SIGTERM, "SIGTERM"),
            _ = self.hangup.recv() => Event::ReopenLogs,
            _ = self.user2.recv() => Event::ReloadHealth,
        }
    }
}

/// The commands of the daemon itself. Those of the parts are given by them.
fn own_commands(
    commands: &Commands,
    settings: &Arc<Settings>,
    logger: &Logger,
    exit: mpsc::UnboundedSender<ExitReason>,
) {
    commands.on(Command::ReopenLogs, {
        let logger = logger.clone();
        move |_| {
            reopen(&logger);
            Answer::silent()
        }
    });
    commands.on(Command::ShutdownAgent, move |_| {
        tracing::info!("COMMAND: Cleaning up to exit.");
        // when nobody listens it is exiting already
        let _ = exit.send(ExitReason::CMD_EXIT);
        Answer::leaving()
    });
    commands.on(Command::FatalAgent, |_| {
        fatal!("COMMAND: netdata now exits.")
    });
    commands.on(Command::DumpConfig, {
        let settings = settings.clone();
        move |_| Answer::ok(settings.generated())
    });
}

/// The configurations that `read-config` and `write-config` can name.
#[derive(Clone)]
struct Files {
    settings: Arc<Settings>,
    cloud: nd_cloud::Cloud,
}

impl Files {
    fn get(&self, file: &str, section: &str, name: &str) -> Option<String> {
        if file != "cloud" {
            return self.settings.config.lookup(section, name);
        }
        let known = (section == "global").then(|| self.cloud.conf_value(name))?;
        known.or_else(|| {
            Some(match name {
                "url" => self.cloud.url(),
                "proxy" => "env".into(),
                "insecure" => "no".into(),
                "token" | "rooms" => String::new(),
                _ => return None,
            })
        })
    }

    fn set(&self, file: &str, section: &str, name: &str, value: &str) {
        if file != "cloud" {
            self.settings.config.set(section, name, value);
        } else if section == "global" {
            self.cloud.set_conf_value(name, value);
        }
    }

    fn commands(self, commands: &Commands) {
        let files = self.clone();
        commands.on(Command::ReadConfig, move |arguments| {
            read_config(&files, arguments)
        });
        commands.on(Command::WriteConfig, move |arguments| {
            write_config(&self, arguments)
        });
    }
}

/// `file|section|name`
fn read_config(files: &Files, arguments: &str) -> Answer {
    let mut words = arguments.splitn(3, '|');
    let (Some(file), Some(section), Some(name)) = (words.next(), words.next(), words.next()) else {
        return Answer::refused();
    };
    match files.get(file, section, name) {
        Some(value) => Answer::ok(value),
        None => {
            tracing::error!(
                "Cannot execute read-config conf_file={file} section={section} / key={name} because no value set"
            );
            Answer::refused()
        }
    }
}

/// `file|section|name|value`. It changes what the daemon has in memory, not the file.
fn write_config(files: &Files, arguments: &str) -> Answer {
    let mut words = arguments.splitn(4, '|');
    let (Some(file), Some(section), Some(name), Some(value)) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return Answer::refused();
    };
    files.set(file, section, name, value);
    tracing::info!("write-config conf_file={file} section={section} key={name} value={value}");
    Answer::silent()
}

fn reopen(logger: &Logger) {
    logger.set_flood_protection_enabled(false);
    logger.reopen();
    logger.set_flood_protection_enabled(true);
}

/// The line that users look for in the journal.
fn log_exit(reasons: ExitReason) {
    let names = reasons.names().collect::<Vec<_>>().join(", ");
    let id = nd_log::msgid::EXIT;
    if reasons.is_normal() {
        tracing::info!(
            msg_id = %id,
            priority = "notice",
            "NETDATA SHUTDOWN: initializing shutdown with code due to: {names}"
        );
    } else {
        tracing::error!(
            msg_id = %id,
            priority = "critical",
            "NETDATA SHUTDOWN: initializing shutdown with code due to: {names}"
        );
    }
}

/// Runs the daemon to its end. `false` when a part had to be given up and may still run.
pub async fn run(ground: Ground) -> bool {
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
        web: bound,
        leftovers,
        mut steps,
        lock: _lock,
    } = ground;
    // the signals that arrive during the start wait for its end
    let mut signals = Signals::new();
    sys::raise_held();
    let settings = Arc::new(settings);
    let started = now_s();
    let mut parts = Parts::default();

    steps.next("commands liveness support");
    let commands = Arc::new(Commands::default());
    let (exit, mut exits) = mpsc::unbounded_channel();
    tokio::spawn(logind::run(exit.clone()));
    own_commands(&commands, &settings, &logger, exit);
    match Socket::bind(&socket) {
        Ok(listening) => {
            leftovers.add(&socket);
            let commands = commands.clone();
            parts.task(Step::RefuseWork, "commands", |stopping| {
                listening.serve(commands, stopping)
            });
        }
        Err(e) => tracing::error!(
            "Cannot listen on the command socket '{}': {e}. netdatacli will not work.",
            socket.display()
        ),
    }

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
    let variables = scripts.variables.clone();

    steps.next("dbengine");
    let storage = Arc::new(storage::start(&mut parts, &settings, &status).await);

    steps.next("sqlite");
    let retained = storage.retained(&settings.directories.cache);
    let metadata =
        metadata::start(&mut parts, &settings, &status, guid.uuid, retained.clone()).await;

    // the engines keep it from here on. Its first host comes when all of them are there: `model::open`.
    let hosts = model::hosts(&settings, &storage);

    steps.next("inflight functions");
    let functions = functions::start(&mut parts);

    steps.next("cloud configuration");
    let front = bound.front().clone();
    let opened = cloud::open(&settings, &hosts, &guid, &metadata, &front, started);
    let cloud = opened.cloud.clone();
    let files = Files {
        settings: settings.clone(),
        cloud: cloud.line.clone(),
    };
    files.commands(&commands);

    steps.next("dyncfg");
    let dyncfg = functions::dyncfg(
        &mut parts,
        &settings,
        &functions,
        &guid,
        &commands,
        cloud.nodes.clone(),
    );

    steps.next("registry");
    let registry = registry::start(&settings).await;

    steps.next("health");
    let health = health::open(&health::Needs {
        settings: &settings,
        hosts: &hosts,
        database: metadata.database().clone(),
        dyncfg: &dyncfg,
        spawner: &spawner,
        variables: &variables,
        cloud: cloud.nodes.clone(),
    });

    steps.next("ML");
    let queries = Arc::default();
    let ml_options = ml::options(&settings);
    // parents and Cloud learn it from the system information
    let mut info = SystemInfo::clone(&info);
    info.set_install_type(&InstallType::read(&settings.directories.config));
    info.ml_capable = true;
    info.ml_enabled = ml_options
        .as_ref()
        .is_some_and(|ml| ml.host_enabled(&settings.host.hostname));
    let info = Arc::new(info);

    let sending = streaming::open(
        &mut parts,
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
        Some(options) => Some(ml::open(&mut parts, &settings, options, &queries, &sending).await),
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
    let needs = model::Needs {
        hosts,
        settings: settings.clone(),
        storage: storage.clone(),
        metadata: metadata.clone(),
        contexts: contexts.clone(),
        functions: functions.calls.clone(),
        health: health.clone(),
        ml: ml.clone(),
        streaming: streaming.clone(),
        cloud: cloud.clone(),
        local_functions: functions.localhost.clone(),
        local_announcer: functions.announcer.clone(),
        about: About {
            guid: guid.text.clone(),
            timezone,
            system: info,
        },
    };
    let Ok(model) = tokio::task::spawn_blocking(move || model::open(&needs)).await else {
        fatal!("the start of the model panicked");
    };
    model::start(&mut parts, &model, &status);
    contexts::start(&mut parts, &contexts, &cloud.nodes);
    model::removal::start(&commands, &model.hosts, &metadata, &cloud);

    steps.next("localhost labels");
    let local = Local {
        host: model.localhost.clone(),
        hosts: model.hosts.clone(),
        settings: settings.clone(),
        scripts: scripts.clone(),
        tz,
    };
    local::start(&mut parts, local, &commands).await;
    metadata::pending::start(&mut parts, &metadata, &model.hosts, &health);
    let rules = alerts::open(&alerts::Needs {
        settings: &settings,
        hosts: &model.hosts,
        contexts: &contexts,
        storage: &storage,
        metadata: &metadata,
        health: &health,
        streaming: &streaming,
        cloud: &cloud.nodes,
        dyncfg: &dyncfg,
        spawner: &spawner,
        variables: &variables,
        queries: &queries,
        started,
    });
    health::start(&mut parts, &health, &rules, &commands).await;
    alerts::start(&mut parts, &rules, &commands).await;

    let pulse = pulse::open(&settings, &model.hosts, front.counters());

    steps.next("claiming info");
    let ready = cloud::join(cloud.clone(), unjoined, &contexts, &health, &commands).await;

    let dirs = &settings.directories;
    let exporting =
        exporting::configuration(&dirs.config, &dirs.stock_config, &settings.host.hostname);
    let connectors = exporting.enabled.then(|| exporting.info_connectors());
    let facts = HealthFacts {
        health: health.clone(),
        hosts: model.hosts.clone(),
    };
    let source = Arc::new(ModelSource::new(model.hosts.clone(), facts.exporting()));

    steps.next("web server api");
    let web_load = bound.load();
    let notification_methods = Arc::default();
    web::ask_notification_methods(&mut parts, scripts, Arc::clone(&notification_methods));
    let build = tools::describe_build(&settings.config, &settings.facts, &settings.directories);
    let disk_quota_mib = storage.disk_quota;
    let needs = web::Needs {
        settings: settings.clone(),
        guid: guid.uuid,
        status: status.clone(),
        functions: functions.calls.clone(),
        registry: registry.clone(),
        hosts: model.hosts.clone(),
        contexts: contexts.clone(),
        storage: storage.clone(),
        build: Arc::new(build),
        ml: ml.clone(),
        health: health.clone(),
        rules: rules.clone(),
        queries,
        counters: front.counters().clone(),
        all_metrics: AllMetricsEndpoint {
            metrics: AllMetrics::new(exporting.prometheus, &settings.host.access_prefix),
            source: source.clone(),
        },
        known: web::Known {
            nodes: web::nodes(&model.hosts),
            nodes_version: model.nodes_version,
            notification_methods,
            disk_quota_mib,
            started,
            streaming: streaming.clone(),
            cloud: cloud.line.clone(),
            exporting: connectors,
        },
    };
    // before the web server: children wait in its sockets since these were bound, and one that is refused stays away for minutes
    streaming::start(&mut parts, &streaming, &contexts);
    web::start(&mut parts, bound, needs).await;

    steps.next("static threads");
    statsd::start(&mut parts, &settings, &model.localhost).await;
    let needs = collectors::Needs {
        settings: &settings,
        hosts: &model.hosts,
        localhost: &model.localhost,
        dyncfg: &dyncfg,
        spawner: &spawner,
        variables: &variables,
    };
    collectors::start(&mut parts, &needs);
    profile::start(&mut parts, &settings, &model.localhost);
    streaming::stop_first(&mut parts, &streaming);
    if let Some(ml) = &ml {
        ml::start(&mut parts, ml, &model.hosts, &model.localhost);
    }
    exporting::start(
        &mut parts,
        exporting.instances,
        source,
        &model.localhost,
        settings.plugins.pulse,
    );
    let watched = cloud::Watched {
        hosts: model.hosts.clone(),
        health: health.clone(),
        streaming: streaming.clone(),
        status: status.clone(),
    };
    cloud::start(&mut parts, ready, watched);
    let sources = pulse::Sources {
        hosts: model.hosts.clone(),
        cloud,
        memory: storage.leaves_memory.then(|| status.clone()),
        storage,
        metadata: metadata.clone(),
        registry,
        functions: functions.calls.clone(),
        health,
        rules,
        ml,
        streaming,
        web: web_load,
        runtime: tokio::runtime::Handle::current(),
    };
    pulse::start(&mut parts, &settings, pulse, &model.localhost, sources);
    memory::start(&mut parts);
    status::watch::start(&mut parts, &status);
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
    // after the status file: who sees it ready may end it at once, and that is no failed start
    commands.set_ready();

    let reason = loop {
        let event = tokio::select! {
            event = signals.next() => event,
            Some(reason) = exits.recv() => break reason,
        };
        match event {
            Event::Exit(reason, name) => {
                tracing::info!("SIGNAL: Received {name}. Cleaning up to exit...");
                break reason;
            }
            Event::ReopenLogs => {
                tracing::info!("SIGNAL: Received SIGHUP. Reopening all log files...");
                // it waits for a line that is being written
                let logger = logger.clone();
                tokio::task::spawn_blocking(move || reopen(&logger));
            }
            Event::ReloadHealth => {
                tracing::info!("SIGNAL: Received SIGUSR2. Reloading HEALTH configuration...");
                let commands = commands.clone();
                tokio::task::spawn_blocking(move || commands.run(Command::ReloadHealth, ""));
            }
        }
    };

    if reason == ExitReason::SIGTERM && system::is_stopping(&spawner).await {
        status.exit.add(ExitReason::SYSTEM_SHUTDOWN);
    }
    // `set` also sees the marks of a system that stops, and a binary that was replaced
    status.exit.set(reason);
    logger.set_flood_protection_enabled(false);
    log_exit(status.exit.get());
    parts.on_stop_blocking(Step::PidFile, "pid file", move || leftovers.remove());
    let timeline = Timeline::begin(status);
    let complete = parts.stop(&timeline).await;
    drop(spawner);
    timeline.end();
    complete
}
