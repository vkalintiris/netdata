// SPDX-License-Identifier: GPL-3.0-or-later
//! The event log of Windows, and the end of a process there. A machine has the publisher `Netdata` registered or not, and
//! both states have tests: a run on one machine leaves out those of the other state, and says so.

use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};

use nd_log::{Logger, Settings};
use nd_test::{this_test, wait_for, wait_until};

use crate::support::{in_a_process, lines, logger, settings};

const LINES: usize = 3000;
/// About all that the queue of the logger has room for.
const BURST: u64 = 5000;
const CHANNELS: [(&str, &str); 5] = [
    ("daemon", "Daemon"),
    ("collector", "Collectors"),
    ("access", "Access"),
    ("health", "Health"),
    ("aclk", "Aclk"),
];

/// The tests that read a channel take turns: a burst pushes the events of another test out of it, and that test adds one to
/// the count of the burst.
fn the_channels() -> MutexGuard<'static, ()> {
    static CHANNELS_IN_USE: Mutex<()> = Mutex::new(());
    CHANNELS_IN_USE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn is_registered() -> bool {
    let publisher = Command::new("wevtutil").args(["gp", "Netdata"]).output();
    publisher.unwrap().status.success()
}

/// The logger of this process.
fn installed(s: &mut Settings) -> Logger {
    let logger = logger();
    s.flood_logs = 0;
    logger.configure(s);
    logger.start_writers().unwrap();
    logger.install().unwrap();
    logger
}

/// The lines of a daemon that wrote [`LINES`] of them and then came to its end.
fn lines_before(test: nd_test::ThisTest, end: impl FnOnce()) -> (bool, Vec<String>) {
    let ended = in_a_process(test, |dir| {
        installed(&mut settings(dir, ""));
        for n in 0..LINES {
            tracing::info!("n{n}");
        }
        end();
    });
    let log = ended.lines("daemon.log");
    let numbers = log.iter().filter(|line| line.contains(" msg=n"));
    assert_eq!(numbers.count(), LINES);
    (ended.status.success(), log)
}

#[test]
fn nothing_is_lost_when_the_process_exits() {
    let (success, _) = lines_before(this_test!(), || assert!(nd_log::flush()));
    assert!(success);
}

#[test]
fn nothing_is_lost_after_a_fatal_error() {
    let (success, log) = lines_before(this_test!(), || nd_log::fatal!("the cause"));
    assert!(!success);
    assert!(log.last().unwrap().contains("the cause"), "{log:?}");
}

fn say_one_line_to_each_log(token: &str) {
    for (source, _) in CHANNELS {
        tracing::error!(source, errno = 5, node = "n1", "{token} 100%1");
    }
}

