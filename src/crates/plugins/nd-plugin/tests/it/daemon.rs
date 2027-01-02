// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    ffi::OsString,
    io::{BufRead, BufReader, Read, Write},
    process::{ChildStdin, Command, Stdio},
    sync::mpsc,
    time::Instant,
};

use nd_plugin_test::TestDaemon;
use nd_test::{LIMIT, Running};

/// The program, with an environment that has something to hide.
pub fn plugin(arguments: &[&str]) -> Command {
    // the variable says where it is on a machine that did not build it
    let program = std::env::var_os("CARGO_BIN_EXE_test-plugin");
    let program = program.unwrap_or_else(|| OsString::from(env!("CARGO_BIN_EXE_test-plugin")));
    let mut command = Command::new(program);
    command
        .args(arguments)
        .env("SECRET", "x")
        .env("NETDATA_X", "1")
        .env("NETDATA_LOG_METHOD", "stderr")
        .env("NETDATA_LOG_FORMAT", "logfmt");
    command
}

/// The plugin, as the daemon has it.
pub struct Daemon {
    pub child: Running,
    stdin: Option<ChildStdin>,
    /// What the real one says to each line.
    real: TestDaemon,
    lines: mpsc::Receiver<String>,
    errors: mpsc::Receiver<String>,
}

/// How a plugin ended.
#[derive(Debug)]
pub struct Ended {
    pub code: Option<i32>,
    /// What it wrote that the test had not read.
    pub lines: Vec<String>,
    pub log: String,
}

pub fn spawn(arguments: &[&str]) -> Daemon {
    spawn_with(arguments, Stdio::piped())
}

pub fn spawn_with(arguments: &[&str], stdin: Stdio) -> Daemon {
    let mut command = plugin(arguments);
    command
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = Running::start(&mut command);
    let (to, lines) = mpsc::channel();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    std::thread::spawn(move || {
        // by hand, so that a carriage return that should not be there stays
        for line in stdout.split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line).into_owned();
            if to.send(line).is_err() {
                return;
            }
        }
    });
    let (to, errors) = mpsc::channel();
    let mut stderr = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        let _ = to.send(text);
    });
    Daemon {
        stdin: child.stdin.take(),
        real: TestDaemon::new(),
        child,
        lines,
        errors,
    }
}

impl Daemon {
    pub fn say(&mut self, text: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }
    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }
    /// The thread that reads returns at the next line, and closes the pipe with it.
    pub fn close_stdout(&mut self) {
        self.lines = mpsc::channel().1;
    }

    /// The lines up to the first one with `text`.
    pub fn until(&self, text: &str) -> Vec<String> {
        let mut seen = Vec::new();
        // for all lines together: a plugin that collects never stops writing
        let end = Instant::now() + LIMIT;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let Ok(line) = self.lines.recv_timeout(left) else {
                panic!("no {text} after {seen:#?}");
            };
            assert_ne!(line, "noise");
            assert!(!line.ends_with('\r'), "{line:?}");
            self.real.line(&line).unwrap();
            let found = line.contains(text);
            seen.push(line);
            if found {
                return seen;
            }
        }
    }

    pub fn end(mut self) -> Ended {
        let status = self.child.end();
        let log = self.errors.recv_timeout(LIMIT).unwrap();
        let lines: Vec<String> = self.lines.iter().collect();
        for line in &lines {
            assert!(!line.ends_with('\r'), "{line:?}");
            if status.success() && !line.starts_with("test.plugin v") {
                self.real.line(line).unwrap();
            }
        }
        Ended {
            code: status.code(),
            lines,
            log,
        }
    }
    /// Asks it to end.
    pub fn quit(mut self) -> Ended {
        self.say("QUIT\n");
        self.end()
    }
}
