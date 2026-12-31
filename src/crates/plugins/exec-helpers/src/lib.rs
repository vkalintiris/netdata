// SPDX-License-Identifier: GPL-3.0-or-later
//! What `nd-run` and `ndsudo` share. Both change who a process is and then run a command, so both are read as
//! security boundaries: this crate stays small, starts no thread and reads no variable of the environment.
//!
//! - [`sys`]: every `unsafe` block of the three packages.
//! - [`signals`]: what a command inherits of the caller's signals.
//! - [`limits`]: what a command inherits of the caller's resource limits.
//! - [`supervision`] (Linux): the process that stays behind a command until none of its descendants is left.
//! - this file: what a program says when it fails, and how it ends when it has a bug.

use std::fmt::Display;
use std::io::{self, Write};
use std::process::ExitStatus;

pub mod limits;
pub mod signals;
#[cfg(target_os = "linux")]
pub mod supervision;
pub mod sys;

/// Writes one line to stderr. Unlike `eprintln!` it does not panic when nobody reads stderr any more.
pub fn complain(message: impl Display) {
    let _ = writeln!(io::stderr(), "{message}");
}

/// Makes a bug end the program with one fixed line and `exit_code`.
///
/// The usual message would look for debug information in files when the caller sets `RUST_BACKTRACE`, and it shows the
/// inside of a privileged program to that caller.
pub fn exit_on_panic(program: &'static str, exit_code: u8) {
    std::panic::set_hook(Box::new(move |_| {
        complain(format_args!("{program}: internal error"));
        sys::exit_now(exit_code);
    }));
}

/// The exit code that stands for the end of a command, as shells build it.
pub fn exit_code_of(status: ExitStatus) -> u8 {
    use std::os::unix::process::ExitStatusExt;

    let code = status.code().or(status.signal().map(|signal| 128 + signal));
    code.and_then(|code| u8::try_from(code).ok()).unwrap_or(126)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn exit_codes_follow_the_shell() {
        assert_eq!(exit_code_of(ExitStatus::from_raw(23 << 8)), 23);
        assert_eq!(exit_code_of(ExitStatus::from_raw(libc::SIGKILL)), 137);
        // A core dump sets one more bit, and real time signals are signals too.
        assert_eq!(
            exit_code_of(ExitStatus::from_raw(libc::SIGSEGV | 0x80)),
            139
        );
        assert_eq!(exit_code_of(ExitStatus::from_raw(40)), 168);
    }
}
