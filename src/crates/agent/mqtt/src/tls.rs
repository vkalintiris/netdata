// SPDX-License-Identifier: GPL-3.0-or-later
//! Certificate verification as the ACLK configures OpenSSL: the system's roots and the name of the
//! peer; `insecure` additionally accepts a self-signed certificate and a name mismatch.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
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

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut store = RootCertStore::empty();
        store.add_parsable_certificates(trusted.iter().cloned());
        // no usable root: only the exceptions below can accept a certificate
        let chain = if store.is_empty() {
            None
        } else {
            WebPkiServerVerifier::builder_with_provider(Arc::new(store), provider.clone())
                .build()
                .ok()
        };

        let verifier = Verifier {
            verification,
            chain,
            trusted,
            provider: provider.clone(),
        };
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        Ok(Self(Arc::new(config)))
    }
}

/// The `openssldir` of the OpenSSL that C links into its static build, set when a static package is compiled. It is
/// then the only default: the installer links it to the store of the system, or to the one in the package.
const OPENSSL_DIR: Option<&str> = option_env!("NETDATA_BUILD_SSL_DIR");

/// What every TLS client of the daemon trusts: `SSL_CTX_set_default_verify_paths()`.
/// [`rustls_native_certs::load_native_certs`] is not it: there, either variable replaces both places. It reads
/// files, so call it outside a busy async context.
pub fn system_roots() -> Vec<CertificateDer<'static>> {
    let (default_file, default_dirs) = default_locations(OPENSSL_DIR.map(Path::new));
    let (file, dirs) = system_locations(
        std::env::var_os("SSL_CERT_FILE"),
        std::env::var_os("SSL_CERT_DIR"),
        default_file,
        default_dirs,
    );
    load_roots(file.as_deref(), &dirs)
}

/// The places of an `openssldir`, or else those the system is known to use.
fn default_locations(openssl_dir: Option<&Path>) -> (Option<PathBuf>, Vec<PathBuf>) {
    match openssl_dir {
        // OpenSSL says nothing about a place that is not there
        Some(dir) => (
            Some(dir.join("cert.pem")).filter(|file| file.exists()),
            Some(dir.join("certs"))
                .into_iter()
                .filter(|certs| certs.is_dir())
                .collect(),
        ),
        // the probe answers with the variable when it is set, which is not used then
        None => (
            openssl_probe::probe().cert_file,
            openssl_probe::candidate_cert_dirs()
                .map(PathBuf::from)
                .collect(),
        ),
    }
}

fn load_roots(file: Option<&Path>, dirs: &[PathBuf]) -> Vec<CertificateDer<'static>> {
    let file = file
        .iter()
        .map(|f| rustls_native_certs::load_certs_from_paths(Some(f), None));
    let dirs = dirs
        .iter()
        .map(|d| rustls_native_certs::load_certs_from_paths(None, Some(d)));
    let mut certs = Vec::new();
    for loaded in file.chain(dirs) {
        for error in &loaded.errors {
            tracing::warn!("cannot load a system certificate: {error}");
        }
        certs.extend(loaded.certs);
    }
    certs.sort_unstable_by(|a, b| a.cmp(b));
    certs.dedup();
    certs
}

/// The certificate file and directories to load: each variable, when set, stands in for its own
/// default only.
fn system_locations(
    file_variable: Option<OsString>,
    dir_variable: Option<OsString>,
    default_file: Option<PathBuf>,
    default_dirs: Vec<PathBuf>,
) -> (Option<PathBuf>, Vec<PathBuf>) {
    let file = match file_variable {
        Some(value) => Some(PathBuf::from(value)).filter(|p| !p.as_os_str().is_empty()),
        None => default_file,
    };
    let dirs = match dir_variable {
        Some(value) => std::env::split_paths(&value)
            .filter(|p| !p.as_os_str().is_empty())
            .collect(),
        None => default_dirs,
    };
    (file, dirs)
}

