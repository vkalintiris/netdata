// SPDX-License-Identifier: GPL-3.0-or-later
//! What tells Netdata Cloud about the alerts, of both kinds. They have rows in the same tables, and Cloud sees one list for a
//! node.
//!
//! An event of an alert goes from one queue to the next, see `queues`: first it waits, since another one may follow. When it is
//! due and Cloud does not have its status, it is to be sent, which `tell_cloud` does. Cloud compares the sum of the versions of all
//! alerts of a node with that of the Agent. If they differ, it gets a snapshot, which has all alerts, in the place of the events.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use nd_model::{Host, HostFlags};
use netdata_health_engine::cloud::{Entry, Kind, Provided, Request, Snapshot as Message, read_id};
use prost::Message as _;
use uuid::Uuid;

use crate::Health;
use crate::health::lock;
use crate::host::Pinned;
use crate::sql::{Id, Value, number, run};

/// So many events of a node are sent, or taken as sent, at once.
macro_rules! most_events {
    () => {
        50
    };
}

mod messages;
pub(crate) mod queues;

/// While a node is away, its queue is looked at every so many seconds.
const LOOK_WHILE_AWAY: i64 = 10;

/// Cloud sends this instead of the sum of the versions when nothing is to be compared.
const NO_VERSION: u64 = 1;

const IS_SENT: &str = "SELECT 1 FROM alert_hash_cloud WHERE hash_id = @hash_id";

const MARK_SENT: &str = "INSERT OR IGNORE INTO alert_hash_cloud (hash_id) VALUES (@hash_id)";

/// A message to Netdata Cloud.
#[derive(Clone, Copy, Debug)]
pub enum ToCloud<'a> {
    /// An event.
    Log(&'a Entry),
    /// A part of all alerts of a node.
    Snapshot(&'a Message),
    Definition(&'a Provided),
}

impl ToCloud<'_> {
    /// Of the message, as the protocol has it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Log(_) => "AlarmLogEntry",
            Self::Snapshot(_) => "AlarmSnapshot",
            Self::Definition(_) => "ProvideAlarmConfiguration",
        }
    }

    #[must_use]
    pub fn encode(self) -> Vec<u8> {
        match self {
            Self::Log(message) => message.encode_to_vec(),
            Self::Snapshot(message) => message.encode_to_vec(),
            Self::Definition(message) => message.encode_to_vec(),
        }
    }
}

/// What became of a message to Cloud.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Taken,
    /// Not now, but it can be tried again.
    Refused,
    /// It is too big for the server, and will be the next time.
    Never,
}

/// The connection to Netdata Cloud. None of these may wait for the network, or ask for an alert.
pub trait Cloud: Send + Sync {
    /// Whether alerts can be sent.
    fn is_online(&self) -> bool;

    fn claim_id(&self) -> Option<Uuid>;

    /// Whether the events of the host are for Cloud: it was registered there.
    fn knows(&self, host: &Host) -> bool;

    fn send(&self, message: ToCloud<'_>) -> Delivery;

    /// Has Cloud hear of the state of the host after this time.
    fn tell_state(&self, host: &Arc<Host>, delay: Duration);
}

/// Without Netdata Cloud.
impl Cloud for () {
    fn is_online(&self) -> bool {
        false
    }

    fn claim_id(&self) -> Option<Uuid> {
        None
    }

    fn knows(&self, _host: &Host) -> bool {
        false
    }

    fn send(&self, _message: ToCloud<'_>) -> Delivery {
        Delivery::Refused
    }

