// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Unix systems share, and the types in which each of them answers.
//!
//! Public here, and not at the top of the crate, is what only Unix has: descriptors, signals, semaphores, policies of the
//! scheduler, users and namespaces. A caller names it as `nd_sys::unix::...`, so one sees that this code is for Unix only,
//! and another system has to provide no more than what is at the top.

pub(crate) mod clock;
pub(crate) mod environment;
pub(crate) mod files;
pub(crate) mod limits;
pub(crate) mod machine;
pub(crate) mod malloc;
pub(crate) mod process;
pub(crate) mod sched;
pub(crate) mod semaphore;
pub(crate) mod sockets;
pub(crate) mod storage;

// the machine
pub use crate::system::{
    RUN_DIRECTORIES, SYSLOG_FACILITIES, SYSLOG_SOCKET, TIMEZONE_NAME, is_null_device,
    semaphore_limits, semaphores_used,
};

// this process and its children
pub use crate::system::{
    SCHED_BATCH, SCHED_IDLE, has_rights_of_its_file, oom_score, set_oom_score,
};
pub use environment::clear_environment;
pub use limits::set_open_files_limits;
pub use process::wait_raw;
pub use sched::{priorities, scheduler, set_scheduler};
pub use semaphore::NamedSemaphore;

// signals
pub use crate::system::{
    below_signal, harmless_signals, interrupted_at, is_from_kernel, signal_code_name,
};

// descriptors and Unix sockets
pub use crate::system::{
    allow_all_to_connect, bind_in, open_descriptors, open_socket_to_all, path_of, reopen_terminal,
};
pub use files::{
    close_from, close_range, close_range_on_exec, duplicate_above, open_directory_of_root,
    set_close_on_exec,
};
