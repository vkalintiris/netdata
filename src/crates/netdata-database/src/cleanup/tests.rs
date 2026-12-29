// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{
    told::listener::{ARE_EMPTY, ERRORS, TIME_OF_DAY_S},
    turns::Turns,
};
use rusqlite::{Connection, params};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    io::{Seek, SeekFrom, Write},
    rc::Rc,
};
use tempfile::TempDir;

const NODE: [u8; 16] = [7; 16];
const OTHER_NODE: [u8; 16] = [8; 16];
const START_S: i64 = 1_000_000;

struct Test {
    meta: Meta,
    /// Another connection.
    of_c: Connection,
    directory: TempDir,
}

/// The UUID of the chart, dimension or whatever has this number.
fn id(number: u32) -> [u8; 16] {
    let mut id = [0xab; 16];
    id[12..].copy_from_slice(&number.to_be_bytes());
    id
}

/// The storage engine has samples of these dimensions. Returns how many it is asked for, each time.
fn has_samples(of: impl IntoIterator<Item = u32>) -> Rc<RefCell<Vec<usize>>> {
    let of: HashSet<_> = of.into_iter().map(id).collect();
    let asked = Rc::<RefCell<Vec<_>>>::default();
    let counts = Rc::clone(&asked);
    ARE_EMPTY.set(Some(Box::new(move |metrics| {
        counts.borrow_mut().push(metrics.len());
        metrics.iter().map(|metric| !of.contains(metric)).collect()
    })));
    asked
}

fn nobody_can_tell() {
    ARE_EMPTY.set(Some(Box::new(|metrics| vec![false; metrics.len()])));
}

fn open() -> Test {
    settings::set_usual();
    TIME_OF_DAY_S.set(START_S);
    let directory = TempDir::new().unwrap();
    let meta = Meta::open(Some(directory.path()), Box::leak(Box::<Turns>::default())).unwrap();
    let of_c = Connection::open(directory.path().join("netdata-meta.db")).unwrap();
    let test = Test {
        meta,
        of_c,
        directory,
    };
    test.run(
        "INSERT INTO host (host_id, hostname) VALUES (x'07070707070707070707070707070707', 'a')",
    );
    test
}

impl Test {
    fn run(&self, sql: &str) {
        self.of_c.execute_batch(sql).unwrap();
    }

    fn chart(&self, number: u32, node: &[u8; 16], context: Option<&str>) {
        let sql =
            "INSERT INTO chart (chart_id, host_id, type, id, context) VALUES (?, ?, 't', 'c', ?)";
        let values = params![id(number), node, context];
        self.of_c.execute(sql, values).unwrap();
        self.label(number);
    }

    /// Gives the chart two labels.
    fn label(&self, chart: u32) {
        let sql = "INSERT INTO chart_label VALUES (?1, 1, 'a', 'x', 0), (?1, 1, 'b', 'y', 0)";
        self.of_c.execute(sql, [id(chart)]).unwrap();
    }

    fn dimensions(&self, chart: u32, numbers: impl IntoIterator<Item = u32>) {
        self.run("BEGIN");
        for number in numbers {
            let sql = "INSERT INTO dimension (dim_id, chart_id, id) VALUES (?, ?, 'd')";
            self.of_c.execute(sql, [id(number), id(chart)]).unwrap();
        }
        self.run("COMMIT");
    }

    /// The numbers of what is in the first column, which is a UUID.
    fn left(&self, table: &str) -> Vec<u32> {
        let column = if table == "dimension" {
            "dim_id"
        } else {
            "chart_id"
        };
        let sql = format!("SELECT DISTINCT {column} FROM {table} ORDER BY 1");
        let mut statement = self.of_c.prepare(&sql).unwrap();
        let rows = statement
            .query_map([], |row| row.get::<_, [u8; 16]>(0))
            .unwrap();
        rows.map(|id| u32::from_be_bytes(id.unwrap()[12..].try_into().unwrap()))
            .collect()
    }

