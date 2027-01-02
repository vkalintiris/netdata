// SPDX-License-Identifier: GPL-3.0-or-later
//! What an agent of Windows trusts; `unix.rs` has the same names.
//!
//! - The store of Windows, with the authorities that a company hands out to its machines.
//! - The directories `anchors` of an installation, where the agent of C had the private authorities of its users.
//! - What Windows trusts when it is asked. The store of a new computer has few public authorities, and not that of Netdata
//!   Cloud: Windows fetches one when it has to check a certificate of it.

use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustls::client::danger::ServerCertVerifier;
use rustls::{CertificateError, Error, pki_types::CertificateDer};
use rustls_platform_verifier::Verifier;

use crate::{
    Chain, Rule, Shown,
    roots::{certificates_in, each_once},
};

const ANCHORS: [&str; 2] = [
    r"etc\pki\ca-trust\source\anchors",
    r"usr\share\pki\ca-trust-source\anchors",
];
/// With one of them set, what it names stands in for the store.
const VARIABLES: [&str; 2] = ["SSL_CERT_FILE", "SSL_CERT_DIR"];
/// Windows is not asked again so soon about what it refused: without a network the answer takes ten seconds, which a
/// thread waits for, and every node that is sent to a parent asks.
const REFUSED_FOR: Duration = Duration::from_secs(900);

static REFUSED: Mutex<Vec<(CertificateDer<'static>, Instant)>> = Mutex::new(Vec::new());

pub(crate) fn system_roots() -> Vec<CertificateDer<'static>> {
    // it knows the variables
    let store = rustls_native_certs::load_native_certs();
    for error in &store.errors {
        tracing::warn!("cannot load a certificate of the store of Windows: {error}");
    }
    let mut certs = store.certs;
    if let Some(root) = nd_sys::windows::install_root().map(Path::new) {
        for anchors in ANCHORS {
            // an installation does not need to have it
            certs.extend(certificates_in(&root.join(anchors)).unwrap_or_default());
        }
    }
    each_once(certs)
}

/// What Windows says of a server whose authority [`system_roots`] did not have. It may use the network for the answer.
pub(crate) fn ask(shown: &Shown<'_>) -> Result<(), Error> {
    let unknown = Err(CertificateError::UnknownIssuer.into());
    if VARIABLES
        .iter()
        .any(|name| std::env::var_os(name).is_some())
    {
        return unknown;
    }
    // locked until the answer, so that others with the same question wait for it
    let mut refused = REFUSED.lock().unwrap_or_else(PoisonError::into_inner);
    refused.retain(|(_, at)| at.elapsed() < REFUSED_FOR);
    if refused.iter().any(|(known, _)| known == shown.certificate) {
        return unknown;
    }
    let verdict = Verifier::new(crate::provider()).and_then(|windows| {
        windows.verify_server_cert(
            shown.certificate,
            shown.intermediates,
            shown.name,
            shown.ocsp_response,
            shown.now,
        )
    });
    let Err(error) = verdict else {
        return Ok(());
    };
    // An authority that it fetched is in the store now. So this also tells whether only the name is wrong, which some
    // clients accept.
    let verdict = Chain::to(&system_roots()).check(shown);
    if verdict == unknown {
        tracing::debug!("Windows does not trust the certificate of the server: {error}");
        refused.push((shown.certificate.clone().into_owned(), Instant::now()));
    }
    verdict
}

#[cfg(test)]
mod tests {
    use rustls::pki_types::{ServerName, UnixTime};

    use super::*;

    #[test]
    fn windows_refuses_a_certificate_of_nobody() -> Result<(), Box<dyn std::error::Error>> {
        let nobody = rcgen::generate_simple_self_signed(["nobody.test".to_string()])?.cert;
        let shown = Shown {
            certificate: nobody.der(),
            intermediates: &[],
            name: &ServerName::try_from("nobody.test")?,
            ocsp_response: &[],
            now: UnixTime::now(),
        };
        assert!(ask(&shown).is_err());
        // remembered, so that Windows is not asked again
        let refused = REFUSED.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(refused.iter().any(|(known, _)| known == nobody.der()));
        Ok(())
    }
}
