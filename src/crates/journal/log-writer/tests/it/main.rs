// SPDX-License-Identifier: GPL-3.0-or-later
//! The log writer through its public interface, on real files.

mod support;

mod append_target;
mod close;
mod crash;
#[cfg(target_os = "linux")]
mod failed_open;
mod fields;
mod lifecycle;
mod naming;
mod realtime_seed;
mod retention;
mod root_preflight;
mod root_retention;
mod rotation;
mod timestamps;
