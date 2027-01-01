// SPDX-License-Identifier: GPL-3.0-or-later
//! What Linux, FreeBSD and macOS have in common, and the managers of each.

use std::{
    io::{self, Read as _},
    path::Path,
};

use nd_text::split::Delimiters;

use crate::file::open;

/// Names of processes that only start others. What they start is grouped by its own name, and not with them.
#[cfg(target_os = "linux")]
pub const MANAGERS: &[&str] = &[
    "init",
    "systemd",
    "containerd-shim-runc-v2",
    "docker-init",
    "tini",
    "dumb-init",
    "openrc-run.sh",
    "crond",
    "gnome-shell",
    "plasmashell",
    "xfwm4",
    "*python3*bin/yugabyted*",
    // the parents of all plugins: the daemon, or the C daemon's own process for that, which has this name only on Linux
    "netdata",
    "spawn-plugins",
];
#[cfg(target_os = "freebsd")]
pub const MANAGERS: &[&str] = &["init", "spawn-plugins"];
#[cfg(target_os = "macos")]
pub const MANAGERS: &[&str] = &[
    "launchd",
    // one for each login over the network
    "sshd-session",
    // the parents of all plugins, as on Linux
    "netdata",
    "spawn-plugins",
];

/// Ends of the names of files that are not shown.
pub const EXTENSIONS: &[&[u8]] = &[b".sh", b".py", b".pl", b".js"];
/// How a command line is taken apart.
pub const DELIMITERS: Delimiters = Delimiters::Whitespace;

/// Whether the kernel surely did not cut a name, so that there is no need to look for the rest. macOS keeps 31 bytes.
pub fn is_whole(name: &[u8]) -> bool {
    cfg!(target_os = "macos") && name.len() < 31
}

/// A program is in directories with its own name, as `X.app/Contents/MacOS/X`. Their names are not the rest of its name.
pub const IS_IN_BUNDLE: bool = cfg!(target_os = "macos");

pub fn read(path: &Path, most: u64) -> io::Result<String> {
    let mut text = Vec::new();
    open(path)?.take(most).read_to_end(&mut text)?;
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// Whether an argument can be the path of a file, which then does not depend on the directory of the process.
pub fn is_path(word: &[u8]) -> bool {
    word.starts_with(b"/")
}

pub fn separates(byte: u8) -> bool {
    byte == b'/'
}
