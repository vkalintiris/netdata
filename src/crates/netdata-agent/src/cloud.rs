// SPDX-License-Identifier: GPL-3.0-or-later
//! Netdata Cloud: what it knows, and messages to it.
use crate::{
    Host,
    sys::{Bytes, cloud as sys},
};
use std::ffi::CStr;

pub use sys::{CloudDelivery as Delivery, CloudTopic as Topic};

impl Host {
    /// Tells Cloud after this many milliseconds whether the host is online, and what it is. Another thread does it.
    pub fn tell_state(&self, delay_ms: u64) {
        // SAFETY: this value holds the host.
        unsafe { sys::schedule_node_state_update(self.as_ptr(), delay_ms) }
    }

    /// Whether Cloud knows the host.
    pub fn is_in_cloud(&self) -> bool {
        // SAFETY: this value holds the host.
        unsafe { sys::nd_agent_cloud_knows(self.as_ptr()) }
    }

    /// Whether the contexts of the host are still to be read from the database. Not so for a host that is new.
    pub fn waits_for_contexts(&self) -> bool {
        // SAFETY: this value holds the host.
        unsafe { sys::nd_agent_cloud_waits_for_contexts(self.as_ptr()) }
    }
}

/// The id with which somebody has claimed the Agent.
pub fn claim() -> Option<[u8; 16]> {
    let mut id = [0; 16];
    // SAFETY: `id` is a place to write to.
    unsafe { sys::nd_agent_cloud_claim(&mut id) };
    (id != [0; 16]).then_some(id)
}

/// Whether Cloud is connected, and takes messages about alerts.
pub fn is_online_for_alerts() -> bool {
    // SAFETY: nothing is asked of the caller.
    unsafe { sys::aclk_online_for_alerts() }
}

/// Sends a message. `name` is that of its type in Protocol Buffers.
#[must_use]
pub fn send(topic: Topic, name: &CStr, message: &[u8]) -> Delivery {
    // SAFETY: the texts are valid for the call, and C has written what it returns.
    let delivery = unsafe {
        Delivery::known(sys::nd_agent_cloud_send(
            topic,
            name.as_ptr(),
            Bytes::of(message),
        ))
    };
    delivery.unwrap_or(Delivery::Refused)
}

/// Gives a message about alerts to who takes those of Cloud, on another thread within some seconds, as if Cloud had sent it.
pub fn ask_later(name: &'static CStr, message: &[u8]) {
    // SAFETY: the message is valid for the call, and the name for ever.
    unsafe { sys::aclk_add_alert_message(name.as_ptr(), message.as_ptr().cast(), message.len()) }
}
