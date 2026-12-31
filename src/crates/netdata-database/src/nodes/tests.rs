// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{settings, told::listener::ERRORS};
use rusqlite::Connection;
use std::time::Duration;
use tempfile::TempDir;

const OWN: [u8; 16] = [1; 16];
const CHILD: [u8; 16] = [2; 16];
const CLAIM: [u8; 16] = [8; 16];
const ID: [u8; 16] = [9; 16];

struct Test {
    meta: Meta,
    /// Another program, which reads and writes the file.
    other: Connection,
    _directory: TempDir,
}

impl Test {
    fn new() -> Self {
        settings::set_usual();
        let directory = TempDir::new().unwrap();
        let meta = Meta::open(Some(directory.path())).unwrap();
        Self {
            meta,
            other: Connection::open(directory.path().join("netdata-meta.db")).unwrap(),
            _directory: directory,
        }
    }

    /// With the own node and a child, both with an id of Cloud.
    fn with_nodes() -> Self {
        let test = Self::new();
        for (uuid, hops) in [(&OWN, 0), (&CHILD, 1)] {
            let node = Node { uuid, hops, ..NODE };
            test.meta.store_node(&node).unwrap();
            test.meta.store_claim(uuid, Some(&CLAIM), 5).unwrap();
            test.meta.set_node_id(uuid, &ID).unwrap();
        }
        test
    }

    fn change(&self, sql: &str) {
        self.other.execute_batch(sql).unwrap();
    }

    /// Each value as SQL has it, so its type is seen too.
    fn rows(&self, sql: &str) -> Vec<String> {
        let mut statement = self.other.prepare(sql).unwrap();
        let columns = statement.column_count();
        let read = |row: &Row<'_>| {
            let values = (0..columns).map(|column| match row.get_ref_unwrap(column) {
                ValueRef::Null => "NULL".into(),
                ValueRef::Integer(number) => number.to_string(),
                ValueRef::Real(real) => format!("{real:?}"),
                ValueRef::Text(text) => format!("'{}'", text.escape_ascii()),
                ValueRef::Blob(blob) => format!("x{:02x}*{}", blob[0], blob.len()),
            });
            Ok(values.collect::<Vec<_>>().join(" "))
        };
        let rows = statement.query_map([], read).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn instances(&self) -> Vec<String> {
        self.rows("SELECT host_id, claim_id, node_id FROM node_instance ORDER BY host_id")
    }

    fn archived(&self) -> (Result<(), Failure>, Vec<ArchivedNode>) {
        let mut nodes = Vec::new();
        let result = self.meta.archived_nodes(|node| {
            nodes.push(ArchivedNode {
                info: node.info.clone(),
                labels: node.labels.clone(),
                hostname: node.hostname.clone(),
                registry_hostname: node.registry_hostname.clone(),
                os: node.os.clone(),
                timezone: node.timezone.clone(),
                abbrev_timezone: node.abbrev_timezone.clone(),
                program_name: node.program_name.clone(),
                program_version: node.program_version.clone(),
                ..*node
            });
        });
        (result, nodes)
    }

    fn archived_uuids(&self) -> Vec<[u8; 16]> {
        let (result, nodes) = self.archived();
        assert_eq!(result, Ok(()));
        nodes.iter().map(|node| node.uuid).collect()
    }

    /// Has the next write of a row to this table fail when `when`.
    fn refuse(&self, change: &str, when: &str) {
        self.change(&format!(
            "CREATE TRIGGER refuse BEFORE {change} WHEN {when} BEGIN SELECT RAISE(ABORT, 'refused'); END"
        ));
    }
}

const NODE: Node<'static> = Node {
    uuid: &CHILD,
    hostname: Some(b"child"),
    registry_hostname: Some(b"at registry"),
    os: Some(b"linux"),
    timezone: Some(b"Europe/Athens"),
    abbrev_timezone: Some(b"EET"),
    program_name: Some(b"netdata"),
    program_version: Some(b"v2"),
    update_every: 2,
    utc_offset: 7200,
    hops: 1,
    memory_mode: 5,
    entries: 3600,
    has_health: true,
    last_connected_s: 1_700_000_000,
};

const ALL_OF_HOST: &str = "SELECT host_id, hostname, registry_hostname, update_every, os, timezone, tags, hops, memory_mode, \
    abbrev_timezone, utc_offset, program_name, program_version, entries, health_enabled, last_connected FROM host";

fn label<'a>(key: &'a str, value: &'a str, source: i64) -> Label<'a> {
    let [key, value] = [key, value].map(|text| Some(text.as_bytes()));
    Label { key, value, source }
}

