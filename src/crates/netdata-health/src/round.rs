// SPDX-License-Identifier: GPL-3.0-or-later
//! The health thread goes over all hosts, again and again. Here is also what is done to all of them when the rules change.

use std::cell::Cell;
use std::ffi::CStr;
use std::thread;
use std::time::Duration;

use netdata_agent::log::Priority;
use netdata_agent::services::{self, Service, Worker};
use netdata_agent::sql::KeptStatements;
use netdata_agent::{HostEntry, Scratch, Unavailable};

use crate::cloud;
use crate::entry::{Pinned, agent, clock, clocks, log};
#[cfg(feature = "agent-tests")]
use crate::interface as c;
use crate::life::{self, Changes};
use crate::messages;
use crate::others;
#[cfg(feature = "agent-tests")]
use crate::trace;
use crate::{settings, silencers};

thread_local! {
    static IS_HEALTH_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// What the health thread is busy with, for the statistics of the Agent.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Job {
    /// It goes over the hosts,
    Hosts,
    /// and prepares one.
    Host,
    /// It looks up data.
    Query,
    Evaluation,
    /// It writes an event to the logs of the Agent.
    Entry,
    /// It cleans the log of a host.
    Log,
    /// It passes events on to Cloud.
    Queue,
    NewCharts,
}

/// Their names on the dashboard, in the same order.
const JOBS: [&CStr; 8] = [
    c"rrd lock",
    c"host lock",
    c"db lookup",
    c"calc eval",
    c"alert log entry",
    c"alert log process",
    c"alert log queue",
    c"rrdset init",
];

pub(crate) fn is_health_thread() -> bool {
    IS_HEALTH_THREAD.get()
}

/// Between two looks whether the health thread may work.
const WAIT: Duration = Duration::from_millis(15);

/// The health thread runs this until the Agent ends.
pub(crate) fn run() {
    let _kept = KeptStatements::new();
    let _worker = Worker::new(c"HEALTH", &JOBS);
    IS_HEALTH_THREAD.set(true);
    let mut clocks = Clocks::default();
    let mut is_silence_logged = false;
    while may_run() {
        if services::alerts_have_to_wait() {
            services::idle();
            if !wait_until(clock().saturating_add(1), || thread::sleep(WAIT)) {
                break;
            }
            continue;
        }

        let now = clock();
        let mut round = Round {
            now,
            next: now.saturating_add(settings::get().round_every.into()),
            has_slept: clocks.have_slept(),
        };
        if round.has_slept {
            if let Some(others) = others::get() {
                others.pause();
            }
            after_sleep();
        }
        #[cfg(feature = "agent-tests")]
        trace::pass(now, round.has_slept);
        if !is_silence_logged && silencers::are_all_disabled() {
            is_silence_logged = true;
            let text = b"Skipping health checks, because all alarms are disabled via API command.";
            log(Priority::Debug, &[text]);
        }

        busy(Job::Hosts);
        life::begin_round();
        round.visit_all();

        if !may_run() || !wait_until(round.next, || sleep_until(round.next)) {
            break;
        }
    }
    messages::stop();
}

/// Whether a pass over a node goes on: the Agent does not end, and the node is still collected.
pub(crate) fn goes_on(node: Pinned<'_>) -> bool {
    may_run() && node.is_evaluated()
}

/// Only for the health thread.
pub(crate) fn may_run() -> bool {
    services::goes_on(Service::Health)
}

pub(crate) fn busy(job: Job) {
    services::busy(job as usize);
}

fn after_sleep() {
    let pause = settings::get().pause_after_sleep;
    let text = format!(
        "Postponing alarm checks for {pause} seconds, because it seems that the system was just resumed from suspension."
    );
    log(Priority::Notice, &[text.as_bytes()]);
    agent().own_host().tell_state(10);
}

/// Waits, or plays the scenario of a test instead. Returns false once that is over.
fn wait_until(time: i64, wait: impl FnOnce()) -> bool {
    #[cfg(feature = "agent-tests")]
    // SAFETY: it has no conditions.
    match unsafe { c::nd_health_play_until(time) } {
        c::Scenario::None => {}
        c::Scenario::Goes => return true,
        c::Scenario::Ended => return false,
    }
    #[cfg(not(feature = "agent-tests"))]
    let _ = time;
    wait();
    true
}

fn sleep_until(time: i64) {
    if clock() < time {
        services::idle();
        while clock() < time && may_run() {
            thread::sleep(messages::tend());
        }
    }
}

/// The clocks at the last look, to see that the computer has slept.
#[derive(Default)]
struct Clocks {
    seen: Option<(u64, u64)>,
}

impl Clocks {
    /// The time of day went on more than twice as far as the other clock.
    fn have_slept(&mut self) -> bool {
        let now = clocks();
        let Some(seen) = self.seen.replace(now) else {
            return false;
        };
        // a clock that was set back says nothing
        let (Some(of_day), Some(awake)) = (now.0.checked_sub(seen.0), now.1.checked_sub(seen.1))
        else {
            return false;
        };
        of_day > awake.saturating_mul(2)
    }
}

struct Round {
    now: i64,
    /// When the next one is.
    next: i64,
    /// The computer has slept since the last one.
    has_slept: bool,
}

impl Round {
    fn visit_all(&mut self) {
        // the memory of the queries is freed after each round
        let mut scratch = Scratch::new();
        for entry in agent().hosts() {
            if !may_run() {
                break;
            }
            // for the whole turn, which waits for messages with no lock held
            let Ok(host) = entry.pin() else {
                continue;
            };
            self.turn(Pinned::of_host(&host), &mut scratch);
            drop(host);
            if has_real_time() {
                messages::tend();
            }
        }
    }

