//! The server certificate.

use std::path::PathBuf;
use std::sync::Arc;

use rustls::pki_types::pem::{self, PemObject};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;

/// Of a chain of certificates.
const LARGEST_FILE: u64 = 1024 * 1024;

/// The `ssl key`, `ssl certificate`, `tls version` and `tls ciphers` settings.
#[derive(Debug, Clone)]
pub struct TlsConfig {
    pub key: PathBuf,
    pub certificate: PathBuf,
    /// The highest version offered; TLS 1.2 is the lowest.
    pub version: String,
    /// OpenSSL cipher names are not supported; anything but `none` is reported.
    pub ciphers: String,
}

#[derive(Debug, thiserror::Error)]
enum TlsError {
    #[error("cannot load '{path}': {reason}")]
    Load { path: PathBuf, reason: String },
    #[error("invalid certificate or key: {0}")]
    Rustls(#[from] rustls::Error),
}

/// `None`, and the server is plain, unless both files exist and load, as in C.
pub(crate) fn acceptor(config: &TlsConfig) -> Option<TlsAcceptor> {
    if !config.key.exists() || !config.certificate.exists() {
        tracing::info!(
            "to use encryption it is necessary to set \"ssl certificate\" and \"ssl key\" in [web] !"
        );
        return None;
    }
    load(config)
        .inspect_err(|e| tracing::error!("netdata won't encrypt communication: {e}"))
        .ok()
}

fn load(config: &TlsConfig) -> Result<TlsAcceptor, TlsError> {
    let failed = |path: &PathBuf, e: pem::Error| TlsError::Load {
        path: path.clone(),
        reason: e.to_string(),
    };
    let read = |path: &PathBuf| nd_files::read(path, LARGEST_FILE).map_err(pem::Error::Io);
    let chain = read(&config.certificate)
        .and_then(|pem| CertificateDer::pem_slice_iter(&pem).collect::<Result<Vec<_>, _>>())
        .map_err(|e| failed(&config.certificate, e))?;
    let key = read(&config.key)
        .and_then(|pem| PrivateKeyDer::from_pem_slice(&pem))
        .map_err(|e| failed(&config.key, e))?;

    let versions: &[_] = match config.version.as_str() {
        "1" | "1.0" | "1.1" => {
            tracing::error!("TLS versions below 1.2 are not supported, offering 1.2");
            &[&rustls::version::TLS12]
        }
        "1.2" => &[&rustls::version::TLS12],
        _ => &[&rustls::version::TLS13, &rustls::version::TLS12],
    };
    if config.ciphers != "none" && !config.ciphers.is_empty() {
        tracing::warn!("\"tls ciphers\" is not supported, using the default suites");
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)?
        .with_no_client_auth()
        .with_single_cert(chain, key)?;
    Ok(TlsAcceptor::from(Arc::new(server)))
}
