// SPDX-License-Identifier: GPL-3.0-or-later
use super::{
    copies::{Again, Description, EndOfCopy, Heir, NewEvent},
    history::{Which, Whose},
    queues::{Due, Noted, Sent, Waiting},
    *,
};
use crate::{settings, turns::Turns};
use rusqlite::Connection;
use std::collections::HashSet;
use tempfile::TempDir;

/// As C makes them.
const TABLES: &str = "
    CREATE TABLE host(host_id BLOB PRIMARY KEY, hostname TEXT);
    CREATE TABLE chart(chart_id blob PRIMARY KEY, host_id blob, type text, id text);
    CREATE TABLE alert_hash(hash_id blob PRIMARY KEY, date_updated int, alarm text, template text,
        on_key text, class text, component text, type text, os text, hosts text, lookup text,
        every text, units text, calc text, families text, plugin text, module text, charts text, green text,
        red text, warn text, crit text, exec text, to_key text, info text, delay text, options text,
        repeat text, host_labels text, p_db_lookup_dimensions text, p_db_lookup_method text, p_db_lookup_options int,
        p_db_lookup_after int, p_db_lookup_before int, p_update_every int, source text, chart_labels text,
        summary text, time_group_condition INT, time_group_value DOUBLE, time_group_options text, dims_group INT,
        data_source INT, kind INT);
    CREATE TABLE health_log (health_log_id INTEGER PRIMARY KEY, host_id blob, alarm_id int,
        config_hash_id blob, name text, chart text, family text, recipient text, units text, exec text,
        chart_context text, last_transition_id blob, chart_name text, kind INT, UNIQUE (host_id, alarm_id));
    CREATE TABLE health_log_detail (health_log_id int, unique_id int, alarm_id int, alarm_event_id int,
        updated_by_id int, updates_id int, when_key int, duration int, non_clear_duration int,
        flags int, exec_run_timestamp int, delay_up_to_timestamp int,
        info text, exec_code int, new_status real, old_status real, delay int,
        new_value double, old_value double, last_repeat int, transition_id blob, global_id int, summary text);
    CREATE TABLE alert_queue (host_id BLOB, health_log_id INT, unique_id INT, alarm_id INT, status INT, date_scheduled INT,
        UNIQUE(host_id, health_log_id, alarm_id));
    CREATE TABLE alert_version (health_log_id INTEGER PRIMARY KEY, unique_id INT, status INT, version INT, date_submitted INT);
    CREATE TABLE aclk_queue (sequence_id INTEGER PRIMARY KEY, host_id blob, health_log_id INT,
        unique_id INT, date_created INT,  UNIQUE(host_id, health_log_id));
    CREATE TABLE alert_hash_cloud (hash_id BLOB PRIMARY KEY);
";

const NODE: [u8; 16] = [7; 16];
const OTHER_NODE: [u8; 16] = [8; 16];
const RULE: [u8; 16] = [9; 16];
const COPIES: i64 = 1 << 31;

const REMOVED: i64 = -2;
const CLEAR: i64 = 1;
const WARNING: i64 = 3;
const CRITICAL: i64 = 4;

struct Test {
    meta: Meta,
    /// The connection of C.
    of_c: Connection,
    _directory: TempDir,
}

impl Test {
    fn new() -> Self {
        settings::set_usual();
        let directory = TempDir::new().unwrap();
        let of_c = Connection::open(directory.path().join("netdata-meta.db")).unwrap();
        of_c.pragma_update(None, "journal_mode", "WAL").unwrap();
        of_c.execute_batch(TABLES).unwrap();
        let turns = Box::leak(Box::<Turns>::default());
        Self {
            meta: Meta::open(Some(directory.path()), turns),
            of_c,
            _directory: directory,
        }
    }

    fn with_rule() -> Self {
        let test = Self::new();
        let rule = Rule {
            id: RULE.into(),
            warning: Some(b"$this > 1"),
            ..Rule::default()
        };
        test.meta.store_rule(&rule, 1).unwrap();
        test
    }

    fn change(&self, sql: &str) {
        self.of_c.execute_batch(sql).unwrap();
    }

    fn rows<const N: usize>(&self, sql: &str) -> Vec<[i64; N]> {
        let mut statement = self.of_c.prepare(sql).unwrap();
        let read = |row: &Row<'_>| Ok(std::array::from_fn(|column| loose::integer(row, column)));
        let rows = statement.query_map([], read).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// Alert, event, status and time of what waits.
    fn waiting(&self) -> Vec<[i64; 4]> {
        self.rows(
            "SELECT alarm_id, unique_id, status, date_scheduled FROM alert_queue ORDER BY rowid",
        )
    }

    /// The events that are to be sent.
    fn submitted(&self) -> Vec<i64> {
        let rows = self.rows("SELECT unique_id FROM aclk_queue ORDER BY sequence_id");
        rows.into_iter().map(|[number]| number).collect()
    }

    fn numbers(&self) -> Vec<i64> {
        let rows = self.rows("SELECT unique_id FROM health_log_detail ORDER BY unique_id");
        rows.into_iter().map(|[number]| number).collect()
    }

    fn store(&self, event: &Event<'_>, due_s: Option<i64>) {
        assert_eq!(self.meta.store_event(&NODE, event, due_s), Ok(()));
    }

    fn sent(&self) -> Vec<Sent> {
        let mut events = Vec::new();
        let read = |sent: &Sent, _: &Event<'_>| events.push(*sent);
        self.meta.submitted_events(&NODE, 50, read).unwrap();
        events
    }
}

fn id(number: i64) -> [u8; 16] {
    u128::try_from(number).unwrap().to_be_bytes()
}

/// An event whose number says the most.
fn event(alert: i64, number: i64, status: i64) -> Event<'static> {
    Event {
        alert,
        rule: RULE.into(),
        name: Some(b"name"),
        chart: Some(b"system.cpu"),
        number,
        of_alert: number % 100,
        when_s: number,
        status,
        old_status: CLEAR,
        transition: id(number).into(),
        global: number * 1_000_000,
        ..Event::default()
    }
}

