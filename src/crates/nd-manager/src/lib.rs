// SPDX-License-Identifier: GPL-3.0-or-later

//! Starts the Agent, its privileged plugins and their helpers with exact privileges, and installs, updates and rolls back
//! its releases.

#![cfg(target_os = "linux")]

mod accounts;
mod as_user;
pub mod caps;
mod channel;
mod checks;
pub mod cli;
pub mod client;
mod commands;
mod components;
mod configuration;
mod download;
mod files;
mod history;
mod installation;
pub mod launcher;
mod libraries;
mod links;
mod migrate;
mod orphans;
mod owners;
pub mod package;
pub mod policy;
pub mod proto;
mod registry;
mod run;
mod schedule;
pub mod service;
mod service_lock;
pub mod settings;
pub mod setup;
mod spawn;
mod start;
pub mod state;
mod status;
mod sys;
mod updates;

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