fn c(text: &str) -> CString {
    CString::new(text).unwrap()
}

#[test]
fn a_node_has_all_of_its_values_and_one_row() {
    let test = Test::new();
    assert_eq!(test.meta.store_node(&NODE), Ok(()));
    let row = "x02*16 'child' 'at registry' 2 'linux' 'Europe/Athens' '' 1 5 'EET' 7200 'netdata' 'v2' 3600 1 1700000000";
    assert_eq!(test.rows(ALL_OF_HOST), [row]);
    assert_eq!(test.instances(), ["x02*16 NULL NULL"]);

    let node = Node {
        hostname: Some(b"\xff"),
        os: Some(b""),
        has_health: false,
        last_connected_s: 1 << 40,
        ..NODE
    };
    assert_eq!(test.meta.store_node(&node), Ok(()));
    let row = "x02*16 '\\xff' 'at registry' 2 '' 'Europe/Athens' '' 1 5 'EET' 7200 'netdata' 'v2' 3600 0 1099511627776";
    assert_eq!(test.rows(ALL_OF_HOST), [row]);
}

#[test]
fn a_text_that_is_missing_becomes_the_default() {
    let test = Test::new();
    let node = Node {
        registry_hostname: None,
        os: None,
        timezone: None,
        abbrev_timezone: None,
        program_name: None,
        program_version: None,
        ..NODE
    };
    assert_eq!(test.meta.store_node(&node), Ok(()));
    let row = "x02*16 'child' 'unknown' 2 'unknown' 'unknown' '' 1 5 NULL 7200 'unknown' 'unknown' 3600 1 1700000000";
    assert_eq!(test.rows(ALL_OF_HOST), [row]);

    let node = Node {
        hostname: None,
        ..NODE
    };
    assert_eq!(test.meta.store_node(&node), Err(Failure::Failed));
    assert_eq!(test.rows(ALL_OF_HOST), [row]);
}

#[test]
fn the_system_information_is_stored_as_a_whole() {
    let test = Test::new();
    let all = "SELECT * FROM host_info ORDER BY system_key";
    let info: [(&[u8], &[u8]); 2] = [(b"A", b"unknown"), (b"B", b"\xfe")];
    assert_eq!(test.meta.store_node_info(&CHILD, &info, 5), Ok(()));
    let rows = ["x02*16 'A' 'unknown' 5", "x02*16 'B' '\\xfe' 5"];
    assert_eq!(test.rows(all), rows);

    test.refuse("INSERT ON host_info", "NEW.system_key = 'B'");
    let info: [(&[u8], &[u8]); 2] = [(b"A", b"new"), (b"B", b"new")];
    assert_eq!(
        test.meta.store_node_info(&CHILD, &info, 6),
        Err(Failure::Failed)
    );
    assert_eq!(test.rows(all), rows);

    test.change("DROP TRIGGER refuse");
    assert_eq!(test.meta.store_node_info(&CHILD, &info[..1], 7), Ok(()));
    assert_eq!(test.rows(all), ["x02*16 'A' 'new' 7", rows[1]]);
}

#[test]
fn labels_take_the_place_of_all_earlier_ones() {
    let test = Test::new();
    let all = "SELECT host_id, source_type, label_key, label_value, date_created FROM host_label ORDER BY host_id, label_key";
    let labels = [label("a", "1", 1), label("b", "", 2)];
    assert_eq!(test.meta.store_node_labels(&OWN, &labels[..1], 4), Ok(()));
    assert_eq!(test.meta.store_node_labels(&CHILD, &labels, 5), Ok(()));
    let of_own = "x01*16 1 'a' '1' 4";
    let rows = [of_own, "x02*16 1 'a' '1' 5", "x02*16 2 'b' '' 5"];
    assert_eq!(test.rows(all), rows);

    // with the deletion of the earlier ones
    test.refuse("INSERT ON host_label", "NEW.label_key = 'c'");
    let labels = [label("a", "2", 1), label("c", "3", 1)];
    assert_eq!(
        test.meta.store_node_labels(&CHILD, &labels, 6),
        Err(Failure::Failed)
    );
    assert_eq!(test.rows(all), rows);

    test.change("DROP TRIGGER refuse");
    assert_eq!(test.meta.store_node_labels(&CHILD, &labels, 7), Ok(()));
    let rows = [of_own, "x02*16 1 'a' '2' 7", "x02*16 1 'c' '3' 7"];
    assert_eq!(test.rows(all), rows);

    let one = label("a", "4", 3);
    assert_eq!(test.meta.store_node_label(&CHILD, &one, 8), Ok(()));
    let one = label("d", "5", 3);
    assert_eq!(test.meta.store_node_label(&CHILD, &one, 9), Ok(()));
    let rows = [of_own, "x02*16 3 'a' '4' 8", rows[2], "x02*16 3 'd' '5' 9"];
    assert_eq!(test.rows(all), rows);

    assert_eq!(test.meta.store_node_labels(&CHILD, &[], 10), Ok(()));
    assert_eq!(test.rows(all), [of_own]);
}