#[test]
fn an_event_comes_back_as_it_was_stored() {
    let test = Test::new();
    let rule = Rule {
        id: RULE.into(),
        source: Some(b"line=1"),
        class: Some(b"class"),
        component: Some(b"component"),
        kind: Some(b"type"),
        ..Rule::default()
    };
    test.meta.store_rule(&rule, 1).unwrap();
    let stored = Event {
        node: Id::None,
        alert: 1,
        rule: RULE.into(),
        name: Some(b"\xffname"),
        chart: Some(b"chart"),
        chart_name: Some(b"name of chart"),
        context: Some(b"context"),
        exec: Some(b"exec"),
        recipient: Some(b"recipient"),
        units: Some(b"units"),
        number: 2,
        of_alert: 3,
        replaced_by: 4,
        replaces: 5,
        when_s: 6,
        duration_s: 7,
        raised_for_s: 8,
        flags: 9,
        sent_s: 10,
        due_s: 11,
        info: Some(b"info"),
        exit_code: -12,
        status: 13,
        old_status: -14,
        delay_s: 15,
        value: Some(16.5),
        old_value: Some(f64::INFINITY),
        last_repeat_s: 18,
        transition: id(19).into(),
        global: 20,
        summary: None,
        source: None,
        class: None,
        component: None,
        kind: None,
    };
    test.store(&stored, None);
    let expected = Event {
        node: NODE.into(),
        source: rule.source,
        class: rule.class,
        component: rule.component,
        kind: rule.kind,
        ..stored
    };
    let mut count = 0;
    let mut check = |event: &Event<'_>| {
        assert_eq!(event, &expected);
        count += 1;
    };
    test.meta.events(&NODE, 0, None, 10, &mut check).unwrap();
    let read = test.meta.last_events_with_rule(&NODE, |event| {
        check(event);
        true
    });
    assert_eq!(read, Ok(()));
    let which = Which::One(&id(19));
    test.meta.history(which, &|| false, &mut check).unwrap();
    assert_eq!(count, 3);
}

#[test]
fn a_text_is_no_id() {
    let test = Test::with_rule();
    test.store(&event(1, 101, WARNING), None);
    test.change("UPDATE health_log_detail SET transition_id = 'sixteen letters.'");
    let mut ids = Vec::new();
    let read = test
        .meta
        .events(&NODE, 0, None, 9, |event| ids.push(event.transition));
    assert_eq!((read, ids), (Ok(()), vec![Id::Bad]));
}

#[test]
fn values_of_tables_are_read_as_c_reads_them() {
    let test = Test::with_rule();
    let nan = Event {
        value: Some(f64::NAN),
        ..event(1, 101, WARNING)
    };
    test.store(&nan, None);
    test.change(
        "UPDATE health_log_detail SET old_value = -0.0, info = 'a' || char(0) || 'b', summary = 5, transition_id = 'x'",
    );
    let mut seen = false;
    let read = test.meta.events(&NODE, 0, None, 10, |event| {
        seen = true;
        assert_eq!(event.value, None);
        assert!(event.old_value.unwrap().is_sign_positive());
        assert_eq!(event.info, Some(b"a".as_slice()));
        // the column makes a text of it
        assert_eq!(event.summary, Some(b"5".as_slice()));
        assert_eq!(event.transition, Id::Bad);
    });
    assert_eq!((read, seen), (Ok(()), true));
}

#[test]
fn an_older_event_that_is_stored_later_is_not_the_latest() {
    let test = Test::with_rule();
    test.store(&event(1, 101, WARNING), Some(1000));
    test.store(&event(1, 103, CRITICAL), Some(900));
    test.store(&event(1, 102, CLEAR), Some(500));
    test.store(&event(2, 201, CLEAR), None);
    // the time of the first one stays when it is the earlier one
    assert_eq!(test.waiting(), [[1, 103, CRITICAL, 900]]);
    test.store(&event(1, 104, WARNING), Some(2000));
    assert_eq!(test.waiting(), [[1, 104, WARNING, 900]]);
    let mut last = Vec::new();
    let read = test.meta.last_events(&NODE, |event| {
        last.push((event.alert, event.number, event.of_alert, event.status));
        true
    });
    assert_eq!(read, Ok(()));
    assert_eq!(last, [(1, 104, 4, WARNING), (2, 201, 1, CLEAR)]);
    // of an event that was cleaned up nobody knows the number
    test.change("DELETE FROM health_log_detail WHERE unique_id = 104");
    test.store(&event(1, 100, CLEAR), None);
    let transitions = "SELECT unique_id FROM health_log_detail WHERE transition_id IN \
                       (SELECT last_transition_id FROM health_log WHERE alarm_id = 1)";
    assert_eq!(test.rows(transitions), [[100]]);
}

