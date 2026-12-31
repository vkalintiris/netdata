// SPDX-License-Identifier: GPL-3.0-or-later
//! `ebpf.plugin`: loads small programs into the kernel (eBPF) that count what happens there, and draws charts of what they counted.
//!
//! A program is attached to a point: a function of the kernel, or a tracepoint that the kernel offers for this. Each time the kernel comes
//! by, the program runs and adds to a counter in a map, a table that the plugin can read too. Every some seconds a module of the plugin
//! reads its maps. The programs are compiled elsewhere (`netdata/kernel-collector` and `netdata/ebpf-co-re`) and come as ELF files of two
//! sorts:
//!
//! - **CO-RE** ("compile once, run everywhere"): one file per subject for all kernels that describe their own types (BTF). Each holds the
//!   same counters several times, for different ways of attaching; [`core`] says which programs make up one way. They are inside of the
//!   plugin, see `build.rs`.
//! - **Legacy**: one file per subject and range of kernels, compiled against the headers of such a kernel. They are in the directory `ebpf.d`
//!   beside the plugin, and [`choose`] finds the right one.
//!
//! # The way of a number
//!
//! ```text
//! ELF file ─▶ object ─▶ load ─▶ kernel ─▶ map ─▶ counters, process_rows ─▶ module ─▶ charts
//!             (made readable    (programs                                    │
//!              for aya)          count)                              per_process: for each application,
//!                                                                    cgroup and service (owners), by scopes
//! ```
//!
//! - [`programs`] tries the sorts and ways until the kernel takes one. When it takes none, that module is left out and the others go on.
//! - [`modules`] has one file for each subject. Look at `swap`: a module that only counts is a table.
//! - [`config`] and [`arguments`] tell which modules run and how.
//!
//! # How to add a module
//!
//! 1. Say in [`core`] which programs of the CO-RE file go to which functions; a legacy file tells that itself.
//! 2. Write `modules/<name>.rs` with a `start`. If the programs only count, that is one static `Counted` (as in `swap`): the maps, where the
//!    counters are in a row, and the charts. Otherwise a `Source` for the maps and a `Module` that draws (as in `mdflush`).
//! 3. Add a line to the table in [`modules`]. The name is also that of the option in `ebpf.d.conf` and of the file in `ebpf.d/`.
//!    With a CO-RE file, add the name to `SUBJECTS` in `build.rs`. The build takes `<name>.skel.h` from the directory that
//!    `NETDATA_EBPF_CORE_HEADERS` names; CMake downloads the headers (`NetdataEBPFCORE.cmake`) and sets it. The legacy files are
//!    downloaded and installed by `NetdataEBPFLegacy.cmake`. A new subject needs a release of those repositories that has it.
//! 4. Teach `examples/trial` to do a known number of these things, and compare on an old and a new kernel.
//!
//! # Charts for each application
//!
//! `process`, `swap`, `vfs` and `shm` count for each process too. This plugin makes the charts of applications, cgroups and services from
//! that itself, and shares it with nobody. The charts of cachestat, dcstat, fd, sockets and DNS in other plugins come from another program,
//! `ebpf-go.plugin`, through a shared memory that only that one writes.

#![deny(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

pub mod arguments;
pub mod choose;
pub mod config;
pub mod core;
pub mod counters;
pub mod kernel;
mod load;
pub mod modules;
pub mod object;
pub mod owners;
pub mod per_process;
mod points;
pub mod process_rows;
pub mod programs;
pub mod scopes;
mod shared;
#[cfg(test)]
mod test_host;

pub use load::{LoadError, Loaded, load};
pub use points::{Choice, Hook, Point};
pub use shared::{Active, Shared};
