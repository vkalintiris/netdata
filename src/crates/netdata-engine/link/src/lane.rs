//! A lane: one yamux stream carrying one gRPC session.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite};

use crate::link::{Caller, Closed, Shared};

type LaneIo = tokio::io::BufWriter<tokio_util::compat::Compat<yamux::Stream>>;

/// A lane, held by the HTTP/2 session that runs on it.
///
/// hyper drops its IO when a session ends for any reason (the far side went
/// away, a keepalive ping went unanswered, a protocol error), so dropping a
/// lane closes the whole link. The driver also waits until both lanes are
/// dropped, which tells it that both session tasks have ended.
///
/// Vectored writes are forwarded: hiding them from h2 cost 28% of the
/// throughput in the experiments.
pub(crate) struct Lane {
    io: LaneIo,
    shared: Arc<Shared>,
    /// The reason given when this lane is the first thing to end.
    ends: Closed,
    /// The far node; the server session puts it in every request.
    caller: Caller,
    // Dropped with the lane; the driver waits until every sender is gone.
    _alive: tokio::sync::mpsc::Sender<()>,
}

impl Lane {
    pub(crate) fn new(
        stream: yamux::Stream,
        write_buffer: usize,
        shared: Arc<Shared>,
        ends: Closed,
        caller: Caller,
        alive: tokio::sync::mpsc::Sender<()>,
    ) -> Lane {
        let io = tokio_util::compat::FuturesAsyncReadCompatExt::compat(stream);

        Lane {
            io: tokio::io::BufWriter::with_capacity(write_buffer, io),
            shared,
            ends,
            caller,
            _alive: alive,
        }
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        self.shared.close(self.ends.clone());
    }
}

impl tonic::transport::server::Connected for Lane {
    type ConnectInfo = Caller;

    fn connect_info(&self) -> Caller {
        self.caller.clone()
    }
}

impl AsyncRead for Lane {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Lane {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}
