// SPDX-License-Identifier: GPL-3.0-or-later

//! The service with commands: updates, trials and returns.

use super::Test;
use super::commands::fill_disk;
use super::releases::layout;
use super::system::*;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

pub const TESTS: &[Test] = &[
    ("crashes_of_the_system_count", crashes_of_the_system_count),
    ("the_signed_policy_counts", the_signed_policy_counts),
    (
        "nothing_of_the_old_agent_stays",
        nothing_of_the_old_agent_stays,
    ),
    ("an_update_in_one_process", an_update_in_one_process),
    ("a_first_start_waits", a_first_start_waits),
    ("one_service_only", one_service_only),
    ("a_release_that_dies_is_left", a_release_that_dies_is_left),
    ("one_accident_is_forgiven", one_accident_is_forgiven),
    (
        "a_crash_after_the_first_answer",
        a_crash_after_the_first_answer,
    ),
    ("silence_is_a_failure", silence_is_a_failure),
    ("a_slow_start_is_no_failure", a_slow_start_is_no_failure),
    (
        "failures_from_before_do_not_count",
        failures_from_before_do_not_count,
    ),
    ("a_first_release_that_fails", a_first_release_that_fails),
    ("later_failures_do_not_return", later_failures_do_not_return),
    ("a_stop_is_no_failure", a_stop_is_no_failure),
    ("an_agent_that_leaves", an_agent_that_leaves),
    ("a_command_during_a_switch", a_command_during_a_switch),
    ("a_command_during_a_trial", a_command_during_a_trial),
    ("a_command_that_told_nobody", a_command_that_told_nobody),
    ("a_store_that_goes_away", a_store_that_goes_away),
    ("a_busy_store_delays_a_return", a_busy_store_delays_a_return),
    ("a_full_disk_delays_a_return", a_full_disk_delays_a_return),
    (
        "a_return_leaves_a_later_choice",
        a_return_leaves_a_later_choice,
    ),
    (
        "a_question_does_not_delay_a_stop",
        a_question_does_not_delay_a_stop,
    ),
    ("a_way_back_that_is_damaged", a_way_back_that_is_damaged),
    (
        "components_of_a_running_agent",
        components_of_a_running_agent,
    ),
];

const OLD: &str = "v2.14.0";
const NEW: &str = "v2.14.1";

fn hangup(service: &Service) {
    service.signal(libc::SIGHUP);
}

fn an_update_in_one_process() {
    update("r1").is(0, &["does not run"]);
    let mut service = Service::with(OLD);
    settled();
    // Without news, a signal changes nothing.
    hangup(&service);
    let pid = status()["service"]["pid"].clone();
    update("r2").is(0, &["Starting v2.14.1", "v2.14.1 runs"]);
    let now = status();
    assert_eq!(now["trial"]["returns_to"], OLD);
    assert_eq!(now["service"]["pid"], pid);
    assert!(service.is_running());
    settled();
    assert_eq!(installed(), [OLD, NEW]);
    // The oldest goes once the newest has shown that it works.
    update("r3").is(0, &[]);
    assert_eq!(installed(), [OLD, NEW, "v2.14.2"]);
    settled();
    wait_for("the old one to go", || installed() == [NEW, "v2.14.2"]);
    assert_eq!(
        agent_log(),
        [
            "start r1 -D",
            "stop r1",
            "start r2 -D",
            "stop r2",
            "start r3 -D"
        ]
    );
    service.stop();
}

fn a_first_start_waits() {
    let mut service = Service::start();
    wait_for("the service to wait", || {
        status()["problems"][0]
            .as_str()
            .unwrap_or("")
            .contains("no release is installed")
    });
    nd(&["status"]).is(
        0,
        &["Running           no\n", "nd-manager update --from PATH"],
    );
    assert!(service.is_running());
    update("r1").is(0, &["v2.14.0 runs"]);
    service.stop();

    // It also stops while it waits.
    reset();
    let service = Service::start();
    wait_for("the service", || status()["service"].is_object());
    service.stop();
}

fn one_service_only() {
    update("r1").is(0, &[]);
    let service = Service::with(OLD);
    nd(&["run"]).is(1, &["runs already", &service.0.id().to_string()]);
    assert_eq!(count("start"), 1);
    service.stop();
}

