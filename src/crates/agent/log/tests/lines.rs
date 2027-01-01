// SPDX-License-Identifier: GPL-3.0-or-later
//! The lines of the files, against those of the C daemon.
//!
//! The expected lines were written by a C program linked with libnetdata that set the same fields with
//! `ND_LOG_STACK` and called `nd_log()`; `time`, `tid` and `thread` are removed.

mod common;

use common::{ERROR, lines, logger, objects, settings};
use nd_log::msgid;
use tracing::field::Empty;

const C_PLAIN: &[&str] = &[
    r#"comm=netdata source=daemon level=info msg=plain"#,
    r#"comm=netdata source=daemon level=info msg="say \"q\" back\\slash x=y\ttab\nnewline \u0001 é € end""#,
    r#"comm=netdata source=daemon level=error errno="2, No such file or directory" msg="cannot open '/tmp/x'""#,
    r#"comm=netdata source=daemon level=error errno="9999, Unknown error 9999" msg=odd"#,
    r#"comm=netdata source=daemon level=notice msg=word"#,
    r#"comm=netdata source=daemon level=warning msg="key=value""#,
    r#"comm=netdata source=daemon level=critical msg=c"#,
    r#"comm=netdata source=daemon level=alert msg=a"#,
    r#"comm=netdata source=daemon level=emergency msg=e"#,
];

fn plain() {
    tracing::info!("plain");
    tracing::info!("say \"q\" back\\slash x=y\ttab\nnewline \u{1} é € end");
    tracing::error!(errno = 2, "cannot open '{}'", "/tmp/x");
    tracing::error!(errno = 9999, "odd");
    tracing::info!(priority = "notice", "word");
    tracing::warn!("key=value");
    tracing::info!(priority = "crit", "c");
    tracing::info!(priority = "alert", "a");
    tracing::info!(priority = "emergency", "e");
    // filtered out by the level
    tracing::debug!("not there");
}

const C_REQUEST: &str = r#"comm=netdata source=daemon level=info msg_id=acb33cb95778476baac702eb7e4e151d module=mod node="node one" instance=disk.sda context=disk.io dimension=reads src_transport=https role=admin permissions=0x1a src_ip=10.0.0.1 src_port=4321 src_forwarded_host=fh src_forwarded_for=ff src_capabilities=7 dst_transport=http dst_ip=::1 dst_port=19999 dst_capabilities="V1 V2" req_method=GET code=200 conn=0 transaction=123456789abcdef0123456789abcdef0 sent_bytes=10 size_bytes=20 prep_ut=30 sent_ut=40 total_ut=70"#;

fn request() {
    let span = tracing::debug_span!(
        "request",
        msg_id = msgid::ACLK_CONNECTION,
        module = "mod",
        node = "node one",
        instance = "disk.sda",
        context = "disk.io",
        dimension = "reads",
        src_transport = "https",
        account = "00000000-0000-0000-0000-000000000000",
        user = "",
        role = "admin",
        permissions = format_args!("0x{:x}", 0x1a),
        src_ip = "10.0.0.1",
        src_port = "4321",
        src_forwarded_host = "fh",
        src_forwarded_for = "ff",
        src_capabilities = 7u64,
        dst_transport = "http",
        dst_ip = "::1",
        dst_port = 19999u16,
        dst_capabilities = "V1 V2",
        req_method = "GET",
        code = Empty,
        conn = 0u64,
        transaction = "12345678-9abc-def0-1234-56789abcdef0",
        sent_bytes = Empty,
        size_bytes = Empty,
        prep_ut = 30u64,
        sent_ut = 40u64,
        total_ut = 70u64,
    );
    span.record("code", 200u64);
    span.record("sent_bytes", 10u64).record("size_bytes", 20u64);
    let _guard = span.enter();
    tracing::info!("all request fields");
    // the access log has no message
    tracing::info!("");
}

