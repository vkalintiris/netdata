// SPDX-License-Identifier: GPL-3.0-or-later
//! `AUDIT_GET` over netlink: one request, and the reply of the kernel.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

use nix::errno::Errno;
use nix::sys::socket::{
    AddressFamily, MsgFlags, NetlinkAddr, SockFlag, SockProtocol, SockType, bind, recvfrom, sendto,
    setsockopt, socket, sockopt,
};
use nix::sys::time::TimeVal;

const AUDIT_GET: u16 = 1000;
const NLMSG_ERROR: u16 = 2;
const NLM_F_REQUEST_ACK: u16 = 0x1 | 0x4;
/// `struct nlmsghdr`.
const HEADER: usize = 16;
/// `struct audit_status`, the parts of new kernels included.
const STATUS: usize = 44;
const TIMEOUT_MILLISECONDS: i64 = 500;
/// Replies to wait for: the acknowledgement may come first.
const RECEIVES: usize = 5;

/// What this program shows of `struct audit_status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// 0 off, 1 on, 2 on and locked until reboot.
    pub enabled: u32,
    /// What the kernel does when it loses events: 0 nothing, 1 print, 2 panic.
    pub failure: u32,
    pub backlog_limit: u32,
    /// Since boot.
    pub lost: u32,
    /// Events that wait for the daemon of audit.
    pub backlog: u32,
}

pub fn status() -> io::Result<Status> {
    let socket = open()?;
    let kernel = NetlinkAddr::new(0, 0);
    sendto(socket.as_raw_fd(), &request(), &kernel, MsgFlags::empty())?;

    let mut buffer = [0; 8192];
    for _ in 0..RECEIVES {
        let (length, from) = match recvfrom::<NetlinkAddr>(socket.as_raw_fd(), &mut buffer) {
            Ok(received) => received,
            Err(Errno::EINTR) => continue,
            Err(error) => return Err(error.into()),
        };
        // only the kernel is believed
        if from.is_none_or(|from| from.pid() != 0) {
            continue;
        }
        if let Some(status) = reply(buffer.get(..length).unwrap_or_default()) {
            return status;
        }
    }
    Err(io::Error::other("no reply"))
}

fn open() -> io::Result<OwnedFd> {
    let socket = socket(
        AddressFamily::Netlink,
        SockType::Raw,
        SockFlag::SOCK_CLOEXEC,
        SockProtocol::NetlinkAudit,
    )?;
    bind(socket.as_raw_fd(), &NetlinkAddr::new(0, 0))?;
    let timeout = TimeVal::new(0, TIMEOUT_MILLISECONDS * 1000);
    setsockopt(&socket, sockopt::ReceiveTimeout, &timeout)?;
    Ok(socket)
}

fn request() -> [u8; HEADER + STATUS] {
    let mut message = [0; HEADER + STATUS];
    let header = [
        &((HEADER + STATUS) as u32).to_ne_bytes()[..],
        &AUDIT_GET.to_ne_bytes(),
        &NLM_F_REQUEST_ACK.to_ne_bytes(),
        // sequence number; the port stays 0
        &1_u32.to_ne_bytes(),
    ]
    .concat();
    for (to, from) in message.iter_mut().zip(header) {
        *to = from;
    }
    message
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(*bytes.get(at..)?.first_chunk()?))
}

/// The status or the refusal in what was received; `None` when it has neither.
fn reply(mut messages: &[u8]) -> Option<io::Result<Status>> {
    loop {
        let length = word(messages, 0)? as usize;
        let kind = u16::from_ne_bytes(*messages.get(4..)?.first_chunk()?);
        let payload = messages.get(HEADER..length)?;
        match kind {
            // eight numbers, from `mask` to `backlog`
            AUDIT_GET if payload.len() >= 32 => {
                return Some(Ok(Status {
                    enabled: word(payload, 4)?,
                    failure: word(payload, 8)?,
                    backlog_limit: word(payload, 20)?,
                    lost: word(payload, 24)?,
                    backlog: word(payload, 28)?,
                }));
            }
            // an error of zero acknowledges the request
            NLMSG_ERROR => {
                let error = word(payload, 0)?.cast_signed();
                if error != 0 {
                    return Some(Err(io::Error::from_raw_os_error(error.saturating_neg())));
                }
            }
            _ => {}
        }
        // messages are aligned to four bytes
        messages = messages.get(length.next_multiple_of(4)..)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u16, words: &[u32]) -> Vec<u8> {
        let length = (HEADER + 4 * words.len()) as u32;
        let mut message = length.to_ne_bytes().to_vec();
        message.extend(kind.to_ne_bytes());
        message.extend([0; 10]);
        message.extend(words.iter().flat_map(|word| word.to_ne_bytes()));
        message
    }

    #[test]
    fn the_status_follows_the_acknowledgement() {
        let mut received = message(NLMSG_ERROR, &[0, 0, 0, 0, 0]);
        received.extend(message(AUDIT_GET, &[0, 1, 2, 812, 0, 64, 3, 5, 0, 0, 0]));
        let status = reply(&received).unwrap().unwrap();
        assert_eq!(
            status,
            Status {
                enabled: 1,
                failure: 2,
                backlog_limit: 64,
                lost: 3,
                backlog: 5,
            }
        );
    }

    #[test]
    fn a_refusal_and_what_is_no_reply() {
        let refused = message(NLMSG_ERROR, &[(-1_i32).cast_unsigned(), 0, 0, 0, 0]);
        let error = reply(&refused).unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(reply(&message(NLMSG_ERROR, &[0])).is_none());
        assert!(reply(&message(AUDIT_GET, &[0, 1])).is_none());
        assert!(reply(&[1, 2, 3]).is_none());
        assert!(reply(&[0; 64]).is_none());
    }

    #[test]
    fn the_request_is_a_whole_message() {
        let request = request();
        assert_eq!(word(&request, 0), Some(60));
        assert_eq!(request.len(), 60);
    }
}
