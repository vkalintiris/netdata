// SPDX-License-Identifier: GPL-3.0-or-later
//! Alerts over PromQL: `nd-alerts` for `alerts.d`.
//!
//! - Needs: `[health]`, `alerts config` and `stock alerts config` of `[directories]`, the model with its contexts and
//!   samples, dynamic configuration, and [`health`](super::health): the silencers, the names of its alerts, and the
//!   tables from which Cloud gets both kinds.
//! - Gives: [`Rules`] to the API; and to `nd-health` its [`OtherAlerts`](nd_health::OtherAlerts), so that everything that
//!   shows alerts shows both kinds.
//! - Runs: [`Alerts::run`] on a thread of its own, and [`Alerts::run_slow`] on two for queries that take long. The scripts are child processes.
//! - Start: after health has read its files, whose names the rules must not have. Stop: [`Step::ExportersHealthWeb`].
//! - Commands: `reload-alerts`; `reload-health` reads these files too.
//! - With `[health] enabled = no` nothing is read and nothing runs.

mod page;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use nd_alerts::{
    Alerts, Change, Chart, Clocks, CloudTables, Daemon, Held, Node, Options, OtherAlerts,
    Processes, Scripts, Sender,
};
use nd_cloud_nodes::Nodes;
use nd_dyncfg::DynCfg;
use nd_health::{Clock, Cloud as _, Health, SystemClock};
use nd_model::{ChartFlags, Host, Hosts};
use nd_process::Spawner;
use nd_promql_store::{Contexts as Catalogue, Samples};
use nd_sqlite::Database;
use tokio::runtime::Handle;
use uuid::Uuid;

use super::contexts::Contexts;
use super::metadata::Metadata;
use super::storage;
use super::streaming::Streaming;
use crate::commands::{Command, Commands};
use crate::environment::Variables;
use crate::frame::Parts;
use crate::protocol::Answer;
use crate::settings::{self, Settings};
use crate::shutdown::Step;

/// A rule whose query takes longer than this does not hold up the others any more.
const PATIENCE: Duration = Duration::from_secs(1);
/// How many of such queries run at once.
const SLOW_THREADS: usize = 2;

/// The alerts of `alerts.d`.
pub type Rules = Alerts<Agent>;

pub struct Needs<'a> {
    pub settings: &'a Settings,
    pub hosts: &'a Arc<Hosts>,
    pub contexts: &'a Contexts,
    pub storage: &'a storage::Joined,
    pub metadata: &'a Metadata,
    pub health: &'a Arc<Health>,
    pub streaming: &'a Arc<Streaming>,
    pub cloud: &'a Arc<Nodes>,
    pub dyncfg: &'a Arc<DynCfg>,
    pub spawner: &'a Spawner,
    pub variables: &'a Variables,
    /// Queries of users that run now.
    pub queries: &'a Arc<AtomicUsize>,
    pub started: i64,
}

/// The daemon as the rules see it.
pub struct Agent {
    hosts: Arc<Hosts>,
    catalogue: Catalogue,
    samples: Samples,
    database: Arc<Database>,
    health: Arc<Health>,
    streaming: Arc<Streaming>,
    cloud: Arc<Nodes>,
    clock: SystemClock,
    scripts: Processes,
    page: page::Dashboard,
    queries: Arc<AtomicUsize>,
    started: i64,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

impl Agent {
    /// The host with this GUID, or the daemon's own.
    fn host_or_own(&self, guid: &str) -> Option<Arc<Host>> {
        self.host(guid).or_else(|| self.hosts.localhost())
    }

    fn host(&self, guid: &str) -> Option<Arc<Host>> {
        self.hosts.by_guid(&Uuid::try_parse(guid).ok()?)
    }

    fn node(&self, host: &Host, now: i64) -> Node {
        let has_health = self.health.is_host_on(host);
        let is_ready = nd_contexts::model::host(host).is_some_and(|known| known.is_surveyed())
            && self.health.postponed_until(host) <= now;
        let status = host.status(now, self.started);
        let online_since = Some(status.since).filter(|since| status.is_live && *since > 0);
        Node {
            guid: host.machine_guid.to_string(),
            name: host.info().hostname.to_string(),
            has_health,
            runs: online_since.is_some() && has_health && is_ready,
            online_since_ms: online_since.map(|since| since * 1000),
            is_in_cloud: self.cloud.knows(host),
        }
    }
}

impl Daemon for Agent {
    type Catalogue = Catalogue;
    type Pages = Samples;

    fn catalogue(&self) -> &Catalogue {
        &self.catalogue
    }

