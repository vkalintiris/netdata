// SPDX-License-Identifier: GPL-3.0-or-later
//! The child of the tests for Windows: this program again, which plays a part that the test names. A child that stays holds
//! the lock of a file, so that everybody can see whether it lives.

use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::io::{BufRead as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use nd_process::{Command, Stdout};

use super::spawner;

/// The directory with the files of those that stay.
pub const DIRECTORY: &str = "ND_PROCESS_TEST_DIRECTORY";

/// How a part says that it came to its own end.
pub const ENDED: &str = "ended";

/// Before what a part prints, as the test program prints lines of its own.
const MARK: &str = "SAYS ";

fn say(text: &str) {
    let mut out = std::io::stdout().lock();
    let written = write!(out, "\n{MARK}{text}\n").and_then(|()| out.flush());
    // the reader is gone, as for a plugin whose daemon died
    if written.is_err() {
        std::process::exit(9);
    }
}

pub fn said(output: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(output);
    let lines = text.lines().filter_map(|line| line.strip_prefix(MARK));
    lines.map(str::to_owned).collect()
}

fn directory() -> PathBuf {
    std::env::var_os(DIRECTORY).unwrap().into()
}

/// Keeps the lock until the end of the process.
fn live(name: &str) {
    let file = File::create(directory().join(name)).unwrap();
    file.lock().unwrap();
    std::mem::forget(file);
}

pub fn lives(file: &Path) -> bool {
    File::open(file).is_ok_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
}

fn sleep() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// This program with a part to play, started by the library of Rust and not by our code.
pub fn not_by_us(part: &str) -> std::process::Command {
    nd_test::the_test!(plays_a_part).as_part(part)
}

/// The arguments with which this program plays a part. None of them needs quotes.
pub fn arguments() -> Vec<String> {
    let command = not_by_us("");
    let arguments = command.get_args();
    arguments
        .map(|argument| argument.to_str().unwrap().to_owned())
        .collect()
}

/// The variable that names the part.
pub fn variable(part: &str) -> (String, OsString) {
    let command = not_by_us(part);
    let (name, value) = command.get_envs().next().unwrap();
    (name.to_str().unwrap().to_owned(), value.unwrap().to_owned())
}

pub fn command(part: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    let (name, value) = variable(part);
    command.args(arguments()).env(name, value);
    command
}

pub fn in_directory(part: &str, directory: &Path) -> Command {
    let mut command = command(part);
    command.env(DIRECTORY, directory);
    command
}

/// It is not waited for: what becomes of it is the question.
#[allow(clippy::zombie_processes)]
fn start_grandchild() {
    not_by_us("grandchild").spawn().unwrap();
}

/// Does nothing unless another test starts it as a child.
#[test]
fn plays_a_part() {
    let Some(part) = nd_test::part() else {
        return;
    };
    match part.as_str() {
        "arguments" => {
            let args = std::env::args().skip_while(|arg| arg != "--").skip(1);
            args.for_each(|arg| say(&format!("{arg:?}")));
        }
        "environment" => {
            for (name, value) in std::env::vars() {
                say(&format!("{name}={value}"));
            }
        }
        "code" => {
            let code = std::env::args().next_back().unwrap();
            std::process::exit(code.parse().unwrap());
        }
        "crash" => std::process::abort(),
        "echo" => {
            for line in std::io::stdin().lock().lines() {
                say(&line.unwrap());
            }
            eprintln!("the end of stdin");
        }
        "much at the end" => {
            std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
            std::io::stdout().write_all(&vec![b'x'; 1_000_000]).unwrap();
            std::process::exit(3);
        }
        "last words" => {
            let lines: Vec<_> = std::io::stdin()
                .lock()
                .lines()
                .map(Result::unwrap)
                .collect();
            eprintln!("{}", lines.join(" "));
        }
        "deaf" => {
            start_grandchild();
            live("deaf");
            sleep();
        }
        "leaves one" => start_grandchild(),
        "grandchild" => {
            live("grandchild");
            let stop = directory().join("stop");
            while !stop.exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        "sleeps" => sleep(),
        "daemon" => play_daemon(),
        "plugin" => play_plugin(),
        other => panic!("no such part: {other}"),
    }
    // nothing more from the test program
    std::process::exit(0);
}

fn play_daemon() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut deaf = command("deaf");
        deaf.stdin_pipe().stdout(Stdout::Pipe);
        let _child = spawner().spawn(&deaf).unwrap();
        live("daemon");
        std::future::pending::<()>().await;
    });
}

fn play_plugin() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    say(&format!("args {args:?}"));
    std::thread::spawn(|| {
        for line in std::io::stdin().lock().lines() {
            say(&format!("told {}", line.unwrap()));
        }
        File::create(directory().join(ENDED)).unwrap();
        std::process::exit(0);
    });
    let mut out = std::io::stdout();
    writeln!(
        out,
        "\nCHART test.x '' 'A title' 'things' x test.x line 1 1\nDIMENSION a '' absolute 1 1"
    )
    .unwrap();
    for value in 1.. {
        let chart = format!("BEGIN test.x\nSET a = {value}\nEND\n");
        if out.write_all(chart.as_bytes()).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