#[test]
fn an_event_and_its_place_in_the_queue_are_one_transaction() {
    let test = Test::with_rule();
    test.change(
        "CREATE TRIGGER refuse BEFORE INSERT ON alert_queue BEGIN SELECT RAISE(ABORT, 'refused'); END",
    );
    let stored = test
        .meta
        .store_event(&NODE, &event(1, 101, WARNING), Some(1));
    assert_eq!(stored, Err(Failure::Failed));
    assert_eq!(test.rows("SELECT 1 FROM health_log"), [[0; 1]; 0]);
    assert!(test.numbers().is_empty());
}

#[test]
fn what_changes_of_an_event() {
    let test = Test::with_rule();
    test.store(&event(1, 101, WARNING), None);
    test.store(&event(1, 102, CRITICAL), None);
    let change = Change {
        number: 101,
        alert: 1,
        transition: id(101),
        replaced_by: 102,
        flags: 6,
        sent_s: 7,
        exit_code: 8,
    };
    test.meta.change_event(&change).unwrap();
    // not that of another alert with the same number
    let other = Change {
        alert: 2,
        flags: 99,
        ..change
    };
    test.meta.change_event(&other).unwrap();
    assert_eq!(
        test.rows("SELECT updated_by_id, flags, exec_run_timestamp, exec_code FROM health_log_detail ORDER BY unique_id"),
        [[102, 6, 7, 8], [0; 4]]
    );
    let status = |flag, without| test.meta.status_of_event_with(&NODE, 1, flag, without);
    assert_eq!(status(4, 102), Ok(Some(WARNING)));
    assert_eq!(status(4, 101), Ok(None));
    assert_eq!(status(1, 102), Ok(None));
    // the newest one counts
    let newest = Change {
        number: 102,
        transition: id(102),
        ..change
    };
    test.meta.change_event(&newest).unwrap();
    assert_eq!(status(4, 0), Ok(Some(CRITICAL)));
}

#[test]
fn old_events_go_but_not_the_latest_one_of_an_alert() {
    let test = Test::with_rule();
    let replaced = |number| Event {
        replaced_by: 1,
        ..event(1, number, WARNING)
    };
    let reminder = |number| Event {
        last_repeat_s: 1,
        ..event(2, number, WARNING)
    };
    for event in [
        replaced(101),
        event(1, 102, WARNING),
        replaced(103),
        event(2, 201, WARNING),
        reminder(202),
        reminder(203),
        replaced(301),
        replaced(302),
    ] {
        test.store(&event, None);
    }
    // its first event is not stored yet
    test.change("INSERT INTO health_log (host_id, alarm_id) VALUES (x'07070707070707070707070707070707', 5)");
    let clean = |node, before_s| test.meta.clean_events(node, before_s).unwrap();
    clean(&OTHER_NODE, 1000);
    assert_eq!(test.numbers().len(), 8);
    clean(&NODE, 301);
    // 201 has a message of its own, 302 is the latest one of alert 1
    assert_eq!(test.numbers(), [102, 201, 203, 301, 302]);
    clean(&NODE, 1000);
    assert_eq!(test.numbers(), [102, 201, 203, 302]);
}

#[test]
fn an_alert_of_which_only_the_log_is_left_ends() {
    let test = Test::with_rule();
    let last = Event {
        flags: 2,
        value: Some(5.0),
        info: Some(b"info"),
        summary: Some(b"summary"),
        ..event(1, 101, WARNING)
    };
    test.store(&last, None);
    let last = LastEvent {
        number: 101,
        alert: 1,
        of_alert: 1,
        status: WARNING,
        transition: id(101).into(),
    };
    let end = End {
        number: 102,
        transition: id(102),
        status: REMOVED,
        flag: 8,
        now_us: 500_000_001,
        due_s: Some(600),
    };
    let unknown = LastEvent {
        transition: id(77).into(),
        ..last
    };
    let bad = LastEvent {
        transition: Id::Bad,
        ..last
    };
    for last in [unknown, bad] {
        assert_eq!(test.meta.end_alert(&NODE, &last, &end), Ok(()));
        assert_eq!(test.numbers(), [101]);
    }
    test.meta.end_alert(&NODE, &last, &end).unwrap();
    let mut events = Vec::new();
    let read = test.meta.events(&NODE, 0, None, 10, |event| {
        assert_eq!(event.info, Some(b"info".as_slice()));
        assert_eq!(event.summary, Some(b"summary".as_slice()));
        events.push((
            (
                event.number,
                event.of_alert,
                event.replaced_by,
                event.replaces,
            ),
            (event.when_s, event.due_s, event.flags, event.global),
            (event.status, event.old_status, event.value, event.old_value),
        ));
    });
    assert_eq!(read, Ok(()));
    assert_eq!(
        events,
        [
            (
                (102, 2, 0, 101),
                (500, 500, 2, 500_000_001),
                (REMOVED, WARNING, None, Some(5.0))
            ),
            (
                (101, 1, 102, 0),
                (101, 0, 10, 101_000_000),
                (WARNING, CLEAR, Some(5.0), None)
            ),
        ]
    );
    assert_eq!(test.waiting(), [[1, 102, REMOVED, 600]]);
    let mut last = Vec::new();
    let read = test.meta.last_events(&NODE, |event| {
        last.push(event.number);
        true
    });
    assert_eq!((read, last), (Ok(()), vec![102]));
}

