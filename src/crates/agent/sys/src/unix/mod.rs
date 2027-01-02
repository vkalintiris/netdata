// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Unix systems share.
//!
//! Public here, and not at the top of the crate, is what only Unix has: descriptors, signals, semaphores, policies of the
//! scheduler, users and namespaces. A caller names it as `nd_sys::unix::...`, so one sees that this code is for Unix only,
//! and another system has to provide no more than what is at the top.
//!
//! What two of the three systems answer in the same way is in `bsd` (FreeBSD and macOS) and `not_apple` (Linux and FreeBSD).
//! The module of a system picks it from there.

#[cfg(any(target_os = "freebsd", target_os = "macos"))]
pub(crate) mod bsd;
pub(crate) mod clock;
pub(crate) mod environment;
pub(crate) mod files;
pub(crate) mod interrupted;
pub(crate) mod limits;
pub(crate) mod machine;
pub(crate) mod malloc;
#[cfg(not(target_os = "macos"))]
pub(crate) mod not_apple;
#[cfg(test)]
mod tests {
    mod pinned;
}
pub(crate) mod process;
pub(crate) mod sched;
pub(crate) mod semaphore;
pub(crate) mod sockets;
pub(crate) mod storage;
pub(crate) mod user;

// the machine
pub use crate::system::{
    RUN_DIRECTORIES, SYSLOG_FACILITIES, SYSLOG_SOCKET, TIMEZONE_NAME, is_null_device,
    semaphore_limits, semaphores_used, uptime_awake,
};

// this process and its children
pub use crate::system::{
    HAS_POLICIES, SCHED_BATCH, SCHED_IDLE, SPAWN_CLOSES_OTHERS, has_rights_of_its_file, oom_score,
    scheduler, set_oom_score, set_scheduler,
};
pub use environment::clear_environment;
pub use limits::set_open_files_limits;
pub use process::{has_exited, wait_raw};
pub use sched::priorities;
pub use semaphore::NamedSemaphore;
pub use user::{Identity, NotBecome, become_user, groups_of};

// signals
pub use crate::system::{DEADLY_SIGNALS, OVERFLOW_SIGNALS, harmless_signals, signal_code_name};
pub use interrupted::{Interrupted, interrupted};

// descriptors, files and Unix sockets
pub use crate::system::{
    Pinned, allow_all_to_connect, bind_in, open_descriptors, path_of, reopen_terminal,
};
pub use crate::system::{open_uncached, space};
pub use files::{
    close_from, close_range, close_range_on_exec, duplicate_above, open_directory_of_root,
    set_close_on_exec,
};
pub use storage::open_shared;