    fn tell_state(&self, _host: &Arc<Host>, _delay: Duration) {}
}

/// What there is once for all nodes.
#[derive(Default)]
pub(crate) struct Shared {
    /// Who changes many alerts in the tables holds this, so that Cloud gets all of the change or nothing.
    hold: Mutex<()>,
    /// To be done with the next events.
    later: Mutex<Vec<Request>>,
    next_reap: AtomicI64,
}

/// An event of an alert that is in the tables.
pub(crate) struct Event {
    /// The row of the alert in `health_log`.
    pub(crate) row: i64,
    pub(crate) entry: i64,
    /// 0 for one of `alerts.d`: another alert can go on in its row, and that has one place in the queue.
    pub(crate) alert: u32,
    pub(crate) transition: Id,
    pub(crate) old_status: i32,
    pub(crate) status: i32,
    pub(crate) when: i64,
}

/// An event of an alert of `alerts.d` that is in the tables, with statuses as they are there.
#[derive(Clone, Copy, Debug)]
pub struct Change {
    /// The row of the alert in `health_log`.
    pub row: i64,
    pub entry: i64,
    pub transition: [u8; 16],
    pub old_status: i32,
    pub status: i32,
}

/// What is known of a node for Cloud. It stays while the node is away. This is the last lock of all: nobody runs SQL with it.
#[derive(Default)]
pub(crate) struct Node(Mutex<State>);

#[derive(Default)]
struct State {
    /// `tell_cloud` has to look at the node.
    has_news: bool,
    /// Cloud wants the events. It stays so.
    is_streaming: bool,
    snapshot: Snapshot,
    /// No event in the queue is due before this. 0 until somebody has looked.
    due: i64,
    /// When the queue is looked at again while the node is away.
    look_again: i64,
    counts: Counts,
}

#[derive(Clone, Copy, Default)]
struct Counts {
    checks: u32,
    events: u32,
    snapshots: u32,
}

/// What Cloud has of a node, for `aclk-state`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub is_streaming: bool,
    pub checks: u32,
    pub events: u32,
    pub snapshots: u32,
    /// The sum of the versions of the alerts.
    pub version: u64,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Snapshot {
    #[default]
    None,
    /// The next one that finds all events of the node in the tables makes it `Ready`.
    Wanted,
    /// The alerts of the node stand still until it is sent.
    Ready,
}

impl Node {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.0)
    }

    fn note_news(&self) {
        self.state().has_news = true;
    }

    fn lower_due(&self, time: i64) {
        let mut state = self.state();
        state.due = state.due.min(time);
    }

    /// Whether an event can be due. Then the queue is taken as empty, and who calls this looks at it.
    fn take_due(&self, now: i64) -> bool {
        let mut state = self.state();
        let is_due = now >= state.due;
        if is_due {
            state.due = i64::MAX;
        }
        is_due
    }

    /// One that is ready already has what the caller wants, since the alerts stand still.
    fn want_snapshot(&self) {
        let mut state = self.state();
        if state.snapshot == Snapshot::None {
            state.snapshot = Snapshot::Wanted;
        }
        state.has_news = true;
    }

    /// `false` if none is wanted.
    fn make_snapshot_ready(&self) -> bool {
        let mut state = self.state();
        let is_wanted = state.snapshot == Snapshot::Wanted;
        if is_wanted {
            state.snapshot = Snapshot::Ready;
            state.has_news = true;
        }
        is_wanted
    }

    /// Alerts of the node end, and not because of what they watch. A snapshot of now would have Cloud tell people that they are
    /// over, so it is made after the next evaluation.
    pub(crate) fn call_off_snapshot(&self) {
        let mut state = self.state();
        if state.snapshot == Snapshot::Ready {
            state.snapshot = Snapshot::Wanted;
        }
    }

    fn is_snapshot_ready(&self) -> bool {
        self.state().snapshot == Snapshot::Ready
    }

    /// Whether to look at the queue while the node is away. An event of `health.d` can be due for all that time, and would have
    /// the queue read each second.
    fn may_look_while_away(&self, now: i64) -> bool {
        let mut state = self.state();
        // further away than that: the clock was set back
        let is_early = now < state.look_again && state.look_again - now <= LOOK_WHILE_AWAY;
        if !is_early {
            state.look_again = now.saturating_add(LOOK_WHILE_AWAY);
        }
        !is_early
    }
}

