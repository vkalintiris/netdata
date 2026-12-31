// SPDX-License-Identifier: GPL-3.0-or-later
//! The socket to the kernel.

use std::io::IoSliceMut;
use std::os::fd::{AsRawFd, OwnedFd};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::socket::{
    AddressFamily, MsgFlags, NetlinkAddr, SockFlag, SockProtocol, SockType, bind, recvmsg, sendto,
    setsockopt, socket, sockopt,
};
use nix::sys::time::TimeVal;

use crate::{Dump, Error, Progress, Record, wire};

/// The kernel builds its dump datagrams to fit the reader's buffer, up to 32 KiB; a single
/// large record may need more.
const BUFFER: usize = 64 * 1024;

/// Asks one netlink protocol. The socket is opened by the first request and stays in the network
/// namespace that the thread was in then: a program that changes namespaces needs a new client.
pub struct Client {
    protocol: SockProtocol,
    /// A dump that takes longer is given up.
    patience: Duration,
    /// Closed after a failed dump: the kernel may still be sending the rest of it.
    socket: Option<OwnedFd>,
    buffer: Vec<u8>,
    seq: u32,
}

impl Client {
    pub fn new(protocol: SockProtocol, patience: Duration) -> Self {
        Client {
            protocol,
            patience,
            socket: None,
            buffer: vec![0; BUFFER],
            seq: 0,
        }
    }

    /// Asks for a dump and calls `record` for each record of the answer. On an error the records
    /// already seen are not a whole answer; see [`Error::Interrupted`].
    pub fn dump(
        &mut self,
        message_type: u16,
        body: &[u8],
        record: &mut Record,
    ) -> Result<(), Error> {
        let socket = match self.socket.take() {
            Some(socket) => socket,
            None => open(self.protocol, self.patience).map_err(Error::Socket)?,
        };
        self.seq = self.seq.wrapping_add(1);

        let request = wire::dump_request(message_type, self.seq, body);
        let kernel = NetlinkAddr::new(0, 0);
        sendto(socket.as_raw_fd(), &request, &kernel, MsgFlags::empty()).map_err(Error::Socket)?;

        let mut dump = Dump::new(self.seq);
        let deadline = Instant::now() + self.patience;
        while Instant::now() < deadline {
            let Some(length) = receive(&socket, &mut self.buffer)? else {
                continue;
            };
            let datagram = self.buffer.get(..length).ok_or(Error::Truncated)?;
            match dump.feed(datagram, record) {
                Ok(Progress::More) => {}
                // an interrupted dump was still read to its end
                result @ (Ok(Progress::Done) | Err(Error::Interrupted)) => {
                    self.socket = Some(socket);
                    return result.map(drop);
                }
                Err(error) => return Err(error),
            }
        }
        Err(Error::TimedOut)
    }
}

fn open(protocol: SockProtocol, patience: Duration) -> Result<OwnedFd, Errno> {
    let socket = socket(
        AddressFamily::Netlink,
        SockType::Raw,
        SockFlag::SOCK_CLOEXEC,
        protocol,
    )?;
    let timeout = TimeVal::new(patience.as_secs() as _, patience.subsec_micros() as _);
    setsockopt(&socket, sockopt::ReceiveTimeout, &timeout)?;
    // port zero lets the kernel choose a free one
    bind(socket.as_raw_fd(), &NetlinkAddr::new(0, 0))?;
    Ok(socket)
}

/// The length of the next datagram, or `None` for one that did not come from the kernel: the
/// administrator of a namespace can send to our socket too, and must not be able to make up
/// records or end the dump.
fn receive(socket: &OwnedFd, buffer: &mut [u8]) -> Result<Option<usize>, Error> {
    let mut slices = [IoSliceMut::new(buffer)];
    loop {
        let received =
            recvmsg::<NetlinkAddr>(socket.as_raw_fd(), &mut slices, None, MsgFlags::empty());
        return match received {
            Ok(message) if message.address.is_none_or(|sender| sender.pid() != 0) => Ok(None),
            Ok(message) if message.flags.contains(MsgFlags::MSG_TRUNC) => Err(Error::Truncated),
            Ok(message) => Ok(Some(message.bytes)),
            Err(Errno::EINTR) => continue,
            Err(Errno::EAGAIN) => Err(Error::TimedOut),
            Err(errno) => Err(Error::Socket(errno)),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::socket::getsockname;

    const PATIENCE: Duration = Duration::from_millis(100);

    // `NETLINK_USERSOCK` lets one program send to another without privileges
    #[test]
    fn what_another_program_sends_is_not_an_answer() {
        let ours = open(SockProtocol::NetlinkUserSock, PATIENCE).unwrap();
        let other = open(SockProtocol::NetlinkUserSock, PATIENCE).unwrap();
        let address = getsockname::<NetlinkAddr>(ours.as_raw_fd()).unwrap();
        let mut buffer = [0; 16];
        // also one that is too large for the buffer does no harm
        for length in [16, 32] {
            sendto(
                other.as_raw_fd(),
                &vec![0; length],
                &address,
                MsgFlags::empty(),
            )
            .unwrap();
            assert_eq!(receive(&ours, &mut buffer), Ok(None));
        }
        assert_eq!(receive(&ours, &mut buffer), Err(Error::TimedOut));
    }

    /// Every system has a loopback interface, and anyone may ask for it.
    #[test]
    fn the_interfaces_of_the_kernel_twice_on_one_socket() {
        const RTM_GETLINK: u16 = 18;
        let mut client = Client::new(SockProtocol::NetlinkRoute, Duration::from_secs(5));
        for _ in 0..2 {
            let mut records = 0;
            client
                .dump(RTM_GETLINK, &[0; 16], &mut |_, _| {
                    records += 1;
                    Ok(())
                })
                .unwrap();
            assert!(records > 0);
        }
    }
}
