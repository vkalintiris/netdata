// SPDX-License-Identifier: GPL-3.0-or-later
//! MQTT 5 as `mqtt_ng.c` speaks it: QoS 1 publishes, subscriptions, topic aliases in both
//! directions, no retransmission and no persistent session.

pub(crate) mod packet;
pub(crate) mod session;

pub use session::{PublishError, Stats};
