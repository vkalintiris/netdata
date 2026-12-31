// SPDX-License-Identifier: GPL-3.0-or-later

//! TLS to the server, with whatever certificate it shows. That is acceptable because no password
//! is ever sent over it and only names and counts of printers and jobs are read; it is also what
//! libcups does for these requests, whatever `client.conf` says about certificates.

use std::io;
use std::sync::Arc;
use std::time::Instant;

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};

use crate::connection::Stream;
use crate::server::{Address, Server};

impl Stream for StreamOwned<ClientConnection, Box<dyn Stream>> {
    fn set_deadline(&mut self, deadline: Instant) {
        self.sock.set_deadline(deadline);
    }
}

pub fn wrap(server: &Server, socket: Box<dyn Stream>) -> io::Result<Box<dyn Stream>> {
    let name = match &server.address {
        Address::Socket(_) => "localhost",
        Address::Host { name, .. } => name,
    };
    let name = ServerName::try_from(name.to_string()).map_err(io::Error::other)?;
    let config = nd_tls::client(nd_tls::Anyone).map_err(io::Error::other)?;
    let config = Arc::new(config.with_no_client_auth());
    let session = ClientConnection::new(config, name).map_err(io::Error::other)?;
    Ok(Box::new(StreamOwned::new(session, socket)))
}
