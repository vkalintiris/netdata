// SPDX-License-Identifier: GPL-3.0-or-later
//! Certificate verification as the ACLK configures OpenSSL: the system's roots and the name of the
//! peer; `insecure` additionally accepts a self-signed certificate and a name mismatch.

use std::sync::Arc;

pub use nd_tls::system_roots;
use nd_tls::{Chain, Rule, Shown};
use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{CertificateError, ClientConfig};
use x509_parser::prelude::{FromDer, X509Certificate};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verification {
    /// A certificate needs X.509 version 3 and the name in a SAN: a common name alone is not matched.
    Full,
    /// `cloud.conf` `insecure`: also a self-signed certificate that is not trusted, and a
    /// certificate for another name. Everything else is still verified.
    AllowSelfSigned,
}

/// The trusted certificates.
#[derive(Debug, Clone)]
pub enum Roots {
    /// What the system trusts, see [`system_roots`]. As with OpenSSL's default verify paths, `SSL_CERT_FILE`
    /// replaces the default certificate file and `SSL_CERT_DIR` the directories, each on its own.
    System,
    Custom(Vec<CertificateDer<'static>>),
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot create the TLS configuration: {0}")]
    Rustls(#[from] rustls::Error),
}

/// A TLS client configuration. Loading the system roots reads files, so build it outside a busy
/// async context and reuse it for one connection attempt.
#[derive(Debug, Clone)]
pub struct Config(pub(crate) Arc<ClientConfig>);

impl Config {
    pub fn new(verification: Verification, roots: Roots) -> Result<Self, ConfigError> {
        let trusted = match roots {
            Roots::System => system_roots(),
            Roots::Custom(certs) => certs,
        };

        let rule = Believed {
            verification,
            // no usable root: only the exceptions below can accept a certificate
            chain: Chain::to(&trusted),
            trusted,
        };
        let config = nd_tls::client(rule)?.with_no_client_auth();
        Ok(Self(Arc::new(config)))
    }
}

#[derive(Debug)]
struct Believed {
    verification: Verification,
    chain: Option<Chain>,
    trusted: Vec<CertificateDer<'static>>,
}

/// Whether the certificate issued itself and is valid now.
fn self_signed_and_current(cert: &CertificateDer<'_>, now: UnixTime) -> Option<(bool, bool)> {
    let (_, parsed) = X509Certificate::from_der(cert).ok()?;
    let now = i64::try_from(now.as_secs()).ok()?;
    let validity = parsed.validity();
    Some((
        parsed.issuer().as_raw() == parsed.subject().as_raw(),
        validity.not_before.timestamp() <= now && now <= validity.not_after.timestamp(),
    ))
}

impl Rule for Believed {
    fn check(&self, shown: &Shown<'_>) -> Result<(), rustls::Error> {
        let result = match &self.chain {
            Some(chain) => chain.check(shown),
            None => Err(CertificateError::UnknownIssuer.into()),
        };
        let Err(error) = result else {
            return Ok(());
        };

        let lenient = self.verification == Verification::AllowSelfSigned;
        // the chain is verified before the name, so a name error means the chain is good
        if lenient
            && matches!(
                error,
                rustls::Error::InvalidCertificate(
                    CertificateError::NotValidForName
                        | CertificateError::NotValidForNameContext { .. }
                )
            )
        {
            tracing::error!("certificate name mismatch accepted, the connection is insecure");
            return Ok(());
        }

        if let Some((self_signed, true)) = self_signed_and_current(shown.certificate, shown.now) {
            if lenient && self_signed {
                tracing::error!("self signed certificate accepted, the connection is insecure");
                return Ok(());
            }
            // OpenSSL accepts a certificate that is itself in the trust store, even one marked
            // as a CA, which webpki refuses as a server certificate
            if self.trusted.iter().any(|c| c == shown.certificate) {
                let parsed = ParsedCertificate::try_from(shown.certificate)?;
                rustls::client::verify_server_name(&parsed, shown.name)?;
                return Ok(());
            }
        }

        Err(error)
    }
}

/// The certificate verification failure inside a handshake error, if that is what failed.
pub(crate) fn certificate_error(error: &std::io::Error) -> Option<String> {
    match error.get_ref()?.downcast_ref::<rustls::Error>()? {
        rustls::Error::InvalidCertificate(reason) => Some(format!("{reason:?}")),
        _ => None,
    }
}