#[test]
fn a_claim_leaves_the_id_and_makes_the_row() {
    let test = Test::new();
    let all = "SELECT * FROM node_instance ORDER BY host_id";
    // there is no row yet
    assert_eq!(test.meta.set_node_id(&OWN, &ID), Ok(()));
    assert_eq!(test.rows(all), [""; 0]);

    assert_eq!(test.meta.store_claim(&OWN, Some(&CLAIM), 5), Ok(()));
    assert_eq!(test.meta.store_claim(&CHILD, None, 6), Ok(()));
    assert_eq!(test.meta.set_node_id(&OWN, &ID), Ok(()));
    assert_eq!(
        test.rows(all),
        ["x01*16 x08*16 x09*16 5", "x02*16 NULL NULL 6"]
    );
    assert_eq!(test.meta.node_id(&OWN), Ok(Some(ID)));
    assert_eq!(test.meta.node_id(&CHILD), Ok(None));
    assert_eq!(test.meta.node_id(&[3; 16]), Ok(None));

    assert_eq!(test.meta.store_claim(&OWN, None, 7), Ok(()));
    assert_eq!(test.rows(all)[0], "x01*16 NULL x09*16 5");
}

#[test]
fn an_id_that_is_none_is_not_told() {
    let test = Test::with_nodes();
    for id in ["x'01'", "'a text'", "7", "NULL"] {
        test.change(&format!("UPDATE node_instance SET node_id = {id}"));
        assert_eq!(test.meta.node_id(&CHILD), Ok(None), "{id}");
    }
    assert!(ERRORS.take().is_empty());
}

#[test]
fn another_claim_takes_the_ids_of_all_nodes_away() {
    let with_ids = ["x01*16 x08*16 x09*16", "x02*16 x08*16 x09*16"];
    let without = ["x01*16 x08*16 NULL", "x02*16 x08*16 NULL"];

    let test = Test::with_nodes();
    assert_eq!(test.meta.forget_node_ids(&OWN, Some(&CLAIM)), Ok(()));
    assert_eq!(test.instances(), with_ids);
    // only the claim of the own node counts
    test.meta.store_claim(&CHILD, Some(&[7; 16]), 5).unwrap();
    assert_eq!(test.meta.forget_node_ids(&OWN, Some(&CLAIM)), Ok(()));
    assert_eq!(test.meta.node_id(&CHILD), Ok(Some(ID)));
    // nobody knows with which claim the ids came
    test.change("UPDATE node_instance SET claim_id = NULL");
    assert_eq!(test.meta.forget_node_ids(&OWN, Some(&CLAIM)), Ok(()));
    assert_eq!(test.meta.node_id(&CHILD), Ok(Some(ID)));
    // a node that is not stored
    assert_eq!(test.meta.forget_node_ids(&[3; 16], None), Ok(()));
    assert_eq!(test.meta.node_id(&CHILD), Ok(Some(ID)));

    for claim in [Some(&[7; 16]), None] {
        let test = Test::with_nodes();
        assert_eq!(test.meta.forget_node_ids(&OWN, claim), Ok(()));
        assert_eq!(test.instances(), without);
    }
}

#[test]
fn a_node_that_is_unregistered_has_no_id_and_was_not_here_for_long() {
    let test = Test::with_nodes();
    let connected = "SELECT last_connected FROM host ORDER BY host_id";
    test.refuse("UPDATE ON host", "NEW.last_connected = 1");
    assert_eq!(test.meta.unregister_node(&CHILD), Err(Failure::Failed));
    assert_eq!(test.meta.node_id(&CHILD), Ok(Some(ID)));

    test.change("DROP TRIGGER refuse");
    assert_eq!(test.meta.unregister_node(&CHILD), Ok(()));
    assert_eq!(
        test.instances(),
        ["x01*16 x08*16 x09*16", "x02*16 x08*16 NULL"]
    );
    assert_eq!(test.rows(connected), ["1700000000", "1"]);
}

