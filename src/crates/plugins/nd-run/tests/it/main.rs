// SPDX-License-Identifier: GPL-3.0-or-later
//! The tests of the program `nd-run`, as a user that cannot switch to another one.

use std::process::{Command, Output, Stdio};

mod command;
mod file_reader;
#[cfg(target_os = "linux")]
mod tree;

const ND_RUN: &str = env!("CARGO_BIN_EXE_nd-run");

/// `nd-run` without an environment.
fn nd_run(arguments: &[&str]) -> Command {
    let mut command = Command::new(ND_RUN);
    command.args(arguments).env_clear().stdin(Stdio::null());
    command
}

fn output_of(command: &mut Command) -> Output {
    command.output().expect("nd-run runs")
}
