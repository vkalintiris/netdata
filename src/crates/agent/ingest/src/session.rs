// SPDX-License-Identifier: GPL-3.0-or-later
//! The state of one connection, and the dispatch of its lines.

use std::borrow::Cow;
use std::sync::Arc;

use nd_base::{DbMode, Seconds};
use nd_model::collect::Now;
use nd_model::{ChartFlags, Host, HostPin, Hosts, Labels};
use nd_plugin_proto::command::{Command, ReplayWindow};
use nd_plugin_proto::{BodyKind, Event, Parser, Repertoire};
use uuid::Uuid;

use crate::cache::{ChartState, HostCache};
use crate::definers::Definers;
use crate::hosts::{Definition, Vnodes};
use crate::refusals::{Refusals, Refused};
use crate::{Outward, revive};

/// Labels of one group that a peer may send before it ends the group.
pub(crate) const MAX_LABELS: usize = 4096;
/// How often the charts and dimensions that were removed are let go.
const SWEEP_EVERY: Seconds = 10;

/// Why the connection has to end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// `DISABLE`: do not run the plugin again.
    Disable,
    /// `EXIT`.
    Exit,
    /// A virtual node cannot be taken now: try again later.
    Retry,
    /// The peer broke the protocol.
    Protocol(Cow<'static, str>),
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disable => f.write_str("disabled by the plugin"),
            Self::Exit => f.write_str("the peer ended"),
            Self::Retry => f.write_str("a virtual node is not available"),
            Self::Protocol(why) => write!(f, "protocol error: {why}"),
        }
    }
}

pub(crate) fn broken(why: &'static str) -> Stop {
    Stop::Protocol(Cow::Borrowed(why))
}

/// How we ask a child for its history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Replication {
    pub enabled: bool,
    /// How far back we ask at most.
    pub period: Seconds,
    /// The longest window of one request.
    pub step: Seconds,
}

impl Default for Replication {
    fn default() -> Self {
        Self {
            enabled: true,
            period: 86_400,
            step: 3600,
        }
    }
}

/// What the handshake with a child decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Child {
    /// For a `CHART` line without one.
    pub update_every: u32,
    /// The child sends the collected values of float dimensions as floats.
    pub float_baseline: bool,
    /// The child tells which points are anomalous.
    pub ml_models: bool,
    pub replication: Replication,
}

/// What a line did to the history that a child sends, for those who watch a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing of the kind, as nearly all lines.
    Nothing,
    /// The child finished to define a chart. `asked`: a request for its history was made; none when one is on its way.
    Defined { asked: bool },
    /// An answer to a request ended. `asked`: the rest was asked for; if not, the chart is live.
    Answered { asked: bool },
}

pub(crate) enum Peer {
    Plugin { filename: String, update_every: u32 },
    Child(Child),
}

/// The end of a plugin makes the charts of this host obsolete that it defined last, as in C.
fn defines_local_charts(peer: &Peer, current: usize) -> bool {
    matches!(peer, Peer::Plugin { .. }) && current == 0
}

/// How much history a host can hold: a memory engine forgets all but its newest samples.
fn kept_by(host: &Host) -> Seconds {
    match host.mode {
        DbMode::DbEngine => Seconds::MAX,
        _ => Seconds::from(host.history) * Seconds::from(host.info().update_every),
    }
}

pub type Clock = Arc<dyn Fn() -> Now + Send + Sync>;

/// What the next lines belong to.
#[derive(Clone, Copy)]
pub(crate) enum Open {
    Nothing,
    Begin {
        elapsed: u64,
    },
    Points {
        update_every: u32,
        end: Seconds,
        wall_clock: Seconds,
    },
    Replay {
        window: ReplayWindow,
        child_now: Option<Seconds>,
        chart_state: Option<(u64, u64)>,
    },
}

/// A host that lines can select.
pub(crate) struct Selected {
    pub host: Arc<Host>,
    pub cache: HostCache,
}

struct ResultInFlight {
    transaction: Uuid,
    status: i32,
    format: Option<nd_functions::ResultFormat>,
    expires: i64,
}

