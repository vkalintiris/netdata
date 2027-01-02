// SPDX-License-Identifier: GPL-3.0-or-later
//! The two files of the registry: what C wrote is read, what is written C reads, and damage is survived.

use std::fs;
use std::path::Path;

use nd_registry::Registry;
use serde_json::json;
use tempfile::TempDir;

use crate::{A, B, NOW, P, access, body, config, from_c, get, request, row, send, urls};

/// The lines of a file, sorted: the order of the URLs is free.
fn lines(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    lines.sort();
    lines
}

#[test]
fn reads_what_c_wrote() {
    let dir = from_c();
    let registry = Registry::open(config(dir.path()));

    let search = body(&get(&registry, &format!("action=search&for={A}"), P));
    let mut expected = vec![
        row(A, "http://one.example:19999/", 2, "renamed"),
        row(A, "http://two.example/", 1, "renamed"),
        row(A, "http://three.example/", 1, "renamed"),
    ];
    expected.sort();
    assert_eq!(urls(&search), expected);
    assert_eq!(search["urls"][0][2], json!(1_798_569_903_000_u64));

    let search = body(&get(&registry, &format!("action=search&for={B}"), P));
    let mut expected = vec![
        row(B, "http://two.example/", 1, "moved"),
        row(B, "https://b.example/x?y=1", 1, "moved"),
    ];
    expected.sort();
    assert_eq!(urls(&search), expected);

    let answer = get(
        &registry,
        &access(A, "http://one.example:19999/", "node-one"),
        P,
    );
    assert_eq!(answer.status, 200);
    let answer = body(&answer);
    assert_eq!(answer["person_guid"], P);
    let mut expected = vec![
        row(A, "http://one.example:19999/", 3, "node-one"),
        row(B, "http://two.example/", 2, "moved"),
        row(B, "https://b.example/x?y=1", 1, "bee"),
    ];
    expected.sort();
    assert_eq!(urls(&answer), expected);
}

/// Saving what was read from C gives C's lines back, with the log applied.
#[test]
fn writes_what_c_reads() {
    let dir = from_c();
    let db = dir.path().join("registry.db");
    let before = fs::read_to_string(&db).unwrap();
    let mut config = config(dir.path());
    // the two entries of the log are more than this: saved while opening
    config.save_every_entries = 1;
    let registry = Registry::open(config);

    // as C saves it, but for a flag it never reads and its totals, which count deleted URLs and one
    // session too many
    let mut expected = [
        "M\t6b33ffaf\t6b33ffaf\t00000004\taaaaaaaa-1111-4222-8333-000000000001",
        "M\t6b33ffaf\t6b33ffaf\t00000002\tbbbbbbbb-1111-4222-8333-000000000002",
        "P\t6b33ffaf\t6b33ffaf\t00000006\tcccccccc-0000-4000-8000-0000000000c1",
        "T\t0000000000000001\t0000000000000002\t0000000000000007\t0000000000000000\t0000000000000003\t0000000000000005",
        "U\t6b33ffaf\t6b33ffaf\t00000001\t00\tbbbbbbbb-1111-4222-8333-000000000002\tbee\thttps://b.example/x?y=1",
        "U\t6b33ffaf\t6b33ffaf\t00000002\t00\taaaaaaaa-1111-4222-8333-000000000001\trenamed\thttp://one.example:19999/",
        "U\t6b33ffaf\t6b33ffaf\t00000002\t00\tbbbbbbbb-1111-4222-8333-000000000002\tmoved\thttp://two.example/",
        "V\t6b33ffaf\t6b33ffaf\t00000001\t00\thttp://three.example/",
        "V\t6b33ffaf\t6b33ffaf\t00000001\t00\thttp://two.example/",
        "V\t6b33ffaf\t6b33ffaf\t00000001\t00\thttp://two.example/",
        "V\t6b33ffaf\t6b33ffaf\t00000001\t00\thttps://b.example/x?y=1",
        "V\t6b33ffaf\t6b33ffaf\t00000002\t00\thttp://one.example:19999/",
    ];
    expected.sort();
    assert_eq!(lines(&db), expected);
    assert_eq!(
        fs::read_to_string(dir.path().join("registry.db.old")).unwrap(),
        before
    );
    assert_eq!(fs::read(dir.path().join("registry-log.db")).unwrap(), b"");
    assert!(!dir.path().join("registry.db.tmp").exists());
    assert!(!dir.path().join("registry.db.old.tmp").exists());

    // and reading it again changes nothing
    let statistics = registry.statistics();
    drop(registry);
    let registry = Registry::open(self::config(dir.path()));
    assert_eq!(registry.statistics(), statistics);
}

