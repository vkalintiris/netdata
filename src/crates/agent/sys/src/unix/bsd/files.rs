// SPDX-License-Identifier: GPL-3.0-or-later
//! Terminals, and who may connect to a Unix socket.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;

/// Opens the terminal of `fd` once more to write to it. The new descriptor does not block, and that of others stays as it is.
pub fn reopen_terminal(fd: impl AsFd) -> io::Result<File> {
    // a name in /dev/fd would give a copy of the descriptor, which shares its flags with others
    OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(nix::unistd::ttyname(fd)?)
}

/// Lets all users connect to a Unix socket that has no name yet: the file gets all rights but those of the umask, and nobody
/// can set others before it is there.
pub fn allow_all_to_connect(_socket: impl AsFd) -> io::Result<()> {
    Ok(())
}