    fn pages(&self) -> &Samples {
        &self.samples
    }

    fn clocks(&self) -> Clocks {
        Clocks {
            time_of_day: self.clock.realtime_us(),
            uptime: self.clock.monotonic_us(),
        }
    }

    fn nodes(&self, time_ms: i64) -> Option<Vec<Node>> {
        let own = self.hosts.localhost()?;
        let now = time_ms / 1000;
        let mut nodes = vec![self.node(&own, now)];
        let all = self.hosts.all();
        let others = all.iter().filter(|host| !host.is_localhost);
        nodes.extend(others.map(|host| self.node(host, now)));
        Some(nodes)
    }

    fn chart(&self, node: &str, chart: &str) -> Option<Chart> {
        let chart = self.host(node)?.chart_by_id(chart)?;
        Some(Chart {
            is_obsolete: chart.flags().contains(ChartFlags::OBSOLETE),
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
        // the silencers have the names of hosts
        let name = self
            .host_or_own(node)
            .map(|host| host.info().hostname.to_string())
            .unwrap_or_default();
        self.health.is_silenced(
            name.as_bytes(),
            alert.as_bytes(),
            chart.as_bytes(),
            context.as_bytes(),
        )
    }

    /// Queries of users go first, and what fills the higher tiers of a child.
    fn must_wait(&self) -> bool {
        let is_backfilling = self
            .streaming
            .receivers()
            .is_some_and(|receivers| receivers.is_backfilling());
        is_backfilling || self.queries.load(Ordering::Relaxed) > 1
    }

    fn sender(&self, node: &str) -> Sender {
        let settings = self.health.settings();
        let name = |host: Option<Arc<Host>>| {
            host.map(|host| host.info().registry_hostname.to_string())
                .unwrap_or_default()
        };
        let host = self.host_or_own(node);
        Sender {
            script: text(&settings.script),
            machine_guid: host
                .as_ref()
                .map(|host| host.machine_guid.to_string())
                .unwrap_or_default(),
            registry_hostname: name(host),
            own_registry_hostname: name(self.hosts.localhost()),
            user_directory: text(&settings.user_directory),
        }
    }

    fn scripts(&self) -> &dyn Scripts {
        &self.scripts
    }

    fn page(&self) -> &dyn nd_alerts::page::Page {
        &self.page
    }

    fn cloud(&self) -> Option<&dyn CloudTables> {
        Some(self)
    }
}

impl CloudTables for Agent {
    fn database(&self) -> &Database {
        &self.database
    }

    fn hold(&self) -> Box<dyn Held + '_> {
        Box::new(self.health.hold_cloud())
    }

    fn queue_change(&self, node: &Uuid, change: &Change) {
        let change = nd_health::Change {
            row: change.row,
            entry: change.entry,
            transition: change.transition,
            old_status: change.old_status,
            status: change.status,
        };
        self.health.queue_change(node.as_bytes(), &change);
    }

    fn send_again(&self, node: &Uuid, row: i64, entry: i64) {
        self.health.send_again(node.as_bytes(), row, entry);
    }

    fn is_listening(&self, node: &Uuid) -> bool {
        self.health.is_cloud_listening(node.as_bytes())
    }
}

/// The same alerts as `nd-health` asks for them. It does not own them, as they own health.
struct Others(Weak<Rules>);

impl nd_health::OtherAlerts for Others {
    fn transitions(
        &self,
        which: &nd_health::Which,
        goes_on: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(nd_alerts::answers::history::Transition<'_>),
    ) {
        let which = match which {
            nd_health::Which::Of {
                nodes,
                after,
                before,
            } => nd_alerts::Which::Of {
                nodes: nodes.clone(),
                after: *after,
                before: *before,
            },
            nd_health::Which::One(id) => nd_alerts::Which::One(*id),
        };
        if let Some(rules) = self.0.upgrade() {
            rules.transitions(&which, goes_on, visit);
        }
    }

    fn definition(&self, id: [u8; 16]) -> Option<nd_alerts::answers::definition::Definition> {
        self.0.upgrade()?.definition(id)
    }

    fn alerts(&self, node: &[u8; 16], visit: &mut dyn FnMut(&nd_alerts::answers::list::Alert<'_>)) {
        if let Some(rules) = self.0.upgrade() {
            rules.alerts(node, visit);
        }
    }

    fn sums(&self, node: &[u8; 16]) -> nd_health::Sums {
        let sums = self.0.upgrade().map(|rules| rules.sums(node));
        let sums = sums.unwrap_or_default();
        nd_health::Sums {
            clear: sums.clear,
            warning: sums.warning,
            critical: sums.critical,
            alerts: sums.alerts,
            transitions: sums.transitions,
        }
    }

    fn pause(&self) {
        if let Some(rules) = self.0.upgrade() {
            rules.pause();
        }
    }

    fn stop(&self) {
        if let Some(rules) = self.0.upgrade() {
            rules.stop();
        }
    }
}

/// `alerts config` and `stock alerts config` of `[directories]`.
fn directories(settings: &Settings) -> (PathBuf, PathBuf) {
    let dirs = &settings.directories;
    let read = |name, default: PathBuf| settings.config.get_path("directories", name, &default);
    (
        read("alerts config", dirs.config.join("alerts.d")),
        read("stock alerts config", dirs.stock_config.join("alerts.d")),
    )
}

/// Nothing is read yet.
pub fn open(needs: &Needs<'_>) -> Arc<Rules> {
    let health = needs.health.settings();
    let (user_directory, stock_directory) = directories(needs.settings);
    let config = &needs.settings.config;
    let options = Options {
        user_directory,
        stock_directory: health.stock_files.is_some().then_some(stock_directory),
        cache_directory: needs.settings.directories.cache.clone(),
        default_recipient: text(&health.recipient),
        is_summary_used: health.is_summary_used,
        script_time_limit: health.time_limit(),
        log_retention: std::time::Duration::from_secs(health.log_retention.into()),
        pause_after_sleep: i32::try_from(health.pause_after_sleep).unwrap_or(i32::MAX),
        promql: nd_promql::Settings::from_config(config, needs.settings.facts.stream_parent),
        sqlite: settings::sqlite(config),
        sqlite_counters: needs.metadata.counters().clone(),
    };
    let rules = Arc::new_cyclic(|me| {
        let agent = Agent {
            hosts: needs.hosts.clone(),
            catalogue: Catalogue::new(needs.hosts.clone(), needs.contexts.clone()),
            samples: Samples::new(needs.hosts.clone(), needs.storage.engine.clone()),
            database: needs.metadata.database().clone(),
            health: needs.health.clone(),
            streaming: needs.streaming.clone(),
            cloud: needs.cloud.clone(),
            clock: SystemClock::default(),
            scripts: Processes::new(
                needs.spawner.clone(),
                Handle::current(),
                needs.variables.to_vec(),
            ),
            page: page::Dashboard::new(needs.dyncfg.clone(), me.clone()),
            queries: needs.queries.clone(),
            started: needs.started,
        };
        Alerts::new(agent, options).run_slow_apart(PATIENCE)
    });
    if health.is_on {
        needs
            .health
            .set_others(Arc::new(Others(Arc::downgrade(&rules))));
    }
    rules
}

/// Reads the rule files again. `reload-health` does it too.
pub fn reload(rules: &Rules) -> Vec<String> {
    if !rules.daemon().health.settings().is_on {
        return vec!["The alerts are disabled in netdata.conf.".to_owned()];
    }
    rules.load()
}

/// Reads the rules, and evaluates them from now on.
pub async fn start(parts: &mut Parts, rules: &Arc<Rules>, commands: &Commands) {
    let reloaded = rules.clone();
    commands.on(Command::ReloadAlerts, move |_| {
        tracing::info!("COMMAND: Reloading the alert rules.");
        let problems = reload(&reloaded);
        if problems.is_empty() {
            Answer::ok("The alert rules are loaded.")
        } else {
            Answer::failed(problems.join("\n"))
        }
    });
    let health = rules.daemon().health.clone();
    if !health.settings().is_on {
        return;
    }
    let loading = rules.clone();
    let loaded = tokio::task::spawn_blocking(move || {
        // the log has the problems. What users changed comes back while the rules are listed.
        loading.load();
        loading.replay_ended();
    });
    if loaded.await.is_err() {
        nd_log::fatal!("the start of the alert rules panicked");
    }
    let (running, stopped) = (rules.clone(), rules.clone());
    parts.thread(
        Step::ExportersHealthWeb,
        "alert rules",
        "HEALTH[PROMQL]",
        move || {
            // both give their last messages a moment, so it must be the same one
            health.stop();
            stopped.stopper().interrupt();
            stopped.stop();
        },
        move || running.run(),
    );
    for number in 0..SLOW_THREADS {
        let (running, stopped) = (rules.clone(), rules.clone());
        parts.thread(
            Step::ExportersHealthWeb,
            "slow alert rules",
            &format!("HEALTH[SLOW{number}]"),
            move || stopped.stop_slow(),
            move || running.run_slow(),
        );
    }
}
