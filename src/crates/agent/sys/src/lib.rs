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
//! For a new system write such a module and add it to the lines below. What only Unix has is not in the list, but in
//! [`unix`].
//!
//! Error numbers are not compared outside of this crate, except in code for one system: they differ between systems.
//! [`std::io::ErrorKind`] has the names, also `StorageFull` for a full disk.

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

#[cfg(target_os = "freebsd")]
pub mod freebsd;
#[cfg(target_os = "linux")]
mod linux;
mod replace;
#[cfg(unix)]
pub mod unix;

#[cfg(target_os = "freebsd")]
use freebsd as system;
#[cfg(target_os = "linux")]
use linux as system;

// the machine
pub use system::{
    BUILT_FOR, HAS_SYSTEMD, Hardware, check_host_prefix, cpus, cpuset, machine_id, memory,
    memory_in_reach, physical_memory,
};
pub use system::{boot_id, since_boot};
pub use unix::clock::{ClockState, clock_state};
pub use unix::machine::{HardwareValue, Memory, interface_index, system_is_shutting_down};

// this process and its threads
pub use system::{
    anonymous_memory, is_single_threaded, memory_of_process, open_files, peak_memory, thread_id,
    thread_name, thread_stack_size, threads,
};
pub use unix::limits::open_files_limits;
pub use unix::malloc::{Allocator, allocator, trim_malloc, tune_malloc};
pub use unix::process::{ProcessMemory, Thread, at_exit, exit_now};
pub use unix::sched::{nice_level, set_nice_level};

// files on disks, and sockets of the network
pub use replace::{Access, NewFile, replace_file};
pub use unix::sockets::reuse_closing_address;
pub use unix::storage::{
    DirLock, free_space, private_file, read_at, read_exact_at, write_all_at, write_private_file,
};

// what only one system has; the collectors of FreeBSD use its module by name
#[cfg(target_os = "linux")]
pub use linux::HardwarePaths;
