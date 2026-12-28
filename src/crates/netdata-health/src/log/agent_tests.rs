// SPDX-License-Identifier: GPL-3.0-or-later
//! What `-W alertqueuetest` of the Agent runs on a database in memory: saves in an order that no scenario can choose, and
//! writes that the database refuses.

use std::sync::Barrier;

use netdata_health_engine::configuration::Identified;
use netdata_health_engine::log::Texts;
use netdata_health_engine::rule::Rule;

use super::*;
use crate::entry::{Host, clock};
use crate::interface::{self as c, Bytes};

const RETENTION: u32 = 3600;

struct Test {
    log: Arc<NodeLog>,
    of: Host,
    host: netdata_agent::Host,
    now: i64,
    report: unsafe extern "C" fn(name: Bytes, passed: bool),
}

/// Runs the cases on a host that is claimed and has no rows, and gives the name and the result of each to `report`.
///
/// # Safety
/// The host is valid, nothing else uses it, and `report` returns normally.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_saves(
    host: *mut c::RRDHOST,
    node: *const [u8; 16],
    report: unsafe extern "C" fn(name: Bytes, passed: bool),
) {
    // SAFETY: the caller follows the rules.
    let of = Host::new(NodeLog::new(unsafe { *node }));
    let test = Test {
        log: of.log.clone(),
        of,
        // SAFETY: the caller follows the rules.
        host: unsafe { netdata_agent::Host::lent(host) },
        now: clock(),
        report,
    };
    test.saves_out_of_order();
    test.detail_that_is_refused();
    test.one_transaction();
    test.last_sent();
    test.clean();
    test.saves_at_once();
    test.reload();
}

fn number(sql: &'static str, values: &[Value<'_>]) -> i64 {
    let mut number = 0;
    let _ = Statement::new(sql).run(values, |row| number = row.number(0));
    number
}

fn change(sql: &'static str) {
    assert!(Statement::new(sql).run_only(&[]).is_ok(), "{sql}");
}

impl Test {
    fn check(&self, name: &str, passed: bool) {
        // SAFETY: the name is valid for the call.
        unsafe { (self.report)(Bytes::of(name.as_bytes()), passed) }
    }