#[test]
fn without_the_event_log_the_lines_are_in_files() {
    if is_registered() {
        eprintln!("not tested: the publisher Netdata is registered");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    logger.configure(&Settings::defaults(
        &dir.path().display().to_string(),
        false,
        None,
    ));
    tracing::subscriber::with_default(logger.subscriber(), || say_one_line_to_each_log("here"));
    logger.collector_line(b"level=info msg=plugin\n".to_vec());
    for (source, _) in CHANNELS {
        let log = lines(dir.path().join(format!("{source}.log")));
        assert!(
            log.iter().any(|line| line.contains("here 100%1")),
            "{log:?}"
        );
        let why = log.iter().any(|line| line.contains("is not registered"));
        assert_eq!(why, source == "daemon", "{log:?}");
    }
    // the line of a plugin is there as it came, not as the message of another line
    let log = lines(dir.path().join("collector.log"));
    assert_eq!(log.last().unwrap(), "level=info msg=plugin", "{log:?}");
    // plugins write to the daemon, and do not look for the event log themselves
    let env = logger.child_env();
    assert!(env.contains(&("NETDATA_LOG_METHOD", "stderr".to_owned())));

    // a full one makes place for a new one, also in the place of an older one
    for token in ["first", "second"] {
        let path = dir.path().join("access.log");
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(20 << 20).unwrap();
        drop(file);
        tracing::subscriber::with_default(logger.subscriber(), || say_one_line_to_each_log(token));
        let log = lines(path);
        assert!(log.len() == 1 && log[0].contains(token), "{log:?}");
        let old = dir.path().join("access.log.old").metadata().unwrap();
        assert_eq!(old.len(), 20 << 20);
    }
    assert!(!dir.path().join("daemon.log.old").exists());
}

/// The newest events of a channel, as XML with the text of their messages.
fn events(channel: &str) -> String {
    let out = Command::new("wevtutil")
        .args(["qe", &format!("Netdata/{channel}"), "/rd:true", "/c:20"])
        // in the code page of a console, which is the default, letters beyond it are lost
        .args(["/f:RenderedXml", "/uni:true"])
        .output()
        .unwrap();
    let units = out.stdout.as_chunks().0.iter();
    let units: Vec<_> = units.map(|unit| u16::from_le_bytes(*unit)).collect();
    String::from_utf16_lossy(&units)
}

#[test]
fn each_channel_has_its_events() {
    let _turn = the_channels();
    if !nd_test::has("registered publisher Netdata", is_registered()) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let logger = logger();
    let log_dir = dir.path().display().to_string();
    logger.configure(&Settings::defaults(&log_dir, false, None));
    let env = logger.child_env();
    assert!(env.contains(&("NETDATA_LOG_METHOD", "etw".to_owned())));
    let token = format!("token{}", std::process::id());
    tracing::subscriber::with_default(logger.subscriber(), || say_one_line_to_each_log(&token));
    logger.collector_line(format!("level=notice msg={token}plugin\n").into_bytes());

    let ids = [0x4302, 0x3302, 0x1309, 0x5304, 0x2302];
    for ((source, channel), id) in CHANNELS.into_iter().zip(ids) {
        let event = wait_for(source, || {
            let text = events(channel);
            let mut all = text.split("<Event ");
            all.find(|event| event.contains(&format!("{token} 100")))
                .map(str::to_owned)
        });
        println!("{event}");
        for part in [
            format!("<EventID>{id}</EventID>"),
            "<Level>2</Level>".to_owned(),
            format!("<Channel>Netdata/{channel}</Channel>"),
            format!("<Data Name='NetdataLogSource'>{source}</Data>"),
            "<Data Name='Node'>n1</Data>".to_owned(),
            "<Data Name='WindowsLastError'>5, ".to_owned(),
            format!("<Data Name='Message'>{token} 100℅1</Data>"),
        ] {
            assert!(event.contains(&part), "{part}: {event}");
        }
        assert_eq!(event.matches("<Data Name=").count(), 65);
    }
    assert!(events("Collectors").contains(&format!("msg={token}plugin")));
    assert!(dir.path().read_dir().unwrap().next().is_none());

    // more than an event may have: it is in a file, with the reason
    let long = "x".repeat(16_383);
    tracing::subscriber::with_default(logger.subscriber(), || {
        tracing::info!(source = "access", request = long, instance = long, "{long}");
    });
    let log = lines(dir.path().join("access.log"));
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log[0].contains("did not take"), "{}", log[0]);
}

/// The number that the event log has given to the newest event of a channel, and its XML.
fn newest(channel: &str) -> (u64, String) {
    let out = Command::new("wevtutil")
        .args(["qe", &format!("Netdata/{channel}"), "/rd:true", "/c:1"])
        .arg("/f:xml")
        .output()
        .unwrap();
    let event = String::from_utf8_lossy(&out.stdout).into_owned();
    let number = event
        .split_once("<EventRecordID>")
        .and_then(|(_, rest)| rest.split_once('<'))
        .map_or(0, |(number, _)| number.parse().unwrap());
    (number, event)
}

/// A channel keeps only some hundreds of events, but numbers all that it has taken: so the numbers count them. Only a
/// daemon that is claimed logs to the channel of the Cloud connection, so nothing else writes there meanwhile.
#[test]
fn a_burst_loses_no_event() {
    let _turn = the_channels();
    if !nd_test::has("registered publisher Netdata", is_registered()) {
        return;
    }
    let (before, _) = newest("Aclk");
    let ended = in_a_process(this_test!(), |dir| {
        installed(&mut Settings::defaults(
            &dir.display().to_string(),
            false,
            None,
        ));
        for n in 0..BURST {
            tracing::info!(source = "aclk", "burst n{n}");
        }
        assert!(nd_log::flush());
    });
    assert!(ended.status.success(), "{}", ended.stderr);
    wait_until("all events", || newest("Aclk").0 >= before + BURST);
    let (after, last) = newest("Aclk");
    assert_eq!(after - before, BURST);
    assert!(last.contains(&format!("burst n{}", BURST - 1)), "{last}");
    // neither a line that the event log did not take, nor one that found no room in the queue
    assert!(ended.dir.path().read_dir().unwrap().next().is_none());
}
