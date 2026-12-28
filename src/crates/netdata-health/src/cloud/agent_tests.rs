// SPDX-License-Identifier: GPL-3.0-or-later
//! What `-W alertqueuetest` of the Agent runs on a database in memory: the queues when an event comes at a moment that no scenario
//! can choose, writes that the database refuses, and when the queues are read at all.

use netdata_agent::Bytes;
use netdata_agent::sql::{KeptStatements, Prepared, Row, SqlError};
use netdata_health_engine::engine::Status;

use super::queues::{REAP_AGE, Sent, Tables, Which, pass_on, reap, submit_entry};
use super::*;
use crate::log::NodeLog;

struct Test {
    of: Host,
    host: netdata_agent::Host,
    /// Cloud does not know this one.
    of_unknown: Host,
    unknown: netdata_agent::Host,
    report: unsafe extern "C" fn(name: Bytes, passed: bool),
}

/// Runs the cases on two hosts, of which Cloud knows the first one, and gives the name and the result of each to `report`. Changes all
/// rows of the tables.
///
/// # Safety
/// The hosts are valid with their ids, nothing else uses them or the database, and `report` returns normally.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_cloud(
    host: *mut c::RRDHOST,
    node: *const [u8; 16],
    unknown: *mut c::RRDHOST,
    unknown_node: *const [u8; 16],
    report: unsafe extern "C" fn(name: Bytes, passed: bool),
) {
    // SAFETY: the caller follows the rules.
    let (node, unknown_node) = unsafe { (*node, *unknown_node) };
    // SAFETY: the same.
    let (host, unknown) = unsafe {
        let [host, unknown] = [host, unknown].map(|host| netdata_agent::Host::lent(host));
        (host, unknown)
    };
    let test = Test {
        of: Host::new(NodeLog::new(node)),
        host,
        of_unknown: Host::new(NodeLog::new(unknown_node)),
        unknown,
        report,
    };
    let cases = [
        Test::event_during_the_sending,
        Test::event_during_the_reading,
        Test::two_readers,
        Test::status_that_cloud_knows,
        Test::events_that_can_never_be_sent,
        Test::one_batch,
        Test::reads_only_when_due,
        Test::row_that_stays,
        Test::event_that_is_refused,
        Test::values_of_tables,
        Test::statement_in_its_own_rows,
        Test::id_of_a_node,
    ];
    for case in cases {
        test.clear();
        case(&test);
    }
    test.clear();
}

fn change(sql: &'static str) {
    assert!(Statement::new(sql).run_only(&[]).is_ok(), "{sql}");
}

impl Test {
    fn check(&self, name: &str, passed: bool) {
        // SAFETY: the name is valid for the call.
        unsafe { (self.report)(Bytes::of(name.as_bytes()), passed) }
    }

    fn clear(&self) {
        for sql in [
            "DELETE FROM alert_queue",
            "DELETE FROM aclk_queue",
            "DELETE FROM alert_version",
            "DELETE FROM health_log_detail",
            "DELETE FROM health_log",
            "DELETE FROM alert_hash",
        ] {
            change(sql);
        }
        for of in [&self.of, &self.of_unknown] {
            *of.cloud.state() = State::default();
        }
    }