/// What the Agent knows of a node for Cloud, at one moment.
struct Known {
    is_in_cloud: bool,
    is_loading: bool,
    is_archived: bool,
    /// The id that the node has there.
    id: Vec<u8>,
    claim: Vec<u8>,
    name: String,
    timezone: Vec<u8>,
    utc_offset: i32,
}

fn in_words(id: Option<Uuid>) -> Vec<u8> {
    id.map(|id| id.to_string().into()).unwrap_or_default()
}

impl Known {
    fn wants_events(&self, state: &State) -> bool {
        self.is_in_cloud && state.is_streaming && !self.is_archived
    }
}

/// For the daemon.
impl Health {
    /// Sends what is new of all nodes, and does what waits since [`ask`](Self::ask). One thread calls it, each second while Cloud
    /// is online.
    pub fn tell_cloud(&self) {
        for request in std::mem::take(&mut *lock(&self.for_cloud.later)) {
            self.ask(request);
        }
        self.reap_sometimes();
        self.each_node(|node| node.tell());
    }

    /// Does what a message of Cloud asks for, which has this name. `false` if it cannot be read.
    pub fn take(&self, name: &[u8], message: &[u8]) -> bool {
        let request = Kind::named(name).and_then(|kind| Request::read(kind, message));
        let is_read = request.is_some();
        if let Some(request) = request {
            self.ask(request);
        }
        is_read
    }

    /// Does what Cloud asks for. If somebody tries to remove the node it is done later: that can take long, and nobody waits for it
    /// here.
    pub fn ask(&self, request: Request) {
        let is_done = match &request {
            Request::Stream { node, version } => self.stream(node, *version),
            Request::Check {
                node,
                claim,
                version,
            } => self.check(node, claim, *version),
            Request::Definition { hash } => {
                self.provide(hash);
                true
            }
        };
        if !is_done {
            self.ask_later(request);
        }
    }

    #[must_use]
    pub fn cloud_state(&self, host: &Host) -> Shown {
        let of = self.of_host(host);
        let version = self.sum_of_versions(&of.log.node);
        let state = of.cloud.state();
        Shown {
            is_streaming: state.is_streaming,
            checks: state.counts.checks,
            events: state.counts.events,
            snapshots: state.counts.snapshots,
            version,
        }
    }

    /// Who changes many alerts of `alerts.d` in the tables holds this, so that Cloud gets all of the change or nothing.
    pub fn hold_cloud(&self) -> MutexGuard<'_, ()> {
        lock(&self.for_cloud.hold)
    }

    /// Cloud hears of the change of an alert of `alerts.d` later, if the alert has not changed again meanwhile.
    pub fn queue_change(&self, node: &[u8; 16], change: &Change) {
        let event = Event {
            row: change.row,
            entry: change.entry,
            alert: 0,
            transition: change.transition,
            old_status: change.old_status,
            status: change.status,
            when: self.clock(),
        };
        self.with_pinned(node, |node| {
            let Some(node) = node else {
                return;
            };
            // the log of the daemon has what went wrong
            let _ = self.with_database(|conn| {
                queues::queue(conn, node, &event);
                Ok(())
            });
        });
    }

    /// Sends an event of `alerts.d` once more, because its texts are other ones now.
    pub fn send_again(&self, node: &[u8; 16], row: i64, entry: i64) {
        self.with_pinned(node, |node| {
            if let Some(node) = node
                && node.submit_entry(row, entry)
            {
                node.of.cloud.note_news();
            }
        });
    }

    /// Whether what left the queue of this node was sent. While Cloud has not asked for the alerts, or a snapshot of them is due,
    /// the queue is emptied without that.
    pub fn is_cloud_listening(&self, node: &[u8; 16]) -> bool {
        self.with_pinned(node, |node| {
            node.is_some_and(|node| {
                let known = node.known();
                let state = node.of.cloud.state();
                known.wants_events(&state) && state.snapshot == Snapshot::None
            })
        })
    }
}