fn a_release_that_dies_is_left() {
    update("r1").is(0, &[]);
    let service = Service::with(OLD);
    let failed = [
        "v2.14.1 failed",
        "exit code 3",
        "The release before is active again",
    ];
    update("dies").is(4, &failed);
    runs(OLD);
    assert_eq!(count("start dies"), 2);
    update("dies").is(3, &["held back", "exit code 3"]);
    nd(&["update", "--accept-held", "--from", &layout("dies")]).is(4, &failed);
    update("repaired").is(0, &["v2.14.1 runs"]);
    assert_eq!(status()["held"], serde_json::Value::Null);
    settled();
    service.stop();
}

fn one_accident_is_forgiven() {
    update("r1").is(0, &[]);
    let service = Service::with(OLD);
    update("accident").is(0, &["v2.14.1 runs"]);
    assert_eq!(count("start accident"), 2);
    assert_eq!(status()["trial"]["failures"], 1);
    settled();
    service.stop();
}

fn a_crash_after_the_first_answer() {
    update("r1").is(0, &[]);
    let service = Service::with(OLD);
    // The command sees it answer, or already fail.
    let output = update("crashes");
    assert!([0, 4].contains(&output.code), "{}", output.text);
    wait_for("the return", || status()["returned"]["from"] == NEW);
    runs(OLD);
    assert!(
        status()["returned"]["reason"]
            .as_str()
            .unwrap()
            .contains("signal 9")
    );
    service.stop();
}

fn silence_is_a_failure() {
    for (name, reason) in [
        ("mute", "has not answered for"),
        ("hangs", "has not answered for"),
        ("loads", "still starting after"),
    ] {
        reset();
        update("r1").is(0, &[]);
        let service = Service::with(OLD);
        update(name).is(4, &[reason]);
        runs(OLD);
        // Once is enough: the next time would take as long.
        assert_eq!(count(&format!("start {name}")), 1);
        service.stop();
    }
}

fn a_slow_start_is_no_failure() {
    update("r1").is(0, &[]);
    times(&[("silence", 700)]);
    let service = Service::with(OLD);
    // It says that it is loading, for longer than it may be silent.
    update("slow").is(0, &["v2.14.1 runs"]);
    settled();
    service.stop();
}

fn failures_from_before_do_not_count() {
    update("r1").is(0, &[]);
    behave(Some("mute"));
    let mut service = Service::start();
    settled();
    // The port of the test is closed, say: no release can do better.
    update("r2").is(
        5,
        &[
            "v2.14.1 is active, but fails",
            "has not answered",
            "rollback",
        ],
    );
    assert_eq!(active(), NEW);
    assert!(service.is_running());
    // Then somebody repairs the system.
    behave(None);
    nd(&["rollback"]).is(0, &["v2.14.0 runs"]);
    service.stop();
}

fn a_first_release_that_fails() {
    let mut service = Service::start();
    wait_for("the service", || status()["service"].is_object());
    update("dies").is(5, &["is active, but fails", "exit code 3"]);
    assert_eq!(service.end().code(), Some(3));
    // An administrator gets an answer from the next one.
    let _service = Service::start();
    update("repaired").is(0, &[]);
}

fn later_failures_do_not_return() {
    update("r1").is(0, &[]);
    update("r2").is(0, &[]);
    let mut service = Service::with(NEW);
    settled();
    behave(Some("dies"));
    let agent = fs::read_to_string(home("agent/pid")).unwrap();
    // SAFETY: the script of this test runs with this pid.
    unsafe { libc::kill(agent.trim().parse().unwrap(), libc::SIGKILL) };
    assert_eq!(service.end().code(), Some(137));
    let mut service = Service::start();
    assert_eq!(service.end().code(), Some(3));
    assert_eq!(active(), NEW);
}

fn a_stop_is_no_failure() {
    update("r1").is(0, &[]);
    Service::with(OLD).stop();
    update("r2").is(0, &[]);
    // At any moment of the start and the trial.
    times(&[("trial", 2000)]);
    for delay in (0..300).step_by(40) {
        let _ = fs::remove_file(Path::new(RUN).join("status.json"));
        let service = Service::start();
        // Before that, it does not handle signals yet.
        wait_for("the service", || {
            Path::new(RUN).join("status.json").exists()
        });
        std::thread::sleep(Duration::from_millis(delay));
        service.stop();
    }
    let trial = status()["trial"].clone();
    assert_eq!(
        (&trial["returns_to"], &trial["failures"]),
        (&OLD.into(), &0.into())
    );
    assert_eq!(active(), NEW);

    // Also while the old one stops.
    let service = Service::with(NEW);
    behave(Some("stubborn"));
    nd(&["rollback"]);
    let command = std::thread::spawn(|| nd(&["update", "--accept-held", "--from", &layout("r2")]));
    wait_for("the switch", || active() == NEW);
    let started = Instant::now();
    service.stop_with_any_code();
    assert!(started.elapsed() < Duration::from_secs(5));
    command
        .join()
        .unwrap()
        .is(5, &["the service stopped before it answered"]);
}

