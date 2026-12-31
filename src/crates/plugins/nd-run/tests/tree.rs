// SPDX-License-Identifier: GPL-3.0-or-later
//! `nd-run --supervise-tree` as its caller sees it: when the command is stopped, and that nothing is left of it.
#![cfg(target_os = "linux")]

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ND_RUN: &str = env!("CARGO_BIN_EXE_nd-run");

/// Leaves an orphan in a session of its own, names it and itself, and then does what follows.
const WITH_ORPHAN: &str =
    "trap '' TERM HUP; (setsid sleep 1000 & echo $! >>pids); echo $$ >>pids; echo >ready;";

struct Tree {
    supervisor: Child,
    directory: tempfile::TempDir,
}

impl Tree {
    /// Runs a script in a directory of its own. The pipes of stdin and stdout become control (3) and status (4).
    fn start(script: &str, extra: &str, options: &str) -> Self {
        Self::start_in(
            tempfile::tempdir().expect("a directory"),
            script,
            extra,
            options,
        )
    }

    fn start_in(directory: tempfile::TempDir, script: &str, extra: &str, options: &str) -> Self {
        let launch = format!(
            "exec \"$0\" --supervise-tree 3 4 {options} -- /bin/sh -c \"$1\" 3<&0 4>&1 {extra} </dev/null >out"
        );
        let supervisor = Command::new("sh")
            .args(["-c", &launch, ND_RUN, script])
            .current_dir(directory.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("sh runs");
        Self {
            supervisor,
            directory,
        }
    }

    fn wait_until_ready(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.path("ready").exists() {
            assert!(Instant::now() < deadline, "the command did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    /// Reads the status to its end, and checks that the processes which the script named are gone.
    #[track_caller]
    fn check(mut self, status: &str, code: i32) -> tempfile::TempDir {
        let mut text = String::new();
        let mut pipe = self.supervisor.stdout.take().expect("the status pipe");
        pipe.read_to_string(&mut text).expect("the status");
        let exit = self.supervisor.wait().expect("the exit");
        let mut errors = String::new();
        let mut stderr = self.supervisor.stderr.take().expect("stderr");
        stderr.read_to_string(&mut errors).expect("text");
        assert_eq!(text, status, "{errors}");
        assert_eq!(exit.code(), Some(code), "{errors}");
        self.check_that_all_are_gone();
        self.directory
    }

    #[track_caller]
    fn check_that_all_are_gone(&self) {
        for pid in fs::read_to_string(self.path("pids"))
            .unwrap_or_default()
            .split_whitespace()
        {
            assert!(!Path::new("/proc").join(pid).exists(), "{pid} is left");
        }
    }
}

#[test]
fn the_end_of_the_command_ends_its_orphans() {
    let tree = Tree::start(&format!("{WITH_ORPHAN} exit 23"), "", "");
    tree.check("NDTREE1 5888\n", 23);
}

#[test]
fn the_caller_stops_the_command() {
    let forever = format!("{WITH_ORPHAN} while :; do sleep 1; done");

    let mut closed = Tree::start(&forever, "", "");
    closed.wait_until_ready();
    drop(closed.supervisor.stdin.take());
    closed.check("NDTREE1 9\n", 137);

    let mut written = Tree::start(&forever, "", "");
    written.wait_until_ready();
    let mut control = written.supervisor.stdin.take().expect("the control pipe");
    control.write_all(b"stop").expect("written");
    written.check("NDTREE1 9\n", 137);

    let signalled = Tree::start(&forever, "", "");
    signalled.wait_until_ready();
    let supervisor = nix::unistd::Pid::from_raw(signalled.supervisor.id() as i32);
    nix::sys::signal::kill(supervisor, nix::sys::signal::Signal::SIGTERM).expect("a signal");
    signalled.check("NDTREE1 9\n", 137);

    let mut unread = Tree::start(&forever, "", "");
    unread.wait_until_ready();
    drop(unread.supervisor.stdout.take());
    assert_eq!(
        unread.supervisor.wait().expect("the exit").code(),
        Some(126)
    );
    unread.check_that_all_are_gone();
}

#[test]
fn the_command_gets_no_descriptor_of_the_protocol_or_the_caller() {
    // The shell of the test itself opens none; `ls` opens one, for the listing.
    let tree = Tree::start(
        "ls /proc/self/fd; grep NoNewPrivs /proc/self/status",
        "7</etc/passwd",
        "",
    );
    let directory = tree.check("NDTREE1 0\n", 0);
    let output = fs::read_to_string(directory.path().join("out")).expect("the output");
    assert_eq!(output, "0\n1\n2\n3\nNoNewPrivs:\t1\n");
}

#[test]
fn the_supervisor_keeps_no_other_descriptor_and_is_private() {
    let directory = tempfile::tempdir().expect("a directory");
    let fifo = directory.path().join("fifo");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).expect("a pipe");
    let mut reader = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo)
        .expect("the reading end");

    // Others of the user can read this file of the command, but not that of the supervisor.
    let script = "cat /proc/$$/environ >environ; echo >ready; while :; do sleep 1; done";
    let mut tree = Tree::start_in(directory, script, "7>fifo 9</etc/passwd", "");
    tree.wait_until_ready();
    assert!(fs::metadata(tree.path("environ")).is_ok_and(|file| file.len() > 0));
    // The end of the file says that nobody has the writing end any more.
    assert_eq!(reader.read(&mut [0]).expect("the end"), 0);
    if !nix::unistd::geteuid().is_root() {
        let descriptors = format!("/proc/{}/fd", tree.supervisor.id());
        let error = fs::read_dir(descriptors).expect_err("refused");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }
    drop(tree.supervisor.stdin.take());
    tree.check("NDTREE1 9\n", 137);
}

#[test]
fn pipes_that_others_hold_are_refused() {
    for extra in ["5<&3", "5>&4", "3</dev/null", "4>/dev/null"] {
        Tree::start("echo >started", extra, "").check("", 126);
    }
}

#[test]
fn a_missing_program_is_an_end_like_others() {
    let mut child = Command::new("sh")
        .args([
            "-c",
            "exec \"$0\" --supervise-tree 3 4 -- /no/such 3<&0 4>&1 </dev/null >/dev/null",
        ])
        .arg(ND_RUN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("sh runs");
    // Kept open: its end would ask the supervisor to stop.
    let _control = child.stdin.take();
    let output = child.wait_with_output().expect("the status");
    assert_eq!(output.stdout, b"NDTREE1 32512\n");
    assert_eq!(output.status.code(), Some(127));
}

/// Makes a record as its owner does, in the directory `record`.
fn directory_with_record(id: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("a directory");
    let record = directory.path().join("record");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&record)
        .expect("a directory");
    for (name, text) in [
        ("pending", format!("NDTREE1 pending {id}\n")),
        ("publication.lock", String::new()),
    ] {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(record.join(name));
        file.and_then(|mut file| file.write_all(text.as_bytes()))
            .expect("a file");
    }
    directory
}

#[test]
fn the_end_is_recorded_once() {
    let id = "0123456789abcdef".repeat(4);
    let options = format!("--completion 5 {id}");
    let directory = directory_with_record(&id);

    let script = format!("{WITH_ORPHAN} test -e record/started && ! test -e record/complete");
    let directory =
        Tree::start_in(directory, &script, "5<record", &options).check("NDTREE1 0\n", 0);
    let record = directory.path().join("record");
    let complete = fs::read_to_string(record.join("complete")).expect("the record");
    assert_eq!(complete, format!("NDTREE1 drained {id}\n"));
    assert!(!record.join("complete.pending").exists());

    let again = Tree::start_in(directory, "echo >again", "5<record", &options).check("", 126);
    assert!(!again.path().join("again").exists());
}

#[test]
fn a_record_of_another_run_is_refused() {
    let directory = directory_with_record(&"0".repeat(64));
    let options = format!("--completion 5 {}", "1".repeat(64));
    let directory = Tree::start_in(directory, "echo >ran", "5<record", &options).check("", 126);
    assert!(!directory.path().join("ran").exists());
    assert!(!directory.path().join("record/started").exists());
}

#[test]
fn a_refusal_before_the_start_is_an_end_too() {
    let id = "a".repeat(64);
    let options = format!("--completion 5 {id}");
    let tree = Tree::start_in(
        directory_with_record(&id),
        "echo >ran",
        "5<record 6<&3",
        &options,
    );
    let directory = tree.check("", 126);
    assert!(!directory.path().join("ran").exists());
    assert!(directory.path().join("record/complete").exists());
}

#[test]
fn an_invalid_id_is_refused() {
    for id in ["0F".repeat(32), "0".repeat(63), "x".into()] {
        let options = format!("--completion 5 {id}");
        let directory = Tree::start_in(
            directory_with_record(&id),
            "echo >ran",
            "5<record",
            &options,
        )
        .check("", 126);
        assert!(!directory.path().join("ran").exists());
        assert!(!directory.path().join("record/started").exists());
    }
}

#[test]
fn a_lock_that_stays_taken_is_refused() {
    let id = "c".repeat(64);
    let options = format!("--completion 5 {id}");
    let directory = directory_with_record(&id);
    let lock = fs::File::open(directory.path().join("record/publication.lock")).expect("the lock");
    lock.lock().expect("locked");

    let directory = Tree::start_in(directory, "echo >ran", "5<record", &options).check("", 126);
    assert!(!directory.path().join("ran").exists());
    assert!(!directory.path().join("record/complete").exists());
}