impl Health {
    /// Sends the events of a node from now on. `false` if it has to be asked again.
    fn stream(&self, node: &str, version: u64) -> bool {
        let Some(id) = read_id(node.as_bytes()) else {
            return true;
        };
        let is_known = self.with_node_of_cloud(id, |host, known| {
            if !host.of.life.is_on() {
                log_refusal(
                    "ACLK STA",
                    node,
                    "Ignoring request to stream alert state changes, health is disabled.",
                );
                return;
            }
            {
                let mut state = host.of.cloud.state();
                // Before the sums are compared: `tell` then notices what it takes as sent meanwhile. It is not waited for, since
                // this thread serves all of Cloud's requests.
                state.is_streaming = true;
                // also for what waits since before a start, which nothing else would send
                state.has_news = true;
            }
            host.compare(known, version);
        });
        if is_known == Some(false) {
            log_refusal(
                "ACLK STA",
                node,
                "Ignoring request to stream alert state changes, invalid node.",
            );
        }
        is_known.is_some()
    }

    /// Has a snapshot sent if Cloud does not have the alerts of the node as they are. `false` as for `stream`.
    fn check(&self, node: &str, claim: &str, version: u64) -> bool {
        let (Some(own_claim), Some(id)) = (self.cloud.claim_id(), read_id(node.as_bytes())) else {
            return true;
        };
        if own_claim.to_string() != claim {
            log_refusal(
                "ACLK REQ",
                node,
                "ALERTS CHECKPOINT VALIDATION REQUEST RECEIVED WITH INVALID CLAIM ID",
            );
            return true;
        }
        let is_known = self.with_node_of_cloud(id, |host, known| host.compare(known, version));
        if is_known == Some(false) {
            log_refusal(
                "ACLK REQ",
                node,
                "ALERTS CHECKPOINT VALIDATION REQUEST RECEIVED FOR INVALID NODE",
            );
        }
        is_known.is_some()
    }

