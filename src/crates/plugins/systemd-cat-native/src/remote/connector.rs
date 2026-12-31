// SPDX-License-Identifier: GPL-3.0-or-later
//! TLS over a connection that `ureq` has opened, with our own settings: `ureq` does not let a certificate
//! verifier be given to the TLS that it brings.

use std::fmt;
use std::io::{Read as _, Write as _};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use ureq::Error;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport,
    TransportAdapter,
};

/// Wraps the connections of `https` URLs. There is no configuration when the URL is not one.
#[derive(Debug)]
pub(super) struct Tls(Option<Arc<ClientConfig>>);

impl Tls {
    pub(super) fn new(config: Option<Arc<ClientConfig>>) -> Self {
        Self(config)
    }
}

impl<In: Transport> Connector<In> for Tls {
    type Out = Either<In, TlsTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, Error> {
        let Some(transport) = chained else {
            return Ok(None);
        };
        if !details.needs_tls() || transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }
        let config = self.0.clone().ok_or(Error::Tls("no TLS settings"))?;
        // an IPv6 address has brackets in a URL, and none in a certificate
        let host = details.uri.host().unwrap_or_default();
        let name = ServerName::try_from(host.trim_start_matches('[').trim_end_matches(']'))
            .map_err(|_| Error::Tls("the host of the URL is no name of a server"))?
            .to_owned();

        let tls = |e: rustls::Error| Error::Io(std::io::Error::other(e));
        let mut session = ClientConnection::new(config, name).map_err(tls)?;
        let mut socket = TransportAdapter::new(transport.boxed());
        socket.set_timeout(details.timeout);
        session.complete_io(&mut socket)?;
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        Ok(Some(Either::B(TlsTransport {
            buffers,
            stream: StreamOwned::new(session, socket),
        })))
    }
}

pub(super) struct TlsTransport {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl fmt::Debug for TlsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TlsTransport")
    }
}

impl Transport for TlsTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        self.stream.get_mut().set_timeout(timeout);
        let output = self.buffers.output();
        self.stream
            .write_all(output.get(..amount).unwrap_or_default())?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        self.stream.get_mut().set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

/// The last connector. It gives every read and every write a time limit of its own, where `ureq` limits a whole
/// phase: a slow server that goes on may take as long as it needs. And it tells the failure of a kept connection,
/// which the server closed while it was idle, from the others.
#[derive(Debug)]
pub(super) struct Watch(pub(super) Duration);

impl<In: Transport> Connector<In> for Watch {
    type Out = Watched<In>;

    fn connect(
        &self,
        _details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, Error> {
        Ok(chained.map(|inner| Watched {
            inner,
            silence: self.0,
            answered: false,
            received: false,
        }))
    }
}

/// A connection that was used before ended before anything of the next answer had come.
#[derive(Debug)]
pub(super) struct Stale;

impl fmt::Display for Stale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the server closed the connection")
    }
}

impl std::error::Error for Stale {}

#[derive(Debug)]
pub(super) struct Watched<T> {
    inner: T,
    silence: Duration,
    /// An earlier request has had an answer.
    answered: bool,
    /// Something of the answer to this request has come.
    received: bool,
}

impl<T> Watched<T> {
    fn limit(&self, timeout: NextTimeout) -> NextTimeout {
        NextTimeout {
            after: self.silence.into(),
            reason: timeout.reason,
        }
    }

    fn stale(&self) -> bool {
        self.answered && !self.received
    }

    fn explain(&self, error: Error) -> Error {
        use std::io::ErrorKind;

        match error {
            Error::Timeout(_) => Error::Io(std::io::Error::new(
                ErrorKind::TimedOut,
                "the server does not respond",
            )),
            Error::Io(e)
                if self.stale()
                    && matches!(
                        e.kind(),
                        ErrorKind::BrokenPipe
                            | ErrorKind::ConnectionReset
                            | ErrorKind::ConnectionAborted
                            | ErrorKind::UnexpectedEof
                    ) =>
            {
                Error::Other(Box::new(Stale))
            }
            other => other,
        }
    }
}

impl<T: Transport> Transport for Watched<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        if self.received {
            self.answered = true;
            self.received = false;
        }
        let timeout = self.limit(timeout);
        self.inner
            .transmit_output(amount, timeout)
            .map_err(|e| self.explain(e))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        let timeout = self.limit(timeout);
        match self.inner.await_input(timeout) {
            Ok(true) => {
                self.received = true;
                Ok(true)
            }
            Ok(false) if self.stale() => Err(Error::Other(Box::new(Stale))),
            Ok(false) => Ok(false),
            Err(e) => Err(self.explain(e)),
        }
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}
