// SPDX-License-Identifier: GPL-3.0-or-later
//! One reader process and the socket to it.

use std::io::IoSlice;
use std::mem::MaybeUninit;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{
    AddressFamily, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags,
    SocketType, socketpair,
};

use crate::program::ReaderProgram;
use crate::wire;

use super::Miss;

const START_LIMIT: Duration = Duration::from_secs(1);
const READ_LIMIT: Duration = Duration::from_millis(350);

#[derive(Debug)]
pub(super) enum StartFailure {
    Failed,
    Incompatible,
}

pub(super) struct Reader {
    child: Child,
    socket: OwnedFd,
    requests: u64,
}

impl Reader {
    /// A failure comes with the process, if it was started and has not ended.
    pub(super) fn start(program: &ReaderProgram) -> Result<Reader, (StartFailure, Option<Child>)> {
        use StartFailure::{Failed, Incompatible};

        let flags = SocketFlags::CLOEXEC;
        let (ours, theirs) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None)
            .map_err(|_| (Failed, None))?;
        let (mut command, _pinned) = program.command().map_err(|_| (Failed, None))?;
        let child = command
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::from(theirs))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| (Failed, None))?;
        // the command still holds the reader's end: without it, its death is seen
        drop(command);

        let reader = Reader {
            child,
            socket: ours,
            requests: 0,
        };
        let mut hello = [0; wire::HELLO_BYTES + 1];
        match reader.receive(&mut hello, START_LIMIT) {
            Ok(n) if hello.get(..n) == Some(&wire::hello()[..]) => Ok(reader),
            received => {
                let failure = if received.is_ok() {
                    Incompatible
                } else {
                    Failed
                };
                Err((failure, reader.end()))
            }
        }
    }

    /// The outer error is a failure of the reader, the inner one of the file.
    pub(super) fn read(&mut self, file: BorrowedFd<'_>) -> Result<wire::Outcome, Miss> {
        self.requests += 1;
        let request = wire::request(self.requests);
        let files = [file];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        control.push(SendAncillaryMessage::ScmRights(&files));
        rustix::net::sendmsg(
            &self.socket,
            &[IoSlice::new(&request)],
            &mut control,
            SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
        )
        .map_err(|error| match error {
            rustix::io::Errno::PIPE | rustix::io::Errno::CONNRESET => Miss::ReaderExited,
            _ => Miss::Channel,
        })?;
        let mut reply = [0; wire::REPLY_BYTES + 1];
        let n = self.receive(&mut reply, READ_LIMIT)?;
        reply
            .get(..n)
            .and_then(|bytes| wire::decode_reply(bytes, self.requests))
            .ok_or(Miss::BadReply)
    }

    fn receive(&self, buffer: &mut [u8], limit: Duration) -> Result<usize, Miss> {
        let deadline = Instant::now() + limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let timeout = Timespec {
                tv_sec: left.as_secs() as i64,
                tv_nsec: left.subsec_nanos().into(),
            };
            let mut polled = [PollFd::new(&self.socket, PollFlags::IN)];
            match poll(&mut polled, Some(&timeout)) {
                Ok(0) => return Err(Miss::TimedOut),
                Ok(_) => break,
                Err(rustix::io::Errno::INTR) => {}
                Err(_) => return Err(Miss::Channel),
            }
        }
        match rustix::net::recv(&self.socket, buffer, RecvFlags::DONTWAIT) {
            Ok((0, _)) | Err(rustix::io::Errno::CONNRESET) => Err(Miss::ReaderExited),
            Ok((n, _)) => Ok(n),
            Err(_) => Err(Miss::Channel),
        }
    }

    /// Kills the process. Returns it if it has not ended yet, as when it hangs in a read.
    pub(super) fn end(mut self) -> Option<Child> {
        let _ = self.child.kill();
        for _ in 0..20 {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Some(self.child)
    }
}