const C_ALERT: &str = r#"comm=netdata source=health level=info alert_id=1 alert_unique_id=2 alert_event_id=3 alert_transition_id=123456789abcdef0123456789abcdef0 alert_config=00000000000000000000000000000001 alert=high_cpu alert_class=Utilization alert_component=CPU alert_type=System alert_exec=/bin/notify alert_recipient=sysadmin alert_duration=-5 alert_value=3.1415927 alert_value_old=null alert_status=WARNING alert_status_old=CLEAR alert_units=% alert_summary="cpu is high" alert_info="line1\nline2" alert_notification_timestamp=2023-11-14T22:13:20.123Z request="/api/v1/x?a=b c" msg="alert fields""#;

fn alert() {
    let span = tracing::info_span!(
        "alert",
        source = "health",
        alert_id = 1u32,
        alert_unique_id = 2u32,
        alert_event_id = 3u32,
        alert_transition_id = "123456789abcdef0123456789abcdef0",
        alert_config = "00000000-0000-0000-0000-000000000001",
        alert = "high_cpu",
    );
    let _guard = span.enter();
    tracing::info!(
        alert_class = "Utilization",
        alert_component = "CPU",
        alert_type = "System",
        alert_exec = "/bin/notify",
        alert_recipient = "sysadmin",
        alert_duration = -5i64,
        alert_value = std::f64::consts::PI - 0.000_000_003_589_793,
        alert_value_old = f64::NAN,
        alert_status = "WARNING",
        alert_status_old = "CLEAR",
        alert_units = "%",
        alert_summary = "cpu is high",
        alert_info = "line1\nline2",
        alert_notification_timestamp = 1_700_000_000_123_456u64,
        request = "/api/v1/x?a=b c",
        "alert fields"
    );
}

/// `time` in UTC, as in the C run.
fn utc() -> bool {
    nd_text::datetime::rfc3339(0, 0, false).starts_with("1970-01-01T00:00:00")
}

#[cfg_attr(windows, ignore = "the texts of errors are those of Unix")]
#[test]
fn logfmt_lines_are_those_of_c() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    logger.configure(&settings(dir.path(), "logfmt"));
    tracing::subscriber::with_default(logger.subscriber(), || {
        plain();
        request();
        alert();
    });

    let daemon = lines(dir.path().join("daemon.log"));
    // the text for an unknown error is that of the library of C
    let plain: Vec<String> = daemon[..C_PLAIN.len()]
        .iter()
        .map(|line| {
            line.replace("error: 9999", "error 9999")
                .replace("No error information", "Unknown error 9999")
        })
        .collect();
    assert_eq!(plain, C_PLAIN);
    assert_eq!(
        &daemon[C_PLAIN.len()..],
        [
            format!(r#"{C_REQUEST} msg="all request fields""#),
            C_REQUEST.to_owned()
        ]
    );
    if utc() {
        assert_eq!(lines(dir.path().join("health.log")), [C_ALERT]);
    }
}

#[cfg_attr(windows, ignore = "the texts of errors are those of Unix")]
#[test]
fn json_lines_are_those_of_c() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    logger.configure(&settings(dir.path(), "json"));
    tracing::subscriber::with_default(logger.subscriber(), || {
        tracing::error!(errno = 2, "cannot open '{}'", "/tmp/x");
        alert();
    });
    let c = |line: &str| serde_json::from_str::<serde_json::Value>(line).unwrap();
    assert_eq!(
        objects(dir.path().join("daemon.log")),
        [c(
            r#"{"comm":"netdata","source":"daemon","level":3,"errno":2,"msg":"cannot open '/tmp/x'"}"#
        )]
    );
    // C writes the non-finite value as null too
    assert_eq!(
        objects(dir.path().join("health.log")),
        [c(
            r#"{"comm":"netdata","source":"health","level":6,"alert_id":1,"alert_unique_id":2,"alert_event_id":3,"alert_transition_id":"123456789abcdef0123456789abcdef0","alert_config":"00000000000000000000000000000001","alert":"high_cpu","alert_class":"Utilization","alert_component":"CPU","alert_type":"System","alert_exec":"/bin/notify","alert_recipient":"sysadmin","alert_duration":-5,"alert_value":3.1415927,"alert_value_old":null,"alert_status":"WARNING","alert_status_old":"CLEAR","alert_units":"%","alert_summary":"cpu is high","alert_info":"line1\nline2","alert_notification_timestamp":1700000000123456,"request":"/api/v1/x?a=b c","msg":"alert fields"}"#
        )]
    );
}

