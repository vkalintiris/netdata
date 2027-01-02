// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors through their public interface: a host made of files in, charts out. The modules of Linux only: those
//! of the other systems are tested beside their code.

mod common_charts;

#[cfg(target_os = "linux")]
mod cgroup_discovery;
#[cfg(target_os = "linux")]
mod hardware;
#[cfg(target_os = "linux")]
mod host;
#[cfg(target_os = "linux")]
mod interfaces;
#[cfg(target_os = "linux")]
mod network_protocols_function;
#[cfg(target_os = "linux")]
mod protocol_counters;
#[cfg(target_os = "linux")]
mod shared_netns;
#[cfg(target_os = "linux")]
mod system;
