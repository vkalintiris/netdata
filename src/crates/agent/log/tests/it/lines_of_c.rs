// SPDX-License-Identifier: GPL-3.0-or-later
//! The lines of the files, against those of the C daemon.
//!
//! The expected lines were written by a C program linked with libnetdata that set the same fields with
//! `ND_LOG_STACK` and called `nd_log()`; `time`, `tid` and `thread` are removed. Not for Windows: the texts of errors are
//! those of Unix.

use nd_log::msgid;
use tracing::field::Empty;

use crate::support::{lines, logger, objects, settings};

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
    // C ran in UTC
    let here = nd_text::datetime::rfc3339(1_700_000_000_123_456, 3, false);
    assert_eq!(
        lines(dir.path().join("health.log")),
        [C_ALERT.replace("2023-11-14T22:13:20.123Z", &here)]
    );
}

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
