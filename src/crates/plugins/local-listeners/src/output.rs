// SPDX-License-Identifier: GPL-3.0-or-later
//! What is printed.

use std::fmt;
use std::io::{self, Write};
use std::time::Duration;

use local_sockets::{Direction, Protocol, Snapshot, Socket};
use nix::sys::resource::{UsageWho, getrusage};

/// Other programs read this line; its form must not change.
pub fn write_listener(out: &mut impl Write, socket: &Socket) -> io::Result<()> {
    let protocol = protocol_name(socket);
    let port = socket.entry.local.port();
    let command_line = socket.command_line();
    if socket.is_dual_stack() {
        writeln!(out, "{protocol}|*|{port}|{command_line}")
    } else {
        let address = socket.entry.local.ip();
        writeln!(out, "{protocol}|{address}|{port}|{command_line}")
    }
}

/// A line for people.
pub fn write_details(out: &mut impl Write, socket: &Socket) -> io::Result<()> {
    let entry = &socket.entry;
    let direction = match socket.direction {
        Direction::Listen => "LISTEN",
        Direction::Inbound => "INBOUND",
        Direction::Outbound => "OUTBOUND",
        Direction::LocalInbound | Direction::LocalOutbound => "LOCAL",
    };
    let identity = socket.identity();
    writeln!(
        out,
        "{}, direction={direction}, pid={}, ppid={}, state=0x{:x}, ns={}, local={}[:{}], remote={}[:{}], uid={}, inode={}, comm={}",
        protocol_name(socket),
        socket.process.as_ref().map_or(0, |process| process.pid),
        identity.map_or(0, |identity| identity.parent),
        entry.state as u8,
        entry.namespace,
        entry.local.ip(),
        entry.local.port(),
        entry.remote.ip(),
        entry.remote.port(),
        OrUnknown(entry.uid),
        entry.inode,
        identity.map_or("", |identity| &identity.name),
    )
}

fn protocol_name(socket: &Socket) -> &'static str {
    let v6 = socket.entry.local.is_ipv6();
    match (socket.entry.protocol, v6, socket.is_dual_stack()) {
        (Protocol::Tcp, false, _) => "TCP",
        (Protocol::Tcp, true, false) => "TCP6",
        (Protocol::Tcp, true, true) => "TCP46",
        (Protocol::Udp, false, _) => "UDP",
        (Protocol::Udp, true, false) => "UDP6",
        (Protocol::Udp, true, true) => "UDP46",
    }
}

struct OrUnknown(Option<u32>);

impl fmt::Display for OrUnknown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(number) => write!(f, "{number}"),
            None => f.write_str("unknown"),
        }
    }
}

pub fn print_processor_time() {
    if let Ok(usage) = getrusage(UsageWho::RUSAGE_SELF) {
        let user = usage.user_time();
        let system = usage.system_time();
        eprintln!("CPU usage: {user} user, {system} system");
    }
}

pub fn print_report(snapshot: &Snapshot) {
    let report = &snapshot.report;
    let total: Duration = report.steps.iter().map(|(_, time)| time).sum();
    eprintln!("\nTIMINGS REPORT:");
    for (step, time) in &report.steps {
        let percent = 100.0 * time.as_secs_f64() / total.as_secs_f64().max(f64::MIN_POSITIVE);
        eprintln!("{step:>20}: {percent:6.2}% {time:.1?}");
    }
    eprintln!("{:>20}: 100.00% {total:.1?}", "TOTAL");
    eprintln!();
    eprintln!(
        "Namespaces [ others: {}, failed: {} ]",
        report.namespaces, report.namespaces_failed
    );
    eprintln!(
        "Processes  [ looked at: {}, denied: {} ]",
        report.processes, report.processes_denied
    );
    eprintln!("Sockets    [ printed: {} ]", snapshot.sockets.len());
}

#[cfg(test)]
mod tests {
    use super::*;
    use local_sockets::{Entry, Identity, Process, Queues, State};
    use std::sync::Arc;

    fn listener(protocol: Protocol, local: &str, v6_only: Option<bool>) -> Socket {
        let local: std::net::SocketAddr = local.parse().unwrap();
        let nowhere = if local.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        Socket {
            entry: Entry {
                protocol,
                state: State::Listen,
                local,
                remote: nowhere.parse().unwrap(),
                inode: 42,
                namespace: 4026531840,
                uid: Some(33),
                v6_only,
                queues: Queues::Listener {
                    waiting: 0,
                    backlog: None,
                },
                tcp_info: None,
            },
            direction: Direction::Listen,
            process: Some(Arc::new(Process {
                pid: 7,
                identity: Some(Identity {
                    name: "nginx".to_owned(),
                    parent: 1,
                    start_time: 5,
                }),
                command_line: "nginx -g x".to_owned(),
            })),
        }
    }

    fn line(socket: &Socket) -> String {
        let mut out = Vec::new();
        write_listener(&mut out, socket).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_lines_that_service_discovery_reads() {
        for (protocol, local, v6_only, expected) in [
            (
                Protocol::Tcp,
                "0.0.0.0:80",
                None,
                "TCP|0.0.0.0|80|nginx -g x\n",
            ),
            (
                Protocol::Tcp,
                "[::]:80",
                Some(false),
                "TCP46|*|80|nginx -g x\n",
            ),
            (
                Protocol::Tcp,
                "[::]:80",
                Some(true),
                "TCP6|::|80|nginx -g x\n",
            ),
            (Protocol::Tcp, "[::]:80", None, "TCP6|::|80|nginx -g x\n"),
            (
                Protocol::Tcp,
                "[::1]:80",
                Some(false),
                "TCP6|::1|80|nginx -g x\n",
            ),
            (
                Protocol::Udp,
                "127.0.0.1:53",
                None,
                "UDP|127.0.0.1|53|nginx -g x\n",
            ),
            (
                Protocol::Udp,
                "[::]:53",
                Some(false),
                "UDP46|*|53|nginx -g x\n",
            ),
            (
                Protocol::Udp,
                "[fe80::1]:53",
                Some(false),
                "UDP6|fe80::1|53|nginx -g x\n",
            ),
        ] {
            assert_eq!(line(&listener(protocol, local, v6_only)), expected);
        }
    }

    #[test]
    fn a_socket_without_a_process_has_an_empty_command_line() {
        let mut socket = listener(Protocol::Tcp, "0.0.0.0:2049", None);
        socket.process = None;
        assert_eq!(line(&socket), "TCP|0.0.0.0|2049|\n");
    }

    #[test]
    fn details_are_in_one_line() {
        let mut out = Vec::new();
        write_details(&mut out, &listener(Protocol::Tcp, "[::]:80", Some(false))).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "TCP46, direction=LISTEN, pid=7, ppid=1, state=0xa, ns=4026531840, local=::[:80], remote=::[:0], uid=33, inode=42, comm=nginx\n"
        );
    }
}