    fn turn(&mut self, node: Pinned<'_>, scratch: &mut Scratch) {
        if !node.is_evaluated() {
            cloud::while_away(node);
            return;
        }
        if !self.prepare(node) {
            return;
        }

        busy(Job::Evaluation);
        if let Some(next) = node.pass(self.now, scratch) {
            self.next = self.next.min(next);
        }
        if !goes_on(node) {
            return;
        }

        busy(Job::Log);
        let node_log = &node.of.log;
        node_log.forget_finished(clock());
        if node_log.is_waiting() {
            services::wake_metasync();
        }
        if !node_log.is_waiting() {
            // the snapshot for Cloud is made from the tables, which are complete now
            cloud::after_pass(node);
        }
        services::idle();
    }

    /// All before the evaluation. Returns false if there is none now.
    fn prepare(&self, node: Pinned<'_>) -> bool {
        let life = &node.of.life;
        life.see();
        if node.of.log.is_waiting() {
            let end = b"\" has pending alert transitions to save, postponing health checks";
            log(Priority::Debug, &[b"Host \"", &node.name(), end]);
            return false;
        }

        if !life.has_begun() {
            begin(node);
        }
        take_changes(node);

        if self.has_slept {
            let pause = settings::get().pause_after_sleep;
            life.postpone(self.now.saturating_add(pause.into()));
            log_of(
                node,
                &format!("Postponing health checks for {pause} seconds."),
            );
        }
        let until = life.postponed_until();
        if until != 0 {
            if self.now < until || !life.resume(until) {
                return false;
            }
            log_of(node, "Resuming health checks after delay.");
        }

        busy(Job::Host);
        !cloud::waits_for_snapshot(node)
    }
}

/// Not in a scenario that plays a second at once: its scripts end before the next one.
pub fn has_real_time() -> bool {
    #[cfg(feature = "agent-tests")]
    // SAFETY: it has no conditions.
    return unsafe { c::nd_health_play_has_real_time() };
    #[cfg(not(feature = "agent-tests"))]
    true
}

fn log_of(node: Pinned<'_>, text: &str) {
    let parts = [b"[", &node.name()[..], b"]: ", text.as_bytes()];
    log(Priority::Debug, &parts);
}

/// Reads the log of a host, and makes its first alerts.
fn begin(node: Pinned<'_>) {
    if !may_run() {
        return;
    }
    let life = &node.of.life;
    node.load_log(life.take_settings());
    #[cfg(feature = "agent-tests")]
    trace::begin(node);
    life.begin();
    if may_run() && life.is_on() {
        make_anew(node, may_run);
    }
}

/// Gives alerts to the charts that are new or have changed.
fn take_changes(node: Pinned<'_>) {
    let changes = node.of.life.take_changes();
    if changes.is_none() {
        return;
    }
    let is_host_relabeled = changes.has(Changes::LABELS);
    for chart in node.host().charts() {
        let chart = chart.get();
        let changes = chart.take_changes();
        let is_relabeled = is_host_relabeled || changes.is_relabeled;
        if !changes.is_new && !is_relabeled {
            continue;
        }
        busy(Job::NewCharts);
        #[cfg(feature = "agent-tests")]
        trace::changed(chart, is_relabeled);
        if is_relabeled {
            node.detach_chart(chart);
        }
        node.attach(chart, None);
        if !may_run() {
            break;
        }
    }
}

/// Deletes all alerts of a host, and makes those of the rules in use, chart by chart as long as `goes_on`.
fn make_anew(node: Pinned<'_>, goes_on: fn() -> bool) {
    node.detach_all(false);
    // what the log knows about them is over
    node.of.log.supersede();
    for chart in node.host().charts() {
        if !goes_on() {
            break;
        }
        // one that a changed chart got meanwhile
        node.detach_chart(chart.get());
        node.attach(chart.get(), None);
    }
}

/// The rules were read again: the alerts of all hosts are made anew.
pub(crate) fn make_all_anew() {
    each_in_use(|node| {
        if node.of.life.is_in_use() {
            make_anew(node, || true);
        }
    });
}

/// The rules of one name were changed: the alerts with this name are made anew.
pub(crate) fn renew(name: &[u8]) {
    each_in_use(|node| {
        node.detach_name(name);
        if node.of.life.is_in_use() {
            for chart in node.host().charts() {
                node.attach(chart.get(), Some(name));
            }
        }
    });
}

/// Visits all hosts, also those that are away. Each is kept during its call.
pub fn each_node(mut visit: impl FnMut(Pinned<'_>)) {
    for host in agent().hosts().filter_map(|entry| entry.pin().ok()) {
        visit(Pinned::of_host(&host));
    }
}

/// Visits the hosts that have alerts. Each is kept during its call.
fn each_in_use(mut visit: impl FnMut(Pinned<'_>)) {
    for host in agent().hosts().filter_map(|entry| pin_in_use(&entry)) {
        visit(Pinned::of_host(&host));
    }
}

/// `None` if the host is gone or has no alerts.
fn pin_in_use(entry: &HostEntry) -> Option<netdata_agent::Host> {
    // an archived host has none, and who removes it may wait for Netdata Cloud
    while entry.has_alerts() {
        match entry.pin() {
            // somebody tries to remove the host: it either goes or stays, and then it needs the change
            Err(Unavailable::Busy) => thread::sleep(Duration::from_millis(1)),
            result => return result.ok(),
        }
    }
    None
}