    /// Whether there is a node with this id of Cloud, for which `work` is called. `None` if somebody tries to remove it.
    fn with_node_of_cloud(&self, id: Id, work: impl FnOnce(Pinned<'_>, &Known)) -> Option<bool> {
        let hosts = self.hosts();
        let Some(host) = hosts.and_then(|hosts| hosts.by_node_id(&Uuid::from_bytes(id))) else {
            return Some(false);
        };
        let host = host.pin()?;
        self.with_node(&host, |node| {
            let known = node.known();
            if known.is_in_cloud {
                work(node, &known);
            }
            Some(known.is_in_cloud)
        })
    }

    /// Of the alerts that Cloud has of a node.
    fn sum_of_versions(&self, node: &Id) -> u64 {
        // the log of the daemon has what went wrong
        self.with_database(|conn| queues::sum(conn, node))
            .unwrap_or_default()
    }

    fn ask_later(&self, request: Request) {
        let mut later = lock(&self.for_cloud.later);
        if !later.contains(&request) {
            later.push(request);
        }
    }

    /// The Agent itself, if Cloud knows it: the id that it has there, and its name.
    fn own_node(&self) -> Option<(String, String)> {
        let own = self.hosts()?.localhost()?;
        let id = own.node_id.load_full()?;
        let name = own.info().hostname.to_string();
        self.cloud.knows(&own).then(|| (id.to_string(), name))
    }

    /// Cloud gets the definition with this hash, unless it has it.
    pub(crate) fn offer_definition(&self, hash: &Id) {
        if self.own_node().is_none() {
            return;
        }
        let sent = self.with_database(|conn| number(conn, IS_SENT, &[Value::Id(hash)]));
        if !matches!(sent, Ok(Some(_))) {
            let hash = Uuid::from_bytes(*hash).to_string();
            self.ask_later(Request::Definition { hash });
        }
    }

    /// Sends a definition. `hash` is as Cloud wrote it, and so it goes back.
    fn provide(&self, hash: &str) {
        let (Some((node, name)), Some(id)) = (self.own_node(), read_id(hash.as_bytes())) else {
            return;
        };
        // it may be of an edit a moment ago
        self.save_definitions();
        let config = self
            .with_database(|conn| messages::definition(conn, &id))
            .ok()
            .flatten();
        if config.is_none() {
            tracing::warn!(
                source = "access",
                "ACLK STA [{node} ({name})]: Alert config for {hash} not found."
            );
            return;
        }
        let message = Provided {
            config_hash: hash.into(),
            config,
        };
        if self.cloud.send(ToCloud::Definition(&message)) == Delivery::Taken {
            self.mark_sent(&id);
        }
    }

    fn mark_sent(&self, definition: &Id) {
        // else it is only sent once more
        let _ = self.with_database(|conn| run(conn, MARK_SENT, &[Value::Id(definition)]));
    }

    /// Deletes what can never be sent, now and then.
    fn reap_sometimes(&self) {
        let next = &self.for_cloud.next_reap;
        let now = self.clock();
        if now < next.load(Ordering::Relaxed) {
            return;
        }
        let wait = match self.with_database(|conn| queues::reap(conn, now)) {
            Ok(_) => queues::REAP_EVERY,
            Err(_) => queues::REAP_RETRY,
        };
        next.store(now.saturating_add(wait), Ordering::Relaxed);
    }

    /// `false` if it is to be sent again, with all others: Cloud uses a snapshot only when it has each part.
    fn send_part(&self, message: &Message) -> bool {
        let delivery = if self.cloud.is_online() {
            self.cloud.send(ToCloud::Snapshot(message))
        } else {
            Delivery::Refused
        };
        let part = format!(
            "Part {} of {} of an alert snapshot",
            message.chunk, message.chunks
        );
        match delivery {
            Delivery::Taken => true,
            Delivery::Refused => {
                tracing::warn!("{part} was not taken; all are sent again");
                false
            }
            // nor would it be taken the next time
            Delivery::Never => {
                tracing::error!("{part} is too big for the server; dropping it");
                true
            }
        }
    }
}

impl Pinned<'_> {
    fn known(self) -> Known {
        let info = self.host.info();
        let flags = self.host.flags();
        Known {
            is_in_cloud: self.is_in_cloud(),
            is_loading: flags.contains(HostFlags::PENDING_CONTEXT_LOAD),
            is_archived: flags.contains(HostFlags::ARCHIVED),
            id: in_words(self.host.node_id.load().as_deref().copied()),
            claim: in_words(self.health.cloud.claim_id()),
            name: info.hostname.to_string(),
            timezone: info.abbreviated_timezone.as_bytes().into(),
            utc_offset: info.utc_offset,
        }
    }

    pub(crate) fn is_in_cloud(self) -> bool {
        self.health.cloud.knows(self.host)
    }

    fn tell(self) {
        let cloud = &self.of.cloud;
        if !cloud.state().has_news {
            return;
        }
        // for one node at a time: the rules of `alerts.d` wait for it
        let _held = self.health.hold_cloud();
        let known = self.known();
        if known.is_loading {
            return;
        }
        let (wants_events, snapshot) = {
            let mut state = cloud.state();
            // before the queues are read, for what is new from now on
            state.has_news = false;
            (known.wants_events(&state), state.snapshot)
        };
        if !wants_events {
            self.pass_on(queues::Which::All);
            if self.take_as_sent() {
                cloud.note_news();
            }
            // Cloud may want the events only since now, and have compared the sums before all of them were noted
            let wants_events = self.known().wants_events(&cloud.state());
            if wants_events {
                cloud.want_snapshot();
            }
            return;
        }
        match snapshot {
            Snapshot::None => self.send_events(&known),
            // Nothing makes it ready while the node is away, which can be for ever. An alert that says so does not wait for it.
            Snapshot::Wanted if !self.is_evaluated() => self.send_events(&known),
            Snapshot::Wanted => cloud.note_news(),
            Snapshot::Ready => {
                cloud.note_news();
                self.send_snapshot(&known);
            }
        }
    }

