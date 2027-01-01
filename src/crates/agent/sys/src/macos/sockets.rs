// SPDX-License-Identifier: GPL-3.0-or-later
//! The TCP and UDP sockets that processes have open. Those of processes of other users take root. A process that has
//! ended gives an error. Who the processes are, [`super::processes`] tells.

use std::ffi::c_int;
use std::io;

use nix::errno::Errno;

use super::proc;
use crate::xnu;
pub use crate::xnu::{OpenSocket, Transport};

const PROC_PIDFDSOCKETINFO: c_int = 3;

/// The sockets of one process.
#[derive(Debug, Default)]
pub struct Sockets {
    pub open: Vec<OpenSocket>,
    /// Sockets that the kernel described in a form that is not known.
    pub unknown: usize,
}

/// The sockets of a process. For one of another user it takes root: `PermissionDenied` without.
pub fn of_process(pid: i32) -> io::Result<Sockets> {
    // of a process without open files the kernel gives nothing and no error
    Errno::clear();
    let files: Vec<libc::proc_fdinfo> = proc::list(pid, libc::PROC_PIDLISTFDS, 0)?;
    let mut sockets = Sockets::default();
    for file in files {
        if c_int::try_from(file.proc_fdtype) != Ok(libc::PROX_FDTYPE_SOCKET) {
            continue;
        }
        let mut answer = [0u8; xnu::SOCKET_SIZE];
        // SAFETY: there is room for as many bytes as is said
        let filled = unsafe {
            libc::proc_pidfdinfo(
                pid,
                file.proc_fd,
                PROC_PIDFDSOCKETINFO,
                answer.as_mut_ptr().cast(),
                xnu::SOCKET_SIZE as c_int,
            )
        };
        match usize::try_from(filled) {
            Ok(xnu::SOCKET_SIZE) => sockets.open.extend(xnu::socket(&answer)),
            Ok(1..) => sockets.unknown += 1,
            // too small a buffer; else the descriptor is closed by now
            _ if Errno::last() == Errno::ENOMEM => sockets.unknown += 1,
            _ => {}
        }
    }
    Ok(sockets)
}

#[cfg(test)]
mod tests {
    use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};

    use super::*;

    fn own() -> i32 {
        std::process::id().cast_signed()
    }

    fn find(local: SocketAddr, remote: Option<SocketAddr>) -> OpenSocket {
        let sockets = of_process(own()).unwrap();
        assert_eq!(sockets.unknown, 0);
        let found = sockets
            .open
            .into_iter()
            .find(|socket| socket.local == local && socket.remote == remote);
        found.unwrap()
    }

    #[test]
    fn a_connection_has_two_sides_and_a_listener_one() {
        for ip in ["127.0.0.1", "::1"] {
            let listener = TcpListener::bind((ip, 0)).unwrap();
            let there = listener.local_addr().unwrap();
            let client = TcpStream::connect(there).unwrap();
            let here = client.local_addr().unwrap();

            let listening = find(there, None);
            assert_eq!((listening.transport, listening.state), (Transport::Tcp, 1));
            // nobody accepted the client
            assert_eq!((listening.waiting, listening.backlog), (1, 128));
            let v6_only = there.is_ipv6().then_some(true);
            assert_eq!(listening.v6_only, v6_only, "std binds {ip} for one family");
            let connected = find(here, Some(there));
            assert_eq!(connected.state, 4);
            assert_ne!(connected.id, listening.id);
        }
    }

    #[test]
    fn a_listener_of_both_families_and_its_caller_of_ipv4() {
        let listener = TcpListener::bind("[::]:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (_accepted, _) = listener.accept().unwrap();

        let listening = find(listener.local_addr().unwrap(), None);
        assert_eq!(listening.v6_only, Some(false));
        let here = client.local_addr().unwrap();
        let mapped = |address: SocketAddr| match address {
            SocketAddr::V4(v4) => SocketAddr::new(v4.ip().to_ipv6_mapped().into(), v4.port()),
            v6 => v6,
        };
        let there = client.peer_addr().unwrap();
        find(mapped(there), Some(mapped(here)));
    }

    #[test]
    fn udp_and_its_bytes_and_a_copy_of_a_descriptor() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let place = receiver.local_addr().unwrap();
        let copy = receiver.try_clone().unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(b"12345", place).unwrap();
        copy.peek(&mut [0; 8]).unwrap();

        let all = of_process(own()).unwrap().open;
        let of_place: Vec<_> = all.iter().filter(|socket| socket.local == place).collect();
        assert_eq!(of_place.len(), 2);
        assert_eq!(of_place[0].id, of_place[1].id);
        assert_eq!(of_place[0].transport, Transport::Udp);
        assert!(of_place[0].received >= 5);
    }
}
