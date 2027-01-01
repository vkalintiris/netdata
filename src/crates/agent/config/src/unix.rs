// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Linux and FreeBSD; `windows.rs` has the same names.

use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;

use nd_text::split::Delimiters;
use nix::unistd::{Uid, User, gethostname};

use crate::{BuildPaths, Facts};

/// What `/` of a path in the configuration stands for, when paths are to be translated.
pub fn install_prefix() -> Option<&'static str> {
    None
}

/// Where the logs go by default, when not into files or the journal.
pub const EVENT_LOG: Option<&str> = None;

/// How a list of quoted paths is split.
pub const QUOTED_PATHS: Delimiters = Delimiters::Config;

fn stderr_is_journal() -> bool {
    let Some(stream) = std::env::var("JOURNAL_STREAM").ok() else {
        return false;
    };
    let stat = io::stderr()
        .as_fd()
        .try_clone_to_owned()
        .and_then(|fd| File::from(fd).metadata());
    stat.is_ok_and(|m| stream == format!("{}:{}", m.dev(), m.ino()))
}

/// The facts of this process and machine. The stream role stays false: only the reader of stream.conf knows it.
pub fn gather(paths: BuildPaths) -> Facts {
    let uid = Uid::current();
    let system_cpus = nd_sys::cpus()
        .or_else(|| std::thread::available_parallelism().ok().map(Into::into))
        .unwrap_or(1);

    Facts {
        paths,
        system_cpus,
        cpuset_cpus: nd_sys::cpuset(),
        memory: nd_sys::memory(),
        default_stack_size: nd_sys::thread_stack_size(),
        is_root: uid.is_root(),
        username: User::from_uid(uid)
            .ok()
            .flatten()
            .map(|u| u.name)
            .unwrap_or_default(),
        hostname: gethostname()
            .map(|h| h.to_string_lossy().into_owned())
            .unwrap_or_default(),
        log_level_env: std::env::var("NETDATA_LOG_LEVEL").ok(),
        stderr_is_journal: stderr_is_journal(),
        stream_parent: false,
        stream_child: false,
    }
}
