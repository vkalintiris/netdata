// SPDX-License-Identifier: GPL-3.0-or-later
//! The health thread goes over all hosts, again and again. Here is also what is done to all of them when the rules change.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use nd_model::{ChartFlags, Host, HostPin};
use nd_query::Evaluator;

use crate::Health;
use crate::clock::Watch;
use crate::host::Pinned;
use crate::life::Changes;
use crate::sql::Refused;

/// What the model notes at a chart for the next round.
const NEW: ChartFlags = ChartFlags::PENDING_HEALTH_INITIALIZATION;
const RELABELED: ChartFlags = ChartFlags::PENDING_LABEL_RECHECK;

/// What the health thread keeps from one round to the next.
#[derive(Default)]
pub struct Rounds {
    evaluator: Evaluator,
    pub(crate) watch: Watch,
    is_silence_logged: bool,
    /// When the next one is: the time of day, and the same by the clock that does not step, in microseconds.
    next: (i64, u64),
}

struct Round<'a> {
    health: &'a Health,
    /// By the clock of the engine, as `next`.
    now: i64,
    /// When the next one is.
    next: i64,
    /// The computer has slept since the last one.
    has_slept: bool,
}

impl Health {
    /// The health thread runs this until [`stop`](Self::stop). It has no alerts to evaluate when `netdata.conf` says so, but it still
    /// counts rounds and empties the queue to Cloud.
    pub fn run(&self) {
        let mut rounds = Rounds::default();
        while self.is_running() {
            self.round(&mut rounds);
            while self.is_running() && !self.is_next_due(&rounds) {
                self.sleep(self.idle());
            }
        }
        self.stop_messages();
        self.save_waiting();
        self.save_refused();
    }

    /// Whether it is time for the next round. A clock that was set back does not put it off.
    pub fn is_next_due(&self, rounds: &Rounds) -> bool {
        let (next, deadline) = rounds.next;
        self.clock() >= next || self.clock.monotonic_us() >= deadline
    }

    /// Looks after the scripts, and saves what others did to the alerts. Returns when to come again.
    pub fn idle(&self) -> Duration {
        let pause = self.tend();
        self.save_waiting();
        pause
    }

    /// Goes over all hosts once. Returns when the next round is due. One thread at a time calls it.
    pub fn round(&self, rounds: &mut Rounds) -> i64 {
        let start = self.clock.monotonic_us();
        let jump = rounds.watch.look(&*self.clock);
        if jump.step < 0 {
            tracing::info!(
                priority = "notice",
                "The clock was set back by {} seconds. The alerts go on as if it was not.",
                -jump.step
            );
        }
        if jump.step != 0 {
            self.engine_time.follow(jump.step, self.clock());
        }
        let now = self.engine_clock();
        let mut round = Round {
            health: self,
            now,
            next: now.saturating_add(self.settings.round_every.into()),
            has_slept: jump.has_slept,
        };
        if round.has_slept {
            if let Some(others) = self.others() {
                others.pause();
            }
            self.after_sleep();
        }
        if !rounds.is_silence_logged && self.are_all_disabled() {
            rounds.is_silence_logged = true;
            tracing::debug!(
                "Skipping health checks, because all alarms are disabled via API command."
            );
        }

        self.round.fetch_add(1, Ordering::Relaxed);
        self.save_waiting();
        for host in self.hosts().map(|hosts| hosts.all()).unwrap_or_default() {
            if !self.is_running() {
                break;
            }
            // for the whole turn, which waits for messages with no lock held
            if let Some(host) = host.pin() {
                self.with_node(&host, |node| round.turn(node, &mut rounds.evaluator));
            }
            self.tend();
        }
        let pause = round.next.saturating_sub(now).max(0) as u64;
        let deadline = start.saturating_add(pause.saturating_mul(1_000_000));
        let next = self.engine_time.time_of_day(round.next);
        rounds.next = (next, deadline);
        next
    }

    fn after_sleep(&self) {
        let pause = self.settings.pause_after_sleep;
        tracing::info!(
            priority = "notice",
            "Postponing alarm checks for {pause} seconds, because it seems that the system was just resumed from suspension."
        );
        if let Some(own) = self.hosts().and_then(|hosts| hosts.localhost()) {
            self.cloud.tell_state(&own, Duration::from_millis(10));
        }
    }

    /// The rules were read again: the alerts of all hosts are made anew.
    pub(crate) fn make_all_anew(&self) {
        self.each_in_use(|node| {
            if node.of.life.is_in_use() {
                node.make_anew(|| true);
            }
        });
    }

    /// The rules of one name were changed: the alerts with this name are made anew.
    pub(crate) fn renew(&self, name: &[u8]) {
        self.each_in_use(|node| {
            node.detach_name(name);
            if node.of.life.is_in_use() {
                for chart in node.host.charts() {
                    node.attach(&chart, Some(name));
                }
            }
        });
    }

