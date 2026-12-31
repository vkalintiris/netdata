// SPDX-License-Identifier: GPL-3.0-or-later
//! `NetdataClaim` writes `claim.conf`, from which the daemon claims itself to Netdata Cloud. The
//! installer runs it, and users may.
//!
//! `NetdataClaim /T token [/R rooms] [/P proxy] [/U url] [/I 0|1] [/F file]`
//!
//! The arguments ([`args`]) become the text of the file ([`conf`]), which replaces an old one as a
//! whole. The exit code ([`Exit`]) is all that the program says: the installer records it. Without
//! arguments it shows [`HELP`]. All that needs Windows is in `windows.rs` of the program.

pub mod args;
pub mod conf;

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub const HELP: &str = "\
To claim this agent, run NetdataClaim with these options:

/T TOKEN\tthe claiming token of your Space (required)
/R ROOMS\tthe rooms to add the agent to
/P PROXY\tthe proxy to use
/U URL\tthe address of Netdata Cloud
/I 1\t\tdo not check the certificate of the server
/F FILE\tthe file to write instead of claim.conf";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Written = 0,
    /// No token, or a value that the file cannot hold.
    BadArguments = 1,
    Internal = 2,
    WriteFailed = 3,
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> Self {
        Self::from(exit as u8)
    }
}

/// Does what the arguments (without the name of the program) ask for. `create` makes the new file.
pub fn claim(
    args: impl IntoIterator<Item = OsString>,
    current_dir: impl FnOnce() -> io::Result<PathBuf>,
    create: impl FnOnce(&Path) -> io::Result<File>,
) -> Exit {
    let arguments = args::Arguments::parse(args);
    let Some(settings) = arguments.settings() else {
        return Exit::BadArguments;
    };
    let path = match arguments.file {
        Some(file) => PathBuf::from(file),
        None => match current_dir() {
            Ok(dir) => conf::default_path(&dir),
            Err(_) => return Exit::Internal,
        },
    };
    match conf::replace(&path, &settings.file_text(), create) {
        Ok(()) => Exit::Written,
        Err(_) => Exit::WriteFailed,
    }
}

#[cfg(test)]
mod tests;
