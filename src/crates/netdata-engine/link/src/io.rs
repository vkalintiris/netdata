//! The byte stream of a link: plain TCP or TLS over it.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite};

/// The stream a link runs on after the setup exchange.
///
/// Vectored writes are forwarded: hiding them from the layers above cost 28%
/// of the throughput in the experiments.
#[derive(Debug)]
pub enum LinkIo {
    Plain(tokio::net::TcpStream),
    Tls(Box<tokio_rustls::TlsStream<tokio::net::TcpStream>>),
}

impl LinkIo {
    /// True when the link is encrypted.
    pub fn is_tls(&self) -> bool {
        matches!(self, LinkIo::Tls(_))
    }
}

impl AsyncRead for LinkIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            LinkIo::Plain(s) => Pin::new(s).poll_read(cx, buf),
            LinkIo::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for LinkIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            LinkIo::Plain(s) => Pin::new(s).poll_write(cx, buf),
            LinkIo::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            LinkIo::Plain(s) => Pin::new(s).poll_write_vectored(cx, bufs),
            LinkIo::Tls(s) => Pin::new(s.as_mut()).poll_write_vectored(cx, bufs),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            LinkIo::Plain(s) => s.is_write_vectored(),
            LinkIo::Tls(s) => s.is_write_vectored(),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            LinkIo::Plain(s) => Pin::new(s).poll_flush(cx),
            LinkIo::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            LinkIo::Plain(s) => Pin::new(s).poll_shutdown(cx),
            LinkIo::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

/// When bytes last arrived from the far engine, shared by a link's stream and
/// the task that drives the link. A read stores the time; nothing wakes.
pub(crate) struct Arrivals {
    start: tokio::time::Instant,
    // The last arrival, in nanoseconds since `start`.
    last: AtomicU64,
}

impl Arrivals {
    /// The count starts now, as if bytes had just arrived.
    pub(crate) fn new() -> Arrivals {
        Arrivals {
            start: tokio::time::Instant::now(),
            last: AtomicU64::new(0),
        }
    }

    fn record(&self) {
        let since = self.start.elapsed().as_nanos();
        self.last
            .store(u64::try_from(since).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    pub(crate) fn last(&self) -> tokio::time::Instant {
        let since = std::time::Duration::from_nanos(self.last.load(Ordering::Relaxed));
        self.start + since
    }
}

/// A link's stream that records in [`Arrivals`] when bytes arrive. Only reads
/// count: what this side writes says nothing about the far side.
///
/// Vectored writes are forwarded, as [`LinkIo`] says why.
pub(crate) struct Watched {
    io: LinkIo,
    arrivals: Arc<Arrivals>,
}

impl Watched {
    pub(crate) fn new(io: LinkIo, arrivals: Arc<Arrivals>) -> Watched {
        Watched { io, arrivals }
    }
}

impl AsyncRead for Watched {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let polled = Pin::new(&mut this.io).poll_read(cx, buf);

        if matches!(polled, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            this.arrivals.record();
        }
        polled
    }
}

impl AsyncWrite for Watched {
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
