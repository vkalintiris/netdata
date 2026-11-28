//! Frames on the local channel: a 4-byte big-endian length, then one `Frame`.
//!
//! Reading uses `recvmsg` directly rather than a codec over `AsyncRead`,
//! because a descriptor travels as ancillary data with the first byte of a
//! frame and a codec would lose it.
//!
//! A `Connection` frame takes the oldest descriptor not yet taken. The kernel
//! may return the bytes before a descriptor's byte in the same read as the
//! descriptor, so a descriptor is only known to lie somewhere in the bytes of
//! the read that brought it. One whose read ended by the end of a frame of
//! another kind belongs to no `Connection` frame: that is a protocol error.

use std::collections::VecDeque;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use prost::Message;

use crate::DetachReason;
use crate::pb;

/// The largest frame either side accepts.
pub(crate) const MAX_FRAME: usize = 1024 * 1024;

/// Descriptors accepted in one `recvmsg` call; more are a protocol error.
const MAX_FDS_PER_READ: usize = 8;

const READ_CHUNK: usize = 64 * 1024;

pub(crate) fn encode(frame: &pb::Frame) -> Vec<u8> {
    let len = frame.encoded_len();
    let mut buf = Vec::with_capacity(4 + len);

    buf.extend_from_slice(&(len as u32).to_be_bytes());
    frame
        .encode(&mut buf)
        .expect("a Vec grows to fit the frame");
    buf
}

/// A descriptor received from the agent and not yet taken by a frame.
struct ReceivedFd {
    fd: OwnedFd,
    /// Stream offset just past the last byte of the read that brought it.
    read_end: u64,
}

/// A complete frame, with the descriptor it carries when it is a `Connection`.
pub(crate) struct Received {
    pub(crate) frame: pb::Frame,
    pub(crate) fd: Option<OwnedFd>,
}

/// Reads frames from the agent and keeps the bytes of a partial frame and the
/// descriptors no frame has taken yet.
pub(crate) struct FrameReader {
    buf: Vec<u8>,
    /// Stream offset of `buf[0]`.
    offset: u64,
    fds: VecDeque<ReceivedFd>,
}

impl FrameReader {
    pub(crate) fn new() -> FrameReader {
        FrameReader {
            buf: Vec::new(),
            offset: 0,
            fds: VecDeque::new(),
        }
    }

    /// The next complete frame. Descriptors the reader drops on an error are
    /// closed.
    pub(crate) async fn next(
        &mut self,
        stream: &tokio::net::UnixStream,
    ) -> Result<Received, DetachReason> {
        loop {
            if let Some(received) = self.take_frame()? {
                return Ok(received);
            }

            stream.readable().await.map_err(DetachReason::Io)?;

            let start = self.buf.len();
            self.buf.resize(start + READ_CHUNK, 0);

            let mut fds = Vec::new();
            let fd = stream.as_raw_fd();
            let tail = &mut self.buf[start..];
            let result = stream.try_io(tokio::io::Interest::READABLE, || {
                recv_with_fds(fd, tail, &mut fds)
            });

            self.buf.truncate(start + *result.as_ref().unwrap_or(&0));

            match result {
                Ok(0) => {
                    return Err(DetachReason::Io(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "the agent closed the connection",
                    )));
                }
                Ok(_) => {
                    let read_end = self.offset + self.buf.len() as u64;
                    for fd in fds {
                        self.fds.push_back(ReceivedFd { fd, read_end });
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                    return Err(DetachReason::Protocol(e.to_string()));
                }
                Err(e) => return Err(DetachReason::Io(e)),
            }
        }
    }

    fn take_frame(&mut self) -> Result<Option<Received>, DetachReason> {
        if self.buf.len() < 4 {
            return Ok(None);
        }

        let len = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
        if len > MAX_FRAME {
            return Err(DetachReason::Protocol(format!(
                "a frame of {len} bytes is larger than {MAX_FRAME}"
            )));
        }

        if self.buf.len() < 4 + len {
            return Ok(None);
        }

        let frame = pb::Frame::decode(&self.buf[4..4 + len])
            .map_err(|e| DetachReason::Protocol(format!("a frame does not decode: {e}")))?;

        self.buf.drain(..4 + len);
        self.offset += (4 + len) as u64;

        let fd = if matches!(frame.body, Some(pb::frame::Body::Connection(_))) {
            match self.fds.pop_front() {
                Some(received) => Some(received.fd),
                None => {
                    return Err(DetachReason::Protocol(
                        "a connection frame arrived without a descriptor".to_string(),
                    ));
                }
            }
        } else {
            // the read that brought it ended within this frame or before it
            if let Some(oldest) = self.fds.front() {
                if oldest.read_end <= self.offset {
                    return Err(DetachReason::Protocol(
                        "the agent sent a descriptor that no connection frame takes".to_string(),
                    ));
                }
            }
            None
        };

        Ok(Some(Received { frame, fd }))
    }
}

/// One `recvmsg` with room for descriptors. Every received descriptor is
/// owned at once, so none can leak, and is close-on-exec, so none reaches a
/// process the engine starts.
fn recv_with_fds(fd: RawFd, buf: &mut [u8], fds: &mut Vec<OwnedFd>) -> std::io::Result<usize> {
    // u64 elements keep the control buffer aligned for cmsghdr
    let space =
        unsafe { libc::CMSG_SPACE((MAX_FDS_PER_READ * std::mem::size_of::<RawFd>()) as u32) }
            as usize;
    let mut control = vec![0u64; space.div_ceil(std::mem::size_of::<u64>())];

    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };

    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = (control.len() * std::mem::size_of::<u64>()) as _;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = libc::MSG_CMSG_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = 0;

    let n = unsafe { libc::recvmsg(fd, &mut msg, flags) };
    if n < 0 {
        return Err(std::io::Error::last_os_error());
    }

    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
    while !cmsg.is_null() {
        let hdr = unsafe { &*cmsg };
        if hdr.cmsg_level == libc::SOL_SOCKET && hdr.cmsg_type == libc::SCM_RIGHTS {
            let data = unsafe { libc::CMSG_DATA(cmsg) };
            let header_len = unsafe { libc::CMSG_LEN(0) } as usize;
            let count = (hdr.cmsg_len as usize - header_len) / std::mem::size_of::<RawFd>();

            for i in 0..count {
                let raw = unsafe { std::ptr::read_unaligned(data.cast::<RawFd>().add(i)) };
                let owned = unsafe { OwnedFd::from_raw_fd(raw) };

                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                unsafe {
                    libc::fcntl(owned.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
                }

                fds.push(owned);
            }
        }
        cmsg = unsafe { libc::CMSG_NXTHDR(&msg, cmsg) };
    }

    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the agent sent more descriptors than one read accepts",
        ));
    }

    Ok(n as usize)
}
