// SPDX-License-Identifier: GPL-3.0-or-later

//! Releases that keep failing with no other to return to, on systems that look for a newer one by themselves.

use super::Test;
use super::downloads::closed;
use super::registry::{Fate, Registry};
use super::system::*;
use serde_json::Value;
use std::fs;
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const TESTS: &[Test] = &[
    (
        "a_first_release_that_crashes_is_replaced",
        a_first_release_that_crashes_is_replaced,
    ),
    (
        "a_release_without_a_way_back_is_replaced",
        a_release_without_a_way_back_is_replaced,
    ),
    (
        "an_old_release_that_crashes_is_replaced",
        an_old_release_that_crashes_is_replaced,
    ),
    ("fixes_are_looked_for_slowly", fixes_are_looked_for_slowly),
    (
        "without_an_update_the_service_ends",
        without_an_update_the_service_ends,
    ),
    (
        "a_stop_during_an_urgent_update",
        a_stop_during_an_urgent_update,
    ),
    (
        "an_agent_that_never_starts_is_replaced",
        an_agent_that_never_starts_is_replaced,
    ),
];

pub fn eager() {
    times(&[
        ("answer", 3000),
        ("silence", 10_000),
        ("look", 100),
        ("trial", 1000),
        ("period", 2000),
        ("retry", 300),
        ("spread", 200),
    ]);
}

/// Starts a service that failed again, as the unit says, until something is so. Returns the one that runs then, and how
/// the others ended.
#[track_caller]
pub fn supervise(
    mut service: Service,
    what: &str,
    mut is_so: impl FnMut() -> bool,
) -> (Service, Vec<i32>) {
    let start = Instant::now();
    let mut codes = Vec::new();
    while !is_so() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "waited too long for: {what}"
        );
        if !service.is_running() {
            codes.push(service.end().code().unwrap());
            std::thread::sleep(Duration::from_millis(100));
            service = Service::start();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    (service, codes)
}

pub fn works(version: &'static str) -> impl FnMut() -> bool {
    move || {
        let status = status();
        status["running"]["version"] == version
            && status["running"]["answers"] == true
            && is_settled()
    }
}

pub fn record(name: &str) -> Value {
    serde_json::from_str(&fs::read_to_string(Path::new(STATE).join(name)).unwrap()).unwrap()
}

/// Then the service has been told that the release failed for good.
fn is_stuck() -> bool {
    record("history.json")["now"]["failures"].as_u64() >= Some(2)
}

fn a_first_release_that_crashes_is_replaced() {
    let registry = Registry::with("dies");
    nd(&["update"]).is(0, &[]);
    eager();
    // There is no fix yet, and then one that fails too.
    let (service, codes) = supervise(Service::start(), "a look", || {
        record("checks.json")["number"].as_u64() >= Some(4)
    });
    assert!(codes.iter().all(|code| *code == 3), "{codes:?}");
    registry.publish("stable", "bad");
    let (service, _) = supervise(service, "the other one", || {
        count("start bad") > 0 && is_stuck()
    });
    // Nobody returns to a release that failed the same way, and so none is held back.
    assert_eq!(active(), "v2.14.3");
    assert_eq!(status()["held"], Value::Null);
    registry.publish("stable", "r4");
    let (service, _) = supervise(service, "the fix", works("v2.14.4"));

    // From then on the trials are as always.
    registry.publish("stable", "worse");
    wait_for("the return", || status()["held"]["version"] == "v2.14.5");
    runs("v2.14.4");
    assert_eq!(count("start worse"), 2);
    wait_for("the hold", || status()["waits"]["reason"] == "held");
    assert_eq!(count("start worse"), 2);
    service.stop();
}

fn a_release_without_a_way_back_is_replaced() {
    let registry = Registry::with("r1");
    nd(&["update"]).is(0, &[]);
    eager();
    let service = Service::with("v2.14.0");
    settled();
    registry.publish("stable", "floordies");
    let (service, _) = supervise(service, "the failure", || {
        service_log().contains("cannot return: ")
    });
    assert_eq!(active(), "v2.14.1");
    registry.publish("stable", "r3");
    let (service, _) = supervise(service, "the fix", works("v2.14.2"));
    assert_eq!(status()["held"], Value::Null);
    service.stop();
}

/// The Agent lives for a much shorter time than the update takes.
fn an_old_release_that_crashes_is_replaced() {
    let registry = Registry::with("r1");
    nd(&["update"]).is(0, &[]);
    eager();
    let service = Service::with("v2.14.0");
    settled();
    service.stop();
    let tree = fs::canonicalize(Path::new(STATE).join("store/current")).unwrap();
    fs::write(tree.join("behaviour"), "dies").unwrap();
    registry.publish("stable", "r3");
    // The update goes on only after the Agent was started again beside it.
    let mut starts = None;
    registry.judge(move |_| {
        let starts = *starts.get_or_insert_with(|| count("start r1"));
        wait_for("other starts", || count("start r1") >= starts + 2);
        Fate::Answer
    });
    let (service, codes) = supervise(Service::start(), "the fix", works("v2.14.2"));
    assert!(codes.iter().all(|code| *code == 3), "{codes:?}");
    let log = service_log();
    assert_eq!(log.matches("Downloading v2.14.2").count(), 1);
    assert!(!log.contains("the update failed"));
    // It was started again during the update.
    assert!(count("start r1") > codes.len() + 2);
    service.stop();
}

