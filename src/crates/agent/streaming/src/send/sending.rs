// SPDX-License-Identifier: GPL-3.0-or-later
//! What a host that may be sent is doing now.
//!
//! It is Off, or Looking for a parent, or Connected to one. The last two belong to a [`Run`], from the start of the host to its
//! stop, which has one task.
//!
//! | event                    | who                      | from                | to                              | outbox |
//! |--------------------------|--------------------------|---------------------|---------------------------------|--------|
//! | [`HostStream::begin`]    | collectors, a child came | Off                 | Looking                         |        |
//! | the same, another route  | a child came             | Looking, Connected  | Looking, of a new run           | closed |
//! | [`HostStream::end`]      | whoever stops the host   | Looking, Connected  | Off                             | closed |
//! | [`HostStream::looks`]    | the task                 | Looking             | Looking, at another [`Step`]    |        |
//! | [`HostStream::connected`]| the task                 | Looking             | Connected                       | opened |
//! | [`HostStream::lost`]     | the task                 | Connected           | Looking, [`Step::Offline`]      | closed |
//! | [`HostStream::retire`]   | the task, host is gone   | Looking, Connected  | Off                             | closed |
//! | overflow, a lost answer  | collectors, replication  | Connected           | Connected, until the task looks | closed |
//!
//! Every other pair of event and state changes nothing. So does a step of a task whose [`Run`] is not the current one: it was
//! stopped, and does not know it yet.
//!
//! All but the last line happen under the lock of [`Sending`]. Who holds it may take the locks of [`Run::parents`] and of the
//! outbox, not one of a chart: a definition asks for the [`Run`] with its chart locked.
//!
//! Collectors do not take this lock for a sample. They read two copies: whether there is a run ([`HostStream::is_running`]), and
//! the session of the outbox. The outbox is open only while the host is Connected.
//!
//! That the end of a connection still has to be told is not here, because only the task knows it. The task of the next run waits
//! until it is done ([`HostStream::turn`]).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use nd_base::Seconds;
use nd_model::HostFlags;
use nd_stream_proto::{Capabilities, handshake::HandshakeReason};
use nd_text::SimplePattern;
use parking_lot::Mutex;
use tokio::sync::SetOnce;

use super::{
    connect::Ends,
    host::{HostStream, Session, wall_seconds},
    parents::{ParentStatus, Parents},
    settings::Route,
    status::{State, Status, TrafficBytes},
};

/// From the start of streaming for a host to its stop.
pub(crate) struct Run {
    pub route: Route,
    pub pattern: Option<SimplePattern>,
    pub parents: Mutex<Parents>,
    /// Why it was stopped, once it is.
    stop: SetOnce<HandshakeReason>,
}

impl Run {
    pub async fn stopped(&self) -> HandshakeReason {
        *self.stop.wait().await
    }
    #[cfg(test)]
    pub fn is_stopped(&self) -> bool {
        self.stop.initialized()
    }
    fn stop(&self, reason: HandshakeReason) {
        // the first reason stays
        let _ = self.stop.set(reason);
    }
}

/// How far a host without a connection is on its way to one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Until the next try.
    Offline,
    /// Others connect first.
    Pending,
    Connecting,
    NoDestination,
    /// The last choice of a parent failed.
    Failed,
}

enum Stage {
    Off {
        /// As they were when the host was stopped.
        parents: Vec<ParentStatus>,
    },
    Looking {
        run: Arc<Run>,
        step: Step,
    },
    Connected {
        run: Arc<Run>,
    },
}

impl Stage {
    fn run(&self) -> Option<&Arc<Run>> {
        match self {
            Self::Off { .. } => None,
            Self::Looking { run, .. } | Self::Connected { run } => Some(run),
        }
    }
    /// For a connection only that there is one: what its charts do is not known here.
    fn state(&self) -> State {
        match self {
            Self::Off { .. } => State::Disabled,
            Self::Looking { step, .. } => match step {
                Step::Offline => State::Offline,
                Step::Pending => State::Pending,
                Step::Connecting => State::Connecting,
                Step::NoDestination => State::NoDestination,
                Step::Failed => State::Failed,
            },
            Self::Connected { .. } => State::Waiting,
        }
    }
}

/// What users see of a connection.
#[derive(Clone, Debug, Default)]
pub(crate) struct Facts {
    /// Agents between the origin and the parent.
    pub hops: i16,
    pub ends: Option<Ends>,
    /// The entry of the configuration.
    pub destination: String,
    pub tls: bool,
}