#[test]
fn what_a_start_reads_of_a_node() {
    let test = Test::with_rule();
    let unknown = Event {
        rule: id(5).into(),
        ..event(4, 401, CLEAR)
    };
    test.store(&event(3, 301, WARNING), None);
    test.store(&event(3, 305, CLEAR), None);
    test.store(&unknown, None);
    let other = event(9, 901, CLEAR);
    test.meta.store_event(&OTHER_NODE, &other, None).unwrap();
    // an older Agent went on with the numbers of the copies
    test.store(&event(COPIES + 1, 500, CLEAR), None);

    let mut loaded = Vec::new();
    let read = test.meta.last_events_with_rule(&NODE, |event| {
        loaded.push(event.number);
        true
    });
    assert_eq!((read, loaded), (Ok(()), vec![305, 500]));
    let mut last = Vec::new();
    let read = test.meta.last_events(&NODE, |event| {
        last.push(event.number);
        true
    });
    last.sort_unstable();
    assert_eq!((read, last), (Ok(()), vec![305, 401, 500]));
    let numbers = |node| test.meta.last_numbers(node, COPIES).unwrap();
    let expected = Numbers {
        alert: 4,
        event: 500,
    };
    assert_eq!(numbers(&NODE), expected);
    assert_eq!(numbers(&id(1)), Numbers::default());
    assert_eq!(test.meta.last_event_number(&NODE), Ok(500));
    assert_eq!(test.meta.last_event_number(&id(1)), Ok(0));

    let alert = |node, chart, name| test.meta.alert(node, chart, name).unwrap();
    let known = Known {
        alert: 9,
        last_event: Some(1),
    };
    assert_eq!(alert(&OTHER_NODE, b"system.cpu", b"name"), Some(known));
    assert_eq!(alert(&OTHER_NODE, b"system.cpu", b"other"), None);
    assert_eq!(alert(&OTHER_NODE, b"other", b"name"), None);
    test.change("DELETE FROM health_log_detail WHERE unique_id = 901");
    let known = Known {
        last_event: None,
        ..known
    };
    assert_eq!(alert(&OTHER_NODE, b"system.cpu", b"name"), Some(known));
}

#[test]
fn who_reads_can_stop() {
    let test = Test::with_rule();
    test.store(&event(1, 101, WARNING), None);
    test.store(&event(2, 201, WARNING), None);
    let mut seen = 0;
    let mut stop = || {
        seen += 1;
        false
    };
    assert_eq!(test.meta.last_events(&NODE, |_| stop()), Ok(()));
    assert_eq!(test.meta.last_events_with_rule(&NODE, |_| stop()), Ok(()));
    assert_eq!(seen, 2);
}

#[test]
fn the_events_of_a_node_come_newest_first() {
    let test = Test::with_rule();
    let of_disk = Event {
        chart: Some(b"disk.sda"),
        // not in the table
        rule: id(5).into(),
        ..event(2, 202, WARNING)
    };
    for event in [event(1, 101, WARNING), of_disk, event(1, 303, CLEAR)] {
        test.store(&event, None);
    }
    test.meta
        .store_event(&OTHER_NODE, &event(1, 404, CLEAR), None)
        .unwrap();
    let numbers = |after, chart: Option<&[u8]>, most| {
        let mut numbers = Vec::new();
        let read = |event: &Event<'_>| numbers.push(event.number);
        test.meta.events(&NODE, after, chart, most, read).unwrap();
        numbers
    };
    assert_eq!(numbers(0, None, 10), [303, 202, 101]);
    assert_eq!(numbers(101, None, 10), [303, 202]);
    assert_eq!(numbers(0, None, 1), [303]);
    assert_eq!(numbers(0, Some(b"system.cpu"), 10), [303, 101]);
    assert_eq!(numbers(0, Some(b"disk.sda"), 10), [202]);
}

#[test]
fn a_rule_comes_back_as_it_was_stored() {
    let test = Test::new();
    let rule = Rule {
        id: RULE.into(),
        alarm: Some(b"alarm"),
        template: Some(b"template"),
        on: Some(b"on"),
        class: Some(b"class"),
        component: Some(b"component"),
        kind: Some(b"type"),
        units: Some(b"units"),
        calculation: Some(b"calculation"),
        warning: Some(b"warning"),
        critical: Some(b"critical"),
        exec: Some(b"exec"),
        recipient: Some(b"recipient"),
        info: Some(b"\xffinfo"),
        summary: Some(b"summary"),
        delay: Some(b"delay"),
        repeat: Some(b"repeat"),
        options: Some(b"options"),
        host_labels: Some(b"host labels"),
        chart_labels: Some(b"chart labels"),
        source: Some(b"source"),
        update_every: 10,
        has_query: true,
        query: Query {
            after: -11,
            before: 12,
            options: 13,
            method: Some(b"method"),
            dimensions: Some(b"dimensions"),
        },
        comparison: 14,
        operand: Some(15.5),
        condition: Some(b"condition"),
        dimension_group: 16,
        data_source: 17,
        ..Rule::default()
    };
    let check = |expected: &Rule<'_>| {
        // the table has a column for its text too
        let every = expected.update_every.to_string();
        let expected = &Rule {
            every: Some(every.as_bytes()),
            ..*expected
        };
        let read = test
            .meta
            .rule(&RULE, false, |rule| assert_eq!(rule, expected));
        assert_eq!(read, Ok(Some(())));
    };
    test.meta.store_rule(&rule, 1).unwrap();
    check(&rule);
    // nothing of the one before stays
    let rule = Rule {
        id: RULE.into(),
        ..Rule::default()
    };
    test.meta.store_rule(&rule, 2).unwrap();
    check(&rule);
    assert_eq!(test.rows("SELECT date_updated FROM alert_hash"), [[2]]);
    assert_eq!(test.meta.rule(&NODE, true, |_| ()), Ok(None));
    // of older Agents
    test.change("UPDATE alert_hash SET p_db_lookup_after = '', p_db_lookup_method = 'sum', os = 'linux', every = '10s'");
    let read = test.meta.rule(&RULE, false, |rule| {
        assert!(!rule.has_query);
        assert_eq!(rule.query.method, Some(b"sum".as_slice()));
        assert_eq!(rule.os, Some(b"linux".as_slice()));
        assert_eq!(rule.every, Some(b"10s".as_slice()));
    });
    assert_eq!(read, Ok(Some(())));
}

