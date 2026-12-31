// SPDX-License-Identifier: GPL-3.0-or-later

//! TLS to the server, with whatever certificate it shows. That is acceptable because no password
//! is ever sent over it and only names and counts of printers and jobs are read; it is also what
//! libcups does for these requests, whatever `client.conf` says about certificates.

use std::io;
use std::sync::Arc;
use std::time::Instant;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};

use crate::connection::Stream;
use crate::server::{Address, Server};

/// Accepts every certificate; the handshake signature is still checked.
#[derive(Debug)]
struct AnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

// rustls calls its `ring` provider deprecated for lack of post-quantum algorithms; it is the one
// that the rest of the agent uses, and the plugin is not the place to bring in another
#[allow(deprecated)]
fn config() -> io::Result<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Ok(ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
        .with_no_client_auth())
}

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
    let session = ClientConnection::new(Arc::new(config()?), name).map_err(io::Error::other)?;
    Ok(Box::new(StreamOwned::new(session, socket)))
}
