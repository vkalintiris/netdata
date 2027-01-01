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
//! a system because of a question that this crate answers. `unix` has what the Unix systems share, `linux`, `freebsd` and
//! `macos` the rest, and `windows` both, under the same names: the list below is the interface, and a system that lacks a name of
//! it does not compile. For a new system write such a module and add it to the lines below. What only Unix has is not in
//! the list, but in `unix`, and what only Windows has is in `windows`.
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
#[cfg(target_os = "macos")]
pub mod macos;
mod replace;
// these ask nothing of their system, so their tests run everywhere
#[cfg(any(windows, test))]
mod install;
#[cfg(any(target_os = "macos", test))]
mod procargs;
#[cfg(any(windows, test))]
mod sid;
#[cfg(any(windows, test))]
mod smbios;
#[cfg(test)]
mod tests;
mod types;
#[cfg(unix)]
pub mod unix;
#[cfg(windows)]
pub mod windows;
#[cfg(any(target_os = "macos", test))]
mod xnu;

#[cfg(target_os = "freebsd")]
use freebsd as system;
#[cfg(target_os = "linux")]
use linux as system;
#[cfg(target_os = "macos")]
use macos as system;
#[cfg(windows)]
use windows as system;

#[cfg(unix)]
use unix as family;
#[cfg(windows)]
use windows as family;

// the machine
pub use family::clock::clock_state;
pub use family::machine::{interface_index, system_is_shutting_down};
pub use system::{
    BUILT_FOR, HAS_SYSTEMD, Hardware, check_host_prefix, cpus, cpuset, machine_id, memory,
    memory_in_reach, physical_memory,
};
pub use system::{boot_id, since_boot};
pub use types::{ClockState, HardwareValue, Memory};

// this process and its threads
pub use family::limits::open_files_limits;
pub use family::malloc::{allocator, trim_malloc, tune_malloc};
pub use family::process::{at_exit, exit_now, processor_time, thread_processor_time};
pub use family::sched::{nice_level, set_nice_level};
pub use system::{
    anonymous_memory, is_single_threaded, memory_of_process, open_files, peak_memory, thread_id,
    thread_name, thread_stack_size, threads,
};
pub use types::{Allocator, ProcessMemory, Space, Thread};

// files on disks, and sockets of the network
pub use family::sockets::reuse_closing_address;
pub use family::storage::{
    DirLock, free_space, private_file, read_at, read_exact_at, sync_to_drive, sync_to_medium,
    write_all_at,
};
pub use replace::{Access, NewFile, replace_file, write_private_file};

// what only one system has; the collectors of FreeBSD and macOS use their modules by name
#[cfg(target_os = "linux")]
pub use linux::HardwarePaths;
