// SPDX-License-Identifier: GPL-3.0-or-later
//! The words that all answers use for sockets. Dashboards filter by them: change none.

use local_sockets::{Direction, Entry, Protocol, Socket};

/// What is shown for a name that is not known.
pub const UNKNOWN: &str = "[unknown]";

/// Whether the local side is the one that was called.
pub fn is_called(direction: Direction) -> bool {
    match direction {
        Direction::Listen | Direction::Inbound | Direction::LocalInbound => true,
        Direction::Outbound | Direction::LocalOutbound => false,
    }
}

pub fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Listen => "listen",
        Direction::Inbound | Direction::LocalInbound => "inbound",
        Direction::Outbound | Direction::LocalOutbound => "outbound",
    }
}

/// Whether a socket is in the network of the host, or in that of a container.
pub fn namespace_type(namespace: u64, own: u64) -> &'static str {
    match namespace == own {
        true => "system",
        false => "container",
    }
}

pub fn protocol_name(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Tcp => "tcp",
        Protocol::Udp => "udp",
    }
}

pub fn state_name(entry: &Entry) -> &'static str {
    match entry.protocol {
        Protocol::Tcp => entry.state.as_str(),
        Protocol::Udp => "stateless",
    }
}

pub fn process_name(socket: &Socket) -> &str {
    match socket.identity() {
        Some(identity) if !identity.name.is_empty() => &identity.name,
        _ => UNKNOWN,
    }
}
