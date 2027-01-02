// SPDX-License-Identifier: GPL-3.0-or-later
//! The logger, through the public interface and with real files, sockets, pipes and processes.

mod fatal;
mod lines;
// what C wrote for the same calls
#[cfg(unix)]
mod lines_of_c;
#[cfg(unix)]
mod services;
#[cfg(unix)]
mod slow_readers;
#[cfg(windows)]
mod windows;
#[cfg(unix)]
mod writers;

mod support;
