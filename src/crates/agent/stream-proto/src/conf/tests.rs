// SPDX-License-Identifier: GPL-3.0-or-later
//! Cases of the unit tests of `stream-conf.c`, and the defaults of its loader.

use super::*;
use crate::compression::CompressionAlgorithm;

const KEY: &str = "22222222-2222-2222-2222-222222222222";
const MACHINE: &str = "33333333-3333-3333-3333-333333333333";

fn conf(entries: &[(&str, &str, &str)]) -> ConfSections {
    let mut conf = ConfSections::new();
    for (section, name, value) in entries {
        conf.set(section, name, value);
    }
    conf
}

fn defaults() -> ReceiverDefaults {
    ReceiverDefaults {
        db_mode: DbMode::DbEngine,
        dbengine_enabled: true,
        history_entries: 3600,
        health_enabled: true,
        health_log_retention_s: 432_000,
        update_every: 1,
        replication: Replication::default(),
    }
}

#[test]
fn the_health_log_of_a_child_is_kept_at_least_a_day() {
    let kept = |c: &ConfSections, of_parent| {
        let defaults = ReceiverDefaults {
            health_log_retention_s: of_parent,
            ..defaults()
        };
        let stream = StreamConf::load(c, &StreamDefaults::default());
        let conf = stream.receiver(c, KEY, MACHINE, &defaults);
        conf.health_log_retention_s
    };
    let of_key = |value| conf(&[(KEY, "health log retention", value)]);
    assert_eq!(kept(&ConfSections::new(), 200_000), 200_000);
    assert_eq!(kept(&of_key("3d"), 200_000), 3 * 86400);
    // never less than a day, as in C
    assert_eq!(kept(&of_key("1h"), 200_000), 86400);
    assert_eq!(kept(&ConfSections::new(), 60), 86400);
}

#[test]
fn the_stream_section_has_defaults_and_limits() {
    let load = |c: &ConfSections| StreamConf::load(c, &StreamDefaults::default());
    let empty = load(&ConfSections::new());
    assert!(
        !empty.enabled
            && !empty.incomplete
            && empty.compression_enabled
            && empty.verify_certificate
    );
    assert_eq!(
        (
            empty.buffer_max_size,
            empty.reconnect_delay_s,
            empty.timeout_s
        ),
        (10 << 20, 15, 300)
    );
    assert_eq!(
        (empty.default_port, empty.initial_clock_resync_iterations),
        (19999, 60)
    );
    assert_eq!(empty.send_charts_matching.as_deref(), Some("*"));

    let lonely = load(&conf(&[(STREAM, "enabled", "yes")]));
    assert!(!lonely.enabled && lonely.incomplete);

    let set = load(&conf(&[
        (STREAM, "enabled", "On"),
        (STREAM, "destination", "parent"),
        (STREAM, "api key", KEY),
        (STREAM, "timeout seconds", "2m"),
        (STREAM, "reconnect delay", "1"),
        (STREAM, "buffer size bytes", "1MiB"),
        (STREAM, "zstd compression level", "7"),
        (STREAM, "ssl skip certificate verification", "yes"),
    ]));
    assert!(set.enabled && !set.verify_certificate);
    assert_eq!(
        (set.timeout_s, set.reconnect_delay_s, set.buffer_max_size),
        (120, 5, 1 << 20)
    );
    assert_eq!(
        set.compression_levels,
        CompressionLevels {
            zstd: 7,
            ..Default::default()
        }
    );

    let both = load(&conf(&[
        (STREAM, "buffer size", "2MiB"),
        (STREAM, "buffer size bytes", "500"),
    ]));
    assert_eq!(both.buffer_max_size, 500);
}

// Expected values: size_parse_bytes() of the C daemon.
#[test]
fn sizes_are_parsed_as_in_c() {
    let size = |v| {
        StreamConf::load(
            &conf(&[(STREAM, "buffer size", v)]),
            &StreamDefaults::default(),
        )
        .buffer_max_size
    };
    let cases = [
        ("1.5KiB", 1536),
        ("2 M", 2_000_000),
        ("1e3", 1000),
        ("0x2.5M", 2_312_500),
        ("0x10", 16),
        // 216200929611454880 bytes, which C cuts to 32 bits
        ("0x300199999999999", u32::MAX),
        ("off", 0),
        ("-1", 10 << 20),
        ("1Gi", 10 << 20),
        ("0x2.5off", 10 << 20),
    ];
    for (value, expected) in cases {
        assert_eq!(size(value), expected, "{value}");
    }
}

