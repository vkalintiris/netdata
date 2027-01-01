// SPDX-License-Identifier: GPL-3.0-or-later
//! What is known of one socket.

use std::net::SocketAddr;
use std::sync::Arc;

use crate::Direction;

#[derive(Clone, Debug)]
pub struct Socket {
    pub entry: Entry,
    pub direction: Direction,
    /// Sockets of the same process share it.
    pub process: Option<Arc<Process>>,
}

impl Socket {
    /// A listener on every address of IPv6 that takes connections of IPv4 too. Tools show its address as `*`.
    pub fn is_dual_stack(&self) -> bool {
        self.direction == Direction::Listen
            && self.entry.v6_only == Some(false)
            && self.entry.local.is_ipv6()
            && self.entry.local.ip().is_unspecified()
    }

    pub fn identity(&self) -> Option<&Identity> {
        self.process.as_ref()?.identity.as_ref()
    }

    /// Empty when it is not known.
    pub fn command_line(&self) -> &str {
        self.process
            .as_ref()
            .map_or("", |process| &process.command_line)
    }
}

/// A row in the kernel's tables of sockets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub protocol: Protocol,
    pub state: State,
    pub local: SocketAddr,
    /// Address and port are zero when there is no other side.
    pub remote: SocketAddr,
    /// Identifies the socket that a process holds; the subflows of an MPTCP connection are several
    /// entries with the inode of that one socket. Never zero: a socket that no process can hold, such as one in `TIME_WAIT`, is left out.
    pub inode: u64,
    /// The network namespace that the socket is in. Compare it with [`crate::Snapshot::own_namespace`].
    pub namespace: u64,
    /// The user who made the socket. On FreeBSD and macOS, the one that the process runs as; on Windows the same, as a number that
    /// stands for its id.
    pub uid: Option<u32>,
    /// Whether a socket of IPv6 refuses IPv4. The kernel tells it only of sockets without another side, and only over netlink.
    pub v6_only: Option<bool>,
    pub queues: Queues,
    /// Only of TCP connections, and only if the query asks for it.
    pub tcp_info: Option<TcpInfo>,
}

impl Entry {
    /// Whether the socket waits for others to call.
    pub(crate) fn is_listener(&self) -> bool {
        match self.protocol {
            Protocol::Tcp => self.state == State::Listen,
            Protocol::Udp => self.remote.ip().is_unspecified() || self.local.ip().is_unspecified(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Protocol {
    Tcp,
    Udp,
}

/// The state of a TCP socket, with the numbers of Linux. Of UDP two are used: `Established` with, `Close` without another side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum State {
    Established = 1,
    SynSent = 2,
    SynReceived = 3,
    FinWait1 = 4,
    FinWait2 = 5,
    TimeWait = 6,
    Close = 7,
    CloseWait = 8,
    LastAck = 9,
    Listen = 10,
    Closing = 11,
}

#[cfg(target_os = "linux")]
impl State {
    pub(crate) const ALL: [Self; 11] = [
        Self::Established,
        Self::SynSent,
        Self::SynReceived,
        Self::FinWait1,
        Self::FinWait2,
        Self::TimeWait,
        Self::Close,
        Self::CloseWait,
        Self::LastAck,
        Self::Listen,
        Self::Closing,
    ];

    /// From the number that Linux has for it.
    pub(crate) fn from_number(number: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|state| *state as u8 == number)
    }
}

impl State {
    /// The name that the Functions of Netdata show.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Established => "established",
            Self::SynSent => "syn-sent",
            Self::SynReceived => "syn-received",
            Self::FinWait1 => "fin-wait1",
            Self::FinWait2 => "fin-wait2",
            Self::TimeWait => "time-wait",
            Self::Close => "close",
            Self::CloseWait => "close-wait",
            Self::LastAck => "last-ack",
            Self::Listen => "listen",
            Self::Closing => "closing",
        }
    }
}

/// The kernel gives the same two numbers of every socket, but they mean something else for a TCP listener.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Queues {
    /// Connections.
    Listener {
        /// Made by the kernel, and not yet accepted by the process.
        waiting: u32,
        /// How many may wait. `/proc/net` does not tell it.
        backlog: Option<u32>,
    },
    /// Bytes.
    Data {
        /// Received, and not yet read by the process.
        receive: u32,
        /// Written by the process, and not yet acknowledged by the other side.
        send: u32,
    },
    /// The system does not tell: Windows.
    Unknown,
}

/// What the kernel measured on a TCP connection. A field is `None` if the kernel is too old for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TcpInfo {
    /// Round trip time in microseconds.
    pub rtt_us: Option<u32>,
    /// Round trip time in microseconds as the receiver estimates it.
    pub receive_rtt_us: Option<u32>,
    /// Segments sent again since the connection was made.
    pub retransmissions: Option<u32>,
}

/// The process that holds a socket. If several do, the one with the lowest PID, but PID 1 only if no other does: it opens
/// sockets on behalf of services.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    /// If the query asks for it, and the process still was there.
    pub identity: Option<Identity>,
    /// If the query asks for it. In one line: a space between arguments, `_` for control characters and `|`.
    pub command_line: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The short name, at most 15 bytes on Linux and macOS and 19 on FreeBSD; the file name of the program on Windows.
    pub name: String,
    pub parent: u32,
    /// Together with the PID it identifies a process for ever. On Linux in clock ticks since boot, on FreeBSD and
    /// macOS in microseconds since the epoch, on Windows in steps of 100 ns since 1601.
    pub start_time: u64,
}
