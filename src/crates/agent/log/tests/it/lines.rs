// SPDX-License-Identifier: GPL-3.0-or-later
//! What a line holds, and which lines are written: threads, context, levels, flood protection and new files.

use crate::support::{ERROR, lines, logger, objects, settings};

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
fn only_the_daemon_log_has_flood_protection_and_it_can_be_off() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    logger.configure(&settings(dir.path(), "protection=3/60"));
    tracing::subscriber::with_default(logger.subscriber(), || {
        for i in 0..6 {
            tracing::info!("m{i}");
            tracing::info!(source = "health", "h{i}");
        }
        logger.set_flood_protection_enabled(false);
        for _ in 0..5 {
            tracing::info!("free");
        }
    });
    let daemon = lines(dir.path().join("daemon.log"));
    let too_many = concat!(
        "comm=netdata source=daemon msg_id=ec87a56120d5431bace51e2fb8bba243 msg=\"LOG FLOOD PROTECTION: too many ",
        "logs (4 logs in 0 seconds, threshold is set to 3 logs in 60 seconds). Preventing more logs from process ",
        "'netdata' for "
    );
    let msg = |m: &str| format!("comm=netdata source=daemon level=info msg={m}");
    assert_eq!(daemon[..3], [msg("m0"), msg("m1"), msg("m2")]);
    assert!(daemon[3].starts_with(too_many), "{}", daemon[3]);
    assert_eq!(daemon[4..], vec![msg("free"); 5]);
    assert_eq!(lines(dir.path().join("health.log")).len(), 6);
}

#[test]
fn the_daemon_log_tells_how_many_lines_were_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    logger.configure(&settings(dir.path(), "protection=3/1"));
    tracing::subscriber::with_default(logger.subscriber(), || {
        for _ in 0..6 {
            tracing::info!("many");
        }
        nd_test::wait_until("the end of the protection", || {
            tracing::info!("more");
            let daemon = lines(dir.path().join("daemon.log"));
            daemon
                .iter()
                .any(|line| line.contains("resuming logging (prevented "))
        });
    });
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
fn a_reopened_log_goes_to_a_new_file() {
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