#[test]
fn alerts_of_charts_that_are_gone() {
    let test = Test::with_rule();
    let of_disk = Event {
        chart: Some(b"disk.sda"),
        ..event(2, 202, WARNING)
    };
    test.store(&event(1, 101, WARNING), None);
    test.store(&of_disk, None);
    test.meta.store_event(&OTHER_NODE, &of_disk, None).unwrap();
    test.change(
        "INSERT INTO host VALUES (x'07070707070707070707070707070707', 'mine'), (x'0808', NULL);
         INSERT INTO chart VALUES (x'01', x'07070707070707070707070707070707', 'system', 'cpu')",
    );
    let mut nodes = Vec::new();
    let read = test
        .meta
        .nodes(|node, name| nodes.push((node, name.map(<[u8]>::to_vec))));
    assert_eq!(read, Ok(()));
    assert_eq!(
        nodes,
        [(NODE.into(), Some(b"mine".into())), (Id::Bad, None)]
    );
    test.meta.delete_alerts_without_chart(&NODE).unwrap();
    let left = "SELECT alarm_id, hex(host_id) = '08080808080808080808080808080808' FROM health_log ORDER BY 2, 1";
    assert_eq!(test.rows(left), [[1, 0], [2, 1]]);
}

#[test]
fn an_event_that_is_due_goes_to_cloud() {
    let test = Test::with_rule();
    test.store(&event(1, 101, WARNING), Some(1000));
    test.store(&event(2, 201, CRITICAL), Some(900));
    let due = |now_s| test.meta.due_events(&NODE, false, now_s).unwrap();
    assert!(due(899).is_empty());
    assert_eq!(due(900).len(), 1);
    assert_eq!(test.meta.next_due_s(&NODE), Ok(Some(900)));
    assert_eq!(test.meta.next_due_s(&OTHER_NODE), Ok(None));

    let events = due(1000);
    assert_eq!([events[0].number, events[1].number], [101, 201]);
    test.change(
        "INSERT INTO alert_queue VALUES (x'07070707070707070707070707070707', 9, 901, 0, 1, 1000)",
    );
    let copies = test.meta.due_events(&NODE, true, 1000).unwrap();
    assert_eq!((copies.len(), copies[0].number), (1, 901));
    test.change("DELETE FROM alert_queue WHERE alarm_id = 0");
    let pass = |event: &Due, is_in_cloud| test.meta.pass_on(&NODE, event, is_in_cloud, 1000);
    // the other alert is raised again after its event was read: neither goes nor is lost
    test.store(&event(2, 202, WARNING), Some(900));
    assert_eq!(pass(&events[1], true), Ok(true));
    assert_eq!(test.waiting().len(), 2);
    assert!(test.submitted().is_empty());

    assert_eq!(pass(&events[0], true), Ok(true));
    assert_eq!(test.submitted(), [101]);
    assert_eq!(test.waiting(), [[2, 202, WARNING, 900]]);
    // Cloud does not know the node
    assert_eq!(pass(&due(1000)[0], false), Ok(false));
    assert!(test.waiting().is_empty());
    assert_eq!(test.submitted(), [101]);
}

#[test]
fn what_cloud_does_not_have_to_hear() {
    let test = Test::with_rule();
    let pass = |number, status| {
        test.store(&event(1, number, status), Some(0));
        let events = test.meta.due_events(&NODE, false, 0).unwrap();
        test.meta.pass_on(&NODE, &events[0], true, 5).unwrap()
    };
    assert!(pass(101, WARNING));
    let [sent] = test.sent()[..] else {
        panic!("one event is to be sent");
    };
    assert_eq!(test.meta.note_sent(&NODE, &sent, 6), Ok(Noted::Gone));
    let version = "SELECT unique_id, status, version, date_submitted FROM alert_version";
    assert_eq!(test.rows(version), [[101, WARNING, 101, 6]]);
    // it has this status
    assert!(!pass(102, WARNING));
    assert_eq!(test.rows(version), [[102, WARNING, 101, 6]]);
    // while a change waits to be sent, that is what it will have
    assert!(pass(103, CLEAR) && pass(104, WARNING));
    assert_eq!(test.submitted(), [104]);
    // of an alert without a condition
    test.change(
        "DELETE FROM aclk_queue; DELETE FROM alert_version; UPDATE alert_hash SET warn = NULL",
    );
    assert!(!pass(105, CLEAR));
    test.change("UPDATE alert_hash SET crit = '1'");
    assert!(pass(106, CLEAR));
}

