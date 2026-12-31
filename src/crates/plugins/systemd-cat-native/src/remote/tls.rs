// SPDX-License-Identifier: GPL-3.0-or-later
//! The TLS settings of an upload: who this client says it is, and which servers it believes.

use std::path::Path;
use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ClientConfig, RootCertStore};

use super::pinned::{AnyServer, Pinned};
use crate::cli::{Remote, Trust};
use crate::complain;

/// All the certificates of a PEM file.
fn certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let failed = |why: &dyn std::fmt::Display| {
        format!("Cannot read certificates from '{}': {why}", path.display())
    };
    let certificates = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|e| failed(&e))?;
    if certificates.is_empty() {
        return Err(failed(&"there is none"));
    }
    Ok(certificates)
}

type Identity = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

fn read_identity(remote: &Remote) -> Result<Identity, String> {
    let chain = certificates(&remote.cert.path)?;
    let key = PrivateKeyDer::from_pem_file(&remote.key.path)
        .map_err(|e| format!("Cannot read the key '{}': {e}", remote.key.path.display()))?;
    Ok((chain, key))
}

/// The certificate and key that identify this client. `None` when the user named neither and the default ones
/// cannot be read: many servers do not ask for them.
fn identity(remote: &Remote) -> Result<Option<Identity>, String> {
    match read_identity(remote) {
        Ok(identity) => Ok(Some(identity)),
        Err(message) if remote.cert.required || remote.key.required => Err(message),
        Err(message) => {
            if remote.cert.path.exists() {
                complain!("WARNING: {message}. Connecting without a client certificate.");
            }
            Ok(None)
        }
    }
}

// rustls calls its `ring` provider deprecated for lack of post-quantum algorithms; it is the one the agent uses
#[allow(deprecated)]
fn provider() -> CryptoProvider {
    rustls::crypto::ring::default_provider()
}

pub(super) fn config(remote: &Remote) -> Result<ClientConfig, String> {
    let provider = Arc::new(provider());
    let failed = |e: &dyn std::fmt::Display| format!("Cannot set up TLS: {e}");
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| failed(&e))?;
    let builder = match &remote.trust {
        Trust::All => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyServer::new(provider))),
        Trust::File(path) => {
            let trusted = certificates(path)?;
            let mut roots = RootCertStore::empty();
            roots.add_parsable_certificates(trusted.iter().cloned());
            let normal = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(|e| failed(&e))?;
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(Pinned::new(normal, trusted)))
        }
    };
    match identity(remote)? {
        Some((chain, key)) => builder
            .with_client_auth_cert(chain, key)
            .map_err(|e| failed(&e)),
        None => Ok(builder.with_no_client_auth()),
    }
}