impl Service {
    /// For an Agent that has to be killed.
    fn stop_with_any_code(mut self) {
        self.signal(libc::SIGTERM);
        self.end();
    }
}

fn an_agent_that_leaves() {
    update("r1").is(0, &[]);
    update("leaves").is(0, &[]);
    // It was asked to, by netdatacli for example.
    let mut service = Service::start();
    assert_eq!(service.end().code(), Some(0));
    assert_eq!(status()["trial"]["failures"], 0);
}

fn a_command_during_a_switch() {
    update("stubborn").is(0, &[]);
    let service = Service::with(NEW);
    let first = std::thread::spawn(|| nd(&["rollback", "v2.13.0", "--from", &layout("old")]));
    wait_for("the first command", || active() == "v2.13.0");
    // The old Agent has 1.5 s to stop, and does not.
    update("r3").is(0, &["v2.14.2 runs"]);
    first
        .join()
        .unwrap()
        .is(5, &["another command replaced v2.13.0"]);
    assert_eq!(count("start old"), 0);
    settled();
    service.stop();
}

fn a_command_during_a_trial() {
    update("r1").is(0, &[]);
    let service = Service::with(OLD);
    settled();
    times(&[("trial", 30_000)]);
    drop(service);
    let service = Service::with(OLD);
    update("r2").is(0, &[]);
    // Nobody knows yet whether the second is any good.
    update("r3").is(0, &[]);
    assert_eq!(status()["trial"]["returns_to"], OLD);
    nd(&["remove", "apps"]).is(0, &["v2.14.2 runs"]);
    assert_eq!(status()["trial"]["returns_to"], OLD);
    behave(Some("dies"));
    hangup(&service);
    let agent = fs::read_to_string(home("agent/pid")).unwrap();
    // SAFETY: the script of this test runs with this pid.
    unsafe { libc::kill(agent.trim().parse().unwrap(), libc::SIGKILL) };
    wait_for("the return", || active() == OLD);
    behave(None);
    assert_eq!(status()["held"]["version"], "v2.14.2");
}

fn a_command_that_told_nobody() {
    update("r1").is(0, &[]);
    times(&[("look", 300)]);
    let service = Service::with(OLD);
    let lock = Path::new(RUN).join("lock");
    // To the command, no service runs.
    fs::rename(&lock, lock.with_extension("away")).unwrap();
    update("r2").is(0, &["does not run"]);
    runs(NEW);
    service.stop();
}

fn a_store_that_goes_away() {
    update("r1").is(0, &[]);
    let mut service = Service::with(OLD);
    let store = Path::new(STATE).join("store");
    let current = fs::read_link(store.join("current")).unwrap();
    fs::remove_file(store.join("current")).unwrap();
    fs::write(store.join("state.json"), "{").unwrap();
    hangup(&service);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(status()["running"]["version"], OLD);
    assert!(service.is_running());

    // At the next start it says what is wrong, and waits.
    drop(service);
    service = Service::start();
    wait_for("the service", || status()["service"].is_object());
    std::os::unix::fs::symlink(current, store.join("current")).unwrap();
    nd(&["repair"]).is(0, &["v2.14.0 is active"]);
    runs(OLD);
    service.stop();
}

fn a_busy_store_delays_a_return() {
    update("r1").is(0, &[]);
    let service = Service::with(OLD);
    settled();
    let command = std::thread::spawn(|| update("dies"));
    wait_for("the new one", || count("start dies") == 1);
    let store = nd_release::Store::open(&Path::new(STATE).join("store"), OLD.parse().unwrap());
    let store = store.unwrap();
    wait_for("another try", || count("start dies") >= 4);
    assert!(service_log().contains("cannot return now"));
    drop(store);
    command.join().unwrap().is(4, &[]);
    runs(OLD);
    service.stop();
}

