// SPDX-License-Identifier: GPL-3.0-or-later
use nd_base::Seconds;
use nd_ingest::Refused;
use nd_model::Replicating;
use nd_stream_proto::{Capabilities, handshake::HandshakeReason};

use crate::send::Ends;

/// What the API and the charts about this daemon show of a host that a child sends, or sent before.
#[derive(Clone, Debug)]
pub struct Status {
    /// None while no child is connected.
    pub connection: Option<Connected>,
    /// While a child is connected its name is "CONNECTED". Then it is why the last connection ended;
    /// [`HandshakeReason::NEVER`] when none did.
    pub reason: HandshakeReason,
    /// Bytes in all connections since the daemon started, compressed as they were.
    pub bytes_in: u64,
    pub bytes_out: u64,
    /// Samples of all connections since the daemon started that did not go into their charts, by reason.
    pub refused: Refused,
}

#[derive(Clone, Debug)]
pub struct Connected {
    pub since: Seconds,
    /// It is not read yet: others that came before send their definitions.
    pub is_waiting: bool,
    /// None until the child got its answer, and for a local socket.
    pub ends: Option<Ends>,
    pub tls: bool,
    pub capabilities: Capabilities,
    pub replicating: Replicating,
    /// Requests for history that were sent, and answers that came.
    pub replication_requests: u64,
    pub replication_answers: u64,
}
