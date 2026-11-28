//! TLS configurations for links, and the certificate verifier that accepts
//! what streaming accepts.
//!
//! Every configuration names the ring provider: the plugin's build contains two
//! rustls backends, so a process default cannot be relied on.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::pki_types::pem::PemObject;

/// What the dialler checks about the acceptor's certificate. The agent sends
/// it, so that links and streaming to the same parent follow one policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustPolicy {
    /// False accepts any certificate; the handshake signatures are still
    /// verified.
    pub verify_certificate: bool,
    /// True also checks that the certificate names the destination.
    pub verify_server_name: bool,
    /// A PEM file of trusted certificates, added to the system store.
    pub ca_file: Option<PathBuf>,
    /// A directory whose files hold trusted certificates, added to the system
    /// store.
    pub ca_path: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub enum TlsConfigError {
    #[error("cannot read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot parse the PEM in {}: {source}", path.display())]
    Pem {
        path: PathBuf,
        #[source]
        source: rustls::pki_types::pem::Error,
    },
    #[error("no certificate in {}", path.display())]
    NoCertificate { path: PathBuf },
    #[error(transparent)]
    Rustls(#[from] rustls::Error),
}

fn ring() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn read(path: &Path) -> Result<Vec<u8>, TlsConfigError> {
    std::fs::read(path).map_err(|source| TlsConfigError::Read {
        path: path.to_owned(),
        source,
    })
}

fn parse_certificates(
    path: &Path,
    pem: &[u8],
) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>, TlsConfigError> {
    let mut certs = Vec::new();
    for cert in rustls::pki_types::CertificateDer::pem_slice_iter(pem) {
        let cert = cert.map_err(|source| TlsConfigError::Pem {
            path: path.to_owned(),
            source,
        })?;
        certs.push(cert);
    }
    Ok(certs)
}

/// The acceptor's configuration, from the agent's certificate chain and key
/// files (PEM). TLS 1.3 only: both ends are engines.
pub fn server_config(
    cert_chain: &Path,
    key: &Path,
) -> Result<Arc<rustls::ServerConfig>, TlsConfigError> {
    let certs = parse_certificates(cert_chain, &read(cert_chain)?)?;
    if certs.is_empty() {
        return Err(TlsConfigError::NoCertificate {
            path: cert_chain.to_owned(),
        });
    }

    let key_der =
        rustls::pki_types::PrivateKeyDer::from_pem_slice(&read(key)?).map_err(|source| {
            TlsConfigError::Pem {
                path: key.to_owned(),
                source,
            }
        })?;

    let config = rustls::ServerConfig::builder_with_provider(ring())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(certs, key_der)?;
    Ok(Arc::new(config))
}

/// The dialler's configuration for a trust policy. TLS 1.3 only.
///
/// Trust files that cannot be read are logged and skipped, as streaming does
/// with `CAfile` and `CApath`, so links and streaming trust the same set.
pub fn client_config(policy: &TrustPolicy) -> Result<Arc<rustls::ClientConfig>, TlsConfigError> {
    let provider = ring();
    let verifier = LinkVerifier::new(policy, provider.clone());

    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Mirrors the child's verification in streaming (OpenSSL): the trusted set is
/// the configured certificates added to the system store; a server certificate
/// that is itself one of the configured certificates is accepted as it is,
/// which webpki would otherwise refuse when it is a self-signed authority used
/// as an end entity (the certificate Netdata's documentation suggests).
#[derive(Debug)]
struct LinkVerifier {
    verify_certificate: bool,
    verify_server_name: bool,
    roots: rustls::RootCertStore,
    // The certificates of ca_file and ca_path, compared byte for byte.
    configured: Vec<rustls::pki_types::CertificateDer<'static>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl LinkVerifier {
    fn new(policy: &TrustPolicy, provider: Arc<rustls::crypto::CryptoProvider>) -> LinkVerifier {
        let mut roots = rustls::RootCertStore::empty();
        let mut configured = Vec::new();

        if policy.verify_certificate {
            if let Some(file) = &policy.ca_file {
                load_trust_file(file, &mut configured);
            }
            if let Some(dir) = &policy.ca_path {
                load_trust_dir(dir, &mut configured);
            }

            let native = rustls_native_certs::load_native_certs();
            for err in &native.errors {
                tracing::debug!("system trust store: {err}");
            }
            roots.add_parsable_certificates(native.certs);
            roots.add_parsable_certificates(configured.iter().cloned());
        }

        LinkVerifier {
            verify_certificate: policy.verify_certificate,
            verify_server_name: policy.verify_server_name,
            roots,
            configured,
            provider,
        }
    }
}

fn load_trust_file(path: &Path, into: &mut Vec<rustls::pki_types::CertificateDer<'static>>) {
    let result = read(path).and_then(|pem| parse_certificates(path, &pem));
    match result {
        Ok(certs) => into.extend(certs),
        Err(err) => tracing::warn!("link trust file skipped: {err}"),
    }
}

fn load_trust_dir(dir: &Path, into: &mut Vec<rustls::pki_types::CertificateDer<'static>>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::warn!("link trust directory {} skipped: {err}", dir.display());
            return;
        }
    };

    for entry in entries.flatten() {
        let path = entry.path();
        // Follows symbolic links: c_rehash fills such directories with links.
        if !path.is_file() {
            continue;
        }
        let result = read(&path).and_then(|pem| parse_certificates(&path, &pem));
        match result {
            Ok(certs) => into.extend(certs),
            Err(err) => tracing::debug!("link trust file skipped: {err}"),
        }
    }
}

impl rustls::client::danger::ServerCertVerifier for LinkVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if !self.verify_certificate {
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        }

        let configured = self
            .configured
            .iter()
            .any(|c| c.as_ref() == end_entity.as_ref());
        if configured && !self.verify_server_name {
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        }

        let cert = rustls::server::ParsedCertificate::try_from(end_entity)?;
        if !configured {
            rustls::client::verify_server_cert_signed_by_trust_anchor(
                &cert,
                &self.roots,
                intermediates,
                now,
                self.provider.signature_verification_algorithms.all,
            )?;
        }
        if self.verify_server_name {
            rustls::client::verify_server_name(&cert, server_name)?;
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