pub struct Session<O> {
    pub(crate) parser: Parser,
    pub(crate) hosts: Arc<Hosts>,
    pub(crate) peer: Peer,
    pub(crate) out: O,
    clock: Clock,
    /// The first is the host of the connection; a plugin may select others.
    pub(crate) selected: Vec<Selected>,
    pub(crate) current: usize,
    /// Keeps the selected virtual node from being removed.
    pub(crate) pin: Option<HostPin>,
    /// The index of the current chart in the cache of the current host.
    pub(crate) scope: Option<usize>,
    pub(crate) open: Open,
    pub(crate) chart_labels: Option<Labels>,
    pub(crate) host_labels: Option<Labels>,
    pub(crate) definition: Option<Definition>,
    pub(crate) vnodes: Vnodes,
    pub(crate) trust_durations: bool,
    result: Option<ResultInFlight>,
    pub(crate) collections: u64,
    pub(crate) refusals: Refusals,
    definers: Definers,
    /// Our number in `definers`.
    pub(crate) connection: u64,
    next_sweep: Seconds,
    /// It was said that a virtual node is this host.
    pub(crate) said_local_vnode: bool,
}

impl<O: Outward> Session<O> {
    fn new(hosts: Arc<Hosts>, host: Arc<Host>, peer: Peer, out: O) -> Self {
        let (repertoire, trust_durations) = match peer {
            Peer::Plugin { .. } => (Repertoire::Plugins, false),
            Peer::Child(_) => (Repertoire::Streaming, true),
        };
        let definers = Definers::default();
        Self {
            connection: definers.connect(),
            definers,
            next_sweep: 0,
            said_local_vnode: false,
            parser: Parser::new(repertoire),
            hosts,
            peer,
            out,
            clock: Arc::new(Now::read),
            selected: vec![Selected {
                host,
                cache: HostCache::default(),
            }],
            current: 0,
            pin: None,
            scope: None,
            open: Open::Nothing,
            chart_labels: None,
            host_labels: None,
            definition: None,
            vnodes: Vnodes::default(),
            trust_durations,
            result: None,
            collections: 0,
            refusals: Refusals::default(),
        }
    }

    /// For a plugin of this daemon. `filename` names it in charts that name no plugin.
    pub fn plugin(
        hosts: Arc<Hosts>,
        localhost: Arc<Host>,
        filename: &str,
        update_every: u32,
        out: O,
    ) -> Self {
        let peer = Peer::Plugin {
            filename: filename.into(),
            update_every,
        };
        Self::new(hosts, localhost, peer, out)
    }

    /// For a child, once it is attached to `host`. Call [`Session::close`] when the connection ends.
    pub fn child(hosts: Arc<Hosts>, host: Arc<Host>, mut child: Child, out: O) -> Self {
        child.replication.period = child.replication.period.min(kept_by(&host));
        reset_replication(&host);
        Self::new(hosts, host, Peer::Child(child), out)
    }

    /// For plugins that run at the same time: give all their sessions the same record, before the first line.
    pub fn share_definers(&mut self, definers: &Definers) {
        self.connection = definers.connect();
        self.definers = definers.clone();
    }

    pub(crate) fn record_definition(&self, chart: &Arc<nd_model::Chart>) {
        if defines_local_charts(&self.peer, self.current) {
            self.definers.defined(chart, self.connection);
        }
    }

    /// Call it when no chart is selected: the indexes of the cache change.
    pub(crate) fn sweep(&mut self, today: Seconds) {
        // a clock that stepped back does not put it off
        if today < self.next_sweep && today >= self.next_sweep - SWEEP_EVERY {
            return;
        }
        self.next_sweep = today.saturating_add(SWEEP_EVERY);
        // what stopped being refused is still to be told
        self.report_refused(false);
        for selected in &mut self.selected {
            selected.cache.sweep(|chart| self.definers.forget(chart));
        }
    }

    /// Tests replace the clock.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    /// The clocks, the wall one in seconds too.
    pub(crate) fn now(&self) -> (Now, Seconds) {
        let now = (self.clock)();
        (now, (now.wall / 1_000_000) as Seconds)
    }

    /// How many collections, function changes and configuration lines the peer has completed.
    pub fn collections(&self) -> u64 {
        self.collections
    }

    pub fn outward(&mut self) -> &mut O {
        &mut self.out
    }

    /// The host of the lines that follow.
    pub(crate) fn host(&self) -> Arc<Host> {
        // `current` only ever takes indexes of `selected`
        Arc::clone(&self.selected[self.current].host)
    }

