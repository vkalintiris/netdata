// SPDX-License-Identifier: GPL-3.0-or-later
//! What tells Netdata Cloud about the alerts, of both kinds. They have rows in the same tables, and Cloud sees one list for a
//! node.
//!
//! An event of an alert goes from one queue to the next, see `queues`: first it waits, since another one may follow. When it is
//! due and Cloud does not have its status, it is to be sent, which `tell_all` does. Cloud compares the sum of the versions of all
//! alerts of a node with that of the Agent. If they differ, it gets a snapshot, which has all alerts, in the place of the events.

use std::ffi::{CStr, c_void};
use std::sync::{Mutex, MutexGuard};

use netdata_health_engine::cloud::{Kind, Provided, Request, read_id};
use prost::Message;
use uuid::Uuid;

use crate::entry::{self, Host, Pinned, Search, clock, lock};
use crate::interface::{self as c, Bytes, Delivery, Job, Outgoing};
use crate::log;
use crate::round::{self, busy};
use crate::sql::{Statement, Value};

/// So many events of a node are sent, or taken as sent, at once.
macro_rules! most_events {
    () => {
        50
    };
}

#[cfg(feature = "agent-tests")]
mod agent_tests;
mod messages;
mod queues;

pub(crate) use queues::queue;

/// While a node is away, its queue is looked at every so many seconds.
const LOOK_WHILE_AWAY: i64 = 10;

/// Cloud sends this instead of the sum of the versions when nothing is to be compared.
const NO_VERSION: u64 = 1;

const IS_SENT: Statement =
    Statement::new("SELECT 1 FROM alert_hash_cloud WHERE hash_id = @hash_id");

const MARK_SENT: Statement =
    Statement::new("INSERT OR IGNORE INTO alert_hash_cloud (hash_id) VALUES (@hash_id)");

static HOLD: Mutex<()> = Mutex::new(());

/// Who changes many alerts in the tables holds this, so that Cloud gets all of the change or nothing.
pub fn hold() -> MutexGuard<'static, ()> {
    lock(&HOLD)
}

/// In a test with threads the others go on here, after something is read and before the reader notes anything.
fn pause() {
    #[cfg(feature = "agent-tests")]
    // SAFETY: it has no conditions.
    unsafe {
        c::nd_health_trace_pause();
    }
}

/// An event of an alert that is in the tables.
pub(crate) struct Event {
    /// The row of the alert in `health_log`.
    pub(crate) row: i64,
    pub(crate) entry: i64,
    /// 0 for one of `alerts.d`: another alert can go on in its row, and that has one place in the queue.
    pub(crate) alert: u32,
    pub(crate) transition: [u8; 16],
    pub(crate) old_status: i32,
    pub(crate) status: i32,
    pub(crate) when: i64,
}

/// An event of an alert of `alerts.d` that is in the tables, with statuses as they are there.
pub struct Change {
    /// The row of the alert in `health_log`.
    pub row: i64,
    pub entry: i64,
    pub transition: [u8; 16],
    pub old_status: i32,
    pub status: i32,
}

/// Cloud hears of the change later, if the alert has not changed again meanwhile.
pub fn queue_change(node: &[u8; 16], change: &Change) {
    if let Some(host) = entry::pin(node) {
        let event = Event {
            row: change.row,
            entry: change.entry,
            alert: 0,
            transition: change.transition,
            old_status: change.old_status,
            status: change.status,
            when: clock(),
        };
        queue(host.node(), &event);
    }
}

/// Sends an event once more, because its texts are other ones now.
pub fn send_again(node: &[u8; 16], row: i64, entry: i64) {
    if let Some(host) = entry::pin(node)
        && queues::submit_entry(host.node(), row, entry as u32)
    {
        host.node().of.cloud.note_news();
    }
}

/// Whether what left the queue of this node was sent. While Cloud has not asked for the alerts, or a snapshot of them is due, the
/// queue is emptied without that.
pub fn is_listening(node: &[u8; 16]) -> bool {
    entry::pin(node).is_some_and(|host| {
        let known = Known::of(host.node());
        let state = host.node().of.cloud.state();
        known.wants_events(&state) && state.snapshot == Snapshot::None
    })
}

/// What is known of a node for Cloud. It stays while the node is away. This is the last lock of all: nobody runs SQL or calls C
/// with it.
#[derive(Default)]
pub(crate) struct Node(Mutex<State>);

#[derive(Default)]
struct State {
    /// `tell_all` has to look at the node.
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

/// For `aclk-state`.
#[derive(Clone, Copy, Default)]
struct Counts {
    checks: u32,
    events: u32,
    snapshots: u32,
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