#[derive(Debug)]
struct Verifier {
    verification: Verification,
    chain: Option<Arc<WebPkiServerVerifier>>,
    trusted: Vec<CertificateDer<'static>>,
    provider: Arc<CryptoProvider>,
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

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let result = match &self.chain {
            Some(chain) => {
                chain.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
            }
            None => Err(CertificateError::UnknownIssuer.into()),
        };
        let Err(error) = result else {
            return Ok(ServerCertVerified::assertion());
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
            return Ok(ServerCertVerified::assertion());
        }

        if let Some((self_signed, true)) = self_signed_and_current(end_entity, now) {
            if lenient && self_signed {
                tracing::error!("self signed certificate accepted, the connection is insecure");
                return Ok(ServerCertVerified::assertion());
            }
            // OpenSSL accepts a certificate that is itself in the trust store, even one marked
            // as a CA, which webpki refuses as a server certificate
            if self.trusted.iter().any(|c| c == end_entity) {
                let parsed = ParsedCertificate::try_from(end_entity)?;
                rustls::client::verify_server_name(&parsed, server_name)?;
                return Ok(ServerCertVerified::assertion());
            }
        }

        Err(error)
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
            &self.provider.signature_verification_algorithms,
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
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The certificate verification failure inside a handshake error, if that is what failed.
pub(crate) fn certificate_error(error: &std::io::Error) -> Option<String> {
    match error.get_ref()?.downcast_ref::<rustls::Error>()? {
        rustls::Error::InvalidCertificate(reason) => Some(format!("{reason:?}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_static_build_looks_in_its_openssl_directory() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("nd-openssldir-{}", std::process::id()));
        let certs = dir.join("certs");
        std::fs::create_dir_all(&certs)?;
        // nothing there yet: OpenSSL skips a missing file in silence
        assert_eq!(default_locations(Some(&dir)), (None, vec![certs.clone()]));

        let of_file = rcgen::generate_simple_self_signed(["file.test".to_string()])?.cert;
        let of_dir = rcgen::generate_simple_self_signed(["dir.test".to_string()])?.cert;
        std::fs::write(dir.join("cert.pem"), of_file.pem())?;
        std::fs::write(certs.join("ca-certificates.crt"), of_dir.pem())?;
        let (file, dirs) = default_locations(Some(&dir));
        let loaded = load_roots(file.as_deref(), &dirs);
        std::fs::remove_dir_all(&dir)?;

        assert_eq!(loaded.len(), 2);
        assert!(loaded.contains(of_file.der()) && loaded.contains(of_dir.der()));
        Ok(())
    }

    /// The behaviour of OpenSSL's `X509_STORE_set_default_paths()`.
    #[test]
    fn each_variable_replaces_only_its_own_default() {
        let locations = |file: Option<&str>, dir: Option<&str>| {
            system_locations(
                file.map(OsString::from),
                dir.map(OsString::from),
                Some("/default.pem".into()),
                vec!["/default".into()],
            )
        };
        let paths = |dirs: &[&str]| dirs.iter().map(PathBuf::from).collect::<Vec<_>>();
        let default_file = Some(PathBuf::from("/default.pem"));
        let own = Some(PathBuf::from("/own.pem"));

        assert_eq!(
            locations(None, None),
            (default_file.clone(), paths(&["/default"]))
        );
        assert_eq!(
            locations(Some("/own.pem"), None),
            (own.clone(), paths(&["/default"]))
        );
        assert_eq!(
            locations(None, Some("/a::/b")),
            (default_file.clone(), paths(&["/a", "/b"]))
        );
        assert_eq!(
            locations(Some("/own.pem"), Some("/a")),
            (own, paths(&["/a"]))
        );
        // set but empty: nothing from that place, the other one stays
        assert_eq!(locations(None, Some("")), (default_file, paths(&[])));
        assert_eq!(locations(Some(""), None), (None, paths(&["/default"])));
    }
}