    pub(crate) fn chart_state(&mut self) -> Result<&mut ChartState, Stop> {
        const NONE: Stop = Stop::Protocol(Cow::Borrowed("no chart is selected"));
        let at = self.scope.ok_or(NONE)?;
        // one lookup, for every value: the other fields are borrowed one by one
        let selected = self.selected.get_mut(self.current).ok_or(NONE)?;
        let state = selected.cache.get_mut(at).ok_or(NONE)?;
        if state.chart.flags().contains(ChartFlags::REMOVED) {
            let today = ((self.clock)().wall / 1_000_000) as Seconds;
            revive::redefine(&selected.host, state, today);
            if defines_local_charts(&self.peer, self.current) {
                self.definers.defined(&state.chart, self.connection);
            }
        }
        Ok(state)
    }

    /// Ends what is open for the current chart, and forgets the chart. Points that arrived stay.
    pub(crate) fn leave_chart(&mut self) {
        self.apply_open();
        self.open = Open::Nothing;
        self.chart_labels = None;
        self.scope = None;
    }

    fn apply_open(&mut self) {
        match self.open {
            Open::Points { .. } => self.apply_points(false),
            Open::Replay { .. } => self.apply_replay_point(),
            Open::Nothing | Open::Begin { .. } => {}
        }
    }

    /// Applies one line, with its newline. Appends to `reply` what has to be sent to the peer. After an error, call
    /// nothing but [`Session::close`].
    pub fn feed(&mut self, line: &[u8], reply: &mut Vec<u8>) -> Result<Outcome, Stop> {
        match self.parser.parse(line) {
            Ok(None) => Ok(Outcome::Nothing),
            Ok(Some(Event::Command(command))) => self.command(command, reply),
            Ok(Some(Event::Body(body))) => {
                match body.kind {
                    BodyKind::FunctionResult { .. } => self.result_end(body.data),
                    BodyKind::Json(kind) => self.json(kind, &body.data),
                }
                Ok(Outcome::Nothing)
            }
            Err(error) => Err(Stop::Protocol(error.to_string().into())),
        }
    }

    fn command(&mut self, command: Command<'_>, reply: &mut Vec<u8>) -> Result<Outcome, Stop> {
        match command {
            Command::ReplayEnd(line) => return self.replay_end(line, reply),
            Command::ChartDefinitionEnd(line) => return self.definition_end(line, reply),
            Command::Begin2(line) => self.begin2(&line),
            Command::Set2(line) => self.set2(&line),
            Command::End2 => self.end2(),
            Command::Begin(line) => self.begin(&line),
            Command::Set(line) => self.set(&line),
            Command::End(line) => self.end(line),
            Command::ReplayBegin(line) => self.replay_begin(&line),
            Command::ReplaySet(line) => self.replay_set(&line),
            Command::ReplayDimensionState(line) => self.replay_dimension_state(&line),
            Command::ReplayChartState(line) => self.replay_chart_state(line),
            Command::Chart(line) => self.define_chart(&line),
            Command::Dimension(line) => self.define_dimension(&line),
            Command::Variable(line) => self.variable(&line),
            Command::ChartLabel(line) => self.chart_label(&line),
            Command::ChartLabelCommit => self.chart_label_commit(),
            Command::HostLabel(line) => {
                self.host_label(&line);
                Ok(())
            }
            Command::Overwrite => {
                self.overwrite();
                Ok(())
            }
            Command::HostDefine { guid, hostname } => self.host_define(guid, hostname),
            Command::HostLabelDefine(line) => self.host_define_label(&line),
            Command::HostDefineEnd => self.host_define_end(),
            Command::Host(guid) => self.select_host(guid),
            Command::Function(line) => {
                let host = self.host();
                self.out.function_add(
                    &host,
                    nd_functions::Definition {
                        name: line.name,
                        help: line.help,
                        tags: line.tags.unwrap_or_default(),
                        timeout_s: line.timeout_s,
                        priority: line.priority,
                        version: line.version,
                        access: line.access,
                    },
                );
                self.collections += 1;
                Ok(())
            }
            Command::FunctionDel { global, name } => {
                let host = self.host();
                self.out.function_del(&host, global, name);
                self.collections += 1;
                Ok(())
            }
            Command::ResultBegin(line) => {
                let transaction = line
                    .transaction
                    .and_then(nd_functions::parse_transaction)
                    .filter(|&t| self.out.function_expected(t));
                if transaction.is_none() {
                    self.parser.discard_body();
                }
                self.result = transaction.map(|transaction| ResultInFlight {
                    transaction,
                    status: line.status,
                    format: line.format,
                    expires: line.expires,
                });
                Ok(())
            }
            Command::Progress(line) => {
                if let Some(t) = line.transaction.and_then(nd_functions::parse_transaction) {
                    self.out
                        .function_progress(t, line.done.into(), line.all.into());
                }
                Ok(())
            }
            Command::Config(line) => {
                self.collections += 1;
                if self.out.config(&line) {
                    Ok(())
                } else {
                    Err(broken("the CONFIG line cannot be used"))
                }
            }
            Command::ClaimedId {
                machine_guid,
                claim_id,
                ..
            } => {
                let host = self.host();
                if !host.is_localhost && *host.machine_guid.as_bytes() == machine_guid.0 {
                    let claim = Some(Uuid::from_bytes(claim_id)).filter(|c| !c.is_nil());
                    self.out.claimed_id(&host, claim);
                }
                Ok(())
            }
            Command::TrustDurations(trust) => {
                self.trust_durations = trust;
                Ok(())
            }
            Command::Flush => {
                self.leave_chart();
                Ok(())
            }
            Command::Disable => Err(Stop::Disable),
            Command::Exit => Err(Stop::Exit),
            // the body follows as an event of its own
            Command::Json(_) | Command::Keepalive | Command::Obsolete => Ok(()),
        }
        .map(|()| Outcome::Nothing)
    }