    pub(crate) fn shown(&self) -> c::CloudState {
        let state = self.state();
        c::CloudState {
            is_streaming: state.is_streaming,
            checks: state.counts.checks,
            events: state.counts.events,
            snapshots: state.counts.snapshots,
        }
    }
}

/// The sum of the versions of the alerts that Cloud has of a node.
pub(crate) fn version(of: &Host) -> u64 {
    queues::sum(&of.log.node)
}

/// What the Agent knows of a node for Cloud, at one moment.
#[derive(Default)]
pub(crate) struct Known {
    is_in_cloud: bool,
    is_loading: bool,
    is_archived: bool,
    /// The id that the node has there.
    id: Vec<u8>,
    claim: Vec<u8>,
    pub(crate) name: Vec<u8>,
    pub(crate) timezone: Vec<u8>,
    pub(crate) utc_offset: i32,
}

unsafe extern "C" fn take_known(context: *mut c_void, node: *const c::CloudNode) {
    // SAFETY: the context is the value of the caller below, and the texts are valid for the call.
    unsafe {
        let node = &*node;
        *context.cast::<Known>() = Known {
            is_in_cloud: node.is_in_cloud,
            is_loading: node.is_loading,
            is_archived: node.is_archived,
            id: node.id.get().into(),
            claim: node.claim.get().into(),
            name: node.name.get().into(),
            timezone: node.timezone.get().into(),
            utc_offset: node.utc_offset,
        };
    }
}

impl Known {
    pub(crate) fn of(node: Pinned<'_>) -> Self {
        // SAFETY: the host is valid.
        unsafe { Self::read(node.host()) }
    }

    /// The Agent itself, if Cloud knows it.
    fn of_agent() -> Option<Self> {
        // SAFETY: null is the Agent itself.
        let known = unsafe { Self::read(std::ptr::null_mut()) };
        (known.is_in_cloud && !known.id.is_empty()).then_some(known)
    }

    /// # Safety
    /// The host is null or valid.
    unsafe fn read(host: *mut c::RRDHOST) -> Self {
        let mut known = Self::default();
        // SAFETY: the caller promises it for the host, and the visitor gets what it expects.
        unsafe { c::nd_health_cloud_node(host, take_known, (&raw mut known).cast()) };
        known
    }

    fn wants_events(&self, state: &State) -> bool {
        self.is_in_cloud && state.is_streaming && !self.is_archived
    }
}

/// Sends what is new of all nodes. One thread does it, each second while Cloud is online.
pub(crate) fn tell_all() {
    queues::reap_sometimes();
    round::each_node(&mut tell);
}

fn tell(node: Pinned<'_>) {
    let cloud = &node.of.cloud;
    if !cloud.state().has_news {
        return;
    }
    // for one node at a time: the rules of `alerts.d` wait for it
    let _held = hold();
    let known = Known::of(node);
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
        queues::pass_on(node, queues::Which::All);
        if queues::take_as_sent(node) {
            cloud.note_news();
        }
        // Cloud may want the events only since now, and have compared the sums before all of them were noted
        let known = Known::of(node);
        let wants_events = known.wants_events(&cloud.state());
        if wants_events {
            cloud.want_snapshot();
        }
        return;
    }
    match snapshot {
        Snapshot::None => send_events(node, &known),
        // Nothing makes it ready while the node is away, which can be for ever. An alert that says so does not wait for it.
        Snapshot::Wanted if !node.is_online() => send_events(node, &known),
        Snapshot::Wanted => cloud.note_news(),
        Snapshot::Ready => {
            cloud.note_news();
            send_snapshot(node, &known);
        }
    }
}

fn send_events(node: Pinned<'_>, known: &Known) {
    if known.claim.is_empty() || known.id.is_empty() {
        return;
    }
    let mut definitions = Vec::new();
    let tables = queues::Tables::new();
    for submitted in messages::submitted(node, known) {
        // there may be more events than these, or it is one that Cloud did not take
        node.of.cloud.note_news();
        let message = submitted.message.encode_to_vec();
        match deliver(Outgoing::Event, &message) {
            Delivery::Refused => break,
            Delivery::Taken => {}
            Delivery::Never => {
                // as if it was sent, or no other event would ever be
                let size = message.len();
                let text = format!(
                    "Alert log entry of {size} bytes is too big for the server; dropping it"
                );
                entry::log(c::Severity::Error, &[text.as_bytes()]);
            }
        }
        node.of.cloud.state().counts.events += 1;
        // Cloud asks for a definition that it does not have when it gets the event
        if let Some(definition) = submitted.definition
            && !definitions.contains(&definition)
        {
            MARK_SENT.run_only(&[Value::uuid(&definition)]);
            definitions.push(definition);
        }
        tables.note(&submitted.event);
        tables.take_off(node, &submitted.event);
    }
}

