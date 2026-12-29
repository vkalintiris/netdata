// SPDX-License-Identifier: GPL-3.0-or-later
//! TLS to a parent. As in the C daemon the chain of the certificate is verified and its name is not: parents are often
//! reached by an address, with a certificate that the user made for something else.

use std::{path::Path, sync::Arc};

use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
};

/// `[stream]` of `stream.conf`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Trust {
    pub verify: bool,
    pub ca_file: Option<String>,
    pub ca_path: Option<String>,
}

#[derive(Debug)]
struct Verifier {
    verify: bool,
    /// None without any trusted certificate.
    chain: Option<Arc<WebPkiServerVerifier>>,
    trusted: Vec<CertificateDer<'static>>,
    provider: Arc<CryptoProvider>,
}

/// It reads the certificates of the system, so it blocks.
pub(crate) fn load(trust: &Trust) -> Result<Arc<ClientConfig>, rustls::Error> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let trusted = if trust.verify {
        trusted(trust)
    } else {
        Vec::new()
    };
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(trusted.iter().cloned());
    let chain = if roots.is_empty() {
        None
    } else {
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .ok()
    };
    let verifier = Verifier {
        verify: trust.verify,
        chain,
        trusted,
        provider: provider.clone(),
    };
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"netdata_stream/2.0".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

fn trusted(trust: &Trust) -> Vec<CertificateDer<'static>> {
    let system = rustls_native_certs::load_native_certs();
    for error in &system.errors {
        tracing::warn!("cannot load a certificate of the system: {error}");
    }
    let mut all = system.certs;
    if let Some(file) = &trust.ca_file {
        add_file(&mut all, Path::new(file));
    }
    if let Some(path) = &trust.ca_path {
        match std::fs::read_dir(path) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    if entry.path().is_file() {
                        add_file(&mut all, &entry.path());
                    }
                }
            }
            Err(error) => tracing::error!("cannot read the CApath '{path}': {error}"),
        }
    }
    all
}

fn add_file(all: &mut Vec<CertificateDer<'static>>, path: &Path) {
    match CertificateDer::pem_file_iter(path) {
        Ok(certificates) => all.extend(certificates.flatten()),
        Err(error) => tracing::error!("cannot read certificates of '{}': {error}", path.display()),
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let accepted = Ok(ServerCertVerified::assertion());
        // OpenSSL accepts a trusted certificate that signed itself as that of the server. Here it must be asked for,
        // because webpki refuses it when it may also sign others.
        if !self.verify || self.trusted.iter().any(|known| known == end_entity) {
            return accepted;
        }
        let Some(chain) = &self.chain else {
            return Err(CertificateError::UnknownIssuer.into());
        };
        match chain.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now) {
            // the name is checked last, so everything else is good
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => accepted,
            verdict => verdict,
        }
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub(crate) fn is_certificate_error(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some_and(|error| matches!(error, rustls::Error::InvalidCertificate(_)))
}