#[test]
fn the_section_of_a_machine_comes_before_that_of_its_key() {
    let c = conf(&[
        (STREAM, "enabled", "yes"),
        (STREAM, "destination", "up"),
        (STREAM, "api key", "k"),
        (KEY, "db", "ram"),
        (KEY, "history", "100"),
        (KEY, "health enabled", "on demand"),
        (KEY, "postpone alarms on connect seconds", "1m30s"),
        (KEY, "compression algorithms order", "gzip"),
        (KEY, "update every", "9"),
        (KEY, "seconds to replicate", "1d"),
        (MACHINE, "retention", "2"),
        (MACHINE, "health enabled", "Yes"),
        (MACHINE, "proxy destination", ""),
        (MACHINE, "enable replication", "no"),
    ]);
    let stream = StreamConf::load(&c, &StreamDefaults::default());
    let r = stream.receiver(&c, KEY, MACHINE, &defaults());
    assert_eq!(
        (r.db_mode, r.history_entries, r.health),
        (DbMode::Ram, 5, HealthMode::Auto)
    );
    assert_eq!(
        (r.health_delay_s, r.health_log_retention_s, r.update_every),
        (90, 432000, 1)
    );
    assert_eq!(
        (
            r.proxy_enabled,
            r.proxy_destination,
            r.proxy_api_key.as_deref()
        ),
        (true, None, Some("k"))
    );
    assert_eq!(
        r.replication,
        Replication {
            enabled: false,
            period: 86400,
            step: 3600
        }
    );
    assert_eq!(
        r.compression_order.algorithms()[0],
        CompressionAlgorithm::Gzip
    );
    assert_eq!(r.keepalive, Keepalive::Auto);
}

#[test]
fn a_child_gets_the_default_database_when_there_is_no_dbengine() {
    let no_engine = ReceiverDefaults {
        db_mode: DbMode::Ram,
        dbengine_enabled: false,
        ..defaults()
    };
    let c = conf(&[(KEY, "db", "dbengine"), (MACHINE, "update every", "2")]);
    let r = StreamConf::load(&c, &StreamDefaults::default()).receiver(&c, KEY, MACHINE, &no_engine);
    assert!(r.dbengine_unavailable && r.db_mode == DbMode::Ram);
    assert_eq!(r.update_every, 2);
}

#[test]
fn the_tcp_keepalive_of_a_child_is_between_30_seconds_and_an_hour() {
    use Keepalive::*;
    let cases = [
        ("auto", Auto),
        ("0", Off),
        ("0ms", Off),
        ("off", Off),
        ("never", Off),
        ("0.1ns", Idle(30)),
        ("-0.1ns", Auto),
        ("0.1ns ago", Auto),
        ("0.1nsago", Auto),
        ("1e-400ns", Idle(30)),
        ("1e-400ns ago", Auto),
        ("0e-400ns", Off),
        ("1ms", Idle(30)),
        ("2m", Idle(120)),
        ("2h", Idle(3600)),
        ("invalid", Auto),
        // without a unit these are seconds
        ("45", Idle(45)),
        ("120", Idle(120)),
        ("600", Idle(600)),
        ("3601", Idle(3600)),
        ("1.5", Idle(30)),
        ("", Auto),
    ];
    for (value, expected) in cases {
        assert_eq!(Keepalive::parse(value), expected, "{value}");
    }
    let c = conf(&[
        (KEY, "tcp keepalive idle", "2m"),
        (MACHINE, "tcp keepalive idle", "3m"),
    ]);
    assert_eq!(Keepalive::resolve(&c, KEY, MACHINE), Idle(180));
}

// Expected values: inicfg_get_duration_seconds() of the C daemon, followed by the clamp of
// stream_conf_receiver_config().
#[test]
fn the_update_every_of_a_child_is_never_negative() {
    let receive = |option: Option<&str>, update_every| {
        let mut c = ConfSections::new();
        if let Some(value) = option {
            c.set(MACHINE, "update every", value);
        }
        let defaults = ReceiverDefaults {
            update_every,
            ..defaults()
        };
        StreamConf::load(&c, &StreamDefaults::default())
            .receiver(&c, KEY, MACHINE, &defaults)
            .update_every
    };
    let cases = [
        (None, 5, 5),
        (None, 0, 0),
        (None, -1, 1),
        (None, -90, 90),
        (None, i32::MIN, 1),
        (Some("-3"), 1, 3),
        (Some("2m"), -1, 120),
        (Some("junk"), 7, 7),
        (Some("junk"), -7, 1),
    ];
    for (value, default, expected) in cases {
        assert_eq!(receive(value, default), expected, "{value:?} {default}");
    }
}

#[test]
fn numbers_too_large_for_their_option_do_not_come_round() {
    let c = conf(&[
        (STREAM, "buffer size", "4GiB"),
        (STREAM, "default port", "85535"),
        (STREAM, "initial clock resync iterations", "65596"),
        (STREAM, "gzip compression level", "4294967297"),
        (KEY, "retention", "4294967296"),
    ]);
    let stream = StreamConf::load(&c, &StreamDefaults::default());
    assert_eq!(
        (
            stream.buffer_max_size,
            stream.default_port,
            stream.initial_clock_resync_iterations,
            stream.compression_levels.gzip,
        ),
        (u32::MAX, u16::MAX, u16::MAX, i32::MAX)
    );
    let receiver = stream.receiver(&c, KEY, MACHINE, &defaults());
    assert_eq!(receiver.history_entries, i32::MAX);
}
