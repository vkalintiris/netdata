//! The byte stream of a link: plain TCP or TLS over it.

use std::io;
use std::pin::Pin;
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
