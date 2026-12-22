// SPDX-License-Identifier: GPL-3.0-or-later

//! Starts the Agent, its privileged plugins and their helpers with exact privileges.

#![cfg(target_os = "linux")]

pub mod caps;
mod channel;
pub mod client;
pub mod launcher;
mod orphans;
pub mod policy;
pub mod proto;
mod registry;
pub mod service;
pub mod setup;
mod spawn;
mod start;
pub mod state;
mod sys;

/// Never fails or waits: neither a closed nor a full log may stop the manager.
pub fn log(message: &str) {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    let stderr = std::io::stderr();
    let mut poll = libc::pollfd {
        fd: stderr.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: poll is one valid entry.
    if unsafe { libc::poll(&mut poll, 1, 0) } == 1 && poll.revents & libc::POLLOUT != 0 {
        let _ = stderr
            .lock()
            .write_all(format!("nd-manager: {message}\n").as_bytes());
    }
}