fn a_return_leaves_a_later_choice() {
    let current = Path::new(STATE).join("store/current");
    update("r1").is(0, &[]);
    let first = fs::read_link(&current).unwrap();
    times(&[("lock", 10_000), ("pause", 500), ("patience", 4000)]);
    let service = Service::with(OLD);
    settled();
    update("r3").is(0, &[]);
    settled();
    let command = std::thread::spawn(|| update("bad"));
    wait_for("the bad one", || count("start bad") == 1);
    let store = nd_release::Store::open(&Path::new(STATE).join("store"), OLD.parse().unwrap());
    let store = store.unwrap();
    wait_for("the second failure", || {
        service_log().contains("returning to release")
    });
    // While the service waits for the store, whoever has it open chooses the oldest one.
    let new = home("current");
    std::os::unix::fs::symlink(first, &new).unwrap();
    assert!(
        Command::new("mv")
            .arg("-T")
            .args([&new, &current])
            .status()
            .unwrap()
            .success()
    );
    drop(store);
    runs(OLD);
    assert_eq!(status()["returned"], serde_json::Value::Null);
    assert_eq!(count("start r3"), 1);
    command.join().unwrap();
    service.stop();
}

fn a_question_does_not_delay_a_stop() {
    update("r1").is(0, &[]);
    behave(Some("hangs"));
    times(&[("answer", 20_000), ("silence", 60_000)]);
    let service = Service::start();
    wait_for("the Agent", || count("start r1") == 1);
    std::thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    service.stop();
    assert!(start.elapsed() < Duration::from_secs(5));
}

fn a_full_disk_delays_a_return() {
    update("r1").is(0, &[]);
    let service = Service::with(OLD);
    settled();
    let command = std::thread::spawn(|| update("dies"));
    wait_for("the new one", || count("start dies") == 1);
    let fill = fill_disk();
    wait_for("another try", || count("start dies") >= 4);
    fs::remove_file(fill).unwrap();
    command.join().unwrap().is(4, &[]);
    runs(OLD);
    assert_eq!(status()["held"]["version"], NEW);
    service.stop();
}

fn a_way_back_that_is_damaged() {
    update("r1").is(0, &[]);
    let mut service = Service::with(OLD);
    settled();
    let releases = Path::new(STATE).join("store/releases");
    let old = fs::read_dir(&releases)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let command = std::thread::spawn(|| update("dies"));
    wait_for("the new one", || count("start dies") == 1);
    fs::write(old.join("release.json"), "{").unwrap();
    command.join().unwrap().is(5, &["There is no way back"]);
    assert_eq!(service.end().code(), Some(3));
    assert_eq!(active(), NEW);
}

fn components_of_a_running_agent() {
    update("r1").is(0, &[]);
    let service = Service::with(OLD);
    settled();
    nd(&["remove", "apps"]).is(0, &["v2.14.0 runs"]);
    assert_eq!(count("start r1"), 2);
    // Another choice with the same result does not start the Agent again.
    nd(&["add", "apps"]).is(0, &["v2.14.0 runs"]);
    nd(&["add", "agent"]).is(0, &["already active"]);
    assert_eq!(count("start r1"), 3);
    service.stop();
}

fn crashes_of_the_system_count() {
    update("r1").is(0, &[]);
    Service::with(OLD).stop();
    update("mute").is(0, &[]);
    for number in 1..=2 {
        // It takes the system down with it before it says anything.
        let service = Service::start();
        wait_for("the start", || count("start mute") == number);
        drop(service);
    }
    let service = Service::with(OLD);
    let reason = status()["returned"]["reason"].clone();
    assert!(
        reason
            .as_str()
            .unwrap()
            .contains("the system or nd-manager ended")
    );
    service.stop();
}

fn the_signed_policy_counts() {
    update("r1").is(0, &[]);
    let policy = "store/current/usr/lib/netdata/nd-manager/policy.json";
    let policy = Path::new(STATE).join(policy);
    for damaged in [r#"{"programs":{}}"#, "{"] {
        fs::write(&policy, damaged).unwrap();
        Service::with(OLD).stop();
    }
    fs::remove_file(policy).unwrap();
    Service::with(OLD).stop();
}

fn nothing_of_the_old_agent_stays() {
    let is_there = || {
        let mut processes = fs::read_dir("/proc").unwrap().flatten();
        processes.any(|p| fs::read(p.path().join("cmdline")).is_ok_and(|c| c == b"sleep\x004321\0"))
    };
    update("r1").is(0, &[]);
    let service = Service::with(OLD);
    update("litters").is(4, &[]);
    runs(OLD);
    assert!(!is_there());
    service.stop();
}
