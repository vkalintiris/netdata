// SPDX-License-Identifier: GPL-3.0-or-later
//! Sockets for tests.

use std::{net::SocketAddr, sync::Arc};

use local_sockets::{
    Direction, Entry, Identity, Process, Protocol, Queues, Socket, State, TcpInfo,
};

/// The namespace of the plugin itself.
pub const OWN_NAMESPACE: u64 = 1;

/// A socket that is described step by step. A step makes a new one, so that a process can have several.
#[derive(Clone)]
pub struct Sample(Socket);

pub fn sockets(samples: Vec<Sample>) -> Vec<Socket> {
    samples.into_iter().map(Sample::into_socket).collect()
}

impl Sample {
    /// PID 0: nobody knows the process.
    pub fn tcp(name: &str, pid: u32) -> Self {
        let nowhere: SocketAddr = ([0, 0, 0, 0], 0).into();
        let process = Process {
            pid,
            identity: Some(Identity {
                name: name.into(),
                parent: 1,
                start_time: u64::from(pid) * 100,
            }),
            command_line: format!("/usr/bin/{name} --serve"),
        };
        Self(Socket {
            entry: Entry {
                protocol: Protocol::Tcp,
                state: State::Established,
                local: nowhere,
                remote: nowhere,
                inode: 1,
                namespace: OWN_NAMESPACE,
                uid: Some(1000),
                v6_only: None,
                queues: Queues::Data {
                    receive: 3,
                    send: 4,
                },
                tcp_info: None,
            },
            direction: Direction::Outbound,
            process: (pid != 0).then(|| Arc::new(process)),
        })
    }

    pub fn into_socket(self) -> Socket {
        self.0
    }

    fn with(&self, change: impl FnOnce(&mut Socket)) -> Self {
        let mut new = self.clone();
        change(&mut new.0);
        new
    }
    fn between(&self, direction: Direction, local: &str, remote: &str) -> Self {
        self.with(|socket| {
            socket.direction = direction;
            socket.entry.local = local.parse().unwrap();
            socket.entry.remote = remote.parse().unwrap();
        })
    }

    pub fn inbound(&self, local: &str, remote: &str) -> Self {
        self.between(Direction::Inbound, local, remote)
    }
    pub fn outbound(&self, local: &str, remote: &str) -> Self {
        self.between(Direction::Outbound, local, remote)
    }
    pub fn local_inbound(&self, local: &str, remote: &str) -> Self {
        self.between(Direction::LocalInbound, local, remote)
    }
    pub fn local_outbound(&self, local: &str, remote: &str) -> Self {
        self.between(Direction::LocalOutbound, local, remote)
    }
    pub fn listening(&self, local: &str) -> Self {
        self.with(|socket| {
            socket.direction = Direction::Listen;
            let entry = &mut socket.entry;
            entry.local = local.parse().unwrap();
            entry.remote.set_port(0);
            if entry.local.is_ipv6() {
                entry.remote = "[::]:0".parse().unwrap();
                entry.v6_only = Some(false);
            }
            entry.state = State::Listen;
            entry.queues = Queues::Listener {
                waiting: 2,
                backlog: Some(128),
            };
        })
    }
    pub fn udp(&self) -> Self {
        self.with(|socket| {
            socket.entry.protocol = Protocol::Udp;
            socket.entry.state = State::Close;
            socket.entry.queues = Queues::Data {
                receive: 0,
                send: 0,
            };
        })
    }
    pub fn of_user(&self, uid: Option<u32>) -> Self {
        self.with(|socket| socket.entry.uid = uid)
    }
    pub fn in_namespace(&self, namespace: u64) -> Self {
        self.with(|socket| socket.entry.namespace = namespace)
    }
    /// Times in microseconds.
    pub fn measured(&self, rtt: u32, retransmissions: u32) -> Self {
        self.with(|socket| {
            socket.entry.tcp_info = Some(TcpInfo {
                rtt_us: Some(rtt),
                receive_rtt_us: Some(rtt * 2),
                retransmissions: Some(retransmissions),
            });
        })
    }
}