    fn node(&self) -> Pinned<'_> {
        // SAFETY: there are no alerts.
        unsafe { Pinned::new(&self.host, &self.of) }
    }

    /// The number of the event is that of the entry.
    fn entry(&self, alert: u32, number: u32, old_status: Status, status: Status) -> Entry {
        self.entry_with(alert, number, old_status, status, |_, _| {})
    }

    fn entry_with(
        &self,
        alert: u32,
        number: u32,
        old_status: Status,
        status: Status,
        change: impl FnOnce(&mut Event, &mut State),
    ) -> Entry {
        let mut event = Event {
            number,
            alert,
            event: number,
            global_id: 0,
            transition: Uuid::new_v4().into_bytes(),
            name: format!("alert{alert}").into_bytes().into(),
            chart: (*b"a.chart").into(),
            hash: [0; 16],
            when: self.now,
            old_status,
            status,
            old_value: 1.0,
            value: 2.0,
            duration: 0,
            raised_for: 0,
            delay: 0,
            due: self.now,
            last_repeat: 0,
            replaces: 0,
        };
        let texts = Texts {
            rule: Arc::new(Identified::from(Rule::default())),
            chart_name: format!("name{number}").into_bytes().into(),
            context: Box::default(),
            units: Box::default(),
            summary: Box::default(),
            info: Box::default(),
        };
        let mut state = State {
            texts: Some(Arc::new(texts)),
            ..State::default()
        };
        change(&mut event, &mut state);
        Entry::new(event, state)
    }

    fn save(&self, entry: &Entry) {
        self.log.try_save(Some(self.node()), entry);
    }

    /// The number of the latest transition of an alert, if the row of the alert has the name of the chart of then.
    fn latest(&self, alert: u32) -> i64 {
        let values = [Value::uuid(&self.log.node), Value::number(alert)];
        number(
            "SELECT hld.unique_id FROM health_log hl, health_log_detail hld WHERE hl.host_id = @host_id \
             AND hl.alarm_id = @alarm_id AND hld.transition_id = hl.last_transition_id \
             AND hl.chart_name = 'name' || hld.unique_id",
            &values,
        )
    }

    /// The entries and the statuses that wait for Netdata Cloud.
    fn queued(&self, alert: u32) -> Vec<(i64, i64)> {
        let sql = "SELECT unique_id, status FROM alert_queue WHERE host_id = @host_id AND alarm_id = @alarm_id";
        let values = [Value::uuid(&self.log.node), Value::number(alert)];
        let mut rows = Vec::new();
        let _ = Statement::new(sql).run(&values, |row| rows.push((row.number(0), row.number(1))));
        rows
    }

    fn details(&self, alert: u32) -> i64 {
        let values = [Value::number(alert), Value::uuid(&self.log.node)];
        number(
            "SELECT COUNT(*) FROM health_log_detail WHERE alarm_id = @alarm_id AND health_log_id IN \
             (SELECT health_log_id FROM health_log WHERE host_id = @host_id)",
            &values,
        )
    }

    /// An alert that is deleted and made again has three transitions in a second. METASYNC saves those of the end and of the
    /// beginning, health the others.
    fn saves_out_of_order(&self) {
        use Status::{Clear, Critical, Removed, Uninitialized, Warning};
        let raised = self.entry(1, 100, Uninitialized, Warning);
        let removed = self.entry(1, 101, Warning, Removed);
        let made = self.entry(1, 102, Removed, Uninitialized);
        let raised_again = self.entry(1, 103, Uninitialized, Warning);
        for entry in [&raised, &made, &raised_again, &removed] {
            self.save(entry);
        }
        self.check(
            "an older transition that is saved last does not become the latest",
            self.latest(1) == 103 && self.details(1) == 4,
        );
        self.check(
            "Cloud gets the newest transition",
            self.queued(1) == [(103, Warning as i64)],
        );

        self.save(&self.entry(2, 202, Uninitialized, Clear));
        change("DELETE FROM alert_queue WHERE alarm_id = 2");
        self.save(&self.entry(2, 201, Clear, Removed));
        self.check(
            "an older transition is not queued after the newer one was sent",
            self.latest(2) == 202 && self.queued(2).is_empty(),
        );

        self.save(&self.entry(3, 301, Uninitialized, Clear));
        let first = self.latest(3);
        self.save(&self.entry(3, 302, Clear, Critical));
        self.check(
            "saves in order move the latest transition forward",
            (first, self.latest(3)) == (301, 302) && self.queued(3) == [(302, Critical as i64)],
        );
    }

    fn detail_that_is_refused(&self) {
        self.save(&self.entry(4, 401, Status::Uninitialized, Status::Clear));
        change(
            "CREATE TRIGGER refuse BEFORE INSERT ON health_log_detail WHEN NEW.unique_id IN (402, 501) \
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
        );
        let lost = self.entry(4, 402, Status::Clear, Status::Warning);
        self.save(&lost);
        // an alert that never has a transition
        self.save(&self.entry(5, 501, Status::Uninitialized, Status::Clear));
        change("DROP TRIGGER refuse");
        self.check(
            "a transition that is refused is neither the latest nor queued",
            self.latest(4) == 401 && self.queued(4) == [(401, Status::Clear as i64)],
        );
        self.check(
            "it is not taken for saved, and is saved with the next change",
            lost.flags() & flags::SAVED == 0 && {
                self.save(&lost);
                self.latest(4) == 402
            },
        );
    }

    /// Netdata Cloud is told of what is in the tables: a crash leaves both or none.
    fn one_transaction(&self) {
        change(
            "CREATE TRIGGER undo BEFORE INSERT ON alert_queue WHEN NEW.alarm_id = 12 \
             BEGIN SELECT RAISE(ROLLBACK, 'undone by the test'); END",
        );
        self.save(&self.entry(12, 1201, Status::Uninitialized, Status::Clear));
        change("DROP TRIGGER undo");
        self.check(
            "a transition and its place in the queue of Cloud are one transaction",
            self.details(12) == 0 && self.queued(12).is_empty(),
        );
    }

    /// A CLEAR is only told when the message before said something else. The entry itself may have been told by the time.
    fn last_sent(&self) {
        let sent = |number, old_status, status| {
            self.entry_with(13, number, old_status, status, |_, state| {
                state.flags |= flags::PROCESSED | flags::EXEC_RUN;
            })
        };
        let first = sent(1301, Status::Clear, Status::Warning);
        let not_sent = self.entry(13, 1302, Status::Warning, Status::Critical);
        let last = sent(1303, Status::Critical, Status::Clear);
        for entry in [&first, &not_sent, &last] {
            self.save(entry);
        }
        self.check(
            "the last message is one that was sent, and not that of the entry itself",
            self.log.last_sent(&last) == Ok(Some(Status::Warning))
                && self.log.last_sent(&first) == Ok(Some(Status::Clear))
                && self
                    .log
                    .last_sent(&self.entry(14, 1401, Status::Clear, Status::Warning))
                    == Ok(None),
        );
    }

    fn clean(&self) {
        let old = self.now - 2 * i64::from(RETENTION);
        let entry = |alert, number, updated_by, last_repeat| {
            self.entry_with(
                alert,
                number,
                Status::Clear,
                Status::Warning,
                |event, state| {
                    event.when = old;
                    event.last_repeat = last_repeat;
                    state.updated_by = updated_by;
                },
            )
        };
        self.save(&entry(6, 601, 602, 0));
        self.save(&entry(6, 602, 0, 0));
        // two reminders of a raised alert: nothing updates them, and the later one is its latest
        self.save(&entry(8, 801, 0, 0));
        self.save(&entry(8, 802, 0, old));
        self.save(&entry(8, 803, 0, old));
        let before = (self.details(6), self.details(8));
        clean(&self.log.node, &self.log, 0);
        self.check(
            "nothing of a node with an unknown retention is deleted",
            (self.details(6), self.details(8)) == before,
        );
        clean(&self.log.node, &self.log, RETENTION);
        self.check(
            "an alert without a latest transition does not stop the clean-up",
            self.details(6) == 1 && self.latest(6) == 602,
        );
        self.check(
            "an old reminder is deleted, the first message and the last reminder stay",
            self.details(8) == 2 && self.latest(8) == 803,
        );
    }

    /// METASYNC saves an event while health has decided its message. The saves overlap often, not always.
    fn saves_at_once(&self) {
        struct Shared<'a>(&'a Test);

        // SAFETY: the host is only read, and the rest of the test may be shared.
        unsafe impl Sync for Shared<'_> {}

        impl Shared<'_> {
            fn save(&self, entry: &Entry) {
                self.0.save(entry);
            }
        }

        let shared = &Shared(self);
        let is_right = |round: u32| {
            let entry = &self.entry(7, 7000 + round, Status::Clear, Status::Warning);
            let start = &Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    start.wait();
                    shared.save(entry);
                });
                scope.spawn(move || {
                    start.wait();
                    entry.change(|state| {
                        state.sent_at = 5;
                        state.exit_code = 3;
                        state.flags |= flags::PROCESSED | flags::EXEC_RUN;
                    });
                    shared.save(entry);
                });
            });
            let values = [
                Value::uuid(&entry.event.transition),
                Value::number(entry.flags()),
            ];
            let sql = "SELECT COUNT(*), SUM(flags = @flags AND exec_run_timestamp = 5 AND exec_code = 3) \
                       FROM health_log_detail WHERE transition_id = @transition_id";
            // the parameters have the order in which the statement names them
            let [transition, flags] = values;
            let mut rows = (0, 0);
            let _ = Statement::new(sql).run(&[flags, transition], |row| {
                rows = (row.number(0), row.number(1))
            });
            rows == (1, 1)
        };
        let right = (0..200).filter(|round| is_right(*round)).count();
        self.check(
            "an entry that two threads save at once has one row, with what it was in the end",
            right == 200 && self.queued(7) == [(7199, Status::Warning as i64)],
        );
    }

    /// The Agent ended while a script ran.
    fn reload(&self) {
        change("INSERT OR IGNORE INTO alert_hash (hash_id) VALUES (zeroblob(16))");
        let running = flags::PROCESSED | flags::EXEC_RUN | flags::EXEC_IN_PROGRESS;
        let set = |_: &mut Event, state: &mut State| state.flags = running;
        self.save(&self.entry_with(9, 9001, Status::Clear, Status::Warning, set));
        // the Agent ended before it saved what replaces the last transition of an alert
        for (alert, flags) in [
            (10, flags::PROCESSED),
            (11, flags::PROCESSED | flags::UPDATED),
        ] {
            let set = |event: &mut Event, state: &mut State| {
                event.when = self.now - 2 * i64::from(RETENTION);
                state.flags = flags;
            };
            self.save(&self.entry_with(alert, alert * 1000, Status::Clear, Status::Removed, set));
        }
        self.log.load(self.node(), b"test", RETENTION);
        let find = |alert| {
            let entries = self.log.entries().into_iter();
            entries
                .filter(|entry| entry.event.alert == alert)
                .collect::<Vec<_>>()
        };
        self.check(
            "an old transition that was replaced is not kept after a start, the last one of an alert is",
            find(10).len() == 1 && find(11).is_empty() && self.details(11) == 1,
        );
        let loaded = find(9);
        let [entry] = &loaded[..] else {
            self.check("an alert that was there at the end is loaded once", false);
            return;
        };
        self.check(
            "an alert that was there at the end is loaded as removed, and no script of it runs",
            entry.event.status == Status::Removed
                && entry.flags() & flags::EXEC_RUN != 0
                && entry.flags() & flags::EXEC_IN_PROGRESS == 0,
        );
        entry.set(flags::UPDATED);
        let later = self.now + 2 * i64::from(RETENTION);
        lock(&self.log.log).forget_old(later, RETENTION.into());
        let is_kept_in_use = find(9).len() == 1;
        drop(loaded);
        lock(&self.log.log).forget_old(later, RETENTION.into());
        self.check(
            "an old entry that was replaced goes once nobody uses it",
            is_kept_in_use && find(9).is_empty(),
        );
    }
}
