// SPDX-License-Identifier: GPL-3.0-or-later
//! Cases of `stream_path_json_unittest()` in `stream-path.c`.

use super::*;

const HOST: &str = "11111111-2222-3333-4444-555555555555";
const PARENT: &str = "66666666-7777-8888-9999-aaaaaaaaaaaa";

fn id(text: &str) -> Uuid {
    Uuid::try_parse(text).unwrap()
}

/// One entry with the numbers written as given.
fn entry(host: &str, hops: &str, since: &str, first: &str, start: &str, stop: &str) -> String {
    format!(
        "{{\"version\":1,\"hostname\":\"h\",\"host_id\":\"{host}\",\"node_id\":null,\"claim_id\":null,\
         \"hops\":{hops},\"since\":{since},\"first_time_t\":{first},\"start_time\":{start},\"shutdown_time\":{stop},\
         \"capabilities\":[\"V1\"],\"flags\":[]}}"
    )
}

fn path(entries: &[String]) -> (StreamPath, Applied) {
    let mut path = StreamPath::default();
    let json = format!(
        "{{\"version\":1,\"streaming_path\":[{}]}}",
        entries.join(",")
    );
    let applied = path.apply(&json).unwrap();
    (path, applied)
}

fn one(
    hops: &str,
    since: &str,
    first: &str,
    start: &str,
    stop: &str,
) -> Option<(i16, u32, u32, i64, i64)> {
    let (path, _) = path(&[entry(HOST, hops, since, first, start, stop)]);
    path.entries().first().map(|e| {
        (
            e.hops,
            e.start_time_ms,
            e.shutdown_time_ms,
            e.since,
            e.first_time,
        )
    })
}

#[test]
fn numbers_of_an_entry_are_read_as_in_c() {
    let max = "4294967295";
    assert_eq!(
        one("32767", "1", "0", max, max),
        Some((32767, u32::MAX, u32::MAX, 1, 0))
    );
    assert_eq!(one("0", "\"1\"", "\"0\"", "0", "0"), Some((0, 0, 0, 1, 0)));
    assert_eq!(one("true", "\"true\"", "\"null\"", "null", "false"), None);
    assert_eq!(
        one("true", "true", "null", "null", "false"),
        Some((1, 0, 0, 1, 0))
    );
    assert_eq!(one("\"1.9\"", "1", "1", "1", "1"), None);
    assert_eq!(
        one("1.9", "1.9", "1.9", "1.9", "1.9"),
        Some((1, 1, 1, 1, 1))
    );
    assert_eq!(
        one("0.9", "1", "0.9", "-0.5", "-0.5"),
        Some((0, 0, 0, 1, 0))
    );
    for hops in ["-65536", "-1", "65536", "\"65536\""] {
        assert_eq!(one(hops, "1", "1", "0", "0"), None, "{hops}");
    }
    for time in ["-1", "4294967296", "\"4294967296\""] {
        assert_eq!(one("0", "1", "1", time, "0"), None, "{time}");
        assert_eq!(one("0", "1", "1", "0", time), None, "{time}");
    }
    let limit = i64::MAX.to_string();
    assert_eq!(
        one("0", &limit, &limit, "0", "0"),
        Some((0, 0, 0, i64::MAX, i64::MAX))
    );
    for over in ["9223372036854775808", "\"9223372036854775808\""] {
        assert_eq!(one("0", over, "1", "0", "0"), None);
        assert_eq!(one("0", "1", over, "0", "0"), None);
    }
    assert_eq!(one("0", "1", "-1", "0", "0"), Some((0, 0, 0, 1, 0)));
    assert_eq!(one("0", "1", "\"-1\"", "0", "0"), None);
}

#[test]
fn entries_without_a_host_or_of_wrong_types_are_rejected() {
    let good = entry(HOST, "0", "1", "0", "0", "0");
    for bad in [
        good.replace("\"h\"", "\"\""),
        good.replace("\"h\"", "null"),
        good.replace(HOST, "00000000-0000-0000-0000-000000000000"),
        good.replace(HOST, "11111111222233334444555555555555"),
        good.replace("\"node_id\":null,", ""),
        good.replace("[\"V1\"]", "[]"),
        good.replace("[\"V1\"]", "[\"V1\",2]"),
        good.replace("\"capabilities\":[\"V1\"],", ""),
        good.replace("\"flags\":[]", "\"flags\":[1]"),
        "5".to_string(),
    ] {
        let (path, applied) = path(std::slice::from_ref(&bad));
        assert!(path.entries().is_empty(), "{bad}");
        assert_eq!(applied.rejected.len(), 1);
    }
    let (path, _) = path(&[good
        .replace("\"flags\":[]", "\"flags\":7")
        .replace("\"h\"", "7")]);
    assert_eq!(path.entries()[0].hostname, "7");
}

#[test]
fn an_applied_path_replaces_the_one_before() {
    let (mut path, applied) = path(&[
        entry(PARENT, "1", "1", "0", "5", "7"),
        entry(HOST, "0", "1", "0", "0", "0"),
    ]);
    assert!(applied.changed);
    assert_eq!(path.entries()[0].host_id, id(HOST));
    assert!(path.is_before_us(id(HOST), id(PARENT), 1));
    assert!(!path.is_before_us(id(PARENT), id(HOST), 1));
    assert!(!path.is_before_us(Uuid::nil(), Uuid::nil(), 1));
    assert_eq!(path.reboot_time_ms(id(PARENT)), 12);

    assert_eq!(path.apply("{"), Err(PathError::NotJson));
    assert_eq!(path.apply("null"), Err(PathError::NotJson));
    assert_eq!(path.entries().len(), 2);
    assert!(path.apply("{}").unwrap().changed);
    assert!(path.entries().is_empty());
}

