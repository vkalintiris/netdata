// SPDX-License-Identifier: GPL-3.0-or-later
//! Where Unix keeps the certificates that it trusts; `windows.rs` has the same names.

use std::path::{Path, PathBuf};

use rustls::pki_types::CertificateDer;

use crate::roots::{load_roots, openssl_dir_locations, system_locations};

/// The `openssldir` of the OpenSSL that C links into its static build, set when a static package is compiled. It is
/// then the only default: the installer links it to the store of the system, or to the one in the package.
const OPENSSL_DIR: Option<&str> = option_env!("NETDATA_BUILD_SSL_DIR");

/// [`rustls_native_certs::load_native_certs`] is not it: there, either variable replaces both places.
pub(crate) fn system_roots() -> Vec<CertificateDer<'static>> {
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
        Some(dir) => openssl_dir_locations(dir),
        // the probe answers with the variable when it is set, which is not used then
        None => (
            openssl_probe::probe().cert_file,
            openssl_probe::candidate_cert_dirs()
                .map(PathBuf::from)
                .collect(),
        ),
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
}
