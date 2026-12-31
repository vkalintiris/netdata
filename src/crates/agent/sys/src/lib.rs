// SPDX-License-Identifier: GPL-3.0-or-later
//! What the agent asks the operating system, in one place for all systems.
//!
//! Two kinds of functions are here:
//! - calls that neither the standard library nor `nix` wraps, so that their `unsafe` code is in one place. A call belongs
//!   here when a function can make it sound whoever calls it, or can say in a few words what the caller has to promise. What
//!   only makes sense where it is used stays there, such as the handlers of signals;
//! - questions that each system answers in its own way: its memory, its identity, the threads of this process.
//!
//! **A caller asks what it needs. Only a module named after a system knows how.** So no other crate has a `cfg` for
//! a system because of a question that this crate answers. `unix` has what the systems share, `linux` and `freebsd` the
//! rest, under the same names: the list below is the interface, and a system that lacks a name of it does not compile.
//! For a new system write such a module and add it to the lines below.

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

#[cfg(target_os = "freebsd")]
pub mod freebsd;
#[cfg(target_os = "linux")]
mod linux;
mod unix;

#[cfg(target_os = "freebsd")]
use freebsd as system;
#[cfg(target_os = "linux")]
use linux as system;

// the machine
pub use system::{
    BUILT_FOR, HAS_SYSTEMD, Hardware, SHUTDOWN_MARKERS, check_host_prefix, cpus, cpuset,
    is_null_device, machine_id, memory, memory_in_reach, physical_memory,
};
pub use system::{boot_id, since_boot};
pub use system::{semaphore_limits, semaphores_used};
pub use unix::clock::{ClockState, clock_state};
pub use unix::machine::{HardwareValue, Memory, interface_index};

// this process and its threads
pub use system::{SCHED_BATCH, SCHED_IDLE};
pub use system::{
    anonymous_memory, has_rights_of_its_file, is_single_threaded, memory_of_process, oom_score,
    open_files, peak_memory, set_oom_score, thread_id, thread_name, thread_stack_size, threads,
};
pub use unix::environment::clear_environment;
pub use unix::limits::{open_files_limits, set_open_files_limits};
pub use unix::malloc::{Allocator, allocator, trim_malloc, tune_malloc};
pub use unix::process::{ProcessMemory, Thread, at_exit, exit_now, wait_raw};
pub use unix::sched::{nice_level, priorities, scheduler, set_nice_level, set_scheduler};

// signals
pub use system::{
    below_signal, harmless_signals, interrupted_at, is_from_kernel, signal_code_name,
};

// files, descriptors and sockets
pub use system::{
    RUN_DIRECTORIES, SYSLOG_FACILITIES, SYSLOG_SOCKET, TIMEZONE_NAME, allow_all_to_connect,
    bind_in, open_descriptors, open_socket_to_all, path_of, reopen_terminal,
};
pub use unix::files::{
    close_from, close_range, close_range_on_exec, duplicate_above, open_directory_of_root,
    set_close_on_exec,
};
pub use unix::semaphore::NamedSemaphore;

// what only one system has; the collectors of FreeBSD use its module by name
#[cfg(target_os = "linux")]
pub use linux::HardwarePaths;