    fn count(&self, sql: &str) -> i64 {
        self.of_c.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    /// Breaks the root of a table or an index, as a disk can.
    fn damage(&self, name: &str) {
        self.run("PRAGMA wal_checkpoint(TRUNCATE)");
        let sql = "SELECT rootpage FROM sqlite_schema WHERE name = ?";
        let page: u32 = self.of_c.query_row(sql, [name], |row| row.get(0)).unwrap();
        let path = self.directory.path().join("netdata-meta.db");
        let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.seek(SeekFrom::Start((u64::from(page) - 1) * 4096))
            .unwrap();
        file.write_all(&[0xff; 4096]).unwrap();
        // what the connections remember of the file is old after that
        self.run("UPDATE metadata_migration SET file_size = 1; INSERT INTO metadata_migration VALUES ('', 0, 0)");
    }

    fn after(&self, seconds: i64, clean_up: &mut CleanUp) -> Option<Leftover> {
        TIME_OF_DAY_S.set(TIME_OF_DAY_S.get() + seconds);
        clean_up.due(&self.meta)
    }
}

/// A clean-up whose first half hour is over.
fn begun(test: &Test) -> CleanUp {
    let mut clean_up = CleanUp::new();
    assert_eq!(clean_up.due(&test.meta), None);
    TIME_OF_DAY_S.set(TIME_OF_DAY_S.get() + FIRST_S);
    clean_up
}

/// Says yes so many times.
fn times(count: u32) -> impl Fn() -> bool {
    let left = Cell::new(count);
    move || {
        let now = left.get();
        left.set(now.saturating_sub(1));
        now > 0
    }
}

fn always() -> bool {
    true
}

#[test]
fn the_last_dimension_takes_its_chart_and_the_labels() {
    let test = open();
    for chart in [1, 2] {
        test.chart(chart, &NODE, None);
    }
    test.dimensions(1, [10, 11]);
    test.dimensions(2, [20, 21]);
    has_samples([11]);
    let mut clean_up = CleanUp::new();
    assert_eq!(test.after(0, &mut clean_up), None);
    assert_eq!(test.after(1799, &mut clean_up), None);
    assert_eq!(test.after(1, &mut clean_up), Some(Leftover::Dimensions));
    clean_up.go_on(&test.meta, Leftover::Dimensions, &always);
    assert_eq!(test.left("dimension"), [11]);
    assert_eq!(test.left("chart"), [1]);
    assert_eq!(test.left("chart_label"), [1]);
    // the others need not wait until this pass goes on, but take turns with it
    assert_eq!(test.after(0, &mut clean_up), Some(Leftover::Charts));
    assert_eq!(test.after(60, &mut clean_up), Some(Leftover::Charts));
    assert_eq!(ERRORS.take(), [""; 0]);
}

#[test]
fn what_the_agent_cannot_tell_stays() {
    let test = open();
    test.chart(1, &NODE, Some("a"));
    test.dimensions(1, 10..20);
    nobody_can_tell();
    let mut clean_up = begun(&test);
    assert_eq!(clean_up.due(&test.meta), Some(Leftover::Dimensions));
    clean_up.go_on(&test.meta, Leftover::Dimensions, &always);
    assert_eq!(test.left("dimension").len(), 10);
    // the pass is over all the same
    assert_eq!(test.after(60, &mut clean_up), Some(Leftover::Charts));

    delete_freed_dimensions(&test.meta, &[id(10)], false, &always);
    schedule_contexts(&test.meta, &[(NODE, b"a")], &always);
    clean_contexts(&test.meta, &NODE, &always);
    assert_eq!(test.left("dimension").len(), 10);
}

/// The deletion is in the same transaction as the question, so nobody waits between them.
#[test]
fn the_agent_is_asked_when_nothing_can_come_between() {
    let test = open();
    test.chart(1, &NODE, None);
    test.dimensions(1, [10]);
    let path = test.directory.path().join("netdata-meta.db");
    let asked = Rc::new(Cell::new(0));
    let count = Rc::clone(&asked);
    ARE_EMPTY.set(Some(Box::new(move |metrics| {
        let other = Connection::open(&path).unwrap();
        other.busy_timeout(Duration::ZERO).unwrap();
        assert!(other.execute_batch("BEGIN IMMEDIATE").is_err());
        count.set(count.get() + 1);
        vec![true; metrics.len()]
    })));
    assert_eq!(delete_dimensions(&test.meta, &[id(10)], false), Ok(1));
    assert_eq!((asked.get(), test.left("dimension")), (1, vec![]));
}

#[test]
fn a_pass_goes_on_where_it_ended() {
    let test = open();
    let part = PART as u32;
    let all = 1000..1000 + 3 * part + 10;
    test.chart(1, &NODE, None);
    test.dimensions(1, all.clone());
    let asked = has_samples(all.clone().filter(|number| number % 2 == 0));
    let mut dimensions = begun(&test).dimensions;
    let mut pass = |most, goes_on: &dyn Fn() -> bool| {
        assert!(dimensions.is_due(&test.meta));
        dimensions.slice(&test.meta, goes_on, most);
        TIME_OF_DAY_S.set(TIME_OF_DAY_S.get() + 59);
        assert!(!dimensions.is_due(&test.meta));
        TIME_OF_DAY_S.set(TIME_OF_DAY_S.get() + 1);
        asked.take()
    };

    // the time is over after a part
    assert_eq!(pass(Duration::ZERO, &always), [PART]);
    let left: Vec<_> = all
        .clone()
        .filter(|number| *number >= 1000 + part || number % 2 == 0)
        .collect();
    assert_eq!(test.left("dimension"), left);
    // the Agent ends
    assert_eq!(pass(SLICE, &|| false), [0; 0]);
    assert_eq!(pass(SLICE, &times(1)), [PART]);
    // enough time for all
    assert_eq!(pass(SLICE, &always), [PART, 10]);
    assert!(
        test.left("dimension")
            .into_iter()
            .eq(all.filter(|number| number % 2 == 0))
    );
}

#[test]
fn all_dimensions_are_looked_at_once_a_week() {
    let test = open();
    test.chart(1, &NODE, None);
    test.dimensions(1, [10, 11]);
    has_samples([10]);
    let mut clean_up = begun(&test);
    assert_eq!(clean_up.due(&test.meta), Some(Leftover::Dimensions));
    // too late for this pass
    test.dimensions(1, [12]);
    clean_up.go_on(&test.meta, Leftover::Dimensions, &always);
    assert_eq!(test.left("dimension"), [10, 12]);

    assert_eq!(test.after(60, &mut clean_up), Some(Leftover::Charts));
    clean_up.go_on(&test.meta, Leftover::Charts, &always);
    assert_eq!(test.after(60, &mut clean_up), Some(Leftover::ChartLabels));
    clean_up.go_on(&test.meta, Leftover::ChartLabels, &always);
    // charts and labels are done for the life of the Agent
    assert_eq!(test.after(3600, &mut clean_up), None);
    assert_eq!(test.after(7 * 86400 - 3661, &mut clean_up), None);
    assert_eq!(test.after(1, &mut clean_up), Some(Leftover::Dimensions));
    has_samples([]);
    clean_up.go_on(&test.meta, Leftover::Dimensions, &always);
    assert_eq!(test.left("dimension"), [0; 0]);
    assert_eq!(test.after(60, &mut clean_up), None);
    assert_eq!(test.after(3600, &mut clean_up), None);
}

#[test]
fn charts_without_dimensions_go_with_their_labels() {
    let test = open();
    for chart in [1, 2, 3] {
        test.chart(chart, &NODE, None);
    }
    test.dimensions(2, [20]);
    let mut clean_up = begun(&test);
    has_samples([20]);
    assert_eq!(clean_up.due(&test.meta), Some(Leftover::Dimensions));
    clean_up.go_on(&test.meta, Leftover::Dimensions, &always);
    assert_eq!(test.after(60, &mut clean_up), Some(Leftover::Charts));
    clean_up.go_on(&test.meta, Leftover::Charts, &always);
    assert_eq!(test.left("chart"), [2]);
    assert_eq!(test.left("chart_label"), [2]);
}

#[test]
fn labels_without_a_chart_go() {
    let test = open();
    test.chart(2, &NODE, None);
    test.dimensions(2, [20]);
    for chart in 1..4 {
        if chart != 2 {
            test.label(chart);
        }
    }
    let mut labels = Pass::new(Leftover::ChartLabels);
    assert!(!labels.is_due(&test.meta));
    TIME_OF_DAY_S.set(TIME_OF_DAY_S.get() + FIRST_S);
    assert!(labels.is_due(&test.meta));
    labels.slice(&test.meta, &always, SLICE);
    assert_eq!(test.left("chart_label"), [2]);
    // the next slice comes later than that of the others
    TIME_OF_DAY_S.set(TIME_OF_DAY_S.get() + 3599);
    assert!(!labels.is_due(&test.meta) && !labels.is_over);
    TIME_OF_DAY_S.set(TIME_OF_DAY_S.get() + 1);
    assert!(!labels.is_due(&test.meta) && labels.is_over);
}

#[test]
fn an_empty_file_is_done_at_once() {
    let test = open();
    let mut clean_up = begun(&test);
    assert_eq!(clean_up.due(&test.meta), None);
    assert!(clean_up.charts.is_over && clean_up.labels.is_over);
    assert_eq!(test.after(7 * 86400 - 1, &mut clean_up), None);
    test.chart(1, &NODE, None);
    test.dimensions(1, [10]);
    assert_eq!(test.after(1, &mut clean_up), Some(Leftover::Dimensions));
}

#[test]
fn a_row_with_a_bad_uuid_stays() {
    let test = open();
    let bad = "INSERT INTO dimension (dim_id, chart_id, id) VALUES (NULL, NULL, 'a'), (x'12', NULL, 'b'), (5, NULL, 'c');
               INSERT INTO chart (chart_id, id) VALUES (NULL, 'a'), (x'12', 'b')";
    test.run(bad);
    test.dimensions(1, [10]);
    let asked = has_samples([]);
    let mut clean_up = begun(&test);
    for what in [Leftover::Dimensions, Leftover::Charts] {
        assert_eq!(test.after(60, &mut clean_up), Some(what));
        clean_up.go_on(&test.meta, what, &always);
    }
    assert_eq!(asked.take(), [1]);
    assert_eq!(test.count("SELECT count(*) FROM dimension"), 3);
    assert_eq!(test.count("SELECT count(*) FROM chart"), 2);
    // both are over
    assert_eq!(test.after(60, &mut clean_up), None);
}

#[test]
fn a_pass_ends_also_when_its_last_rows_are_gone() {
    let test = open();
    test.chart(1, &NODE, None);
    test.dimensions(1, [10, 11]);
    has_samples([10]);
    let mut clean_up = begun(&test);
    assert_eq!(clean_up.due(&test.meta), Some(Leftover::Dimensions));
    test.run("DELETE FROM dimension WHERE rowid = 2");
    clean_up.go_on(&test.meta, Leftover::Dimensions, &always);
    assert_eq!(test.after(60, &mut clean_up), Some(Leftover::Charts));
}

#[test]
fn a_file_that_another_program_holds_is_tried_again() {
    let test = open();
    test.chart(1, &NODE, None);
    test.dimensions(1, 10..15);
    has_samples([]);
    let mut dimensions = begun(&test).dimensions;
    assert!(dimensions.is_due(&test.meta));
    test.run("BEGIN IMMEDIATE");
    dimensions.slice(&test.meta, &always, SLICE);
    test.run("COMMIT");
    assert!(ERRORS.take()[0].contains("database is locked"));
    assert_eq!(test.left("dimension").len(), 5);
    TIME_OF_DAY_S.set(TIME_OF_DAY_S.get() + 59);
    assert!(!dimensions.is_due(&test.meta));
    TIME_OF_DAY_S.set(TIME_OF_DAY_S.get() + 1);
    assert!(dimensions.is_due(&test.meta));
    dimensions.slice(&test.meta, &always, SLICE);
    assert_eq!(test.left("dimension"), [0; 0]);
}

#[test]
fn a_part_is_deleted_as_a_whole_or_not_at_all() {
    let test = open();
    test.chart(1, &NODE, None);
    test.dimensions(1, 10..15);
    has_samples([]);
    let refuse = "CREATE TRIGGER t BEFORE DELETE ON dimension WHEN old.rowid = 4 \
                  BEGIN SELECT RAISE(ABORT, 'not this one'); END";
    test.run(refuse);
    let mut clean_up = begun(&test);
    assert_eq!(clean_up.due(&test.meta), Some(Leftover::Dimensions));
    clean_up.go_on(&test.meta, Leftover::Dimensions, &always);
    assert!(ERRORS.take()[0].contains("not this one"));
    assert_eq!(test.left("dimension").len(), 5);
    assert_eq!(clean_up.dimensions.place, 0);
}

#[test]
fn charts_and_labels_that_cannot_be_deleted_keep_the_place() {
    for (table, what) in [
        ("chart", Leftover::Charts),
        ("chart_label", Leftover::ChartLabels),
    ] {
        let test = open();
        for number in 1..4 {
            match what {
                Leftover::Charts => test.chart(number, &NODE, None),
                _ => test.label(number),
            }
        }
        let refuse = format!(
            "CREATE TRIGGER t BEFORE DELETE ON {table} WHEN old.rowid = 2 \
             BEGIN SELECT RAISE(ABORT, 'not this one'); END"
        );
        test.run(&refuse);
        let mut pass = Pass::new(what);
        assert!(!pass.is_due(&test.meta));
        TIME_OF_DAY_S.set(TIME_OF_DAY_S.get() + FIRST_S);
        assert!(pass.is_due(&test.meta));
        pass.slice(&test.meta, &always, SLICE);
        assert!(ERRORS.take()[0].contains("not this one"));
        assert_eq!((pass.place, test.left(table)), (0, vec![1, 2, 3]));
    }
}

/// DB-D7: nothing is deleted when a question of a pass has no answer, and the pass stands still.
#[test]
fn a_failed_read_deletes_nothing() {
    // what is damaged, and which pass reads it
    let cases = [
        ("dimension", Leftover::Dimensions),
        ("ind_d2", Leftover::Dimensions),
        ("chart", Leftover::Charts),
        ("ind_d2", Leftover::Charts),
        ("chart_label", Leftover::ChartLabels),
        ("sqlite_autoindex_chart_1", Leftover::ChartLabels),
    ];
    for (name, what) in cases {
        let test = open();
        test.chart(1, &NODE, None);
        test.chart(2, &NODE, None);
        test.dimensions(2, [20, 21]);
        test.label(3);
        has_samples([]);
        let mut pass = Pass::new(what);
        assert!(!pass.is_due(&test.meta));
        TIME_OF_DAY_S.set(TIME_OF_DAY_S.get() + FIRST_S);
        assert!(pass.is_due(&test.meta));
        test.damage(name);
        pass.slice(&test.meta, &always, SLICE);
        assert!(ERRORS.take()[0].contains("malformed"), "{name} {what:?}");
        assert_eq!(pass.place, 0, "{name} {what:?}");
        let count = |table: &str| test.count(&format!("SELECT count(*) FROM {table} NOT INDEXED"));
        for (table, rows) in [("dimension", 2), ("chart", 2), ("chart_label", 6)] {
            if table != name {
                assert_eq!(count(table), rows, "{table}: {name} {what:?}");
            }
        }
    }
}

/// Without the last row, the table would look empty, and the pass would end for a week, or for ever.
#[test]
fn a_pass_that_cannot_begin_is_tried_again() {
    let test = open();
    test.chart(1, &NODE, None);
    test.dimensions(1, [10]);
    has_samples([]);
    let mut clean_up = begun(&test);
    let rename = |from: &str, to: &str| test.run(&format!("ALTER TABLE {from} RENAME TO {to}"));
    test.run("DROP TRIGGER del_chart; DROP TRIGGER del_chart_label");
    for table in ["dimension", "chart", "chart_label"] {
        rename(table, &format!("{table}_away"));
    }
    assert_eq!(clean_up.due(&test.meta), None);
    assert!(ERRORS.take()[0].contains("no such table"));
    for table in ["dimension", "chart", "chart_label"] {
        rename(&format!("{table}_away"), table);
    }
    assert_eq!(test.after(59, &mut clean_up), None);
    assert_eq!(test.after(1, &mut clean_up), Some(Leftover::Dimensions));
    clean_up.go_on(&test.meta, Leftover::Dimensions, &always);
    assert_eq!(test.after(60, &mut clean_up), Some(Leftover::Charts));
    clean_up.go_on(&test.meta, Leftover::Charts, &always);
    assert_eq!(test.after(3480, &mut clean_up), Some(Leftover::ChartLabels));
}

/// The queue: the node, and the context.
fn waiting(test: &Test) -> Vec<(u8, String)> {
    let sql = "SELECT host_id, context FROM ctx_metadata_cleanup ORDER BY 1, 2";
    let mut statement = test.of_c.prepare(sql).unwrap();
    let rows = statement.query_map([], |row| Ok((row.get::<_, [u8; 16]>(0)?[0], row.get(1)?)));
    rows.unwrap().map(Result::unwrap).collect()
}

fn queue(test: &Test, contexts: &[(&[u8; 16], &str)]) {
    let contexts: Vec<_> = contexts
        .iter()
        .map(|(host, context)| (**host, context.as_bytes()))
        .collect();
    schedule_contexts(&test.meta, &contexts, &always);
}

#[test]
fn a_context_waits_once_with_its_last_time() {
    let test = open();
    queue(&test, &[(&NODE, "a"), (&NODE, "b"), (&OTHER_NODE, "a")]);
    TIME_OF_DAY_S.set(START_S + 9);
    // bytes that are no UTF-8 are a text too
    schedule_contexts(&test.meta, &[(NODE, b"b"), (NODE, b"\xff")], &always);
    let times = "SELECT group_concat(date_created) FROM \
                 (SELECT date_created FROM ctx_metadata_cleanup ORDER BY host_id, context)";
    let times: String = test.of_c.query_row(times, [], |row| row.get(0)).unwrap();
    assert_eq!(times, "1000000,1000009,1000009,1000000");
    let texts = "SELECT count(*) FROM ctx_metadata_cleanup WHERE typeof(context) = 'text'";
    assert_eq!(test.count(texts), 4);
    schedule_contexts(&test.meta, &[(NODE, b"late")], &|| false);
    assert_eq!(test.count(texts), 4);
}

/// Two contexts of this node wait, and one of another node.
fn with_contexts() -> Test {
    let test = open();
    test.chart(1, &NODE, Some("a"));
    test.chart(2, &NODE, Some("b"));
    test.chart(3, &NODE, Some("c"));
    test.chart(4, &OTHER_NODE, Some("a"));
    test.chart(5, &NODE, Some("a"));
    test.chart(6, &NODE, None);
    for chart in 1..7 {
        test.dimensions(chart, [chart * 10, chart * 10 + 1]);
    }
    queue(&test, &[(&NODE, "a"), (&NODE, "b"), (&OTHER_NODE, "a")]);
    test
}

#[test]
fn the_contexts_of_a_node_that_wait_are_cleaned() {
    let test = with_contexts();
    has_samples([11, 20, 21]);
    clean_contexts(&test.meta, &NODE, &always);
    // neither a context that does not wait, nor another node
    let left = [11, 20, 21, 30, 31, 40, 41, 60, 61];
    assert_eq!(test.left("dimension"), left);
    assert_eq!(test.left("chart"), [1, 2, 3, 4, 6]);
    assert_eq!(waiting(&test), [(8, "a".into())]);

    // nobody is asked when none waits
    ARE_EMPTY.set(None);
    clean_contexts(&test.meta, &NODE, &always);
    // C has one empty text for both
    has_samples([]);
    queue(&test, &[(&NODE, "")]);
    clean_contexts(&test.meta, &NODE, &always);
    assert_eq!(test.left("dimension"), left[..7]);
}

/// A context is taken off only after all of its dimensions.
#[test]
fn a_context_waits_until_all_is_done() {
    let test = with_contexts();
    let part = PART as u32;
    test.dimensions(5, 1000..1000 + part);
    has_samples([]);
    let all = test.left("dimension").len();
    // nothing is known of the contexts when the reading ends early
    clean_contexts(&test.meta, &NODE, &|| false);
    clean_contexts(&test.meta, &NODE, &times(3));
    assert_eq!(
        (test.left("dimension").len(), waiting(&test).len()),
        (all, 3)
    );
    // also when it goes on after that
    let calls = Cell::new(0);
    let not_the_third = || {
        calls.set(calls.get() + 1);
        calls.get() != 3
    };
    clean_contexts(&test.meta, &NODE, &not_the_third);
    assert_eq!(calls.get(), 3);
    assert_eq!(
        (test.left("dimension").len(), waiting(&test).len()),
        (all, 3)
    );
    // each row that is read asks, then each part
    let rows = part + 6;
    clean_contexts(&test.meta, &NODE, &times(rows + 1));
    assert_eq!(
        (test.left("dimension").len(), waiting(&test).len()),
        (all - PART, 3)
    );
    clean_contexts(&test.meta, &NODE, &times(6 + 1));
    assert_eq!((test.left("dimension").len(), waiting(&test).len()), (6, 3));
    clean_contexts(&test.meta, &NODE, &always);
    assert_eq!(waiting(&test).len(), 1);
}

#[test]
fn a_context_waits_when_something_fails() {
    // the queue, the charts of the node, their dimensions
    for name in [
        "sqlite_autoindex_ctx_metadata_cleanup_1",
        "ind_c3",
        "ind_d2",
    ] {
        let test = with_contexts();
        has_samples([]);
        test.damage(name);
        clean_contexts(&test.meta, &NODE, &always);
        assert!(ERRORS.take()[0].contains("malformed"), "{name}");
        let rows = "SELECT count(*) FROM dimension NOT INDEXED";
        assert_eq!(test.count(rows), 12, "{name}");
        let rows = "SELECT count(*) FROM ctx_metadata_cleanup NOT INDEXED";
        assert_eq!(test.count(rows), 3, "{name}");
    }

    let test = with_contexts();
    has_samples([]);
    let refuse = "CREATE TRIGGER t BEFORE DELETE ON dimension BEGIN SELECT RAISE(ABORT, 'no'); END";
    test.run(refuse);
    clean_contexts(&test.meta, &NODE, &always);
    assert_eq!(
        (test.left("dimension").len(), waiting(&test).len()),
        (12, 3)
    );
    test.run("DROP TRIGGER t");
    clean_contexts(&test.meta, &NODE, &always);
    assert_eq!((test.left("dimension").len(), waiting(&test).len()), (6, 1));
}

#[test]
fn a_context_waits_while_the_log_is_long() {
    let test = with_contexts();
    has_samples([]);
    assert!(has_short_log(&test.meta));
    let log = test.directory.path().join("netdata-meta.db-wal");
    let size = fs::metadata(&log).unwrap().len();
    let resize = |size| {
        let log = fs::OpenOptions::new().write(true).open(&log).unwrap();
        log.set_len(size).unwrap();
    };
    // SQLite does not read what comes after its last commit
    resize((160 << 20) + 1);
    assert!(!has_short_log(&test.meta));
    clean_contexts(&test.meta, &NODE, &always);
    assert_eq!(
        (test.left("dimension").len(), waiting(&test).len()),
        (12, 3)
    );
    resize(160 << 20);
    assert!(has_short_log(&test.meta));
    resize(size);
    clean_contexts(&test.meta, &NODE, &always);
    assert_eq!(waiting(&test).len(), 1);
}

#[test]
fn dimensions_that_the_agent_freed_go() {
    let test = open();
    test.chart(1, &NODE, None);
    test.dimensions(1, 0..600);
    let numbers: Vec<_> = (0..520).map(id).collect();
    let asked = has_samples([3]);
    delete_freed_dimensions(&test.meta, &numbers, false, &times(2));
    assert_eq!(asked.take(), [PART, PART]);
    let left = [3].into_iter().chain(512..600);
    assert!(test.left("dimension").into_iter().eq(left));

    // nobody is asked: this Agent never had stored samples
    ARE_EMPTY.set(None);
    delete_freed_dimensions(&test.meta, &numbers, true, &always);
    assert!(test.left("dimension").into_iter().eq(520..600));
}

/// One part that fails does not stop the others.
#[test]
fn a_freed_dimension_that_fails_stays_for_the_next_pass() {
    let test = open();
    test.chart(1, &NODE, None);
    test.dimensions(1, 0..300);
    let refuse = "CREATE TRIGGER t BEFORE DELETE ON dimension WHEN old.rowid = 7 \
                  BEGIN SELECT RAISE(ABORT, 'no'); END";
    test.run(refuse);
    let numbers: Vec<_> = (0..300).map(id).collect();
    delete_freed_dimensions(&test.meta, &numbers, true, &always);
    assert!(test.left("dimension").into_iter().eq(0..256));
}

#[test]
fn alerts_of_nodes_that_are_gone_go() {
    let test = open();
    test.run(
        "INSERT INTO health_log (health_log_id, host_id, alarm_id) VALUES
             (1, x'07070707070707070707070707070707', 1), (2, x'08080808080808080808080808080808', 1);
         INSERT INTO health_log_detail (health_log_id, unique_id) VALUES (1, 1), (2, 2), (3, 3);
         INSERT INTO alert_version (health_log_id) VALUES (1), (2), (3);
         INSERT INTO alert_queue (host_id, health_log_id) VALUES
             (x'07070707070707070707070707070707', 1), (x'08080808080808080808080808080808', 2)",
    );
    clean_health(&test.meta);
    let left = |table| {
        test.count(&format!(
            "SELECT group_concat(health_log_id) = '1' FROM {table}"
        ))
    };
    for table in [
        "health_log",
        "health_log_detail",
        "alert_version",
        "alert_queue",
    ] {
        assert_eq!(left(table), 1, "{table}");
    }

    // one that fails does not stop the others
    test.run(
        "INSERT INTO alert_queue (host_id) VALUES (x'08'); ALTER TABLE health_log RENAME TO away",
    );
    clean_health(&test.meta);
    assert_eq!(test.count("SELECT count(*) FROM alert_queue"), 1);
    assert_eq!(test.count("SELECT count(*) FROM alert_version"), 1);
}

#[test]
fn free_pages_go_once_a_minute() {
    let test = open();
    test.run("CREATE TABLE t (a); INSERT INTO t VALUES (zeroblob(4000000)); DROP TABLE t");
    let free = || test.count("PRAGMA freelist_count");
    let before = free();
    assert!(before > 900);
    let mut clean_up = CleanUp::new();
    clean_up.shrink(&test.meta);
    let after = free();
    assert_eq!(after, before - before / 10);
    TIME_OF_DAY_S.set(START_S + 59);
    clean_up.shrink(&test.meta);
    assert_eq!(free(), after);
    TIME_OF_DAY_S.set(START_S + 60);
    clean_up.shrink(&test.meta);
    assert!(free() < after);
}
