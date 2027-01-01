// SPDX-License-Identifier: GPL-3.0-or-later
//! TLS to a parent. As in the C daemon the chain of the certificate is verified and its name is not: parents are often
//! reached by an address, with a certificate that the user made for something else.

use std::{path::Path, sync::Arc};

use nd_tls::{Chain, Rule, Shown};
use rustls::{CertificateError, ClientConfig, pki_types::CertificateDer};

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
        chain: Chain::to_system(&trusted),
        trusted,
    };
    let mut config = nd_tls::client(rule)?.with_no_client_auth();
    config.alpn_protocols = vec![b"netdata_stream/2.0".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

fn trusted(trust: &Trust) -> Vec<CertificateDer<'static>> {
    let file = trust.ca_file.as_deref().map(|path| {
        let found = nd_tls::certificates_of(Path::new(path));
        ("CAfile", path, found)
    });
    let directory = trust.ca_path.as_deref().map(|path| {
        let found = nd_tls::certificates_in(Path::new(path));
        ("CApath", path, found)
    });
    let mut all = nd_tls::system_roots();
    for (option, path, found) in file.into_iter().chain(directory) {
        match found {
            Ok(found) if found.is_empty() => {
                tracing::error!("there is no certificate in the {option} '{path}'");
            }
            Ok(found) => all.extend(found),
            Err(error) => tracing::error!("cannot read the {option} '{path}': {error}"),
        }
    }
    all
}

impl Rule for Believed {
    fn check(&self, shown: &Shown<'_>) -> Result<(), rustls::Error> {
        if !self.verify {
            return Ok(());
        }
        let Err(error) = self.chain.check(shown) else {
            return Ok(());
        };
        match &error {
            // the name is checked last, so everything else is good
            rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            ) => Ok(()),
            rustls::Error::InvalidCertificate(
                CertificateError::Expired
                | CertificateError::ExpiredContext { .. }
                | CertificateError::NotValidYet
                | CertificateError::NotValidYetContext { .. },
            ) => Err(error),
            // OpenSSL accepts a trusted certificate that signed itself as that of the server. Here it must be asked for,
            // because webpki refuses it when it may also sign others.
            _ if self.trusted.iter().any(|known| known == shown.certificate) => Ok(()),
            _ => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, date_time_ymd};
    use rustls::pki_types::{ServerName, UnixTime};

    use super::*;

    /// What a parent that shows this certificate hears from a child that trusts it.
    fn verdict(years: (i32, i32), is_ca: bool) -> Result<(), rustls::Error> {
        let mut params = CertificateParams::new(["parent.test".to_string()]).unwrap();
        params.not_before = date_time_ymd(years.0, 1, 1);
        params.not_after = date_time_ymd(years.1, 1, 1);
        if is_ca {
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        }
        let key = KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        let trusted = vec![certificate.der().clone()];
        let rule = Believed {
            verify: true,
            chain: Chain::to(&trusted),
            trusted,
        };
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        rule.check(&Shown {
            certificate: certificate.der(),
            intermediates: &[],
            name: &ServerName::try_from("192.0.2.1").unwrap(),
            ocsp_response: &[],
            now: UnixTime::since_unix_epoch(since.unwrap()),
        })
    }

    #[test]
    fn a_trusted_certificate_that_signed_itself_is_good_until_it_expires() {
        for is_ca in [false, true] {
            assert_eq!(verdict((2020, 2100), is_ca), Ok(()));
            for years in [(2020, 2021), (2100, 2101)] {
                let error = std::io::Error::other(verdict(years, is_ca).unwrap_err());
                let reason = nd_tls::why_refused(&error).unwrap();
                assert!(reason.contains(" days"), "{reason}");
            }
        }
    }
}
