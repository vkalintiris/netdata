// SPDX-License-Identifier: GPL-3.0-or-later
//! `NetdataClaim.exe`: see the head of `lib.rs`.

// no console: the installer runs it, and a user gets a message box
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;

#[cfg(windows)]
mod windows;

#[cfg(windows)]
fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // with any argument there is never a window: the installer's one would be invisible and wait forever
    if args.is_empty() {
        windows::message_box("Netdata Claim", netdata_claim::HELP);
        return ExitCode::SUCCESS;
    }
    netdata_claim::claim(args, std::env::current_dir, windows::create_private).into()
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "NetdataClaim is a program for Windows.");
    netdata_claim::Exit::Internal.into()
}
