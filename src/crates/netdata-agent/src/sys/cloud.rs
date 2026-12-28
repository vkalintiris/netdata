// SPDX-License-Identifier: GPL-3.0-or-later
//! Netdata Cloud: `src/aclk/aclk-rust.c`, `src/aclk/aclk.c`, `src/aclk/aclk_query_queue.c` and
//! `src/database/sqlite/sqlite_aclk.c`. The caller may hold locks of its own component.
use super::*;
use hosts::RRDHOST;

/// Where Cloud listens for a message.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum CloudTopic {
    /// The events of alerts.
    AlarmLog,
    /// The definitions of alerts.
    AlarmConfig,
    /// All alerts of a node.
    AlarmSnapshot,
}

/// What became of a message.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloudDelivery {
    /// It is on its way.
    Taken,
    /// Not now: there is no connection, or no space.
    Refused,
    /// It is too big for the server.
    Never,
}

given_by_c!(CloudDelivery: Taken, Refused, Never);

unsafe extern "C" {
    /// Tells Cloud after `delay` milliseconds whether the host is online, and what it is. Another thread does it. Takes the lock of
    /// that one's queue inside.
    pub fn schedule_node_state_update(host: *mut RRDHOST, delay: u64);

    /// Whether the Agent keeps something about the host for Cloud: it does so once Cloud knows the host. Takes no lock.
    pub fn nd_agent_cloud_knows(host: *const RRDHOST) -> bool;

    /// Whether the contexts of the host are still to be read from the database. Not so for a host that is new, which
    /// `nd_agent_host_contexts` cannot tell. Takes no lock.
    pub fn nd_agent_cloud_waits_for_contexts(host: *const RRDHOST) -> bool;

    /// Writes the id with which somebody has claimed the Agent, zeros without one. Takes a lock of its own.
    pub fn nd_agent_cloud_claim(id: *mut [u8; 16]);

    /// Whether Cloud is connected, and takes messages about alerts. Takes no lock.
    pub fn aclk_online_for_alerts() -> bool;

    /// Copies a message and sends it. `name` is that of its type in Protocol Buffers, with a NUL at the end.
    pub fn nd_agent_cloud_send(
        topic: CloudTopic,
        name: *const c_char,
        message: Bytes,
    ) -> MaybeUninit<CloudDelivery>;

    /// Copies a message about alerts, and gives it on another thread within some seconds to who takes those of Cloud
    /// (`netdata_health_cloud_asks`). The name ends with a NUL and is never freed. Takes the lock of that thread's queue inside.
    pub fn aclk_add_alert_message(name: *const c_char, message: *const c_void, size: usize);
}