fn send_snapshot(node: Pinned<'_>, known: &Known) {
    queues::pass_on(node, queues::Which::All);
    // the snapshot does not depend on what may be left
    queues::take_as_sent(node);
    let cloud = &node.of.cloud;
    // it was called off if alerts ended before the tables were read
    let is_sent = queues::rebuild(node)
        && cloud.is_snapshot_ready()
        && (known.claim.is_empty() || messages::snapshot(node, known, send_part));
    let mut state = cloud.state();
    if is_sent {
        state.counts.snapshots += 1;
        // else the next one is wanted already
        if state.snapshot == Snapshot::Ready {
            state.snapshot = Snapshot::None;
        }
    } else {
        // The alerts are evaluated before the next try, or nobody would hear of them for as long as the tables cannot be written
        // or the connection takes nothing.
        state.snapshot = Snapshot::Wanted;
    }
}

/// `false` if it is to be sent again, with all others: Cloud uses a snapshot only when it has each part.
fn send_part(message: &netdata_health_engine::cloud::Snapshot) -> bool {
    let data = message.encode_to_vec();
    let delivery = if is_online() {
        deliver(Outgoing::Snapshot, &data)
    } else {
        Delivery::Refused
    };
    let (is_done, severity, why) = match delivery {
        Delivery::Taken => return true,
        Delivery::Refused => (
            false,
            c::Severity::Warning,
            "was not taken; all are sent again",
        ),
        // nor would it be taken the next time
        Delivery::Never => (
            true,
            c::Severity::Error,
            "is too big for the server; dropping it",
        ),
    };
    let (part, parts, size) = (message.chunk, message.chunks, data.len());
    let text = format!("Part {part} of {parts} of an alert snapshot, {size} bytes, {why}");
    entry::log(severity, &[text.as_bytes()]);
    is_done
}

fn is_online() -> bool {
    // SAFETY: it has no conditions.
    unsafe { c::nd_health_is_cloud_online() }
}

fn deliver(what: Outgoing, message: &[u8]) -> Delivery {
    // SAFETY: the message is valid for the call.
    unsafe { c::nd_health_send_to_cloud(what, Bytes::of(message)) }
}

/// Whether the alerts of the node have to stand still, since a snapshot of them is about to be sent. When nobody can send it, they
/// go on, and it has what is in the tables when it is sent.
pub(crate) fn waits_for_snapshot(node: Pinned<'_>) -> bool {
    let is_ready = {
        let state = node.of.cloud.state();
        state.snapshot == Snapshot::Ready && state.is_streaming
    };
    is_ready && is_online()
}

/// The node is evaluated, and all its events are in the tables. Only the health thread calls it.
pub(crate) fn after_pass(node: Pinned<'_>) {
    if node.of.cloud.make_snapshot_ready() {
        // who takes the node away marks that first, and calls the snapshot off then
        if !node.is_online() {
            node.of.cloud.call_off_snapshot();
        }
        return;
    }
    busy(Job::Queue);
    if queues::pass_on(node, queues::Which::All) {
        node.of.cloud.note_news();
    }
}

/// The node is not evaluated now. Its alerts of `alerts.d` go on, those of `health.d` wait for it.
pub(crate) fn while_away(node: Pinned<'_>) {
    if node.is_in_cloud()
        && node.of.cloud.may_look_while_away(clock())
        && queues::pass_on(node, queues::Which::OfAlertsD)
    {
        node.of.cloud.note_news();
    }
}

/// Does what a message of Cloud asks for. `false` if it cannot be read.
pub(crate) fn take(name: &CStr, message: &[u8]) -> bool {
    let Some(kind) = Kind::named(name) else {
        return false;
    };
    let Some(request) = Request::read(kind, message) else {
        return false;
    };
    let is_done = match &request {
        Request::Stream { node, version } => stream(node, *version),
        Request::Check {
            node,
            claim,
            version,
        } => check(node, claim, *version),
        Request::Definition { hash } => {
            provide(hash);
            true
        }
    };
    if !is_done {
        ask_later(kind, message);
    }
    true
}

fn ask_later(kind: Kind, message: &[u8]) {
    // SAFETY: the name lives as long as the Agent, and the message is valid for the call.
    unsafe { c::nd_health_ask_later(kind.name().as_ptr(), Bytes::of(message)) };
}

