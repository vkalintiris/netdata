// SPDX-License-Identifier: GPL-3.0-or-later
//! What Windows and its programs expect from whoever starts a process: how arguments become one line, how variables become
//! a block, what an exit code means. Nothing here asks the system, so all of it is tested on every system.
//!
//! Texts are UTF-16, as Windows has them: a path or an argument need not be valid Unicode.

pub(crate) mod arguments;
pub(crate) mod environment;
pub(crate) mod line;
pub(crate) mod paths;

use crate::child::Exit;

/// How the files of plugins end. The first four are those of C, where `.plugin` is a script for bash, which is refused here
/// with a line in the log. The others are the scripts that Windows can run.
pub(crate) const PLUGIN_SUFFIXES: &[&str] = &[
    ".plugin.exe",
    "_plugin.exe",
    "-plugin.exe",
    ".plugin",
    ".plugin.ps1",
    ".plugin.bat",
    ".plugin.cmd",
];

/// The code of a program that Ctrl-C ended. C gives it to what it ends, and so do we.
pub(crate) const STOPPED: u32 = 0xC000_013A;
/// `STATUS_FATAL_APP_EXIT`, which C takes for an end on purpose too.
const FATAL_APP_EXIT: u32 = 0x4000_0015;

/// A crash leaves the number of the exception as the exit code. Small negative codes, such as that of `exit(-1)`, are codes.
pub(crate) fn exit_of(code: u32) -> Exit {
    match code {
        STOPPED | FATAL_APP_EXIT => Exit::Stopped,
        // a breakpoint and a single step; errors of the system; exceptions of C++ and of .NET
        0x8000_0003 | 0x8000_0004 | 0xC000_0000..=0xCFFF_FFFF | 0xE06D_7363 | 0xE043_4352 => {
            Exit::Crashed
        }
        code => Exit::Code(code.cast_signed()),
    }
}

#[cfg(test)]
mod tests;