    fn send_events(self, known: &Known) {
        if known.claim.is_empty() || known.id.is_empty() {
            return;
        }
        let cloud = &self.of.cloud;
        let mut definitions = Vec::new();
        for submitted in messages::submitted(self, known) {
            // there may be more events than these, or it is one that Cloud did not take
            cloud.note_news();
            match self.health.cloud.send(ToCloud::Log(&submitted.message)) {
                Delivery::Refused => break,
                Delivery::Taken => {}
                // as if it was sent, or no other event would ever be
                Delivery::Never => {
                    tracing::error!("Alert log entry is too big for the server; dropping it");
                }
            }
            cloud.state().counts.events += 1;
            // Cloud asks for a definition that it does not have when it gets the event
            if let Some(definition) = submitted.definition
                && !definitions.contains(&definition)
            {
                self.health.mark_sent(&definition);
                definitions.push(definition);
            }
            let event = submitted.event;
            // the log of the daemon has what went wrong; then the event is sent once more
            let _ = self.health.with_database(|conn| {
                let now = self.health.clock();
                queues::note(conn, &event, now)?;
                queues::take_off(conn, self.id(), &event)
            });
        }
    }

    fn send_snapshot(self, known: &Known) {
        self.pass_on(queues::Which::All);
        // the snapshot does not depend on what may be left
        self.take_as_sent();
        let cloud = &self.of.cloud;
        // it was called off if alerts ended before the tables were read
        let is_sent = self.rebuild()
            && cloud.is_snapshot_ready()
            && (known.claim.is_empty()
                || messages::snapshot(self, known, |part| self.health.send_part(part)));
        let mut state = cloud.state();
        if is_sent {
            state.counts.snapshots += 1;
            // else the next one is wanted already
            if state.snapshot == Snapshot::Ready {
                state.snapshot = Snapshot::None;
            }
        } else {
            // The alerts are evaluated before the next try, or nobody would hear of them for as long as the tables cannot be
            // written or the connection takes nothing.
            state.snapshot = Snapshot::Wanted;
        }
    }

    fn compare(self, known: &Known, version: u64) {
        let of = format!(
            "for host \"{}\", node \"{}\"",
            known.name,
            String::from_utf8_lossy(&known.id)
        );
        if version == NO_VERSION {
            note(&format!(
                "Cloud requested to skip alert version verification {of}"
            ));
            return;
        }
        let own = self.health.sum_of_versions(self.id());
        if own != version {
            note(&format!(
                "Scheduling alert snapshot {of} (version: cloud {version}, local {own})"
            ));
            self.of.cloud.want_snapshot();
        }
        self.of.cloud.state().counts.checks += 1;
    }

    /// Whether the alerts of the node have to stand still, since a snapshot of them is about to be sent. When nobody can send it,
    /// they go on, and it has what is in the tables when it is sent.
    pub(crate) fn waits_for_snapshot(self) -> bool {
        let is_ready = {
            let state = self.of.cloud.state();
            state.snapshot == Snapshot::Ready && state.is_streaming
        };
        is_ready && self.health.cloud.is_online()
    }

    /// The node is evaluated, and all its events are in the tables. Only the health thread calls it.
    pub(crate) fn after_pass(self) {
        let cloud = &self.of.cloud;
        if cloud.make_snapshot_ready() {
            // who takes the node away marks that first, and calls the snapshot off then
            if !self.is_evaluated() {
                cloud.call_off_snapshot();
            }
            return;
        }
        if self.pass_on(queues::Which::All) {
            cloud.note_news();
        }
    }

    /// The node is not evaluated now. Its alerts of `alerts.d` go on, those of `health.d` wait for it.
    pub(crate) fn look_while_away(self) {
        let cloud = &self.of.cloud;
        if self.is_in_cloud()
            && cloud.may_look_while_away(self.health.clock())
            && self.pass_on(queues::Which::OfAlertsD)
        {
            cloud.note_news();
        }
    }
}

/// Writes to the log what is wrong with a request.
fn log_refusal(start: &str, node: &str, why: &str) {
    note(&format!("{start} [{node} (N/A)]: {why}"));
}

fn note(text: &str) {
    tracing::info!(source = "access", priority = "notice", "{text}");
}
