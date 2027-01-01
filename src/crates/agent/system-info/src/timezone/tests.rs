// SPDX-License-Identifier: GPL-3.0-or-later
use std::os::unix::fs::symlink;

use super::*;
use crate::unix::timezone::detect_name;

/// A zone file with a summer time (`DST`, two hours east) from 1000 to 2000 seconds and `STD` around it.
const ZONE: &[u8] = b"TZif2\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\
    \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x01\0\0\0\x04\0\0\0\0\0\0UTC\0\
    TZif2\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\
    \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x02\0\0\0\x02\0\0\0\x08\
    \0\0\0\0\0\0\x03\xe8\0\0\0\0\0\0\x07\xd0\x01\0\
    \0\0\x0e\x10\0\0\0\0\x1c\x20\x01\x04STD\0DST\0\n\n";

struct Machine {
    dir: tempfile::TempDir,
    sources: Sources,
}

fn machine() -> Machine {
    let dir = tempfile::tempdir().unwrap();
    let zoneinfo = dir.path().join("usr/share/zoneinfo");
    std::fs::create_dir_all(zoneinfo.join("Test")).unwrap();
    std::fs::write(zoneinfo.join("Test/Zone"), ZONE).unwrap();
    let sources = Sources {
        localtime: dir.path().join("localtime"),
        timezone_file: dir.path().join("timezone"),
        zoneinfo,
    };
    Machine { dir, sources }
}

fn at(sources: &Sources, name: &str, now: i64) -> (String, i32) {
    let timezone = zone_at(sources, name, true, false, now);
    (timezone.abbreviation, timezone.offset)
}

// the answers are those of timezone_info_from_tzfile() for the same file and times
#[test]
fn reads_zone_files_as_c_does() {
    let machine = machine();
    for (now, abbreviation, offset) in [
        (0, "STD", 3600),
        (999, "STD", 3600),
        (1000, "DST", 7200),
        (1999, "DST", 7200),
        (2000, "STD", 3600),
        (1_800_000_000, "STD", 3600),
    ] {
        let found = at(&machine.sources, "Test/Zone", now);
        assert_eq!(found, (abbreviation.to_string(), offset), "{now}");
    }
}

#[test]
fn a_zone_that_cannot_be_read_gives_the_local_one_or_utc() {
    let machine = machine();
    let sources = &machine.sources;
    for name in [
        "Test/Nowhere",
        "../zoneinfo/Test/Zone",
        "/etc/localtime",
        "",
    ] {
        assert_eq!(at(sources, name, 1500), ("UTC".to_string(), 0), "{name}");
    }
    symlink(sources.zoneinfo.join("Test/Zone"), &sources.localtime).unwrap();
    assert_eq!(at(sources, "Test/Nowhere", 1500), ("DST".to_string(), 7200));
    std::fs::write(sources.zoneinfo.join("Test/Broken"), &ZONE[..60]).unwrap();
    assert_eq!(at(sources, "Test/Broken", 0), ("STD".to_string(), 3600));
}

#[test]
fn the_name_comes_from_the_link_then_from_the_file() {
    let machine = machine();
    let sources = &machine.sources;
    assert_eq!(detect_name(sources), None);

    std::fs::write(&sources.timezone_file, " Europe/Athens\n\0junk").unwrap();
    assert_eq!(detect_name(sources).as_deref(), Some("Europe/Athens"));

    // a link that does not lead into the zone database says nothing
    let elsewhere = machine.dir.path().join("elsewhere");
    symlink(&elsewhere, &sources.localtime).unwrap();
    assert_eq!(detect_name(sources).as_deref(), Some("Europe/Athens"));

    std::fs::remove_file(&sources.localtime).unwrap();
    let database = if cfg!(target_os = "macos") {
        "/var/db/timezone/zoneinfo"
    } else {
        "/usr/share/zoneinfo"
    };
    symlink(format!("{database}/Asia/Kolkata"), &sources.localtime).unwrap();
    assert_eq!(detect_name(sources).as_deref(), Some("Asia/Kolkata"));
}

#[test]
fn tz_names_the_zone_unless_it_is_a_path() {
    let machine = machine();
    let sources = &machine.sources;
    std::fs::write(&sources.timezone_file, "Test/Zone\n").unwrap();
    assert_eq!(
        detect(sources, Some("Asia/Kolkata"), 0).name,
        "Asia/Kolkata"
    );
    for tz in [None, Some(""), Some(":/etc/localtime")] {
        assert_eq!(detect(sources, tz, 0).name, "Test/Zone", "{tz:?}");
    }
    let unsafe_name = detect(sources, Some("../secret"), 0);
    assert_eq!(
        (unsafe_name.name.as_str(), unsafe_name.is_tzdb_name),
        ("unknown", true)
    );
}

#[test]
fn without_a_name_the_abbreviation_stands_in() {
    let machine = machine();
    let sources = &machine.sources;
    assert_eq!(detect(sources, None, 0).name, "unknown");

    std::fs::write(&sources.localtime, ZONE).unwrap();
    let detected = detect(sources, None, 1500);
    assert_eq!(
        (detected.name.as_str(), detected.is_tzdb_name),
        ("DST", false)
    );
    let timezone = detected.resolve(sources, None, 1500);
    assert_eq!((timezone.name.as_str(), timezone.offset), ("DST", 7200));
}

#[test]
fn the_configured_name_wins_and_empty_is_not_configured() {
    let machine = machine();
    let sources = &machine.sources;
    let detected = Detected {
        name: "Test/Zone".to_string(),
        is_tzdb_name: true,
    };
    let empty = detected.resolve(sources, Some(""), 1500);
    assert_eq!(
        (empty.name.as_str(), empty.user_configured),
        ("Test/Zone", false)
    );

    let set = Detected {
        name: "CET".to_string(),
        is_tzdb_name: false,
    }
    .resolve(sources, Some("Test/Zone"), 1500);
    assert!(set.user_configured && set.is_tzdb_name);
    assert_eq!((set.abbreviation.as_str(), set.offset), ("DST", 7200));
}

#[test]
fn a_rule_in_place_of_a_name_is_followed() {
    let machine = machine();
    assert_eq!(at(&machine.sources, "JST-9", 0), ("JST".to_string(), 32400));
}

#[test]
fn refreshing_keeps_what_was_configured_and_follows_the_machine() {
    let machine = machine();
    let sources = &machine.sources;
    std::fs::write(&sources.timezone_file, "Test/Zone\n").unwrap();
    let detected = detect(sources, None, 0);

    let configured = detected.resolve(sources, Some("JST-9"), 0);
    let twice = configured
        .refreshed(sources, None, 1500)
        .refreshed(sources, None, 1500);
    assert_eq!(twice, configured);

    let summer = detected
        .resolve(sources, None, 0)
        .refreshed(sources, None, 1500);
    assert_eq!((summer.abbreviation.as_str(), summer.offset), ("DST", 7200));

    let from_tz = detect(sources, Some("JST-9"), 0).resolve(sources, None, 0);
    assert_eq!(from_tz.refreshed(sources, Some("JST-9"), 0), from_tz);
    assert_eq!(from_tz.refreshed(sources, None, 0).name, "Test/Zone");
}