#[test]
fn an_event_that_comes_while_one_is_sent_stays() {
    let test = Test::with_rule();
    test.store(&event(1, 101, WARNING), None);
    test.store(&event(1, 102, CLEAR), None);
    test.store(&event(2, 201, CLEAR), None);
    let submit = |row, number| test.meta.submit_event(&NODE, row, number, 5).unwrap();
    submit(1, 101);
    let first = test.sent()[0];
    let expected = Sent {
        place: first.place,
        number: 101,
        version: 101,
        status: WARNING,
        row: 1,
    };
    assert_eq!(first, expected);
    submit(1, 102);
    submit(2, 201);
    let note = |event: &Sent| test.meta.note_sent(&NODE, event, 6);
    assert_eq!(note(&first), Ok(Noted::Replaced));
    let sent = test.sent();
    assert_eq!([sent[0].number, sent[1].number], [102, 201]);
    let mut count = 0;
    test.meta
        .submitted_events(&NODE, 1, |_, _| count += 1)
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(note(&sent[0]), Ok(Noted::Gone));
    assert_eq!(test.submitted(), [201]);
}

#[test]
fn what_cloud_has_of_a_node() {
    let test = Test::with_rule();
    for event in [
        event(1, 101, WARNING),
        event(1, 102, CLEAR),
        event(2, 201, CRITICAL),
        event(3, 301, REMOVED),
    ] {
        test.store(&event, None);
    }
    test.meta
        .store_event(&OTHER_NODE, &event(1, 901, CLEAR), None)
        .unwrap();
    // of an alert without a last event, and of two that are another node's
    test.change(
        "INSERT INTO health_log (health_log_id, host_id, alarm_id) VALUES (50, x'07070707070707070707070707070707', 50),
             (51, x'08080808080808080808080808080808', 51);
         INSERT INTO alert_version VALUES (50, 1, 1, 1000, 1), (51, 1, 1, 6000, 1), (4, 1, 1, 5000, 1), (1, 101, 3, 101, 1)",
    );
    test.meta.rebuild_versions(&NODE, 8).unwrap();
    let versions =
        "SELECT health_log_id, unique_id, status, version, date_submitted FROM alert_version";
    assert_eq!(
        test.rows(versions),
        [
            [1, 102, CLEAR, 102, 8],
            [2, 201, CRITICAL, 201, 8],
            [3, 301, REMOVED, 301, 8],
            [4, 1, 1, 5000, 1],
            [51, 1, 1, 6000, 1]
        ]
    );
    // without the one that is removed
    assert_eq!(test.meta.sum_of_versions(&NODE), Ok(303));
    assert_eq!(test.meta.sum_of_versions(&id(1)), Ok(0));
    let read = |most: usize| {
        let mut alerts = Vec::new();
        let read = test.meta.alerts_for_cloud(&NODE, |event, version, count| {
            alerts.push((event.number, version, count));
            alerts.len() < most
        });
        assert_eq!(read, Ok(()));
        alerts
    };
    assert_eq!(read(10), [(102, 102, 2), (201, 201, 2)]);
    assert_eq!(read(1).len(), 1);
}

#[test]
fn events_that_can_never_be_sent_go() {
    let test = Test::with_rule();
    let unknown = Event {
        rule: id(5).into(),
        ..event(3, 301, WARNING)
    };
    test.store(&event(1, 101, WARNING), None);
    test.store(&event(2, 201, WARNING), None);
    test.store(&unknown, None);
    for (row, number) in [(1, 101), (2, 202), (3, 301), (77, 1)] {
        test.meta.submit_event(&NODE, row, number, 10).unwrap();
    }
    assert_eq!(test.meta.delete_unsendable(10, 100), Ok(0));
    assert_eq!(test.meta.delete_unsendable(11, 2), Ok(2));
    assert_eq!(test.meta.delete_unsendable(11, 100), Ok(1));
    assert_eq!(test.submitted(), [101]);
}

#[test]
fn the_rules_that_cloud_has() {
    let test = Test::new();
    assert_eq!(test.meta.cloud_has_rule(&RULE), Ok(false));
    test.meta.note_rule_in_cloud(&RULE).unwrap();
    test.meta.note_rule_in_cloud(&RULE).unwrap();
    assert_eq!(test.meta.cloud_has_rule(&RULE), Ok(true));
}

#[test]
fn the_history_of_all_nodes() {
    let test = Test::with_rule();
    let other = Event {
        name: Some(b"other"),
        context: Some(b"disk.io"),
        // not known any more
        rule: id(5).into(),
        ..event(2, 201, CRITICAL)
    };
    test.store(&event(1, 101, WARNING), None);
    test.store(&event(1, 102, CLEAR), None);
    test.store(&other, None);
    test.meta
        .store_event(&OTHER_NODE, &event(1, 301, WARNING), None)
        .unwrap();

    let nodes = HashSet::from([NODE, OTHER_NODE]);
    let mine = HashSet::from([NODE]);
    let none = HashSet::new();
    let numbers = |which| {
        let mut numbers = Vec::new();
        let read = test
            .meta
            .history(which, &|| false, |event| numbers.push(event.number));
        assert_eq!(read, Ok(()));
        numbers
    };
    let of = |nodes, name, context| Which::Of {
        nodes,
        after: 101_000_000,
        before: 301_000_000,
        name,
        context,
    };
    // from clear to clear says nothing
    assert_eq!(numbers(of(&nodes, None, None)), [301, 201, 101]);
    assert_eq!(numbers(of(&mine, None, None)), [201, 101]);
    assert_eq!(numbers(of(&nodes, Some(b"other"), None)), [201]);
    assert_eq!(numbers(of(&nodes, None, Some(b"disk.io"))), [201]);
    assert!(numbers(of(&none, None, None)).is_empty());
    let short = Which::Of {
        nodes: &nodes,
        after: 101_000_001,
        before: 300_999_999,
        name: None,
        context: None,
    };
    assert_eq!(numbers(short), [201]);
    assert_eq!(numbers(Which::One(&id(102))), [102]);

    let whose = Whose {
        alert: 2,
        node: NODE.into(),
        context: b"disk.io".into(),
    };
    assert_eq!(test.meta.alert_of_event(&id(201)), Ok(vec![whose]));
    assert_eq!(test.meta.alert_of_event(&id(5)), Ok(vec![]));
}