struct Now {
    stage: Stage,
    since: Seconds,
    /// Why it is in this stage.
    reason: HandshakeReason,
    connections: u32,
    /// Of this connection, or the one before.
    last: Facts,
}

impl Now {
    /// The only place that changes the stage.
    fn enter(&mut self, stage: Stage, reason: HandshakeReason) {
        if self.stage.state() != stage.state() {
            self.since = wall_seconds();
        }
        self.stage = stage;
        self.reason = reason;
    }
    fn is_run(&self, run: &Arc<Run>) -> bool {
        self.stage.run().is_some_and(|now| Arc::ptr_eq(now, run))
    }
}

pub(crate) struct Sending {
    now: Mutex<Now>,
    /// Whether there is a run.
    is_running: AtomicBool,
}

impl Default for Sending {
    fn default() -> Self {
        Self {
            now: Mutex::new(Now {
                stage: Stage::Off {
                    parents: Vec::new(),
                },
                since: wall_seconds(),
                reason: HandshakeReason::NEVER,
                connections: 0,
                last: Facts::default(),
            }),
            is_running: AtomicBool::new(false),
        }
    }
}

impl HostStream {
    #[inline]
    pub fn is_running(&self) -> bool {
        self.sending.is_running.load(Ordering::Relaxed)
    }
    pub fn run(&self) -> Option<Arc<Run>> {
        self.sending.now.lock().stage.run().cloned()
    }

    /// The run that needs a task now. None when it already runs with these settings, or the host is gone.
    pub fn begin(&self, route: Route) -> Option<Arc<Run>> {
        let mut now = self.sending.now.lock();
        // whoever closes says so first, and then ends each run, for which it needs the lock
        if self.shared.is_closed.load(Ordering::Acquire) {
            return None;
        }
        // It is marked before its removal is told, so either this sees the mark or `end` finds the run.
        let host = self.host.upgrade()?;
        if host.flags().contains(HostFlags::REMOVED) {
            return None;
        }
        let reason = HandshakeReason::PREPARING;
        if let Some(run) = now.stage.run() {
            if run.route == route {
                return None;
            }
            run.stop(reason);
            self.outbox.close(reason);
        }
        let run = Arc::new(Run {
            pattern: route.pattern(),
            parents: Mutex::new(Parents::new(route.addresses(), self.shared.waits)),
            route,
            stop: SetOnce::new(),
        });
        let stage = Stage::Looking {
            run: run.clone(),
            step: Step::Offline,
        };
        now.enter(stage, reason);
        if !self.sending.is_running.swap(true, Ordering::Relaxed) {
            self.shared.runs.fetch_add(1, Ordering::Relaxed);
        }
        Some(run)
    }
    /// Nothing is sent after it. The task tells the end of the connection, and the task of a new run waits for that.
    pub fn end(&self, reason: HandshakeReason) {
        self.turn_off(&mut self.sending.now.lock(), reason);
    }
    /// The task of this run ends by itself.
    pub fn retire(&self, run: &Arc<Run>, reason: HandshakeReason) {
        let mut now = self.sending.now.lock();
        if now.is_run(run) {
            self.turn_off(&mut now, reason);
        }
    }
    fn turn_off(&self, now: &mut Now, reason: HandshakeReason) {
        let Some(run) = now.stage.run() else {
            return;
        };
        run.stop(reason);
        let parents = {
            let mut parents = run.parents.lock();
            parents.stopped(reason);
            parents.status(&self.shared.known_parents)
        };
        self.outbox.close(reason);
        self.sending.is_running.store(false, Ordering::Relaxed);
        self.shared.runs.fetch_sub(1, Ordering::Relaxed);
        now.enter(Stage::Off { parents }, reason);
    }

    pub fn looks(&self, run: &Arc<Run>, step: Step, reason: HandshakeReason) {
        let mut now = self.sending.now.lock();
        if now.is_run(run) && matches!(now.stage, Stage::Looking { .. }) {
            let run = run.clone();
            now.enter(Stage::Looking { run, step }, reason);
        }
    }
    /// Samples can be sent from here on. False when the run was stopped: then there is no session, and no end to tell.
    pub fn connected(&self, run: &Arc<Run>, session: Session, facts: Facts) -> bool {
        let mut now = self.sending.now.lock();
        if !now.is_run(run) || !matches!(now.stage, Stage::Looking { .. }) {
            return false;
        }
        now.enter(
            Stage::Connected { run: run.clone() },
            HandshakeReason::CONNECTED,
        );
        now.connections = now.connections.saturating_add(1);
        now.last = facts;
        self.count_from_zero();
        self.outbox.open(session, self.shared.buffer_max());
        true
    }
    pub fn lost(&self, run: &Arc<Run>, reason: HandshakeReason) {
        let mut now = self.sending.now.lock();
        if now.is_run(run) && matches!(now.stage, Stage::Connected { .. }) {
            let stage = Stage::Looking {
                run: run.clone(),
                step: Step::Offline,
            };
            now.enter(stage, reason);
            self.outbox.close(reason);
        }
    }