#[test]
fn the_thread_and_its_name_are_in_the_line() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    logger.configure(&settings(dir.path(), "logfmt"));
    let subscriber = logger.subscriber();
    std::thread::Builder::new()
        .name("WEB[1]".to_owned())
        .spawn(move || tracing::subscriber::with_default(subscriber, || tracing::info!("x")))
        .unwrap()
        .join()
        .unwrap();
    let line = std::fs::read_to_string(dir.path().join("daemon.log")).unwrap();
    assert!(line.starts_with("time="), "{line}");
    assert!(
        line.contains(" tid=") && line.contains(" thread=WEB[1] msg=x\n"),
        "{line}"
    );
}

#[test]
fn inner_context_wins_and_threads_start_empty() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    logger.configure(&settings(dir.path(), "logfmt"));
    tracing::subscriber::with_default(logger.subscriber(), || {
        // a level that no source writes still carries its fields
        let outer = tracing::trace_span!("outer", node = "a", context = "c", other = 1);
        let _outer = outer.enter();
        let inner = tracing::info_span!("inner", node = "b", context = "");
        let _inner = inner.enter();
        tracing::info!(count = 3, source = "y", "unknown fields");
        tracing::info!(node = "z", source = "collector", "moved");
    });
    assert_eq!(
        lines(dir.path().join("daemon.log")),
        [
            r#"comm=netdata source=daemon level=info node=b context=c msg="unknown fields count=3 source=y""#
        ]
    );
    assert_eq!(
        lines(dir.path().join("collector.log")),
        [r#"comm=netdata source=collector level=info node=z context=c msg=moved"#]
    );
}

#[test]
fn each_source_has_its_level() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    let mut s = settings(dir.path(), "logfmt");
    s.level = "error".to_owned();
    s.health = format!("level=debug@{}/health.log", dir.path().display());
    logger.configure(&s);
    tracing::subscriber::with_default(logger.subscriber(), || {
        tracing::info!("no");
        tracing::info!(priority = "alert", "yes");
        tracing::debug!(source = "health", "yes");
    });
    assert_eq!(lines(dir.path().join("daemon.log")).len(), 1);
    assert_eq!(lines(dir.path().join("health.log")).len(), 1);
}

#[test]
fn a_field_that_logs_does_not_recurse() {
    struct Noisy;
    impl std::fmt::Display for Noisy {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            tracing::error!("from inside");
            f.write_str("noisy")
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    logger.configure(&settings(dir.path(), "logfmt"));
    tracing::subscriber::with_default(logger.subscriber(), || tracing::info!("{Noisy}"));
    assert_eq!(
        lines(dir.path().join("daemon.log")),
        ["comm=netdata source=daemon level=info msg=noisy"]
    );
}

#[test]
fn flood_protection_of_the_daemon_log() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    logger.configure(&settings(dir.path(), "protection=3/1"));
    tracing::subscriber::with_default(logger.subscriber(), || {
        for i in 0..6 {
            tracing::info!("m{i}");
            tracing::info!(source = "health", "h{i}");
        }
        std::thread::sleep(std::time::Duration::from_millis(2100));
        tracing::info!("after");
        logger.set_flood_protection_enabled(false);
        for _ in 0..5 {
            tracing::info!("free");
        }
    });
    let daemon = lines(dir.path().join("daemon.log"));
    let too_many = concat!(
        "comm=netdata source=daemon msg_id=ec87a56120d5431bace51e2fb8bba243 msg=\"LOG FLOOD PROTECTION: too many ",
        "logs (4 logs in 0 seconds, threshold is set to 3 logs in 1 seconds). Preventing more logs from process ",
        "'netdata' for "
    );
    let resuming = concat!(
        "comm=netdata source=daemon msg_id=ec87a56120d5431bace51e2fb8bba243 ",
        "msg=\"LOG FLOOD PROTECTION: resuming logging (prevented 3 logs in the last 1 seconds).\""
    );
    let msg = |m: &str| format!("comm=netdata source=daemon level=info msg={m}");
    assert_eq!(daemon[..3], [msg("m0"), msg("m1"), msg("m2")]);
    assert!(daemon[3].starts_with(too_many), "{}", daemon[3]);
    assert_eq!(daemon[4..6], [msg("after"), resuming.to_owned()]);
    assert_eq!(daemon[6..], vec![msg("free"); 5]);
    assert_eq!(lines(dir.path().join("health.log")).len(), 6);
}