#[test]
fn a_long_history_ends_when_nobody_waits_for_it() {
    let test = Test::with_rule();
    test.store(&event(1, 101, WARNING), None);
    test.change(
        "INSERT INTO health_log_detail (health_log_id, unique_id, new_status, global_id) \
         WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i + 1 FROM n WHERE i < 50000) SELECT 1, i, 3, i FROM n",
    );
    let nodes = HashSet::from([NODE]);
    let which = Which::Of {
        nodes: &nodes,
        after: 0,
        before: i64::MAX,
        name: None,
        context: None,
    };
    let mut seen = 0;
    assert_eq!(test.meta.history(which, &|| true, |_| seen += 1), Ok(()));
    assert_eq!(seen, 0);
    assert_eq!(test.meta.history(which, &|| false, |_| seen += 1), Ok(()));
    assert_eq!(seen, 49_002);
}

/// One with an event, of an alert that has a rule. Returns its row and number.
fn copy(test: &Test, name: &str) -> (i64, i64) {
    let rule = Rule {
        id: id(6).into(),
        template: Some(b"copy"),
        every: Some(b"10"),
        update_every: 10,
        source: Some(b"first"),
        ..Rule::default()
    };
    test.meta.store_rule_of_copies(&rule, 1).unwrap();
    let (row, alert) = test
        .meta
        .create_copy(&NODE, name, "system.cpu", COPIES + 1)
        .unwrap();
    test.meta.describe_copy(row, &DESCRIPTION).unwrap();
    test.meta
        .store_event_of_copy(&event_of_copy(row, alert, 1, &id(row * 100)))
        .unwrap();
    (row, alert)
}

const DESCRIPTION: Description<'static> = Description {
    rule: &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 6],
    recipient: "recipient",
    units: "units",
    context: "context",
    chart_name: "name of chart",
};

fn event_of_copy(row: i64, alert: i64, number: i64, transition: &[u8; 16]) -> NewEvent<'_> {
    NewEvent {
        row,
        alert,
        number,
        when_s: 1000 + number,
        duration_s: 2,
        raised_for_s: 3,
        status: WARNING,
        old_status: CLEAR,
        no_data_s: 4,
        value: 5.5,
        old_value: 6.5,
        transition,
        summary: "summary",
        info: "info",
    }
}

#[test]
fn a_copy_is_there_with_its_last_event() {
    let test = Test::with_rule();
    test.store(&event(1, 101, WARNING), None);
    let (row, alert) = copy(&test, "copy");
    assert_eq!(alert, COPIES + 1);
    let (_, next) = copy(&test, "next");
    assert_eq!(next, COPIES + 2);
    // the Agent ended before it had an event
    test.meta
        .create_copy(&NODE, "empty", "system.cpu", 1)
        .unwrap();
    // one of `health.d` without an event is not its business
    test.change(&format!(
        "INSERT INTO alert_version (health_log_id, status) VALUES ({row}, 4);
         INSERT INTO health_log (host_id, alarm_id) VALUES (x'07070707070707070707070707070707', 77)"
    ));

    let copies = test.meta.copies().unwrap();
    assert_eq!(copies.len(), 2);
    let expected = copies::Copy {
        row,
        node: NODE,
        name: "copy".into(),
        chart: "system.cpu".into(),
        alert,
        number: 1,
        transition: id(row * 100),
        status: WARNING,
        when_s: 1001,
        rule: id(6),
        no_data_s: 4,
        notifies_clear: true,
        in_cloud: CRITICAL,
    };
    assert_eq!(copies[0], expected);
    assert_eq!(copies[1].in_cloud, 0);
    assert_eq!(test.rows("SELECT count(*) FROM health_log"), [[4]]);
}