    pub fn status(&self) -> Status {
        let (mut status, run) = {
            let now = self.sending.now.lock();
            let state = now.stage.state();
            let replicating = self.replication.progress();
            let status = Status {
                state: match state {
                    State::Waiting if replicating.started == 0 => State::Waiting,
                    State::Waiting if replicating.now > 0 => State::Replicating,
                    State::Waiting => State::Running,
                    _ => state,
                },
                since: now.since,
                reason: now.reason,
                connections: now.connections,
                hops: now.last.hops,
                ends: now.last.ends.filter(|_| state.is_connected()),
                destination: now.last.destination.clone(),
                tls: now.last.tls,
                // none also when the buffer closed itself
                capabilities: self
                    .outbox
                    .session()
                    .map_or(Capabilities::empty(), |session| session.capabilities),
                replicating,
                // of the connection there is; without one there is nothing
                traffic: match state.is_connected() {
                    true => self.traffic(),
                    false => TrafficBytes::default(),
                },
                received: self.received.load(Ordering::Relaxed),
                parents: match &now.stage {
                    Stage::Off { parents } => parents.clone(),
                    _ => Vec::new(),
                },
                buffer: (self.outbox.used(), self.outbox.max()),
            };
            (status, now.stage.run().cloned())
        };
        if let Some(run) = run {
            status.parents = run.parents.lock().status(&self.shared.known_parents);
        }
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send::{
        outbox::Traffic,
        tests::child::{Child, conf, route},
    };

    /// What others can see of a stage.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Seen {
        Off,
        Looking(State),
        Connected,
        /// Connected, but the buffer closed itself.
        Closed,
    }
    use Seen::{Closed, Connected, Looking, Off};
    const OFFLINE: Seen = Looking(State::Offline);

    #[derive(Clone, Copy, Debug)]
    enum Event {
        Begin,
        BeginElsewhere,
        End,
        Looks(Step),
        Connects,
        Loses,
        Retires,
        Overflows,
        LosesAnAnswer,
    }

    struct Walk {
        child: Child,
        stream: Arc<HostStream>,
        /// The run that began last, also when it was stopped.
        run: Option<Arc<Run>>,
        sessions: u64,
    }

    impl Walk {
        /// No task runs: the test takes all steps.
        fn new() -> Self {
            let child = Child::new(conf("127.0.0.1:1"));
            let stream = HostStream::of_or_new(&child.local, &child.sender.shared);
            Self {
                child,
                stream,
                run: None,
                sessions: 0,
            }
        }
        fn to(seen: Seen) -> Self {
            let mut walk = Self::new();
            let way: &[Event] = match seen {
                Off => &[Event::Begin, Event::End],
                Looking(_) => &[Event::Begin],
                Connected => &[Event::Begin, Event::Connects],
                Closed => &[Event::Begin, Event::Connects, Event::Overflows],
            };
            for event in way {
                walk.take(*event);
            }
            assert_eq!(walk.seen(), seen);
            walk
        }
        fn take(&mut self, event: Event) {
            let run = self.run.clone();
            self.take_as(run.as_ref(), event);
        }
        /// Steps of the task are those of `run`.
        fn take_as(&mut self, run: Option<&Arc<Run>>, event: Event) {
            let stream = &self.stream;
            let reason = HandshakeReason::TIMEOUT;
            match (event, run) {
                (Event::Begin, _) => {
                    if let Some(run) = stream.begin(route("here")) {
                        self.run = Some(run);
                    }
                }
                (Event::BeginElsewhere, _) => self.run = stream.begin(route("there")),
                (Event::End, _) => stream.end(HandshakeReason::RECEIVER_LEFT),
                (Event::Overflows, _) => {
                    // together more than fits, each not so long that the buffer grows for it
                    for _ in 0..5 {
                        let max = stream.outbox.max();
                        let id = stream.session().map_or(0, |session| session.id);
                        let text = vec![b' '; max / 4];
                        let _ = stream.outbox.commit(id, Traffic::Data, &text);
                    }
                }
                (Event::LosesAnAnswer, _) => {
                    let reason = HandshakeReason::INTERNAL_ERROR;
                    stream.outbox.give_up(self.sessions, reason);
                }
                (_, None) => panic!("no run began"),
                (Event::Looks(step), Some(run)) => stream.looks(run, step, reason),
                (Event::Connects, Some(run)) => {
                    self.sessions += 1;
                    let session = Session {
                        id: self.sessions,
                        capabilities: Capabilities::PATHS,
                    };
                    stream.connected(run, session, Facts::default());
                }
                (Event::Loses, Some(run)) => stream.lost(run, reason),
                (Event::Retires, Some(run)) => stream.retire(run, reason),
            }
        }
        /// Checks that all copies agree.
        fn seen(&self) -> Seen {
            let stream = &self.stream;
            let status = stream.status();
            let is_open = stream.session().is_some();
            let seen = match status.state {
                State::Disabled => Off,
                State::Waiting | State::Replicating | State::Running if is_open => Connected,
                State::Waiting | State::Replicating | State::Running => Closed,
                state => Looking(state),
            };
            assert_eq!(is_open, seen == Connected);
            assert_eq!(status.capabilities.is_empty(), !is_open);
            assert_eq!(stream.is_running(), seen != Off);
            assert_eq!(stream.run().is_some(), seen != Off);
            let runs = self.child.sender.shared.runs.load(Ordering::Relaxed);
            assert_eq!(runs, usize::from(seen != Off));
            let is_current = |run: &Arc<Run>| {
                let current = stream.run();
                current.is_some_and(|current| Arc::ptr_eq(&current, run))
            };
            if let Some(run) = &self.run {
                assert_eq!(run.is_stopped(), !is_current(run));
            }
            seen
        }
    }