    fn result_end(&mut self, body: Vec<u8>) {
        self.collections += 1;
        if let Some((transaction, reply)) = self.answer(body) {
            self.out.function_result(transaction, reply);
        }
    }

    /// The reply of the result in progress, with `body`.
    fn answer(&mut self, body: Vec<u8>) -> Option<(Uuid, nd_functions::Reply)> {
        let result = self.result.take()?;
        let (_, now) = self.now();
        let status = u16::try_from(result.status).unwrap_or(591);
        let format = result.format.unwrap_or(nd_functions::ResultFormat::Plain);
        let mut reply = nd_functions::Reply::new(status, format, body);
        reply.expires = if result.expires > now {
            result.expires
        } else {
            0
        };
        Some((result.transaction, reply))
    }

    fn json(&mut self, kind: nd_plugin_proto::command::JsonKind, data: &[u8]) {
        use nd_plugin_proto::command::JsonKind;
        let host = self.host();
        match kind {
            JsonKind::StreamPath => self.out.stream_path(&host, data),
            JsonKind::MlModel => self.out.ml_model(&host, data),
            JsonKind::Unknown => tracing::warn!("discarding a JSON payload of an unknown kind"),
        }
    }

    /// The connection is over. A plugin's virtual nodes go offline and its local charts become obsolete; a child's
    /// replications end. Gives all that was refused, also by the end itself.
    pub fn close(mut self) -> Refused {
        self.finish();
        self.refused()
    }

    pub(crate) fn finish(&mut self) {
        if matches!(&self.peer, Peer::Child(child) if child.replication.enabled) {
            // Values may be missing. Stored, it would count as received, and the rest would never be asked for again.
            self.open = Open::Nothing;
        }
        // The connection ended inside a result. The call must hear an error code of the sender, not one of ours.
        if let Some(body) = self.parser.take_body()
            && let Some((transaction, reply)) = self.answer(body)
        {
            self.out.function_result(transaction, reply.truncated());
        }
        self.leave_chart();
        self.report_refused(true);
        match self.peer {
            Peer::Plugin { .. } => {
                self.vnodes.release_all();
                let (_, now) = self.now();
                if let Some(local) = self.selected.first() {
                    for state in local.cache.iter() {
                        if !self.definers.is_last(&state.chart, self.connection) {
                            continue;
                        }
                        if !state.chart.flags().contains(ChartFlags::OBSOLETE) {
                            state.chart.set_obsolete(now);
                        }
                        self.definers.forget(&state.chart);
                    }
                }
            }
            Peer::Child(_) => {
                if let Some(child) = self.selected.first() {
                    reset_replication(&child.host);
                }
            }
        }
    }
}

/// No chart waits for history of a connection that is gone.
fn reset_replication(host: &Host) {
    for chart in host.charts() {
        chart.update_flags(
            ChartFlags::RECEIVER_REPLICATION_FINISHED,
            ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS,
        );
    }
}
