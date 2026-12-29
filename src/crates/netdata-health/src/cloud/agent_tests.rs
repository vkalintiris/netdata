// SPDX-License-Identifier: GPL-3.0-or-later
//! What `-W alertqueuetest` of the Agent runs on a database in memory: the queues when an event comes at a moment that no scenario
//! can choose, writes that the database refuses, and when the queues are read at all.

use netdata_agent::Bytes;
use netdata_database::{
    health::queues::{Noted, Sent},
    meta::probe,
};
use netdata_health_engine::engine::Status;

use super::queues::{REAP_AGE, Which, note_sent, pass_on, reap, submit_entry};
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
        Test::id_of_a_node,
    ];
    for case in cases {
        test.clear();
        case(&test);
    }
    test.clear();
}

fn change(sql: &'static str) {
    assert!(probe::change(sql, &[]), "{sql}");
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
        let node = self.node();
        let is_done = probe::change(
            "INSERT INTO health_log (health_log_id, host_id, alarm_id, config_hash_id, name, chart, last_transition_id) \
             VALUES (?1, ?2, ?1, zeroblob(16), 'alert', 'chart', ?3)",
            &[&alert, node.id(), &transition],
        ) && probe::change(
            "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, transition_id, new_status, old_status, \
             when_key) VALUES (?1, ?2, ?1, ?3, ?4, 1, ?5)",
            &[&alert, &entry, &transition, &(status as i32), &clock()],
        );
        assert!(is_done, "an alert for a test");
    }

    /// Puts an event into the first queue, as a run before this one did: nobody is told.
    fn wait(&self, node: Pinned<'_>, alert: i64, entry: i64, status: Status, seconds: i64) {
        let sql = "INSERT INTO alert_queue (host_id, health_log_id, unique_id, alarm_id, status, date_scheduled) \
             VALUES (?1, ?2, ?3, ?2, ?4, ?5) \
             ON CONFLICT (host_id, health_log_id, alarm_id) DO UPDATE SET status = excluded.status, \
             unique_id = excluded.unique_id";
        let due = clock() + seconds;
        let is_done = probe::change(sql, &[node.id(), &alert, &entry, &(status as i32), &due]);
        assert!(is_done, "an event for a test");
    }

    /// The events in the first queue.
    fn waiting(&self, node: Pinned<'_>) -> Vec<i64> {
        self.events(
            node,
            "SELECT unique_id FROM alert_queue WHERE host_id = ? ORDER BY rowid",
        )
    }

    /// Those that are to be sent.
    fn submitted(&self) -> Vec<i64> {
        self.events(
            self.node(),
            "SELECT unique_id FROM aclk_queue WHERE host_id = ? ORDER BY sequence_id",
        )
    }

    fn events(&self, node: Pinned<'_>, sql: &'static str) -> Vec<i64> {
        let rows = probe::numbers(sql, &[node.id()]);
        rows.into_iter().map(|[number]| number).collect()
    }

    /// The first event that is to be sent.
    fn sent(&self) -> Sent {
        let sql = "SELECT sequence_id, unique_id, health_log_id FROM aclk_queue WHERE host_id = ? LIMIT 1";
        let rows = probe::numbers(sql, &[self.node().id()]);
        let [[place, number, row]] = rows[..] else {
            panic!("an event is in the queue");
        };
        Sent {
            place,
            number,
            version: 1,
            status: Status::Clear as i64,
            row,
        }
    }

    fn event_during_the_sending(&self) {
        submit_entry(self.node(), 1, 1001);
        let sent = self.sent();
        submit_entry(self.node(), 1, 1002);
        let newer = self.sent();
        self.check(
            "a newer event takes the place of the one that is being sent",
            newer.number == 1002 && newer.place == sent.place,
        );
        let noted = note_sent(self.node(), &sent);
        self.check(
            "an event that comes during the sending stays",
            noted == Ok(Noted::Replaced) && self.submitted() == [1002],
        );
        let noted = note_sent(self.node(), &newer);
        self.check(
            "an event goes when it is sent",
            noted == Ok(Noted::Gone) && self.submitted().is_empty(),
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
        let most = i64::from(MOST_EVENTS);
        let count = most + 7;
        for alert in 1..=count {
            self.alert(alert, 5000 + alert, Status::Warning);
            submit_entry(self.node(), alert, 5000 + alert);
        }
        let mut read = Vec::new();
        let _ = meta::of_agent().and_then(|it| {
            it.submitted_events(self.node().id(), MOST_EVENTS, |sent, _| {
                read.push(sent.number)
            })
        });
        self.check(
            "one batch of events is sent at once, the oldest first",
            read.into_iter().eq(5001..=5000 + most),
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

    fn id_of_a_node(&self) {
        self.check(
            "a node has the id that its parent gave it",
            Uuid::try_parse_ascii(&Known::of(&self.host).id).is_ok(),
        );
    }
}