#[test]
fn the_events_of_a_copy() {
    let test = Test::with_rule();
    let (row, alert) = copy(&test, "copy");
    // an event that is written again, after the Agent ended
    test.change(&format!(
        "INSERT INTO health_log_detail (health_log_id, unique_id) VALUES ({row}, 2), ({row}, 3)"
    ));
    test.meta
        .store_event_of_copy(&event_of_copy(row, alert, 2, &id(2)))
        .unwrap();
    assert_eq!(test.numbers(), [1, 2]);
    let last = id(3);
    let end = EndOfCopy {
        row,
        last: 2,
        number: 3,
        when_s: 1100,
        status: REMOVED,
        transition: &last,
        why: "It ended. ",
    };
    test.meta.end_copy(&end).unwrap();
    let mut seen = 0;
    let which = "SELECT when_key, duration, new_status, old_status, new_value * 10, old_value * 10, alarm_event_id, \
                 info = 'It ended. info' FROM health_log_detail WHERE unique_id = 3";
    assert_eq!(
        test.rows(which),
        [[1100, 98, REMOVED, WARNING, 55, 55, 3, 1]]
    );
    assert_eq!(test.meta.copies().unwrap()[0].transition, id(3));

    // the first one is not sent yet
    test.meta.submit_event(&NODE, row, 1, 5).unwrap();
    test.meta.forget_events_of_copy(row, 3).unwrap();
    assert_eq!(test.numbers(), [1, 3]);

    let waiting = Waiting {
        row,
        number: 3,
        alert: 0,
        status: REMOVED,
        transition: id(3),
        due_s: 9,
    };
    test.meta.queue_event(&NODE, &waiting).unwrap();
    // one that is not the last one does not wait
    let old = Waiting {
        number: 1,
        transition: id(row * 100),
        ..waiting
    };
    test.meta.queue_event(&NODE, &old).unwrap();
    assert_eq!(test.waiting(), [[0, 3, REMOVED, 9]]);
    assert_eq!(test.meta.due_events(&NODE, true, 9).unwrap().len(), 1);
    assert_eq!(
        test.meta.rows_with_waiting_events(),
        Ok(HashSet::from([row]))
    );

    let again = Again {
        row,
        last: 3,
        number: 4,
        no_data_s: 77,
        summary: "new summary",
        info: "new info",
    };
    let description = Description {
        units: "other",
        ..DESCRIPTION
    };
    test.meta
        .repeat_event_of_copy(&again, &description)
        .unwrap();
    assert_eq!(test.waiting(), [[0, 4, REMOVED, 9]]);
    test.meta.submit_event(&NODE, row, 4, 5).unwrap();
    let read = test.meta.submitted_events(&NODE, 10, |_, event| {
        seen += 1;
        assert_eq!((event.number, event.replaces), (4, 77));
        assert_eq!(event.units, Some(b"other".as_slice()));
        assert_eq!(event.info, Some(b"new info".as_slice()));
        assert_eq!(event.summary, Some(b"new summary".as_slice()));
        assert_eq!(event.recipient, Some(b"recipient".as_slice()));
        assert_eq!(event.context, Some(b"context".as_slice()));
        assert_eq!(event.chart_name, Some(b"name of chart".as_slice()));
    });
    assert_eq!((read, seen), (Ok(()), 1));

    test.change(&format!(
        "INSERT INTO alert_version (health_log_id) VALUES ({row})"
    ));
    test.meta.delete_copy(row).unwrap();
    for table in [
        "health_log",
        "health_log_detail",
        "alert_version",
        "alert_queue",
        "aclk_queue",
    ] {
        assert_eq!(
            test.rows(&format!("SELECT count(*) FROM {table}")),
            [[0]],
            "{table}"
        );
    }
}

#[test]
fn only_the_place_of_a_rule_of_copies_changes() {
    let test = Test::new();
    copy(&test, "copy");
    let rule = Rule {
        id: id(6).into(),
        template: Some(b"other"),
        source: Some(b"second"),
        ..Rule::default()
    };
    test.meta.store_rule_of_copies(&rule, 2).unwrap();
    let read = test.meta.rule(&id(6), true, |rule| {
        assert_eq!(rule.template, Some(b"copy".as_slice()));
        assert_eq!(rule.source, Some(b"second".as_slice()));
        assert_eq!(
            (rule.every, rule.update_every),
            (Some(b"10".as_slice()), 10)
        );
    });
    assert_eq!(read, Ok(Some(())));
    assert_eq!(
        test.rows("SELECT date_updated, kind FROM alert_hash"),
        [[2, 1]]
    );
}

#[test]
fn an_alert_that_goes_on_as_another_kind() {
    let test = Test::with_rule();
    copy(&test, "name");
    test.store(&event(1, 101, WARNING), None);
    test.store(&event(1, 102, CLEAR), None);
    test.store(&event(2, 50, CRITICAL), None);
    let heir = |row, number, status| Heir {
        row,
        number,
        status,
        when_s: number,
    };
    let heirs = test.meta.heirs(&NODE, "name", "system.cpu").unwrap();
    assert_eq!(heirs, [heir(3, 50, CRITICAL), heir(2, 102, CLEAR)]);
    assert_eq!(test.meta.heirs(&NODE, "name", "other"), Ok(vec![]));
}

/// A build without `alerts.d` takes the copies of an earlier one for its own, and ends them.
#[test]
fn who_sees_the_copies() {
    let sees = i64::from(cfg!(not(feature = "promql")));
    let test = Test::with_rule();
    let (row, alert) = copy(&test, "copy");
    let transition = id(row * 100);
    let mut seen = 0;
    test.meta
        .last_events(&NODE, |_| {
            seen += 1;
            true
        })
        .unwrap();
    test.meta
        .last_events_with_rule(&NODE, |_| {
            seen += 1;
            true
        })
        .unwrap();
    test.meta.events(&NODE, 0, None, 10, |_| seen += 1).unwrap();
    test.meta
        .history(Which::One(&transition), &|| false, |_| seen += 1)
        .unwrap();
    assert_eq!(seen, 4 * sees);
    let count = |found: usize| i64::try_from(found).unwrap();
    assert_eq!(
        count(test.meta.alert_of_event(&transition).unwrap().len()),
        sees
    );
    let known = test.meta.alert(&NODE, b"system.cpu", b"copy").unwrap();
    assert_eq!(i64::from(known.is_some()), sees);
    let rule = test.meta.rule(&id(6), false, |_| ()).unwrap();
    assert_eq!(i64::from(rule.is_some()), sees);
    let numbers = test.meta.last_numbers(&NODE, alert + 1).unwrap();
    assert_eq!(
        numbers,
        Numbers {
            alert: sees * alert,
            event: sees
        }
    );
    test.meta.delete_alerts_without_chart(&NODE).unwrap();
    assert_eq!(test.rows("SELECT count(*) FROM health_log"), [[1 - sees]]);
}