/// Neither a service that starts again and again nor an answer without a newer release makes the pauses shorter.
fn fixes_are_looked_for_slowly() {
    let registry = Registry::with("dies");
    nd(&["update"]).is(0, &[]);
    times(&[
        ("look", 100),
        ("trial", 1000),
        ("retry", 1000),
        ("period", 60_000),
    ]);
    let before = record("checks.json")["number"].as_u64().unwrap();
    registry.log();
    let start = Instant::now();
    let is_over = || start.elapsed() > Duration::from_secs(12);
    let (service, codes) = supervise(Service::start(), "some looks", is_over);
    assert!(codes.len() > 10, "{codes:?}");
    // On average after 1, 2, 4 and 8 seconds, and each at half of that at the earliest.
    let looks = record("checks.json")["number"].as_u64().unwrap() - before;
    assert!((2..=5).contains(&looks), "{looks}");
    let schedule = record("schedule.json");
    assert_eq!(schedule["need"], "fix");
    assert!(schedule["failures"].as_u64() >= Some(looks));
    drop(service);
    assert_eq!(registry.archives("dies").len(), 0);
}

fn without_an_update_the_service_ends() {
    let (soon, later) = (("retry", 1), ("retry", 1_800_000));
    for (lines, change) in [
        ("", later),
        ("updates: false", soon),
        (closed().as_str(), soon),
    ] {
        reset();
        let registry = Registry::with("r3");
        registry.configure(lines);
        update("dies").is(0, &[]);
        eager();
        change_times(&[change, ("period", 86_400_000)]);
        let start = Instant::now();
        // On a busy system, a start can take a second.
        let is_over = || start.elapsed() > Duration::from_secs(4) && count("start dies") > 6;
        let (service, codes) = supervise(Service::start(), "some ends", is_over);
        assert!(codes.len() > 5, "{lines}: {codes:?}");
        assert!(codes.iter().all(|code| *code == 3), "{lines}: {codes:?}");
        assert_eq!(registry.log().len(), 0, "{lines}");
        drop(service);
    }

    // One that waits only for its moment in the window is as good as one that runs.
    reset();
    let registry = Registry::with("r3");
    registry.configure("window: {days: [sun, mon, tue, wed, thu, fri, sat]}");
    update("dies").is(0, &[]);
    eager();
    change_times(&[("retry", 1), ("spread", 3_600_000)]);
    let enough = || count("start dies") > 12;
    let (mut service, codes) = supervise(Service::start(), "many starts", enough);
    assert!(codes.len() < 6, "{codes:?}");
    assert!(service.is_running());
    assert_eq!(registry.log().len(), 0);
}

fn a_stop_during_an_urgent_update() {
    for moment in 0..6 {
        reset();
        let registry = Registry::with("r3");
        update("dies").is(0, &[]);
        eager();
        change_times(&[("restart", 400)]);
        let (send, asked) = mpsc::channel();
        registry.judge(move |_| {
            let _ = send.send(());
            Fate::Stall(0)
        });
        let (mut service, _) =
            supervise(Service::start(), "the update", || asked.try_recv().is_ok());
        let (starts, start) = (count("start dies"), Instant::now());
        wait_for("other starts", || count("start dies") > starts + 1);
        assert!(start.elapsed() > Duration::from_millis(400));
        assert!(service.is_running());
        nd(&["status"]).is(0, &["one is running now"]);
        // The Agent runs for 0.1 of 0.5 seconds.
        std::thread::sleep(Duration::from_millis(90 * moment));
        service.signal(libc::SIGTERM);
        let code = service.end().code().unwrap();
        // One that runs may not catch the signal yet, or just end by itself.
        let runs = !service_log().trim_end().ends_with("with exit code 3");
        let allowed: &[i32] = if runs { &[0, 143, 3] } else { &[0] };
        assert!(allowed.contains(&code), "{moment}: {code}");
        assert_eq!(processes_of(FETCH), [0; 0]);
        assert_eq!(count("overlap"), 0);
    }
}

/// The unit is ready only when the service says so, and is ended otherwise.
fn an_agent_that_never_starts_is_replaced() {
    let registry = Registry::with("r3");
    update("r1").is(0, &[]);
    eager();
    let tree = fs::canonicalize(Path::new(STATE).join("store/current")).unwrap();
    fs::remove_file(tree.join("usr/sbin/netdata")).unwrap();
    registry.judge(|_| Fate::Stall(0));
    let path = home("notify");
    let _ = fs::remove_file(&path);
    let socket = UnixDatagram::bind(&path).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    change_times(&[("restart", 60_000)]);
    let start = Instant::now();
    let service = loop {
        assert!(start.elapsed() < Duration::from_secs(30), "no update");
        let mut command = part(&["nd-manager", "run", "-D"]);
        command.env("NOTIFY_SOCKET", &path);
        let mut service = Service::of(command);
        let mut text = [0; 64];
        let n = socket.recv(&mut text).unwrap();
        match &text[..n] {
            b"READY=1" => break service,
            _ => _ = service.end(),
        }
    };
    assert_eq!(active(), "v2.14.0");
    registry.be_good();
    wait_for("the fix", works("v2.14.2"));
    service.stop();
}
