// SPDX-License-Identifier: GPL-3.0-or-later
//! The tests of the program `log2journal`.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

mod c_fixtures;
mod entries;
mod program;

/// The program under test. The variables of cargo also name it where the tests run on another machine than the build.
fn program() -> OsString {
    std::env::var_os("CARGO_BIN_EXE_log2journal")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_log2journal").into())
}

fn start(args: &[&str]) -> Child {
    Command::new(program())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("log2journal starts")
}

fn run(args: &[&str], input: &[u8]) -> Output {
    let mut child = start(args);
    let mut stdin = child.stdin.take().expect("a pipe");
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output().expect("log2journal ends");
    let _ = writer.join();
    output
}

fn entries(args: &[&str], input: &[u8]) -> String {
    let output = run(args, input);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The directory of the C program, with its configurations and fixtures.
fn source() -> PathBuf {
    let manifest =
        std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").into());
    Path::new(&manifest).join("../../../collectors/log2journal")
}