/// The lines of plugins (`nd_process::TracingLog`): somebody may be debugging one.
#[test]
fn an_unlimited_event_is_outside_the_flood_protection() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    logger.configure(&settings(dir.path(), "protection=3/60"));
    tracing::subscriber::with_default(logger.subscriber(), || {
        for i in 0..10 {
            tracing::info!(unlimited = true, "p{i}");
        }
        // they did not use up what the others may log
        for i in 0..6 {
            tracing::info!("m{i}");
        }
        tracing::info!(unlimited = true, "last");
    });
    let daemon = lines(dir.path().join("daemon.log"));
    let msg = |m: &str| format!("comm=netdata source=daemon level=info msg={m}");
    let plugin: Vec<String> = (0..10).map(|i| msg(&format!("p{i}"))).collect();
    assert_eq!(daemon[..10], plugin);
    assert_eq!(daemon[10..13], [msg("m0"), msg("m1"), msg("m2")]);
    assert!(daemon[13].contains("too many logs"), "{}", daemon[13]);
    assert_eq!(daemon[14..], [msg("last")]);
}

#[test]
fn reopen_after_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    let logger = logger();
    logger.configure(&settings(dir.path(), "logfmt"));
    tracing::subscriber::with_default(logger.subscriber(), || {
        tracing::info!("1");
        std::fs::rename(path("daemon.log"), path("daemon.log.1")).unwrap();
        tracing::info!("2");
        logger.reopen();
        tracing::info!("3");
    });
    let messages = |name| -> Vec<String> {
        lines(path(name))
            .iter()
            .filter_map(|l| l.split_once("msg=").map(|(_, m)| m.to_owned()))
            .collect()
    };
    assert_eq!(
        messages("daemon.log.1"),
        ["1", "2", "\"Reopening all log files.\""]
    );
    assert_eq!(messages("daemon.log"), ["\"Log files re-opened.\"", "3"]);
}

#[test]
fn a_nul_does_not_cut_the_message() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    let mut s = settings(dir.path(), "");
    s.health = format!("json@{}/health.log", dir.path().display());
    logger.configure(&s);
    tracing::subscriber::with_default(logger.subscriber(), || {
        tracing::info!("seen\0hidden");
        tracing::info!(source = "health", node = "a\0b", "seen\0");
    });
    assert_eq!(
        lines(dir.path().join("daemon.log")),
        [r#"comm=netdata source=daemon level=info msg="seen\u0000hidden""#]
    );
    let health = std::fs::read_to_string(dir.path().join("health.log")).unwrap();
    let line: serde_json::Value = serde_json::from_str(health.trim_end()).unwrap();
    assert_eq!(line["node"], "a\0b");
    assert_eq!(line["msg"], "seen\0");
}

#[test]
fn errno_zero_is_no_errno() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    let mut s = settings(dir.path(), "");
    s.health = format!("json@{}/health.log", dir.path().display());
    logger.configure(&s);
    tracing::subscriber::with_default(logger.subscriber(), || {
        for source in ["daemon", "health"] {
            tracing::info!(source, errno = 0, "signed");
            tracing::info!(source, errno = 0u64, "unsigned");
            tracing::info!(source, errno = "0", "text");
        }
        // as an empty text, it does not hide what the context says
        let _span = tracing::info_span!("call", errno = 2).entered();
        tracing::info!(errno = 0, "inner");
    });
    let daemon = lines(dir.path().join("daemon.log"));
    assert_eq!(daemon.len(), 4, "{daemon:?}");
    assert!(
        daemon[..3].iter().all(|l| !l.contains(ERROR.0)),
        "{daemon:?}"
    );
    assert!(
        daemon[3].contains(&format!("{}=\"2, ", ERROR.0)),
        "{daemon:?}"
    );
    let health = objects(dir.path().join("health.log"));
    assert_eq!(health.len(), 3, "{health:?}");
    assert!(
        health.iter().all(|l| l.get(ERROR.0).is_none()),
        "{health:?}"
    );
}
