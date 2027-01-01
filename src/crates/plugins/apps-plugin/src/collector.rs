// SPDX-License-Identifier: GPL-3.0-or-later
//! Everything that runs while the plugin collects: the update at each tick, the charts, the Functions, and the services
//! for other parts of Netdata.
//!
//! They share [`Accounting`] under one lock. The tick holds it while it reads `/proc`, so that all others see whole scans; a
//! Function that comes in this moment waits for a part of a second.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use nd_plugin::{
    Call, Cx, End, Env, Failure, Function, Functions, Module, ModuleDef, Plugin, PluginSink, Setup,
    Sink, Start, Tick,
};

use crate::{
    accounting::Accounting,
    cgroups::client::Client,
    charts::{ChartMaker, Moment, own::OwnCharts},
    function,
    ipc::Endpoint,
    jvm::Jvm,
    lookup::{Answer, Server},
    scan::now,
    system::{Host, System},
};

const MODULE: ModuleDef<Shared> = ModuleDef {
    module: "",
    ..ModuleDef::new("apps.plugin", "apps", Start::Module(start))
};

/// How often `profile-speed` collects.
const PROFILE_ROUNDS: u32 = 500;

type State = Arc<Mutex<Accounting<Host>>>;

struct Shared {
    accounting: State,
    /// Asks the daemon about cgroups. None without a daemon.
    client: Option<Client>,
    server: Option<Server>,
    /// The module takes it when it starts.
    jvm: Mutex<Option<Jvm>>,
    /// Makes charts about the plugin itself.
    about_the_plugin: bool,
}

fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn run(plugin: Plugin, accounting: Accounting<Host>) -> Result<(), End> {
    let shared = share(&plugin, accounting);
    let jvm = lock(&shared.jvm).as_ref().map(Jvm::function);
    plugin.collect_and_answer(&[MODULE], shared, |setup| {
        let setup = setup.clone();
        let answer = move |call: &Call| function::answer(call, &mut lock(&setup.shared.accounting));
        let processes = Function::new(function::NAME, function::HELP, answer);
        let mut all = vec![processes.timeout(10).priority(10)];
        all.extend(jvm);
        Functions::new(all)
    })
}

/// Collects many times without a pause.
pub fn profile(plugin: &Plugin, accounting: Accounting<Host>) -> Result<(), End> {
    let setup = Setup::new(
        plugin.options.clone(),
        plugin.host_prefix.clone(),
        plugin.update_every,
        Arc::default(),
        share(plugin, accounting),
        plugin.stop.clone(),
    );
    let mut module = start(&setup.env(&MODULE)).map_err(End::failed)?;
    let sink = PluginSink::new(plugin.output.clone(), plugin.update_every);
    for _ in 0..PROFILE_ROUNDS {
        if plugin.stop.is_set() {
            break;
        }
        let cx = Cx {
            sink: &*sink,
            tick: Tick::read(plugin.update_every),
        };
        module.collect(&cx).map_err(End::failed)?;
        sink.end_of_tick();
    }
    Ok(())
}

fn share(plugin: &Plugin, accounting: Accounting<Host>) -> Shared {
    let accounting = Arc::new(Mutex::new(accounting));
    // the services are about cgroups
    let endpoint = Host::KNOWN
        .cgroups
        .then(|| Endpoint::of(&plugin.environment));
    let (client, server) = match &endpoint.flatten() {
        Some(endpoint) => connect(endpoint, &accounting),
        None => (None, None),
    };
    Shared {
        accounting,
        client,
        server,
        jvm: Mutex::new(Jvm::start(plugin)),
        about_the_plugin: plugin.environment.internals_monitoring(),
    }
}

fn connect(endpoint: &Endpoint, accounting: &State) -> (Option<Client>, Option<Server>) {
    let state = accounting.clone();
    let answered = move |answered| {
        lock(&state).scanner.cgroups.answered(answered);
        true
    };
    let state = accounting.clone();
    let look_up = move |ids: &[u32]| {
        let accounting = lock(&state);
        let scanner = &accounting.scanner;
        Answer::new(ids, scanner.number, &scanner.table, &scanner.cgroups)
    };
    let client = Client::start(endpoint, answered)
        .inspect_err(|error| tracing::error!("cannot ask the daemon about cgroups: {error}"));
    let server = Server::start(endpoint, look_up)
        .inspect_err(|error| tracing::error!("cannot answer about processes: {error}"));
    (client.ok(), server.ok())
}

struct Collector {
    setup: Arc<Setup<Shared>>,
    maker: ChartMaker,
    own: OwnCharts,
    jvm: Option<Jvm>,
}

fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let shared = &env.setup.shared;
    let accounting = lock(&shared.accounting);
    Ok(Box::new(Collector {
        maker: ChartMaker::new(
            env,
            Host::KNOWN,
            &accounting.settings,
            accounting.has_proportional_memory(),
        ),
        own: OwnCharts::new(env, Host::KNOWN, shared.about_the_plugin),
        jvm: lock(&shared.jvm).take(),
        setup: env.setup.clone(),
    }))
}

impl Module for Collector {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let shared = &self.setup.shared;
        let mut guard = lock(&shared.accounting);
        let accounting = &mut *guard;
        accounting.update()?;
        if let Some(client) = &shared.client {
            client.ask(accounting.scanner.cgroups.questions());
        }

        for target in accounting.families.retire(now()) {
            if let Some(mut charts) = target.charts {
                charts.obsolete();
            }
        }
        let client = shared.client.as_ref().map(|client| &*client.requests);
        let server = shared.server.as_ref().map(|server| &*server.requests);
        self.own.update(cx, accounting, client, server);
        let moment = Moment {
            shares: accounting.shares,
            ebpf: accounting.ebpf_available,
        };
        for targets in accounting.families.each() {
            self.maker.update(cx, targets, moment);
        }
        if let Some(jvm) = &mut self.jvm {
            jvm.update(cx, &mut accounting.system, &accounting.scanner);
        }
        Ok(())
    }
}