#[test]
fn the_node_of_an_earlier_guid_becomes_a_child() {
    let test = Test::with_nodes();
    let hops = "SELECT hops FROM host ORDER BY host_id";
    let node = Node {
        uuid: &[3; 16],
        hops: 0,
        ..NODE
    };
    test.meta.store_node(&node).unwrap();
    test.change("UPDATE host SET hops = 2 WHERE host_id = x'02020202020202020202020202020202'");
    // of a node that is gone
    test.meta.store_claim(&[4; 16], None, 5).unwrap();

    test.refuse("DELETE ON node_instance", "true");
    assert_eq!(test.meta.own_node(&[3; 16]), Err(Failure::Failed));
    assert_eq!(test.rows(hops), ["0", "2", "0"]);

    test.change("DROP TRIGGER refuse");
    assert_eq!(test.meta.own_node(&[3; 16]), Ok(()));
    assert_eq!(test.rows(hops), ["1", "2", "0"]);
    let instances = [
        "x01*16 x08*16 x09*16",
        "x02*16 x08*16 x09*16",
        "x03*16 NULL NULL",
    ];
    assert_eq!(test.instances(), instances);
}

#[test]
fn an_archived_node_comes_with_all_that_is_stored_of_it() {
    let test = Test::with_nodes();
    let info: [(&[u8], &[u8]); 2] = [(b"A", b"1"), (b"B", b"2\0hidden")];
    test.meta.store_node_info(&CHILD, &info, 5).unwrap();
    test.meta.store_node_info(&OWN, &[(b"C", b"3")], 5).unwrap();
    let labels = [label("_is_ephemeral", "true", 1), label("b", "", 2)];
    test.meta.store_node_labels(&CHILD, &labels, 5).unwrap();
    test.meta
        .store_node_labels(&OWN, &[label("c", "3", 1)], 5)
        .unwrap();

    let (result, nodes) = test.archived();
    let expected = ArchivedNode {
        uuid: CHILD,
        hostname: Some(c("child")),
        registry_hostname: Some(c("at registry")),
        os: Some(c("linux")),
        timezone: Some(c("Europe/Athens")),
        abbrev_timezone: Some(c("EET")),
        program_name: Some(c("netdata")),
        program_version: Some(c("v2")),
        update_every: 2,
        utc_offset: 7200,
        hops: 1,
        entries: 3600,
        last_connected_s: 1_700_000_000,
        is_ephemeral: true,
        is_registered: true,
        info: vec![(c("A"), c("1")), (c("B"), c("2"))],
        labels: vec![(c("_is_ephemeral"), c("true"), 1), (c("b"), c(""), 2)],
    };
    assert_eq!((result, nodes), (Ok(()), vec![expected]));

    test.meta
        .store_node_label(&CHILD, &label("_is_ephemeral", "false", 1), 5)
        .unwrap();
    test.meta.unregister_node(&CHILD).unwrap();
    let (_, nodes) = test.archived();
    assert_eq!(
        (nodes[0].is_ephemeral, nodes[0].is_registered),
        (false, false)
    );
    assert_eq!(nodes[0].last_connected_s, 1);
}

/// The columns of a table that an old Agent made may allow NULL, and SQLite keeps a text in a column for numbers.
#[test]
fn an_archived_node_is_read_with_the_rules_of_c() {
    let test = Test::new();
    test.change(
        "DROP TABLE host; CREATE TABLE host AS SELECT x'02020202020202020202020202020202' AS host_id, NULL AS hostname, \
         NULL AS registry_hostname, NULL AS update_every, NULL AS os, NULL AS timezone, 1.5 AS hops, NULL AS abbrev_timezone, \
         '-3600 s' AS utc_offset, NULL AS program_name, NULL AS program_version, NULL AS entries, NULL AS last_connected",
    );
    let node = ArchivedNode {
        uuid: CHILD,
        update_every: 1,
        utc_offset: -3600,
        hops: 1,
        ..ArchivedNode::default()
    };
    assert_eq!(test.archived(), (Ok(()), vec![node]));
    test.change("UPDATE host SET update_every = 0");
    assert_eq!(test.archived().1[0].update_every, 0);
}

#[test]
fn a_node_with_a_bad_uuid_is_left_out_and_told() {
    let test = Test::with_nodes();
    test.change("UPDATE host SET host_id = x'01', hops = 1 WHERE hops = 0");
    assert_eq!(test.archived_uuids(), [CHILD]);
    let errors = ERRORS.take();
    assert!(errors.len() == 1 && errors[0].starts_with("Skipping archived host: host_id"));
}