/// Sends the events of a node from now on. `false` if somebody tries to remove the node. That can take long, and may need this
/// thread, so nobody waits for it here.
fn stream(node: &str, version: u64) -> bool {
    let Some(id) = read_id(node.as_bytes()) else {
        return true;
    };
    let is_known = with_node_of_cloud(&id, |host, known| {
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
            // Before the sums are compared: the push then notices what it takes as sent meanwhile. It is not waited for, since
            // this thread serves all of Cloud's requests.
            state.is_streaming = true;
            // also for what waits since before a start, which nothing else would send
            state.has_news = true;
        }
        compare(host, known, version);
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
fn check(node: &str, claim: &str, version: u64) -> bool {
    let own_claim = own_claim();
    let Some(id) = read_id(node.as_bytes()).filter(|_| !own_claim.is_empty()) else {
        return true;
    };
    if own_claim != claim.as_bytes() {
        log_refusal(
            "ACLK REQ",
            node,
            "ALERTS CHECKPOINT VALIDATION REQUEST RECEIVED WITH INVALID CLAIM ID",
        );
        return true;
    }
    let is_known = with_node_of_cloud(&id, |host, known| compare(host, known, version));
    if is_known == Some(false) {
        log_refusal(
            "ACLK REQ",
            node,
            "ALERTS CHECKPOINT VALIDATION REQUEST RECEIVED FOR INVALID NODE",
        );
    }
    is_known.is_some()
}

fn own_claim() -> Vec<u8> {
    // SAFETY: null is the Agent itself.
    unsafe { Known::read(std::ptr::null_mut()) }.claim
}

/// Whether there is a node with this id of Cloud, for which `work` is called. `None` if somebody tries to remove it.
fn with_node_of_cloud(id: &[u8; 16], work: impl FnOnce(Pinned<'_>, &Known)) -> Option<bool> {
    let host = match entry::search(id, c::IdOf::Cloud) {
        Search::Found(host) => host,
        Search::Busy => return None,
        Search::Nowhere => return Some(false),
    };
    let known = Known::of(host.node());
    if known.is_in_cloud {
        work(host.node(), &known);
    }
    Some(known.is_in_cloud)
}

fn compare(host: Pinned<'_>, known: &Known, version: u64) {
    let of = |start: &'static [u8], end: &[u8]| {
        note(&[
            start,
            b" for host \"",
            &known.name,
            b"\", node \"",
            &known.id,
            b"\"",
            end,
        ]);
    };
    if version == NO_VERSION {
        of(b"Cloud requested to skip alert version verification", b"");
        return;
    }
    let own = queues::sum(host.id());
    pause();
    if own != version {
        let versions = format!(" (version: cloud {version}, local {own})");
        of(b"Scheduling alert snapshot", versions.as_bytes());
        host.of.cloud.want_snapshot();
    }
    host.of.cloud.state().counts.checks += 1;
}

/// Writes to the log what is wrong with a request.
fn log_refusal(start: &str, node: &str, why: &str) {
    let text = format!("{start} [{node} (N/A)]: {why}");
    note(&[text.as_bytes()]);
}

fn note(parts: &[&[u8]]) {
    log_access(c::Severity::Notice, parts);
}

fn log_access(severity: c::Severity, parts: &[&[u8]]) {
    let text = parts.concat();
    // SAFETY: the text is valid for the call.
    unsafe { c::nd_health_log(c::Journal::Access, severity, Bytes::of(&text)) };
}

/// Asks for a definition in the place of Cloud, unless Cloud has it.
pub(crate) fn tell_of(hash: &[u8; 16]) {
    let mut is_sent = false;
    IS_SENT.run(&[Value::uuid(hash)], |_| is_sent = true);
    if is_sent || Known::of_agent().is_none() {
        return;
    }
    let message = Request::for_definition(Uuid::from_bytes(*hash).to_string());
    ask_later(Kind::SendAlarmConfiguration, &message);
}

/// Sends a definition. `hash` is as Cloud wrote it, and so it goes back.
fn provide(hash: &str) {
    let (Some(agent), Some(id)) = (Known::of_agent(), read_id(hash.as_bytes())) else {
        return;
    };
    // it may be of an edit a moment ago
    log::save_definitions();
    let config = messages::definition(&id);
    if config.is_none() {
        let parts = [
            b"ACLK STA [",
            &agent.id[..],
            b" (",
            &agent.name,
            b")]: Alert config for ",
            hash.as_bytes(),
            b" not found.",
        ];
        log_access(c::Severity::Warning, &parts);
        return;
    }
    let config_hash = hash.into();
    let message = Provided {
        config_hash,
        config,
    };
    if matches!(
        deliver(Outgoing::Definition, &message.encode_to_vec()),
        Delivery::Taken
    ) {
        MARK_SENT.run_only(&[Value::uuid(&id)]);
    }
}