    /// Visits all hosts, also those that are away. Each is kept during its call.
    pub(crate) fn each_node(&self, mut visit: impl FnMut(Pinned<'_>)) {
        for host in self.hosts().map(|hosts| hosts.all()).unwrap_or_default() {
            if let Some(host) = host.pin() {
                self.with_node(&host, &mut visit);
            }
        }
    }

    /// Visits the hosts that have alerts. Each is kept during its call.
    fn each_in_use(&self, mut visit: impl FnMut(Pinned<'_>)) {
        for host in self.hosts().map(|hosts| hosts.all()).unwrap_or_default() {
            if let Some(host) = self.pin_in_use(&host) {
                self.with_node(&host, &mut visit);
            }
        }
    }

    /// `None` if the host is gone or has no alerts.
    fn pin_in_use(&self, host: &Arc<Host>) -> Option<HostPin> {
        let of = self.of_host(host);
        // one that is closed has none, and who removes it may wait for Netdata Cloud
        while of.is_open() && of.life.is_in_use() {
            if let Some(pin) = host.pin() {
                return Some(pin);
            }
            // somebody tries to remove the host: it either goes or stays, and then it needs the change
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }
}

impl Round<'_> {
    fn turn(&mut self, node: Pinned<'_>, evaluator: &mut Evaluator) {
        // a known host can become virtual without a change that somebody is told of
        if node.host.is_virtual() && !node.of.life.is_on() {
            self.health.switch(node.host, true);
        }
        if !node.is_evaluated() {
            node.look_while_away();
            return;
        }
        if !self.prepare(node) {
            return;
        }
        // Those of the alerts that were just made. The rows of an alert are written in their order then.
        if node.of.log.is_waiting() {
            self.health.save_waiting();
        }
        if let Some(next) = node.pass(self.now, evaluator) {
            self.next = self.next.min(next);
        }
        if !self.health.is_running() || !node.may_go_on() {
            return;
        }

        let log = &node.of.log;
        log.forget_finished(self.health.clock());
        // the snapshot for Cloud is made from the tables, which have to be complete
        if log.is_waiting() {
            self.health.save_waiting();
        }
        if !log.is_waiting() {
            node.after_pass();
        }
    }

    /// All before the evaluation. Returns false if there is none now.
    fn prepare(&self, node: Pinned<'_>) -> bool {
        let life = &node.of.life;
        life.see(self.health.round.load(Ordering::Relaxed));
        // without its log a host would begin with new alerts
        if !life.has_begun() && (self.health.busy.is_for_now() || node.begin().is_err()) {
            return false;
        }
        node.take_changes();

        let name = node.name();
        if self.has_slept {
            let pause = self.health.settings.pause_after_sleep;
            life.postpone(self.now.saturating_add(pause.into()));
            tracing::debug!("[{name}]: Postponing health checks for {pause} seconds.");
        }
        let until = life.postponed_until();
        if until != 0 {
            if self.now < until || !life.resume(until) {
                return false;
            }
            tracing::debug!("[{name}]: Resuming health checks after delay.");
        }
        !node.waits_for_snapshot()
    }
}

impl Pinned<'_> {
    /// Reads the log of the host, and makes its first alerts. `Err` if the database does not give the log yet.
    fn begin(self) -> Result<(), Refused> {
        let life = &self.of.life;
        self.load_log(life.take_settings(self.health.settings.log_retention))?;
        self.begin_labels();
        #[cfg(test)]
        self.health.probe.begin(self);
        life.begin();
        if life.is_on() {
            self.make_anew(|| self.health.is_running());
        }
        Ok(())
    }

    /// Gives alerts to the charts that are new or have changed.
    fn take_changes(self) {
        let changes = self.of.life.take_changes();
        if changes.is_none() {
            return;
        }
        let is_host_relabeled = changes.has(Changes::LABELS);
        for chart in self.host.charts() {
            let flags = chart.flags();
            if !is_host_relabeled && !flags.intersects(NEW | RELABELED) {
                continue;
            }
            let flags = chart.clear_flags(NEW | RELABELED);
            if is_host_relabeled || flags.contains(RELABELED) {
                self.detach_chart(&chart);
            }
            self.attach(&chart, None);
            if !self.health.is_running() {
                break;
            }
        }
    }

    /// Deletes all alerts of a host, and makes those of the rules in use, chart by chart as long as `goes_on`.
    fn make_anew(self, goes_on: impl Fn() -> bool) {
        self.detach_all(false);
        // what the log knows about them is over
        self.of.log.supersede();
        for chart in self.host.charts() {
            if !goes_on() {
                break;
            }
            // before its labels are read: what is noted until now needs no second look
            chart.clear_flags(NEW | RELABELED);
            // one that a changed chart got meanwhile
            self.detach_chart(&chart);
            self.attach(&chart, None);
        }
    }
}