#[test]
fn logs_every_change_and_replays_it() {
    let dir = from_c();
    let log = dir.path().join("registry-log.db");
    fs::write(&log, "").unwrap();
    let registry = Registry::open(config(dir.path()));

    get(&registry, &access(B, "http://new.example/", "new"), P);
    let delete =
        format!("action=delete&machine={B}&url=http://new.example/&delete_url=http://two.example/");
    assert_eq!(body(&get(&registry, &delete, P))["status"], "ok");

    let time = format!("{NOW:08x}");
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        format!(
            "A\t{time}\t{P}\t{B}\tnew\thttp://new.example/\n\
             D\t{time}\t{P}\t{B}\thttp://two.example/\thttp://new.example/\n"
        )
    );

    let search = format!("action=search&for={B}");
    let before = body(&get(&registry, &search, P));
    let statistics = registry.statistics();
    drop(registry);
    let registry = Registry::open(config(dir.path()));
    assert_eq!(body(&get(&registry, &search, P)), before);
    assert_eq!(registry.statistics(), statistics);
}

#[test]
fn survives_damaged_files() {
    let dir = from_c();
    let db = dir.path().join("registry.db");
    let log = dir.path().join("registry-log.db");
    let mut damaged = fs::read(&db).unwrap();
    damaged.extend_from_slice(b"garbage\nP\tshort\nU\t\n\0\0\0\0\n\xff\xfe\n");
    damaged.extend(std::iter::repeat_n(b'x', 100_000));
    fs::write(&db, damaged).unwrap();
    // a crash left half an entry
    let mut entries = fs::read(&log).unwrap();
    entries.extend_from_slice(b"A\t6b33");
    fs::write(&log, entries).unwrap();

    let registry = Registry::open(config(dir.path()));
    let statistics = registry.statistics().unwrap();
    assert_eq!((statistics.persons, statistics.machines), (1, 2));
    get(&registry, &access(A, "http://after.example/", "after"), P);
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.contains("A\t6b33\nA\t"), "{text}");
}

#[test]
fn a_failed_save_loses_nothing() {
    let dir = from_c();
    let db = dir.path().join("registry.db");
    let log = dir.path().join("registry-log.db");
    let before = fs::read(&db).unwrap();
    let tmp = dir.path().join("registry.db.tmp");
    fs::create_dir(&tmp).unwrap();
    let mut config = config(dir.path());
    config.save_every_entries = 2;
    let registry = Registry::open(config.clone());

    let visit = access(A, "http://after.example/", "after");
    let at = |now: i64| {
        let mut request = request(&visit, P);
        request.now = now;
        send(&registry, request);
    };
    at(NOW);
    assert_eq!(fs::read(&db).unwrap(), before);
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 3);

    // the next attempt waits a minute
    fs::remove_dir(&tmp).unwrap();
    at(NOW + 59);
    assert_eq!(fs::read(&db).unwrap(), before);
    // a leftover of an interrupted save is written over
    fs::write(&tmp, "half a database, longer than nothing").unwrap();
    at(NOW + 60);
    assert_ne!(fs::read(&db).unwrap(), before);
    assert_eq!(fs::read(&log).unwrap(), b"");
    assert!(!tmp.exists());

    let statistics = registry.statistics();
    drop(registry);
    assert_eq!(Registry::open(config).statistics(), statistics);
}

#[test]
fn refuses_what_is_not_a_file() {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join("registry.db")).unwrap();
    fs::create_dir(dir.path().join("registry-log.db")).unwrap();
    let registry = Registry::open(config(dir.path()));
    let response = get(&registry, &access(A, "http://x", "n"), "");
    assert_eq!(response.status, 200);
}

/// Lists this long took minutes to load when every URL was compared with all those before it. Such a fault would not
/// fail this test, only make it very slow.
#[test]
fn long_url_lists_are_loaded_in_order() {
    const URLS: u32 = 100_000;
    let dir = TempDir::new().unwrap();
    let times = "00000001\t00000001\t00000001";
    let url = |i: u32| format!("http://long.example/{}{i:08}", "x".repeat(80));
    let mut db = format!("M\t{times}\t{A}\n");
    for i in 0..URLS {
        db += &format!("V\t{times}\t00\t{}\n", url(i));
    }
    db += &format!("P\t{times}\t{P}\n");
    for i in 0..URLS {
        db += &format!("U\t{times}\t00\t{A}\tname\t{}\n", url(i));
    }
    fs::write(dir.path().join("registry.db"), db).unwrap();

    let registry = Registry::open(config(dir.path()));
    let statistics = registry.statistics().unwrap();
    assert_eq!(
        (statistics.persons_urls, statistics.machines_urls),
        (u64::from(URLS), u64::from(URLS))
    );
    // a URL that is visited again is shown first
    let answer = body(&get(&registry, &access(A, &url(1), "name"), P));
    assert_eq!(answer["urls"].as_array().unwrap().len(), URLS as usize);
    assert_eq!(
        (&answer["urls"][0][1], &answer["urls"][1][1]),
        (&json!(url(1)), &json!(url(0)))
    );
}
