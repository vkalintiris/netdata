// SPDX-License-Identifier: GPL-3.0-or-later
//! What the TLS clients of the agent have in common. Which certificates each of them believes is its own [`Rule`].

#![forbid(unsafe_code)]

use std::sync::Arc;

use rustls::{
    ClientConfig, ConfigBuilder, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
    client::{
        WantsClientCert, WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};

mod roots;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as system;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as system;

pub use roots::system_roots;

/// The cryptography of every TLS connection of the agent, of clients and servers.
// rustls calls it deprecated for lack of post-quantum algorithms
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// What a server shows to say who it is.
pub struct Shown<'a> {
    pub certificate: &'a CertificateDer<'a>,
    pub intermediates: &'a [CertificateDer<'a>],
    pub name: &'a ServerName<'a>,
    pub ocsp_response: &'a [u8],
    pub now: UnixTime,
}

/// Which servers a client believes. That the server has the key of its certificate is checked whatever the rule says.
pub trait Rule: std::fmt::Debug + Send + Sync + 'static {
    fn check(&self, shown: &Shown<'_>) -> Result<(), Error>;
}

/// Any certificate will do.
#[derive(Debug)]
pub struct Anyone;

impl Rule for Anyone {
    fn check(&self, _: &Shown<'_>) -> Result<(), Error> {
        Ok(())
    }
}

/// The usual rule: a chain to a trusted certificate, valid now, for the name of the server. The name is checked last.
#[derive(Debug)]
pub struct Chain(Arc<WebPkiServerVerifier>);

impl Chain {
    /// None without any usable certificate.
    pub fn to(trusted: &[CertificateDer<'static>]) -> Option<Self> {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(trusted.iter().cloned());
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider())
            .build()
            .ok()
            .map(Self)
    }
}

impl Rule for Chain {
    fn check(&self, shown: &Shown<'_>) -> Result<(), Error> {
        self.0
            .verify_server_cert(
                shown.certificate,
                shown.intermediates,
                shown.name,
                shown.ocsp_response,
                shown.now,
            )
            .map(drop)
    }
}

/// The settings of a client that believes the servers that `rule` accepts. Still to say: who the client is.
pub fn client(rule: impl Rule) -> Result<ConfigBuilder<ClientConfig, WantsClientCert>, Error> {
    let provider = provider();
    let verifier = Verifier {
        rule,
        provider: provider.clone(),
    };
    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier)))
}

#[derive(Debug)]
struct Verifier<R> {
    rule: R,
    provider: Arc<CryptoProvider>,
}

impl<R: Rule> ServerCertVerifier for Verifier<R> {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.rule.check(&Shown {
            certificate: end_entity,
            intermediates,
            name: server_name,
            ocsp_response,
            now,
        })?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
