// SPDX-License-Identifier: GPL-3.0-or-later

//! The service with commands: updates, trials and returns.

use super::Test;
use super::commands::fill_disk;
use super::releases::layout;
use super::system::*;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
use std::path::Path;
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
    ("settings_that_cannot_be_read", settings_that_cannot_be_read),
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
    ("a_full_disk_allows_a_return", a_full_disk_allows_a_return),
    ("a_stop_that_is_cut_off", a_stop_that_is_cut_off),
    (
        "two_updates_without_a_service",
        two_updates_without_a_service,
    ),
    ("an_end_without_an_answer", an_end_without_an_answer),
    ("a_slow_agent_gets_more_time", a_slow_agent_gets_more_time),
    (
        "the_running_release_is_not_pruned",
        the_running_release_is_not_pruned,
    ),
    (
        "processes_that_do_not_end_are_told",
        processes_that_do_not_end_are_told,
    ),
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
    nd(&["status"]).is(0, &["Running           no\n", "the service downloads one"]);
    assert!(service.is_running());
    update("r1").is(0, &["v2.14.0 runs"]);
    service.stop();

    // It also stops while it waits.
    reset();
    let service = Service::start();
    wait_for("the service", || status()["service"].is_object());
    service.stop();
}

fn settings_that_cannot_be_read() {
    let file = "/etc/netdata/netdata.conf";
    let _ = fs::remove_dir_all("/etc/netdata");
    fs::create_dir("/etc/netdata").unwrap();
    fs::write(file, "").unwrap();
    let mode = |mode| fs::set_permissions(file, PermissionsExt::from_mode(mode)).unwrap();
    mode(0o600);
    update("r1").is(0, &[]);
    let service = Service::with(OLD);
    let meta = fs::metadata(file).unwrap();
    assert_eq!((meta.gid(), meta.mode() & 0o777), (NETDATA, 0o640));
    update("r2").is(0, &["v2.14.1 runs"]);
    settled();
    service.stop();

    // Not even once with the defaults, and the release is not to blame.
    chown(file, None, Some(9)).unwrap();
    let starts = count("start");
    let mut service = Service::start();
    wait_for("the service to wait", || {
        let problem = status()["problems"][0].to_string();
        problem.contains("cannot read '/etc/netdata/netdata.conf'")
    });
    hangup(&service);
    std::thread::sleep(Duration::from_millis(500));
    assert!(service.is_running());
    assert_eq!(count("start"), starts);
    mode(0o644);
    hangup(&service);
    runs(NEW);
    assert_eq!(count("start"), starts + 1);
    service.stop();
    fs::remove_dir_all("/etc/netdata").unwrap();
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
    // It says that it is loading, for longer than it may be silent. Every answer of a busy host may take a while.
    times(&[
        ("silence", 4000),
        ("answer", 2000),
        ("loading", 60_000),
        ("patience", 60_000),
    ]);
    let service = Service::with(OLD);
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
        let mut service = Service::start();
        // Before that, it does not handle signals yet.
        wait_for("the service", || {
            Path::new(RUN).join("status.json").exists()
        });
        std::thread::sleep(Duration::from_millis(delay));
        service.signal(libc::SIGTERM);
        // The Agent may have just started, and not catch the signal yet. For the unit that is a success too.
        let code = service.end().code();
        assert!(matches!(code, Some(0 | 143)), "{delay}: {code:?}");
        assert_eq!(count("overlap"), 0);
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
    let new = current.with_extension("new");
    std::os::unix::fs::symlink(first, &new).unwrap();
    fs::rename(new, &current).unwrap();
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

fn a_full_disk_allows_a_return() {
    let reserve = Path::new(STATE).join("reserve");
    update("r1").is(0, &[]);
    times(&[("look", 100)]);
    let service = Service::with(OLD);
    settled();
    let command = std::thread::spawn(|| update("dies"));
    wait_for("the new one", || count("start dies") == 1);
    let fill = fill_disk();
    command.join().unwrap().is(4, &[]);
    runs(OLD);
    assert_eq!(status()["held"]["version"], NEW);
    fs::remove_file(&fill).unwrap();
    wait_for("the next reserve", || reserve.exists());

    // The next one takes no room, so giving it up does not help.
    fs::File::create(&reserve)
        .unwrap()
        .set_len(256 << 10)
        .unwrap();
    let command =
        std::thread::spawn(|| nd(&["update", "--accept-held", "--from", &layout("dies")]));
    let before = count("start dies");
    wait_for("the new one", || count("start dies") > before);
    fill_disk();
    wait_for("another try", || count("start dies") >= before + 4);
    wait_for("the reason", || {
        let text = nd(&["status"]).text;
        text.contains("The service cannot return to v2.14.0 now: ") && text.contains("No space")
    });
    assert_eq!(active(), NEW);
    fs::remove_file(fill).unwrap();
    command.join().unwrap().is(4, &[]);
    runs(OLD);
    assert_eq!(status()["problems"], serde_json::json!([]));
    service.stop();
}

/// The one who asked for the stop loses patience, as 'docker stop' does after 10 seconds.
fn a_stop_that_is_cut_off() {
    update("r1").is(0, &[]);
    times(&[("trial", 60_000), ("stop", 60_000)]);
    Service::with(OLD).stop();
    update("stubborn").is(0, &[]);
    let end_agent = || {
        let agent = fs::read_to_string(home("agent/pid")).unwrap();
        // SAFETY: the script of this test runs with this pid.
        unsafe { libc::kill(agent.trim().parse().unwrap(), libc::SIGKILL) };
    };
    for _ in 0..3 {
        let mut service = Service::with(NEW);
        service.signal(libc::SIGTERM);
        std::thread::sleep(Duration::from_millis(300));
        assert!(service.is_running());
        service.signal(libc::SIGKILL);
        service.end();
        end_agent();
    }
    let mut service = Service::with(NEW);
    assert_eq!(status()["trial"]["failures"], 0);
    // Without a stop that somebody asked for, it is a crash.
    service.signal(libc::SIGKILL);
    service.end();
    end_agent();
    let service = Service::with(NEW);
    assert_eq!(status()["trial"]["failures"], 1);
    end_agent();
    service.stop_with_any_code();
}

fn two_updates_without_a_service() {
    update("r1").is(0, &[]);
    let service = Service::with(OLD);
    settled();
    service.stop();
    // The service never saw the first of them, so nobody knows whether it works.
    update("r2").is(0, &["does not run"]);
    update("bad").is(0, &["does not run"]);
    let service = Service::start();
    wait_for("the return", || status()["returned"].is_object());
    runs(OLD);
    assert_eq!(count("start r2"), 0);
    service.stop();
}

fn an_end_without_an_answer() {
    update("r1").is(0, &[]);
    let mut service = Service::with(OLD);
    update("quits").is(4, &["exit code 0"]);
    runs(OLD);
    assert!(service.is_running());
    service.stop();
}

fn a_slow_agent_gets_more_time() {
    let patient = [("silence", 10_000), ("answer", 3000), ("patience", 60_000)];
    let loading = |time| {
        let mut all = patient.to_vec();
        all.push(("loading", time));
        times(&all);
    };
    update("slow").is(0, &[]);
    loading(60_000);
    let service = Service::with(NEW);
    settled();
    // As long as the one before needed, but not three times as long.
    service.stop();
    let history = Path::new(STATE).join("history.json");
    let text = fs::read_to_string(&history).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(value["now"]["answered"].as_u64() >= Some(1));
    value["now"]["answered"] = 20.into();
    fs::write(&history, value.to_string()).unwrap();
    loading(100);
    behave(Some("slow"));
    update("r3").is(0, &[]);
    let service = Service::start();
    runs("v2.14.2");
    settled();
    assert_eq!(count("start r3"), 1);
    service.stop();
}

fn the_running_release_is_not_pruned() {
    let lock = Path::new(RUN).join("lock");
    update("r1").is(0, &[]);
    times(&[("trial", 3000)]);
    let service = Service::with(OLD);
    // To the commands, no service runs, so it goes on with the first one.
    fs::rename(&lock, lock.with_extension("away")).unwrap();
    update("r2").is(0, &["does not run"]);
    update("r3").is(0, &["does not run"]);
    let history = Path::new(STATE).join("history.json");
    wait_for("the end of the trial and of the cleaning", || {
        let text = fs::read_to_string(&history).unwrap();
        text.contains("\"trial\": null") && text.contains("\"prune\": false")
    });
    assert!(count("stop") == 0 && status()["running"]["version"] == OLD);
    assert_eq!(installed(), [OLD, NEW, "v2.14.2"]);
    service.stop();
}

const CHAIN: &str = "agent/chain";

/// Each process lives only until it has started the next one, so it is hard to kill. Ends by itself.
pub fn chain() {
    let end = Instant::now() + Duration::from_secs(9);
    let mut last = Instant::now();
    while Instant::now() < end {
        if last.elapsed() > Duration::from_millis(20) {
            last = Instant::now();
            let _ = fs::write(home(CHAIN), "");
        }
        // SAFETY: this process has one thread.
        if unsafe { libc::fork() } > 0 {
            // SAFETY: nothing has to be cleaned up.
            unsafe { libc::_exit(0) };
        }
    }
}

/// The Agent was taken over.
fn processes_that_do_not_end_are_told() {
    let lives = || {
        let changed = fs::metadata(home(CHAIN)).unwrap().modified().unwrap();
        changed.elapsed().unwrap() < Duration::from_millis(500)
    };
    update("r1").is(0, &[]);
    behave(Some("chain"));
    let service = Service::with(OLD);
    settled();
    assert!(lives());
    behave(None);
    update("r2").is(0, &[]);
    let is_told = service_log().contains("start others all the time");
    println!(
        "  the chain was {}",
        if is_told { "told" } else { "caught" }
    );
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(lives(), is_told);
    wait_for("its own end", || !lives());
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
