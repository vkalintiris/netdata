// SPDX-License-Identifier: GPL-3.0-or-later
//! TLS to a parent. As in the C daemon the chain of the certificate is verified and its name is not: parents are often
//! reached by an address, with a certificate that the user made for something else.

use std::{path::Path, sync::Arc};

use nd_tls::{Chain, Rule, Shown};
use rustls::{
    CertificateError, ClientConfig,
    pki_types::{CertificateDer, pem::PemObject},
};

/// `[stream]` of `stream.conf`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Trust {
    pub verify: bool,
    pub ca_file: Option<String>,
    pub ca_path: Option<String>,
}

#[derive(Debug)]
struct Believed {
    verify: bool,
    /// None without any trusted certificate.
    chain: Option<Chain>,
    trusted: Vec<CertificateDer<'static>>,
}

/// It reads the certificates of the system, so it blocks.
pub(crate) fn load(trust: &Trust) -> Result<Arc<ClientConfig>, rustls::Error> {
    let trusted = if trust.verify {
        trusted(trust)
    } else {
        Vec::new()
    };
    let rule = Believed {
        verify: trust.verify,
        chain: Chain::to(&trusted),
        trusted,
    };
    let mut config = nd_tls::client(rule)?.with_no_client_auth();
    config.alpn_protocols = vec![b"netdata_stream/2.0".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

fn trusted(trust: &Trust) -> Vec<CertificateDer<'static>> {
    let mut all = nd_tls::system_roots();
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

impl Rule for Believed {
    fn check(&self, shown: &Shown<'_>) -> Result<(), rustls::Error> {
        // OpenSSL accepts a trusted certificate that signed itself as that of the server. Here it must be asked for,
        // because webpki refuses it when it may also sign others.
        if !self.verify || self.trusted.iter().any(|known| known == shown.certificate) {
            return Ok(());
        }
        let Some(chain) = &self.chain else {
            return Err(CertificateError::UnknownIssuer.into());
        };
        match chain.check(shown) {
            // the name is checked last, so everything else is good
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(()),
            verdict => verdict,
        }
    }
}

pub(crate) fn is_certificate_error(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some_and(|error| matches!(error, rustls::Error::InvalidCertificate(_)))
}
