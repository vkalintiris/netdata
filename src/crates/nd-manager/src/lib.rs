// SPDX-License-Identifier: GPL-3.0-or-later

//! Starts the Agent, its privileged plugins and their helpers with exact privileges.

#![cfg(target_os = "linux")]

pub mod caps;
pub mod client;
pub mod launcher;
pub mod policy;
pub mod proto;
mod spawn;
mod sys;
