// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading what a child writes.

use std::io;
use std::os::windows::io::AsRawHandle as _;
use std::pin::Pin;
use std::ptr;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, ReadBuf};
use tokio::net::windows::named_pipe::NamedPipeServer;
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

/// What a child writes. A child that writes nothing, with a length of zero, makes a read of Windows return nothing too. That
/// is not the end of its output, for which every reader would take it.
pub struct ReadPipe {
    pipe: NamedPipeServer,
    /// Nobody can write any more, and what was written has left the pipe.
    is_over: bool,
}

impl ReadPipe {
    pub(super) fn new(pipe: NamedPipeServer) -> Self {
        Self {
            pipe,
            is_over: false,
        }
    }

    fn is_empty_and_closed(&self) -> bool {
        // SAFETY: the pipe is open, and nothing is asked for but the result
        let result = unsafe {
            PeekNamedPipe(
                self.pipe.as_raw_handle(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        result == 0
    }
}

impl AsyncRead for ReadPipe {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        loop {
            ready!(Pin::new(&mut self.pipe).poll_read(context, buffer))?;
            if buffer.filled().len() > before || buffer.remaining() == 0 || self.is_over {
                return Poll::Ready(Ok(()));
            }
            // tokio reads ahead, and may have the last bytes already: so once more when the pipe is over
            self.is_over = self.is_empty_and_closed();
        }
    }
}
