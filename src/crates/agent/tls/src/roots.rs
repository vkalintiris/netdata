// SPDX-License-Identifier: GPL-3.0-or-later
//! Certificates in files. Where a system keeps those that it trusts is in `unix.rs` and `windows.rs`.

use std::io;
use std::path::Path;

use rustls::pki_types::{CertificateDer, pem::PemObject};

use crate::system;

/// What every TLS client of the daemon trusts. It reads files, so call it outside a busy async context. Windows may trust
/// more, see [`crate::Chain::to_system`].
pub fn system_roots() -> Vec<CertificateDer<'static>> {
    system::system_roots()
}

pub(crate) fn each_once(mut certs: Vec<CertificateDer<'static>>) -> Vec<CertificateDer<'static>> {
    certs.sort_unstable_by(|a, b| a.cmp(b));
    certs.dedup();
    certs
}

/// The certificates of a file, in PEM or, as Windows exports them, in DER. None when it holds something else.
pub fn certificates_of(file: &Path) -> io::Result<Vec<CertificateDer<'static>>> {
    let bytes = std::fs::read(file)?;
    // the first bytes of every certificate in DER, which no text starts with
    if bytes.starts_with(&[0x30, 0x82]) {
        return Ok(vec![bytes.into()]);
    }
    // Notepad of Windows puts a mark before the first line
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    Ok(CertificateDer::pem_slice_iter(text).flatten().collect())
}

/// The certificates of all files of a directory, see [`certificates_of`]. It may also hold other files.
pub fn certificates_in(dir: &Path) -> io::Result<Vec<CertificateDer<'static>>> {
    let mut certs = Vec::new();
    for path in std::fs::read_dir(dir)?.flatten().map(|entry| entry.path()) {
        if !path.is_file() {
            continue;
        }
        match certificates_of(&path) {
            Ok(found) => certs.extend(found),
            Err(error) => tracing::warn!("cannot read '{}': {error}", path.display()),
        }
    }
    Ok(certs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificates_are_read_in_both_forms() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let pem = rcgen::generate_simple_self_signed(["pem.test".to_string()])?.cert;
        let der = rcgen::generate_simple_self_signed(["der.test".to_string()])?.cert;
        std::fs::write(dir.path().join("a.pem"), format!("\u{feff}{}", pem.pem()))?;
        std::fs::write(dir.path().join("b.cer"), der.der())?;
        std::fs::write(dir.path().join("README"), "put certificates here")?;
        std::fs::create_dir(dir.path().join("more"))?;
        let found = certificates_in(dir.path())?;
        assert_eq!(found.len(), 2);
        assert!(found.contains(pem.der()) && found.contains(der.der()));
        assert!(certificates_in(&dir.path().join("none")).is_err());
        Ok(())
    }
}
