// SPDX-License-Identifier: GPL-3.0-or-later
//! What the tests of the program share.

use std::process::{Command, Output, Stdio};

pub const ND_RUN: &str = env!("CARGO_BIN_EXE_nd-run");

/// `nd-run` without an environment.
pub fn nd_run(arguments: &[&str]) -> Command {
    let mut command = Command::new(ND_RUN);
    command.args(arguments).env_clear().stdin(Stdio::null());
    command
}

pub fn output_of(command: &mut Command) -> Output {
    command.output().expect("nd-run runs")
}