#[test]
fn what_is_behind_a_parent_that_disconnects_leaves_the_path() {
    let own = id(HOST);
    let (mut both, _) = path(&[
        entry(HOST, "0", "1", "0", "0", "0"),
        entry(PARENT, "1", "1", "0", "0", "0"),
    ]);
    assert!(both.parent_disconnected(own, true));
    assert_eq!(both.entries().len(), 1);
    let (mut parent, _) = path(&[entry(PARENT, "1", "1", "0", "0", "0")]);
    assert!(!parent.parent_disconnected(own, false));
    assert!(parent.parent_disconnected(own, true));
    assert!(parent.entries().is_empty());
}

#[test]
fn the_own_entry_is_written_and_read_back() {
    let own = PathEntry::own(&OwnEntry {
        hostname: "a\"b\\c\n\u{1b}é",
        host_id: id(HOST),
        node_id: Uuid::nil(),
        claim_id: id(PARENT),
        start_time_ms: 2,
        shutdown_time_ms: 3,
        capabilities: Capabilities::V1 | Capabilities::LZ4,
        receiver: None,
        is_local: true,
        agent_start: 100,
        ephemeral: false,
        virtual_host: false,
        health: true,
        ml: true,
        first_time: 50,
    });
    let json = StreamPath::default().to_json(&own);
    assert_eq!(
        json,
        format!(
            "{{\"version\":1,\"streaming_path\":[{{\"version\":1,\"hostname\":\"a\\\"b\\\\c\\n\\u001Bé\",\
             \"host_id\":\"{HOST}\",\"node_id\":null,\"claim_id\":\"{PARENT}\",\"hops\":0,\"since\":100,\
             \"first_time_t\":50,\"start_time\":2,\"shutdown_time\":3,\"capabilities\":[\"V1\",\"LZ4\"],\
             \"flags\":[\"aclk\",\"health\",\"ml\"]}}]}}"
        )
    );

    // what was written is read back, and the own entry replaces its stored copy
    let mut path = StreamPath::default();
    assert!(path.apply(&json).unwrap().changed);
    assert_eq!(path.entries(), std::slice::from_ref(&own));
    let stale = PathEntry {
        hops: -1,
        ..own.clone()
    };
    assert_eq!(path.to_json(&stale).matches("\"hops\"").count(), 1);
}

// rrdhost_stream_path_total_reboot_time_ms() adds two uint32_t fields.
#[test]
fn reboot_time_wraps_at_32_bits() {
    let (path, _) = path(&[entry(HOST, "0", "1", "0", "4294967295", "2")]);
    assert_eq!(path.reboot_time_ms(id(HOST)), 1);
}

// Expected values: json_tokener_parse() of json-c.
#[test]
fn json_may_be_nested_as_deep_as_c_takes_it() {
    let nested = |levels: usize, leaf: &str| {
        let text = format!("{}{leaf}{}", "[".repeat(levels), "]".repeat(levels));
        StreamPath::default().apply(&text).is_ok()
    };
    assert!(nested(32, "") && nested(31, "1"));
    assert!(!nested(32, "1") && !nested(32, "{}") && !nested(33, ""));
}

/// The longest entry an agent writes: a hostname as long as DNS has them, every capability and flag.
fn longest_entry(n: u32) -> String {
    let id = Uuid::from_u128(u128::from(n) + 1);
    let own = PathEntry {
        hostname: "h".repeat(253),
        host_id: id,
        node_id: id,
        claim_id: id,
        hops: i16::MAX,
        since: i64::MAX,
        first_time: i64::MAX,
        start_time_ms: u32::MAX,
        shutdown_time_ms: u32::MAX,
        capabilities: Capabilities::all(),
        flags: PathFlags::all(),
    };
    let json = StreamPath::default().to_json(&own);
    let from = json.find("[{").unwrap() + 1;
    json[from..json.len() - 2].to_string()
}

fn longest_path(entries: u32) -> String {
    let entries: Vec<String> = (0..entries).map(longest_entry).collect();
    format!(
        "{{\"version\":1,\"streaming_path\":[{}]}}",
        entries.join(",")
    )
}

#[test]
fn the_longest_honest_path_is_taken_and_a_longer_text_is_not_parsed() {
    let json = longest_path(1024);
    let mut path = StreamPath::default();
    assert!(path.apply(&json).unwrap().rejected.is_empty());
    assert_eq!(path.entries().len(), 1024);

    let longer = json + &" ".repeat(1 << 16);
    assert!(path.apply(&longer).is_err());
    assert_eq!(path.entries().len(), 1024);
}

#[test]
fn a_path_of_more_agents_than_there_can_be_leaves_no_entry() {
    let entries = vec![entry(HOST, "0", "1", "0", "0", "0"); 1025];
    let (path, applied) = path(&entries);
    assert!(path.entries().is_empty());
    assert_eq!(
        applied.rejected,
        ["array has 1025 items, the maximum is 1024"]
    );
}
