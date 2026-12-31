// SPDX-License-Identifier: GPL-3.0-or-later
//! Which server certificates are believed.
//!
//! The normal verifier of `rustls` decides. It refuses some certificates that are themselves in the trust file and
//! that people use: a self-signed one that says it is a CA (as `openssl req -x509` makes them), one that names its
//! host only in the CN, and one whose issuer is not in the file. A certificate that is byte for byte in the trust
//! file is accepted despite these, when its name fits: the alternative names, or the CN when there are none, as
//! `curl` checks it. Every other complaint stands, so an expired certificate is refused. The server still has to
//! prove that it has the key.

use nd_tls::{Chain, Rule, Shown};
use rustls::client::verify_server_name;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::server::ParsedCertificate;
use rustls::{CertificateError, Error};

#[derive(Debug)]
pub(super) struct Pinned {
    pub(super) normal: Chain,
    pub(super) trusted: Vec<CertificateDer<'static>>,
}

/// The complaints that do not count for a certificate of the trust file. `webpki` checks the dates before it
/// looks for any of these.
fn forgiven(error: &Error) -> bool {
    let Error::InvalidCertificate(error) = error else {
        return false;
    };
    match error {
        CertificateError::UnknownIssuer
        | CertificateError::NotValidForName
        | CertificateError::NotValidForNameContext { .. } => true,
        CertificateError::Other(other) => {
            matches!(
                other.0.downcast_ref(),
                Some(webpki::Error::CaUsedAsEndEntity)
            )
        }
        _ => false,
    }
}

fn check_name(certificate: &CertificateDer<'_>, name: &ServerName<'_>) -> Result<(), Error> {
    let parsed = ParsedCertificate::try_from(certificate)?;
    let Err(error) = verify_server_name(&parsed, name) else {
        return Ok(());
    };
    let without_alternative_names = matches!(
        &error,
        Error::InvalidCertificate(CertificateError::NotValidForNameContext { presented, .. })
            if presented.is_empty()
    );
    let host = name.to_str();
    let fits = without_alternative_names
        && common_name(certificate).is_some_and(|cn| matches_host(&cn, &host));
    if fits { Ok(()) } else { Err(error) }
}

/// Whether `pattern` names `host`; a leading `*.` stands for one label.
fn matches_host(pattern: &str, host: &str) -> bool {
    match pattern.strip_prefix("*.") {
        Some(domain) => host
            .split_once('.')
            .is_some_and(|(_, rest)| rest.eq_ignore_ascii_case(domain)),
        None => pattern.eq_ignore_ascii_case(host),
    }
}

/// The tag and content of the DER value at the start of `input`, and what follows it.
fn der_value(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 {
            return None;
        }
        let (bytes, rest) = rest.split_at_checked(count)?;
        let length = bytes.iter().fold(0, |n, &b| n << 8 | usize::from(b));
        (length, rest)
    };
    let (content, rest) = rest.split_at_checked(length)?;
    Some((tag, content, rest))
}

/// The last CN of the subject. A subject is a list of sets of (object id, string) pairs.
fn common_name(certificate: &CertificateDer<'_>) -> Option<String> {
    const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
    let parsed = webpki::EndEntityCert::try_from(certificate).ok()?;
    let mut sets = parsed.subject();
    let mut found = None;
    while let Some((_, set, rest)) = der_value(sets) {
        sets = rest;
        let mut pairs = set;
        while let Some((_, pair, rest)) = der_value(pairs) {
            pairs = rest;
            let (_, id, value) = der_value(pair)?;
            if id == COMMON_NAME {
                let (_, text, _) = der_value(value)?;
                found = String::from_utf8(text.to_vec()).ok();
            }
        }
    }
    found
}

impl Rule for Pinned {
    fn check(&self, shown: &Shown<'_>) -> Result<(), Error> {
        match self.normal.check(shown) {
            Err(error) if forgiven(&error) && self.trusted.contains(shown.certificate) => {
                check_name(shown.certificate, shown.name)
            }
            other => other,
        }
    }
}
