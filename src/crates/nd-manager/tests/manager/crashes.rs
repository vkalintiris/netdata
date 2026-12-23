// SPDX-License-Identifier: GPL-3.0-or-later

//! Kills nd-manager right before each system call that changes something, and goes on afterwards.
//!
//! `STRIDE` leaves steps out: with 5, every fifth is tested.

use super::Test;
use super::releases::layout;
use super::system::*;
use super::trace::KILLED;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

pub const TESTS: &[Test] = &[
    ("records_reach_the_disk", records_reach_the_disk),
    ("an_update_dies_anywhere", an_update_dies_anywhere),
    ("a_rollback_dies_anywhere", a_rollback_dies_anywhere),
    (
        "a_command_dies_while_the_agent_runs",
        a_command_dies_while_the_agent_runs,
    ),
    ("a_return_dies_anywhere", a_return_dies_anywhere),
    ("a_trial_dies_anywhere", a_trial_dies_anywhere),
];

pub const LOG: &str = "/opt/t/trace.log";
const SAVED: &str = "/opt/t/saved";

pub fn stride() -> usize {
    std::env::var("STRIDE").map_or(1, |s| s.parse().unwrap())
}

fn copy(from: &str, to: &str) {
    let mut command = Command::new("cp");
    command.arg("-a").arg(format!("{from}/.")).arg(to);
    assert!(command.status().unwrap().success());
}

/// Keeps what the system holds now, to begin there again.
fn save() {
    let _ = fs::remove_dir_all(SAVED);
    fs::create_dir(SAVED).unwrap();
    copy(STATE, SAVED);
}

fn restore() {
    reset();
    copy(SAVED, STATE);
}

pub fn traced(number: usize, args: &[&str]) -> Command {
    let number = number.to_string();
    part(
        &[
            &["trace", &number, LOG, "/proc/self/exe", "nd-manager"],
            args,
        ]
        .concat(),
    )
}

fn steps() -> Vec<String> {
    let text = fs::read_to_string(LOG).unwrap();
    text.lines().map(String::from).collect()
}

fn record(name: &str) -> Value {
    let text = fs::read_to_string(Path::new(STATE).join(name)).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// A rename must not become visible before the content is on the disk, and is not done before it is there itself.
fn records_reach_the_disk() {
    update("r1").is(0, &[]);
    finish(traced(0, &["update", "--from", &layout("r2")])).is(0, &[]);
    let steps = steps();
    let position = |what: &str| {
        let found = steps
            .iter()
            .position(|s| s.starts_with("rename") && s.contains(what));
        found.unwrap_or_else(|| panic!("no {what} in {steps:#?}"))
    };
    let changes = position("changes.json.new");
    let around = [&steps[changes - 1], &steps[changes + 1]];
    assert!(around.iter().all(|s| s.starts_with("sync")), "{steps:#?}");
    let write = steps[..changes]
        .iter()
        .rposition(|s| s.starts_with("write"));
    assert_eq!(write, Some(changes - 2), "{steps:#?}");
    assert!(changes < position("current"), "{steps:#?}");
}

/// Kills a command at each step without a service.
fn dies_anywhere(args: &[&str], from: &str, to: &str, mut check: impl FnMut(&str)) {
    save();
    let mut activated = 0;
    for number in (1..).step_by(stride()) {
        restore();
        let output = finish(traced(number, args));
        if output.code != KILLED {
            output.is(0, &[]);
            assert!(number > 40, "{number}");
            // Large strides can miss the few steps after the activation.
            assert!(activated > 0 || stride() > 5);
            println!("  {number} steps");
            return;
        }
        let now = active();
        assert!(now == from || now == to, "step {number}: {now}");
        activated += usize::from(now == to);
        check(&now);
        nd(&["verify"]).is(0, &[]);
        // Nothing stands in the way of another try.
        nd(args).is(0, &[]);
        assert_eq!(active(), to, "step {number}");
        assert_eq!(status()["problems"], serde_json::json!([]));
    }
}

fn an_update_dies_anywhere() {
    update("r1").is(0, &[]);
    let args = ["update", "--from", &layout("r2")];
    dies_anywhere(&args, "v2.14.0", "v2.14.1", |now| {
        if now == "v2.14.1" {
            // The service knows where to return to.
            let last = record("changes.json")["last"].as_array().unwrap().clone();
            let back = last.last().unwrap()["back"]["release"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(back.starts_with("v2.14.0"), "{last:?}");
        }
    });
}

fn a_rollback_dies_anywhere() {
    update("r1").is(0, &[]);
    update("r2").is(0, &[]);
    let args = ["rollback", "v2.14.0"];
    dies_anywhere(&args, "v2.14.1", "v2.14.0", |now| {
        if now == "v2.14.0" {
            assert_eq!(record("changes.json")["hold"]["version"], "v2.14.1");
        }
    });
}

fn a_command_dies_while_the_agent_runs() {
    update("r1").is(0, &[]);
    save();
    let args = ["update", "--from", &layout("r2")];
    // The last steps are the interesting ones.
    finish(traced(0, &args)).is(0, &[]);
    let all = steps().len();
    for number in (all - 40..=all + 1).step_by(stride()) {
        restore();
        times(&[("look", 200), ("trial", 100)]);
        let service = Service::with("v2.14.0");
        let output = finish(traced(number, &args));
        assert!([0, KILLED].contains(&output.code), "{}", output.text);
        runs(&active());
        update("r2").is(0, &[]);
        runs("v2.14.1");
        service.stop();
    }
}

/// Kills the service at each step from the start of a new release to the end of its trial.
fn service_dies_anywhere(name: &str, is_over: impl Fn() -> bool, check: impl Fn()) {
    update("r1").is(0, &[]);
    let service = Service::with("v2.14.0");
    settled();
    service.stop();
    update(name).is(0, &[]);
    save();
    for number in (1..).step_by(stride()) {
        restore();
        times(&[("pause", 20), ("trial", 100)]);
        let mut first = Service::of(traced(number, &["run"]));
        wait_for("the end of the trial or of the service", || {
            !first.is_running() || is_over()
        });
        if first.is_running() {
            assert!(number > 40, "{number}");
            println!("  {number} steps");
            // SIGTERM would end the tracer alone. The kernel then kills what it traces.
            return;
        }
        assert_eq!(first.end().code(), Some(KILLED), "step {number}");
        let second = Service::start();
        wait_for("the end of the trial", &is_over);
        check();
        second.stop();
    }
}

fn a_return_dies_anywhere() {
    let is_over = || active() == "v2.14.0" && is_settled() && count("start r1") > 0;
    let is_over = || is_over() && status()["running"]["answers"] == true;
    service_dies_anywhere("dies", is_over, || {
        let status = status();
        assert_eq!(status["held"]["version"], "v2.14.1");
        assert_eq!(status["returned"]["from"], "v2.14.1");
        assert_eq!(status["problems"], serde_json::json!([]));
        nd(&["verify"]).is(0, &[]);
    });
}

fn a_trial_dies_anywhere() {
    let is_over = || is_settled() && status()["running"]["answers"] == true;
    let is_over = || is_over() && status()["running"]["version"] == "v2.14.1";
    service_dies_anywhere("r2", is_over, || {
        let status = status();
        // One crash is an accident.
        assert_eq!(active(), "v2.14.1");
        assert_eq!(status["returned"], Value::Null);
        assert_eq!(status["held"], Value::Null);
        assert_eq!(installed(), ["v2.14.0", "v2.14.1"]);
    });
}
