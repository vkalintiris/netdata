// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

fn line(words: &str) -> CommandLine {
    parse(words.split_whitespace().map(OsString::from))
}

#[test]
fn defaults() {
    let got = line("");
    assert_eq!(got.action, Action::Collect);
    let o = got.options;
    assert_eq!((o.sensors_every, o.events_every), (5, 30));
    assert!(o.events && o.restart && !o.debug && !o.reread_sdr_cache);
    assert_eq!(o.sensor_flags, 0x21);
    assert_eq!(o.event_flags, 0x01);
    assert!(o.connection.hostname.is_none() && o.connection.driver_type.is_none());
    assert!(got.complaints.is_empty());
}

#[test]
fn seconds() {
    for (words, sensors, events, complaints) in [
        ("10", 10, 30, 0),
        ("60", 60, 60, 0),
        ("1", 5, 30, 1),
        ("10 20", 10, 30, 1),
        ("86400", 5, 30, 1),
        ("0", 5, 30, 1),
    ] {
        let got = line(words);
        assert_eq!(
            (
                got.options.sensors_every,
                got.options.events_every,
                got.complaints.len()
            ),
            (sensors, events, complaints),
            "{words}"
        );
    }
}

#[test]
fn the_order_of_words_changes_nothing() {
    let a = line("hostname 10.0.0.1 driver-type lanplus noauthcodecheck").options;
    let b = line("noauthcodecheck driver-type LANPLUS hostname 10.0.0.1").options;
    for o in [a, b] {
        assert_eq!(o.connection.protocol_version, Some(1));
        assert_eq!(o.connection.driver_type, None);
        // not for IPMI 2.0
        assert_eq!(o.connection.workaround_flags, 0);
    }
    for words in [
        "hostname host noauthcodecheck",
        "no-auth-code-check hostname host",
    ] {
        assert_eq!(
            line(words).options.connection.workaround_flags,
            0x20,
            "{words}"
        );
    }
    for words in ["noauthcodecheck", "noauthcodecheck hostname LocalHost"] {
        assert_eq!(
            line(words).options.connection.workaround_flags,
            0,
            "{words}"
        );
    }
    let inside = line("driver-type open").options.connection;
    assert_eq!(
        (inside.driver_type, inside.protocol_version),
        (Some(2), None)
    );
}

#[test]
fn a_value_that_is_missing_is_not_read() {
    for option in [
        "hostname",
        "username",
        "password",
        "driver-type",
        "ignore",
        "sdr-cache-dir",
    ] {
        let got = line(option);
        assert_eq!(got.complaints.len(), 1, "{option}");
        assert!(got.secrets.is_empty());
        assert!(got.options.connection.hostname.is_none());
    }
}

#[test]
fn secrets_and_lists() {
    let got = line(
        "5 username admin password pw hostname h:623 ignore 1,2,,3,0 ignore 9 ignore-status x4",
    );
    assert_eq!(got.secrets, [2, 4, 6]);
    let o = got.options;
    assert_eq!(o.connection.username.as_bytes(), b"admin");
    assert_eq!(o.connection.password.as_bytes(), b"pw");
    assert_eq!(
        o.connection.hostname.as_deref().map(|h| h.to_bytes()),
        Some(&b"h:623"[..])
    );
    assert_eq!(o.ignore, HashSet::from([1, 2, 3, 9]));
    assert_eq!(o.ignore_status, HashSet::from([4]));
}

#[test]
fn flags() {
    let o = line(
        "interpret-oem-data assume-system-event-record ignore-non-interpretable-sensors bridge-sensors \
         shared-sensors no-discrete-reading ignore-scanning-disabled assume-bmc-owner reread-sdr-cache no-sel no-restart",
    )
    .options;
    assert_eq!(
        o.sensor_flags,
        0x01 | 0x02 | 0x04 | 0x08 | 0x10 | 0x40 | 0x80
    );
    assert_eq!(o.event_flags, 0x07);
    assert!(o.reread_sdr_cache && !o.events && !o.restart);
}

#[test]
fn version_help_and_unknown_words() {
    assert_eq!(line("-V").action, Action::Version);
    assert_eq!(line("5 --help").action, Action::Help);
    // without effect in the C plugin too, whose test for it is never true
    assert_eq!(
        line("entity-sensor-names").complaints,
        ["ignoring parameter 'entity-sensor-names'"]
    );
}
