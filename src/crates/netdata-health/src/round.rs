// SPDX-License-Identifier: GPL-3.0-or-later
//! The health thread goes over all hosts, again and again. Here is also what is done to all of them when the rules change.

use std::ffi::c_void;
use std::thread;

use crate::cloud;
use crate::entry::{Host, Pinned, clock, clocks, log};
use crate::interface::{self as c, Job};
use crate::life::{self, Changes};
use crate::messages;
use crate::node::name_of;
use crate::others;
use crate::{settings, silencers};

/// The health thread runs this until the Agent ends.
pub(crate) fn run() {
    let mut clocks = Clocks::default();
    let mut is_silence_logged = false;
    while may_run() {
        // SAFETY: it has no conditions.
        if unsafe { c::nd_health_must_wait() } {
            idle();
            // SAFETY: the same.
            if !wait_until(clock().saturating_add(1), || unsafe { c::nd_health_wait() }) {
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
            // SAFETY: the same.
            unsafe { c::nd_health_after_sleep() };
        }
        #[cfg(feature = "agent-tests")]
        // SAFETY: the same.
        unsafe {
            c::nd_health_trace_pass(now, round.has_slept);
        }
        if !is_silence_logged && silencers::are_all_disabled() {
            is_silence_logged = true;
            let text = b"Skipping health checks, because all alarms are disabled via API command.";
            log(c::Severity::Debug, &[text]);
        }

        busy(Job::Hosts);
        life::begin_round();
        // SAFETY: the visitor gets what it expects.
        unsafe { c::nd_health_round(take_turn, (&raw mut round).cast()) };

        if !may_run() || !wait_until(round.next, || sleep_until(round.next)) {
            break;
        }
    }
    messages::stop();
}

/// Whether a pass over a node goes on: the Agent does not end, and the node is still collected.
pub(crate) fn goes_on(node: Pinned<'_>) -> bool {
    may_run() && node.is_online()
}

fn may_run() -> bool {
    // SAFETY: it has no conditions.
    unsafe { c::nd_health_may_run() }
}

pub(crate) fn busy(job: Job) {
    // SAFETY: this is the health thread, which is registered.
    unsafe { c::nd_health_busy(job) }
}

fn idle() {
    // SAFETY: the same.
    unsafe { c::nd_health_idle() }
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
        idle();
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

/// A host has its turn in the `Round` that `context` points to.
unsafe extern "C" fn take_turn(
    context: *mut c_void,
    host: *mut c::RRDHOST,
    engine: *const c::Engine,
    scratch: *mut c_void,
) {
    // SAFETY: `run` gave the round and does not use it meanwhile. C keeps the host, which has this engine, during the call.
    unsafe {
        let round = &mut *context.cast::<Round>();
        round.turn(host, &(*engine).host, scratch);
    }
}

impl Round {
    /// Safety: the host is valid, `of` is what Rust has of it, and `scratch` is what `nd_health_query` needs.
    unsafe fn turn(&mut self, host: *mut c::RRDHOST, of: &Host, scratch: *mut c_void) {
        // SAFETY: the caller promises that the host is valid.
        unsafe {
            let node = Pinned::new(host, of);
            if !node.is_online() {
                cloud::while_away(node);
                return;
            }
            if !self.prepare(host, of) {
                return;
            }

            busy(Job::Evaluation);
            if let Some(next) = of.pass(host, self.now, scratch) {
                self.next = self.next.min(next);
            }
            if !goes_on(node) {
                return;
            }

            busy(Job::Log);
            of.log.forget_finished(clock());
            if of.log.is_waiting() {
                c::nd_health_save_soon();
            }
            if !of.log.is_waiting() {
                // the snapshot for Cloud is made from the tables, which are complete now
                cloud::after_pass(node);
            }
            idle();
        }
    }

    /// All before the evaluation. Returns false if there is none now. Safety: the host is valid.
    unsafe fn prepare(&self, host: *mut c::RRDHOST, of: &Host) -> bool {
        of.life.see();
        if of.log.is_waiting() {
            // SAFETY: the caller promises that the host is valid.
            let name = unsafe { name_of(host) };
            let end = b"\" has pending alert transitions to save, postponing health checks";
            log(c::Severity::Debug, &[b"Host \"", &name, end]);
            return false;
        }

        // SAFETY: the same.
        unsafe {
            if !of.life.has_begun() {
                begin(host, of);
            }
            take_changes(host, of);
        }

        if self.has_slept {
            let pause = settings::get().pause_after_sleep;
            of.life.postpone(self.now.saturating_add(pause.into()));
            let text = format!("Postponing health checks for {pause} seconds.");
            // SAFETY: the same.
            unsafe { log_of(host, &text) };
        }
        let until = of.life.postponed_until();
        if until != 0 {
            if self.now < until || !of.life.resume(until) {
                return false;
            }
            // SAFETY: the same.
            unsafe { log_of(host, "Resuming health checks after delay.") };
        }

        busy(Job::Host);
        // SAFETY: the same.
        !cloud::waits_for_snapshot(unsafe { Pinned::new(host, of) })
    }
}

/// Safety: the host is valid.
unsafe fn log_of(host: *mut c::RRDHOST, text: &str) {
    // SAFETY: the caller promises it.
    let name = unsafe { name_of(host) };
    log(c::Severity::Debug, &[b"[", &name, b"]: ", text.as_bytes()]);
}

/// Reads the log of a host, and makes its first alerts. Safety: the host is valid.
unsafe fn begin(host: *mut c::RRDHOST, of: &Host) {
    if !may_run() {
        return;
    }
    // SAFETY: the caller promises that the host is valid.
    unsafe {
        of.load_log(host, of.life.take_settings());
        #[cfg(feature = "agent-tests")]
        c::nd_health_trace_loaded(host);
        of.life.begin();
        if may_run() && of.life.is_on() {
            make_anew(host, of, may_run);
        }
    }
}

/// Gives alerts to the charts that are new or have changed. Safety: the host is valid.
unsafe fn take_changes(host: *mut c::RRDHOST, of: &Host) {
    let changes = of.life.take_changes();
    if changes.is_none() {
        return;
    }
    let is_host_relabeled = changes.has(Changes::LABELS);
    let mut look = |chart: *mut c::RRDSET| {
        // SAFETY: the chart is valid during the call, and the caller promises that the host is.
        unsafe {
            let changes = c::nd_health_take_changes(chart);
            let is_relabeled = is_host_relabeled || changes.is_relabeled;
            if !changes.is_new && !is_relabeled {
                return true;
            }
            busy(Job::NewCharts);
            #[cfg(feature = "agent-tests")]
            c::nd_health_trace_changed(chart, is_relabeled);
            if is_relabeled {
                of.detach_chart(host, chart);
            }
            of.attach(host, chart, b"");
        }
        may_run()
    };
    // SAFETY: the same.
    unsafe { each_chart(host, &mut look) }
}

/// Deletes all alerts of a host, and makes those of the rules in use, chart by chart as long as `goes_on`. Safety: the host is
/// valid.
unsafe fn make_anew(host: *mut c::RRDHOST, of: &Host, goes_on: fn() -> bool) {
    // SAFETY: the caller promises that the host is valid, and each chart is during the call.
    unsafe {
        of.detach_all(host, false);
        // what the log knows about them is over
        of.log.supersede();
        each_chart(host, &mut |chart| {
            if !goes_on() {
                return false;
            }
            // one that a changed chart got meanwhile
            of.detach_chart(host, chart);
            of.attach(host, chart, b"");
            true
        });
    }
}

/// The rules were read again: the alerts of all hosts are made anew.
pub(crate) fn make_all_anew() {
    each_host(&mut |host, of| {
        if of.life.is_in_use() {
            // SAFETY: the host is valid during the call.
            unsafe { make_anew(host, of, || true) }
        }
    });
}

/// The rules of one name were changed: the alerts with this name are made anew.
pub(crate) fn renew(name: &[u8]) {
    each_host(&mut |host, of| {
        // SAFETY: the host is valid during the call, and so is each chart.
        unsafe {
            of.detach_name(host, name);
            if of.life.is_in_use() {
                each_chart(host, &mut |chart| {
                    of.attach(host, chart, name);
                    true
                });
            }
        }
    });
}

type ChartVisit<'a> = &'a mut dyn FnMut(*mut c::RRDSET) -> bool;

/// Visits the charts of a host until the visitor returns false. Each is valid during its call. Safety: the host is valid.
unsafe fn each_chart(host: *mut c::RRDHOST, mut visit: ChartVisit<'_>) {
    unsafe extern "C" fn call(context: *mut c_void, chart: *mut c::RRDSET) -> bool {
        // SAFETY: the function below gave the visitor and does not use it meanwhile.
        unsafe { (*context.cast::<ChartVisit<'_>>())(chart) }
    }

    // SAFETY: the caller promises that the host is valid, and the visitor gets what it expects.
    unsafe { c::nd_health_charts(host, call, (&raw mut visit).cast()) }
}

/// Visits all hosts, also those that are away. Each is kept during its call.
pub fn each_node(mut visit: &mut dyn FnMut(Pinned<'_>)) {
    unsafe extern "C" fn call(
        context: *mut c_void,
        host: *mut c::RRDHOST,
        engine: *const c::Engine,
        _scratch: *mut c_void,
    ) {
        // SAFETY: the function below gave the visitor and does not use it meanwhile. C keeps the host, which has this engine,
        // during the call.
        unsafe {
            let visit = &mut *context.cast::<&mut dyn FnMut(Pinned<'_>)>();
            visit(Pinned::new(host, &(*engine).host));
        }
    }

    // SAFETY: the visitor gets what it expects.
    unsafe { c::nd_health_every_node(call, (&raw mut visit).cast()) }
}

type HostVisit<'a> = &'a mut dyn FnMut(*mut c::RRDHOST, &Host);

/// Visits the hosts that have alerts. Each is valid during its call.
fn each_host(mut visit: HostVisit<'_>) {
    unsafe extern "C" fn call(
        context: *mut c_void,
        host: *mut c::RRDHOST,
        engine: *const c::Engine,
        _scratch: *mut c_void,
    ) {
        // SAFETY: the function below gave the visitor and does not use it meanwhile. C keeps the host, which has this engine,
        // during the call.
        unsafe { (*context.cast::<HostVisit<'_>>())(host, &(*engine).host) }
    }

    // SAFETY: the visitor gets what it expects.
    unsafe { c::nd_health_hosts_in_use(call, (&raw mut visit).cast()) }
}