/// As the Agent does, which asks for the id of each node that it makes, and stores nodes meanwhile.
#[test]
fn everything_works_while_the_nodes_come() {
    let test = Test::with_nodes();
    let (mut nodes, mut ids) = (0, 0);
    let result = test.meta.archived_nodes(|node| {
        nodes += 1;
        assert_eq!(test.meta.node_id(&node.uuid), Ok(Some(ID)));
        assert_eq!(test.meta.store_node(&NODE), Ok(()));
    });
    assert_eq!((result, nodes), (Ok(()), 1));
    let result = test.meta.node_ids(|node, id| {
        ids += 1;
        assert_eq!(test.meta.set_node_id(node, id), Ok(()));
    });
    assert_eq!((result, ids), (Ok(()), 2));
}

#[test]
fn a_failure_is_told_and_the_nodes_come() {
    let test = Test::with_nodes();
    test.change("ALTER TABLE host_info RENAME TO gone");
    let (result, nodes) = test.archived();
    assert_eq!((result, nodes.len()), (Err(Failure::Failed), 1));

    test.change("DROP TABLE node_instance");
    let (result, nodes) = test.archived();
    assert_eq!((result, nodes.len()), (Err(Failure::Failed), 0));
    assert_eq!(
        test.meta.node_ids(|_, _| panic!("there are none")),
        Err(Failure::Failed)
    );
    assert_eq!(test.meta.node_id(&OWN), Err(Failure::Failed));
}

#[test]
fn the_ids_of_all_nodes() {
    let test = Test::with_nodes();
    test.meta.set_node_id(&CHILD, &[6; 16]).unwrap();
    // one without an id, one that is no node any more, and two that are damaged
    test.change(
        "INSERT INTO host (host_id, hostname) VALUES (x'03030303030303030303030303030303', 'a'), (x'04', 'b'),
             (x'05050505050505050505050505050505', 'c');
         INSERT INTO node_instance (host_id, node_id) VALUES (x'06060606060606060606060606060606', zeroblob(16));
         UPDATE node_instance SET node_id = zeroblob(16) WHERE host_id = x'04';
         UPDATE node_instance SET node_id = 'text' WHERE host_id = x'05050505050505050505050505050505';",
    );
    let mut ids = Vec::new();
    let result = test.meta.node_ids(|node, id| ids.push((*node, *id)));
    ids.sort_unstable();
    assert_eq!((result, ids), (Ok(()), vec![(OWN, ID), (CHILD, [6; 16])]));
    let mut errors = ERRORS.take();
    errors.sort_unstable();
    assert_eq!(errors.len(), 2);
    assert!(errors[0].contains("host_id is not") && errors[1].contains("node_id is not"));
}

#[test]
fn nodes_are_found_by_their_hostname() {
    let test = Test::with_nodes();
    test.change(
        "UPDATE host SET hostname = 'a' WHERE hops = 0;
         UPDATE host SET hostname = 'ALL_NODES' WHERE hops = 1;
         INSERT INTO host (host_id, hostname) VALUES (x'04', 'a')",
    );
    let named = |hostname| {
        let mut nodes = Vec::new();
        let give = |node: &[u8; 16]| {
            // the caller stores something of each node
            assert_eq!(test.meta.unregister_node(node), Ok(()));
            nodes.push(*node);
        };
        assert_eq!(test.meta.nodes_named(hostname, give), Ok(()));
        nodes.sort_unstable();
        nodes
    };
    assert_eq!(named(Some(b"a")), [OWN]);
    assert_eq!(named(Some(b"A")), [[0; 16]; 0]);
    assert_eq!(named(Some(b"ALL_NODES")), [CHILD]);
    assert_eq!(named(None), [OWN, CHILD]);
}

/// METASYNC stores charts for long, and children connect meanwhile.
#[test]
fn an_id_can_be_read_while_somebody_writes() {
    let test = Test::with_nodes();
    let _turn = test.meta.patient_turn().unwrap();
    test.change("BEGIN IMMEDIATE; UPDATE node_instance SET node_id = NULL");
    assert_eq!(test.meta.node_id(&OWN), Ok(Some(ID)));
    test.change("ROLLBACK");
}

#[test]
fn nothing_happens_after_the_end() {
    let test = Test::with_nodes();
    test.meta.close(Duration::MAX);
    assert_eq!(test.meta.store_node(&NODE), Err(Failure::Closed));
    assert_eq!(test.meta.node_id(&OWN), Err(Failure::Closed));
    let (result, nodes) = test.archived();
    assert_eq!((result, nodes.len()), (Err(Failure::Closed), 0));
    let named = test.meta.nodes_named(None, |_| panic!("it is closed"));
    assert_eq!(named, Err(Failure::Closed));
}
