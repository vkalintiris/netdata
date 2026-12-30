// SPDX-License-Identifier: GPL-3.0-or-later
use std::{sync::Arc, time::Duration};

use nd_base::{DbMode, Seconds};
use nd_model::{Host, HostTier};
use nd_stream_proto::handshake::HandshakeReason;
use uuid::Uuid;

/// Whether this daemon watches a child with alerts, from the moment it connects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Health {
    pub enabled: bool,
    /// No alert of the child is evaluated before this time; zero for at once.
    pub postponed_until: Seconds,
    pub log_retention_s: u32,
}

/// The end of a connection, as the rest of the daemon needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Departure {
    pub reason: HandshakeReason,
    /// The child had alerts here. They end with its connection, whether health is `yes` or `auto` for it.
    pub stop_health: bool,
    /// How long Cloud is not told that the child is offline, because it may only restart.
    pub tell_cloud_after: Duration,
}

/// What receiving needs from the rest of the daemon, besides [`crate::Environment`]. Calls of [`Self::connected`] and
/// [`Self::disconnected`] for one host never overlap.
#[expect(unused_variables, reason = "the names document the arguments")]
pub trait Daemon: Send + Sync + 'static {
    /// Where a new child keeps its samples, highest resolution first. `history` counts only for modes in memory.
    fn tiers(&self, mode: DbMode, history: u32, update_every: u32) -> Box<[HostTier]>;
    /// False while the daemon starts or stops.
    fn accepts_children(&self) -> bool {
        true
    }
    /// The address of Netdata Cloud, for children that are not connected to it themselves.
    fn cloud_url(&self) -> String;

    /// A child is attached to its host and starts to send soon: tell contexts, machine learning, health and Cloud.
    fn connected(&self, host: &Arc<Host>, health: Health) {}
    /// The child is gone and its host is offline. Its functions are not available any more.
    fn disconnected(&self, host: &Arc<Host>, departure: Departure) {}
    /// The child was claimed, or got another claim id: store it.
    fn claimed(&self, host: &Arc<Host>, claim_id: Option<Uuid>) {}
    /// A trained model of the child, for machine learning, which also sends it on to the next parent.
    fn ml_model(&self, host: &Arc<Host>, json: &[u8]) {}
}