    fn node(&self) -> Pinned<'_> {
        // SAFETY: there are no alerts.
        unsafe { Pinned::new(&self.host, &self.of) }
    }

    fn unknown(&self) -> Pinned<'_> {
        // SAFETY: the same.
        unsafe { Pinned::new(&self.unknown, &self.of_unknown) }
    }

    /// An alert with an event, whose row has the number `alert`.
    fn alert(&self, alert: i64, entry: i64, status: Status) {
        change(
            "INSERT OR IGNORE INTO alert_hash (hash_id, warn) VALUES (zeroblob(16), '$this > 1')",
        );
        let transition = Uuid::new_v4().into_bytes();
        let row = [
            Value::number(alert),
            Value::uuid(self.node().id()),
            Value::uuid(&transition),
        ];
        let detail = [
            Value::number(alert),
            Value::number(entry),
            Value::uuid(&transition),
            Value::number(status as i32),
        ];
        let is_done = Statement::new(
            "INSERT INTO health_log (health_log_id, host_id, alarm_id, config_hash_id, name, chart, last_transition_id) \
             VALUES (@id, @host_id, @id, zeroblob(16), 'alert', 'chart', @transition)",
        )
        .run_only(&row)
        .is_ok()
            && Statement::new(
                "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, transition_id, new_status, old_status, \
                 when_key) VALUES (@id, @entry, @id, @transition, @status, 1, UNIXEPOCH())",
            )
            .run_only(&detail)
            .is_ok();
        assert!(is_done, "an alert for a test");
    }

    /// Puts an event into the first queue, as a run before this one did: nobody is told.
    fn wait(&self, node: Pinned<'_>, alert: i64, entry: i64, status: Status, seconds: i64) {
        let sql = "INSERT INTO alert_queue (host_id, health_log_id, unique_id, alarm_id, status, date_scheduled) \
             VALUES (@host_id, @health_log_id, @unique_id, @health_log_id, @status, UNIXEPOCH() + @seconds) \
             ON CONFLICT (host_id, health_log_id, alarm_id) DO UPDATE SET status = excluded.status, \
             unique_id = excluded.unique_id";
        let values = [
            Value::uuid(node.id()),
            Value::number(alert),
            Value::number(entry),
            Value::number(status as i32),
            Value::number(seconds),
        ];
        let is_done = Statement::new(sql).run_only(&values);
        assert!(is_done.is_ok(), "an event for a test");
    }

    /// The events in the first queue.
    fn waiting(&self, node: Pinned<'_>) -> Vec<i64> {
        self.events(
            node,
            "SELECT unique_id FROM alert_queue WHERE host_id = @host_id ORDER BY rowid",
        )
    }

    /// Those that are to be sent.
    fn submitted(&self) -> Vec<i64> {
        self.events(
            self.node(),
            "SELECT unique_id FROM aclk_queue WHERE host_id = @host_id ORDER BY sequence_id",
        )
    }

    fn events(&self, node: Pinned<'_>, sql: &'static str) -> Vec<i64> {
        let mut events = Vec::new();
        let _ =
            Statement::new(sql).run(&[Value::uuid(node.id())], |row| events.push(row.number(0)));
        events
    }

    /// The first event that is to be sent.
    fn sent(&self) -> Sent {
        let mut sent = None;
        let sql = "SELECT sequence_id, unique_id, health_log_id FROM aclk_queue WHERE host_id = @host_id LIMIT 1";
        let _ = Statement::new(sql).run(&[Value::uuid(self.node().id())], |row| {
            sent = Some(Sent {
                place: row.number(0),
                entry: row.number(1),
                version: 1,
                status: Status::Clear as i32,
                alert_row: row.number(2),
            });
        });
        sent.expect("an event in the queue")
    }

    fn event_during_the_sending(&self) {
        submit_entry(self.node(), 1, 1001);
        let sent = self.sent();
        submit_entry(self.node(), 1, 1002);
        let newer = self.sent();
        self.check(
            "a newer event takes the place of the one that is being sent",
            newer.entry == 1002 && newer.place == sent.place,
        );
        let tables = Tables::new();
        let is_gone = tables.take_off(self.node(), &sent);
        self.check(
            "an event that comes during the sending stays",
            !is_gone && self.submitted() == [1002],
        );
        let is_gone = tables.take_off(self.node(), &newer);
        self.check(
            "an event goes when it is sent",
            is_gone && self.submitted().is_empty(),
        );
    }

    /// The trigger is the other thread: it comes after the event was read, and before its row is deleted.
    fn event_during_the_reading(&self) {
        self.wait(self.node(), 7, 3001, Status::Warning, 0);
        change(
            "CREATE TRIGGER newer AFTER INSERT ON aclk_queue \
             BEGIN UPDATE alert_queue SET unique_id = 3002, status = 4; END",
        );
        pass_on(self.node(), Which::All);
        change("DROP TRIGGER newer");
        self.check(
            "an event that comes while the first queue is read stays",
            self.submitted() == [3001] && self.waiting(self.node()) == [3002],
        );
        self.check(
            "and is due",
            pass_on(self.node(), Which::All)
                && self.submitted() == [3002]
                && self.waiting(self.node()).is_empty(),
        );
    }

    /// The trigger is the other reader: after this one has read all events, it submits a newer one of the second alert.
    fn two_readers(&self) {
        self.wait(self.node(), 8, 3003, Status::Warning, 0);
        self.wait(self.node(), 9, 3004, Status::Warning, 0);
        change(
            "CREATE TRIGGER other AFTER INSERT ON aclk_queue WHEN NEW.health_log_id = 8 BEGIN \
             DELETE FROM alert_queue WHERE unique_id = 3004; \
             INSERT INTO aclk_queue (host_id, health_log_id, unique_id) VALUES (NEW.host_id, 9, 3005); END",
        );
        pass_on(self.node(), Which::All);
        change("DROP TRIGGER other");
        self.check(
            "an older event does not take the place of a newer one that another thread submitted",
            self.submitted() == [3003, 3005],
        );
        // the trigger is not for a row that is replaced
        change("DELETE FROM aclk_queue");
        self.wait(self.node(), 8, 3006, Status::Warning, 0);
        self.wait(self.node(), 9, 3007, Status::Warning, 0);
        self.node().of.cloud.lower_due(0);
        change(
            "CREATE TRIGGER other AFTER INSERT ON aclk_queue WHEN NEW.health_log_id = 8 BEGIN \
             UPDATE alert_queue SET unique_id = 3008, date_scheduled = UNIXEPOCH() + 1000 WHERE unique_id = 3007; END",
        );
        pass_on(self.node(), Which::All);
        change("DROP TRIGGER other");
        self.check(
            "an event is not submitted early because it took the place of one that was due",
            self.submitted() == [3006],
        );
    }

    fn status_that_cloud_knows(&self) {
        let pass = |entry, status| {
            self.wait(self.node(), 1, entry, status, 0);
            self.node().of.cloud.lower_due(0);
            pass_on(self.node(), Which::All)
        };
        change(
            "INSERT INTO alert_version (health_log_id, unique_id, status, version) VALUES (1, 1002, 1, 1)",
        );
        self.check(
            "a status that Cloud knows is not sent",
            !pass(1003, Status::Clear) && self.submitted().is_empty(),
        );
        // it is raised and clears again before anything can be sent
        let is_queued = pass(1004, Status::Warning) && pass(1005, Status::Clear);
        self.check(
            "a raise that was not sent is replaced by the clear",
            is_queued && self.submitted() == [1005],
        );
    }

    fn events_that_can_never_be_sent(&self) {
        submit_entry(self.node(), 1, 2001);
        self.alert(2, 2002, Status::Warning);
        submit_entry(self.node(), 2, 2002);
        self.check(
            "an event whose alert is gone stays while it is new",
            reap(REAP_AGE) == Some(0) && self.submitted() == [2001, 2002],
        );
        change("UPDATE aclk_queue SET date_created = UNIXEPOCH() - 7200");
        self.check(
            "later it goes, and one that only waits stays",
            reap(REAP_AGE) == Some(1) && self.submitted() == [2002],
        );
    }

    fn one_batch(&self) {
        const MOST: usize = most_events!();
        let count = MOST as i64 + 7;
        for alert in 1..=count {
            self.alert(alert, 5000 + alert, Status::Warning);
            submit_entry(self.node(), alert, 5000 + alert as u32);
        }
        let mut read = Vec::new();
        let _ = messages::SUBMITTED.run(&[Value::uuid(self.node().id())], |row| {
            read.push(row.number(0));
        });
        self.check(
            "one batch of events is sent at once, the oldest first",
            read.into_iter().eq(5001..=5000 + MOST as i64),
        );
        let may_have_more = queues::take_as_sent(self.node());
        self.check(
            "all batches are taken as sent",
            !may_have_more && self.submitted().is_empty(),
        );
    }

    fn reads_only_when_due(&self) {
        let node = self.unknown();
        let due = || node.of.cloud.state().due;
        let pass = || pass_on(node, Which::All);

        self.wait(node, 11, 4001, Status::Warning, 0);
        pass();
        self.check(
            "the queue is read once after a start",
            self.waiting(node).is_empty() && due() == i64::MAX,
        );
        self.wait(node, 12, 4002, Status::Warning, 0);
        pass();
        self.check(
            "it is not read when nothing can be due",
            self.waiting(node) == [4002],
        );
        let now = clock();
        self.wait(node, 13, 4003, Status::Warning, 600);
        node.of.cloud.lower_due(now + 600);
        node.of.cloud.lower_due(now);
        pass();
        self.check(
            "what is due goes, and the next one says when the queue is read again",
            self.waiting(node) == [4003] && (now + 600..i64::MAX).contains(&due()),
        );
        self.wait(node, 14, 4004, Status::Warning, 0);
        pass();
        self.check(
            "it is not read before that",
            self.waiting(node) == [4003, 4004],
        );
    }

    fn row_that_stays(&self) {
        let node = self.unknown();
        change("CREATE TRIGGER keep BEFORE DELETE ON alert_queue BEGIN SELECT RAISE(IGNORE); END");
        self.wait(node, 15, 4005, Status::Warning, 0);
        pass_on(node, Which::All);
        change("DROP TRIGGER keep");
        self.check(
            "a row that could not be deleted is still due",
            self.waiting(node) == [4005] && node.of.cloud.state().due <= clock(),
        );
        pass_on(node, Which::All);
        self.check(
            "and goes the next time",
            self.waiting(node).is_empty() && node.of.cloud.state().due == i64::MAX,
        );
    }

    fn event_that_is_refused(&self) {
        let node = self.node();
        change(
            "CREATE TRIGGER refuse BEFORE INSERT ON aclk_queue \
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
        );
        self.wait(node, 16, 4006, Status::Warning, 0);
        let now = clock();
        let is_queued = pass_on(node, Which::All);
        change("DROP TRIGGER refuse");
        let due = node.of.cloud.state().due;
        self.check(
            "an event that the database refuses stays, and is tried again some seconds later",
            !is_queued && self.waiting(node) == [4006] && (now + 1..=now + 11).contains(&due),
        );
        node.of.cloud.state().due = 0;
        self.check(
            "then it goes on",
            pass_on(node, Which::All)
                && self.waiting(node).is_empty()
                && self.submitted() == [4006],
        );
    }

    /// Protocol Buffers of other languages would write a -0.0, and ours do not.
    fn values_of_tables(&self) {
        let insert = Statement::new(
            "INSERT INTO health_log_detail (health_log_id, unique_id, new_value, old_value, info) \
             VALUES (-1, 1, @new_value, -0.0, 'a' || char(0) || 'b')",
        );
        let read =
            "SELECT new_value, old_value, info FROM health_log_detail WHERE health_log_id = -1";
        let (mut has_sign, mut text) = (true, Vec::new());
        let is_written = insert.run_only(&[Value::real(-0.0)]);
        let ok = is_written
            .and_then(|()| {
                Statement::new(read).run(&[], |row| {
                    has_sign = row.real(0).is_sign_negative() || row.real(1).is_sign_negative();
                    text = row.text(2).to_vec();
                })
            })
            .is_ok();
        self.check("a zero of the tables has no sign", ok && !has_sign);
        self.check("a text of the tables ends at a NUL", ok && text == b"a");
    }

    /// The rows of the first run would be lost, or read when they are gone.
    fn statement_in_its_own_rows(&self) {
        const TWO: Statement = Statement::often("SELECT 1 UNION ALL SELECT 2");

        let expected = [(1, 1), (1, 2), (2, 1), (2, 2)];
        type Visitor<'a> = &'a mut dyn FnMut(&Row<'_>);
        let all_twice = |run: &dyn Fn(Visitor<'_>) -> Result<(), SqlError>| {
            (0..2).all(|_| {
                let (mut rows, mut is_done) = (Vec::new(), true);
                let outer = run(&mut |outer| {
                    let inner = run(&mut |inner| rows.push((outer.number(0), inner.number(0))));
                    is_done &= inner.is_ok();
                });
                outer.is_ok() && is_done && rows == expected
            })
        };
        let prepared = Prepared::new(&TWO);
        let _kept = KeptStatements::new();
        self.check(
            "a statement can run for each of its own rows",
            all_twice(&|visit| TWO.run(&[], visit)) && all_twice(&|visit| prepared.run(&[], visit)),
        );
    }

    fn id_of_a_node(&self) {
        self.check(
            "a node has the id that its parent gave it",
            Uuid::try_parse_ascii(&Known::of(&self.host).id).is_ok(),
        );
    }
}