    /// The table at the head of this file: each event in each stage.
    #[test]
    fn every_event_in_every_stage() {
        let failed = Event::Looks(Step::Failed);
        let is_failed = Looking(State::Failed);
        for (event, from_off, from_looking, from_connected, from_closed) in [
            (Event::Begin, OFFLINE, OFFLINE, Connected, Closed),
            (Event::BeginElsewhere, OFFLINE, OFFLINE, OFFLINE, OFFLINE),
            (Event::End, Off, Off, Off, Off),
            (failed, Off, is_failed, Connected, Closed),
            (Event::Connects, Off, Connected, Connected, Closed),
            (Event::Loses, Off, OFFLINE, OFFLINE, OFFLINE),
            (Event::Retires, Off, Off, Off, Off),
            (Event::Overflows, Off, OFFLINE, Closed, Closed),
            (Event::LosesAnAnswer, Off, OFFLINE, Closed, Closed),
        ] {
            for (from, to) in [
                (Off, from_off),
                (OFFLINE, from_looking),
                (Connected, from_connected),
                (Closed, from_closed),
            ] {
                let mut walk = Walk::to(from);
                walk.take(event);
                assert_eq!(walk.seen(), to, "{event:?} from {from:?}");
            }
        }
    }

    #[test]
    fn steps_of_a_stopped_run_change_nothing() {
        for from in [Off, OFFLINE, Connected, Closed] {
            for event in [
                Event::Looks(Step::Failed),
                Event::Connects,
                Event::Loses,
                Event::Retires,
            ] {
                let mut walk = Walk::to(Connected);
                let stopped = walk.run.clone();
                walk.take(Event::BeginElsewhere);
                match from {
                    Off => walk.take(Event::End),
                    Connected => walk.take(Event::Connects),
                    Closed => {
                        walk.take(Event::Connects);
                        walk.take(Event::Overflows);
                    }
                    Looking(_) => {}
                }
                assert_eq!(walk.seen(), from);
                let before = walk.stream.status();
                walk.take_as(stopped.as_ref(), event);
                assert_eq!(walk.seen(), from, "{event:?}");
                let after = walk.stream.status();
                assert_eq!(after.reason, before.reason);
                assert_eq!(after.connections, before.connections);
            }
        }
    }

    #[test]
    fn why_a_connection_ended() {
        let mut walk = Walk::to(Connected);
        assert_eq!(walk.stream.outbox.closed(1), None);
        walk.take(Event::LosesAnAnswer);
        let closed = |walk: &Walk| walk.stream.outbox.closed(1);
        assert_eq!(closed(&walk), Some(HandshakeReason::INTERNAL_ERROR));

        // a task that sees the closed buffer before its stop tells the reason of the stop
        let mut walk = Walk::to(Connected);
        walk.take(Event::End);
        assert_eq!(closed(&walk), Some(HandshakeReason::RECEIVER_LEFT));
        let mut walk = Walk::to(Connected);
        walk.take(Event::BeginElsewhere);
        assert_eq!(closed(&walk), Some(HandshakeReason::PREPARING));
    }
}
