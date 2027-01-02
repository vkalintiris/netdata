// SPDX-License-Identifier: GPL-3.0-or-later
//! The tests of the program `systemd-cat-native`.

mod support;

// a journal is of Unix: `windows.rs` has what is tested there
#[cfg(unix)]
mod local;
#[cfg(unix)]
mod netdata;
mod remote;
#[cfg(windows)]
mod windows;
