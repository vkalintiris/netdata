// SPDX-License-Identifier: GPL-3.0-or-later
//! What a row of the tables of Windows means. It calls nothing, so that its tests run everywhere.

use std::net::SocketAddr;

use crate::{Entry, Protocol, Queues, State};

/// Sockets of Windows have no network namespaces that the tables tell of.
pub const NAMESPACE: u64 = 0;

/// One row of a table of sockets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub protocol: Protocol,
    pub local: SocketAddr,
    /// Zero when there is no other side.
    pub remote: SocketAddr,
    /// `MIB_TCP_STATE_*`; zero for UDP.
    pub state: u32,
    /// Zero for a connection that no process has any more.
    pub pid: u32,
    /// When the socket was made, in steps of 100 ns since 1601; zero when the table does not say.
    pub created: u64,
}

impl Row {
    /// `number` stands for the socket, as the inode does elsewhere. Windows tells nothing of the queues.
    pub fn entry(&self, number: u64, uid: Option<u32>) -> Entry {
        Entry {
            protocol: self.protocol,
            state: match self.protocol {
                Protocol::Tcp => state(self.state),
                Protocol::Udp => State::Close,
            },
            local: self.local,
            remote: self.remote,
            inode: number,
            namespace: NAMESPACE,
            uid,
            v6_only: None,
            queues: Queues::Unknown,
            tcp_info: None,
        }
    }

    /// Whether a process of the id of this row that started at `started` can be its maker. An id is used again soon after
    /// its process ended, while connections that it closed stay until the other side agrees.
    ///
    /// The times are compared only for these. When somebody sets the clock back, a process seems to start after its sockets.
    pub fn may_be_of(&self, started: u64) -> bool {
        let is_closed = matches!(
            state(self.state),
            State::FinWait1 | State::FinWait2 | State::Closing | State::LastAck | State::Close
        );
        let may_be_left = self.protocol == Protocol::Tcp && is_closed;
        self.pid != 0 && (!may_be_left || self.created == 0 || started <= self.created)
    }
}

/// From `MIB_TCP_STATE_*`. The last one, `DELETE_TCB`, and what Windows may add are closed sockets.
fn state(number: u32) -> State {
    match number {
        2 => State::Listen,
        3 => State::SynSent,
        4 => State::SynReceived,
        5 => State::Established,
        6 => State::FinWait1,
        7 => State::FinWait2,
        8 => State::CloseWait,
        9 => State::Closing,
        10 => State::LastAck,
        11 => State::TimeWait,
        _ => State::Close,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(protocol: Protocol, state: u32, pid: u32, created: u64) -> Row {
        Row {
            protocol,
            local: "10.0.0.1:80".parse().unwrap(),
            remote: "0.0.0.0:0".parse().unwrap(),
            state,
            pid,
            created,
        }
    }

    #[test]
    fn states_are_those_of_windows() {
        let names: Vec<_> = (1..=13).map(|number| state(number).as_str()).collect();
        assert_eq!(
            names,
            [
                "close",
                "listen",
                "syn-sent",
                "syn-received",
                "established",
                "fin-wait1",
                "fin-wait2",
                "close-wait",
                "closing",
                "last-ack",
                "time-wait",
                "close",
                "close"
            ]
        );
        let udp = row(Protocol::Udp, 0, 4, 0).entry(7, None);
        assert_eq!(
            (udp.state, udp.inode, udp.queues),
            (State::Close, 7, Queues::Unknown)
        );
    }

    #[test]
    fn a_process_that_started_after_the_socket_did_not_make_it() {
        let closed = row(Protocol::Tcp, 7, 8, 100);
        assert!(closed.may_be_of(100) && closed.may_be_of(1));
        assert!(!closed.may_be_of(101));
        assert!(row(Protocol::Tcp, 7, 8, 0).may_be_of(101));
        // somebody has these open, so the id is right whatever the clock says
        assert!(row(Protocol::Tcp, 5, 8, 100).may_be_of(101));
        assert!(row(Protocol::Udp, 0, 8, 100).may_be_of(101));
        // a connection that waits for its end has no process
        assert!(!row(Protocol::Tcp, 11, 0, 0).may_be_of(0));
    }
}
