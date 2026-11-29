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
//!
//! A process at its limit of open files cannot take a passed descriptor: the
//! kernel drops it and marks the read as truncated. On Linux a read brings the
//! descriptors of one message at most, and the agent sends one descriptor per
//! `Connection` frame, so a truncated read with no descriptor lost exactly one.
//! The reader records it as lost in the place of that descriptor, with the same
//! pairing, and the `Connection` frame that takes it is a lost connection.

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

/// The descriptor the agent passed with a `Connection` frame.
#[derive(Debug)]
pub(crate) enum Descriptor {
    Received(OwnedFd),
    /// The kernel dropped it because this process had no free descriptor.
    Lost,
}

/// A descriptor received from the agent and not yet taken by a frame.
struct ReceivedFd {
    descriptor: Descriptor,
    /// Stream offset just past the last byte of the read that brought it.
    read_end: u64,
}

/// A complete frame, with the descriptor it carries when it is a `Connection`.
pub(crate) struct Received {
    pub(crate) frame: pb::Frame,
    pub(crate) fd: Option<Descriptor>,
}

/// What one `recvmsg` returned beside the descriptors.
struct Read {
    len: usize,
    /// The kernel dropped descriptors (`MSG_CTRUNC`).
    truncated: bool,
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

            let read = match result {
                Ok(read) => read,
                Err(e) => {
                    self.buf.truncate(start);
                    if e.kind() == std::io::ErrorKind::WouldBlock {
                        continue;
                    }
                    return Err(DetachReason::Io(e));
                }
            };

            self.buf.truncate(start + read.len);
            if read.len == 0 {
                return Err(DetachReason::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "the agent closed the connection",
                )));
            }

            self.read_done(fds, read.truncated)?;
        }
    }

    /// Records the descriptors of a read whose bytes were just appended to
    /// `buf`, each with the end of that read.
    fn read_done(&mut self, fds: Vec<OwnedFd>, truncated: bool) -> Result<(), DetachReason> {
        let read_end = self.offset + self.buf.len() as u64;

        if truncated {
            // Some of several descriptors were dropped, so which frame takes
            // which is not known. Linux brings the descriptors of one message
            // per read and the agent sends one per message, so this happens
            // only where a read can bring the descriptors of more messages.
            if !fds.is_empty() {
                return Err(DetachReason::Protocol(format!(
                    "the kernel dropped some of the descriptors of one read and kept {} (no \
                     free descriptor, or more than {MAX_FDS_PER_READ}), so which connection \
                     frame takes which is not known",
                    fds.len()
                )));
            }

            self.fds.push_back(ReceivedFd {
                descriptor: Descriptor::Lost,
                read_end,
            });
            return Ok(());
        }

        for fd in fds {
            self.fds.push_back(ReceivedFd {
                descriptor: Descriptor::Received(fd),
                read_end,
            });
        }
        Ok(())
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
                Some(received) => Some(received.descriptor),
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
/// process the engine starts. A dropped descriptor is reported as
/// `truncated`, not as an error.
fn recv_with_fds(fd: RawFd, buf: &mut [u8], fds: &mut Vec<OwnedFd>) -> std::io::Result<Read> {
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

    Ok(Read {
        len: n as usize,
        truncated: msg.msg_flags & libc::MSG_CTRUNC != 0,
    })
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;

    use super::{Descriptor, FrameReader, encode};
    use crate::{DetachReason, pb};

    fn connection(client_port: &str) -> Vec<u8> {
        encode(&pb::Frame {
            id: 0,
            body: Some(pb::frame::Body::Connection(pb::Connection {
                client_ip: "localhost".to_string(),
                client_port: client_port.to_string(),
                tls_available: false,
                tls_required: false,
            })),
        })
    }

    fn unsupported() -> Vec<u8> {
        encode(&pb::Frame {
            id: 0,
            body: Some(pb::frame::Body::Unsupported(pb::Unsupported {})),
        })
    }

    /// Any descriptor will do: the reader does not look at what it is.
    fn some_fd() -> OwnedFd {
        OwnedFd::from(tempfile::tempfile().unwrap())
    }

    /// Feeds the reader one read, as `next` does after `recvmsg`.
    fn read(
        reader: &mut FrameReader,
        bytes: &[u8],
        fds: Vec<OwnedFd>,
        truncated: bool,
    ) -> Result<(), DetachReason> {
        reader.buf.extend_from_slice(bytes);
        reader.read_done(fds, truncated)
    }

    fn port_and_descriptor(reader: &mut FrameReader) -> (String, Option<Descriptor>) {
        let received = reader.take_frame().unwrap().expect("a complete frame");
        match received.frame.body {
            Some(pb::frame::Body::Connection(c)) => (c.client_port, received.fd),
            other => panic!("expected a connection frame, got {other:?}"),
        }
    }

    fn expect_protocol(result: Result<(), DetachReason>, what: &str) {
        match result {
            Err(DetachReason::Protocol(message)) => {
                assert!(message.contains(what), "unexpected reason: {message}")
            }
            other => panic!("expected a protocol error, got {other:?}"),
        }
    }

    #[test]
    fn a_truncated_read_without_descriptor_is_a_lost_connection() {
        let mut reader = FrameReader::new();

        read(&mut reader, &connection("1"), Vec::new(), true).unwrap();
        read(&mut reader, &connection("2"), vec![some_fd()], false).unwrap();

        let (port, fd) = port_and_descriptor(&mut reader);
        assert_eq!(port, "1");
        assert!(matches!(fd, Some(Descriptor::Lost)), "{fd:?}");

        let (port, fd) = port_and_descriptor(&mut reader);
        assert_eq!(port, "2");
        assert!(matches!(fd, Some(Descriptor::Received(_))), "{fd:?}");

        assert!(reader.take_frame().unwrap().is_none());
    }

    #[test]
    fn a_lost_entry_that_no_connection_frame_takes_is_a_protocol_error() {
        let mut reader = FrameReader::new();

        read(&mut reader, &unsupported(), Vec::new(), true).unwrap();
        match reader.take_frame() {
            Err(DetachReason::Protocol(message)) => {
                assert!(message.contains("no connection frame takes"), "{message}")
            }
            Err(other) => panic!("expected a protocol error, got {other:?}"),
            Ok(_) => panic!("expected a protocol error, got a frame"),
        }
    }

    #[test]
    fn a_truncated_read_with_descriptors_is_a_protocol_error() {
        let mut reader = FrameReader::new();

        let mut bytes = connection("1");
        bytes.extend_from_slice(&connection("2"));
        expect_protocol(
            read(&mut reader, &bytes, vec![some_fd()], true),
            "which connection frame takes which is not known",
        );
    }
}
