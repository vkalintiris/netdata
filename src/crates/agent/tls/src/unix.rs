// SPDX-License-Identifier: GPL-3.0-or-later
//! Where Unix keeps the certificates that it trusts; `windows.rs` has the same names.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rustls::{CertificateError, Error, pki_types::CertificateDer};

use crate::{Shown, roots::each_once};

/// The `openssldir` of the OpenSSL that C links into its static build, set when a static package is compiled. It is
/// then the only default: the installer links it to the store of the system, or to the one in the package.
const OPENSSL_DIR: Option<&str> = option_env!("NETDATA_BUILD_SSL_DIR");

/// `SSL_CTX_set_default_verify_paths()`. [`rustls_native_certs::load_native_certs`] is not it: there, either variable
/// replaces both places.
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
        None => known_locations(),
    }
}

/// The places the system is known to use.
#[cfg(not(target_os = "macos"))]
fn known_locations() -> (Option<PathBuf>, Vec<PathBuf>) {
    // the probe answers with the variable when it is set, which is not used then
    (
        openssl_probe::probe().cert_file,
        openssl_probe::candidate_cert_dirs()
            .map(PathBuf::from)
            .collect(),
    )
}

/// The places of the OpenSSL of the system and of the packages of C; the Keychain is not read.
#[cfg(target_os = "macos")]
fn known_locations() -> (Option<PathBuf>, Vec<PathBuf>) {
    let (_, dirs) = openssl_dir_locations(Path::new("/etc/ssl"));
    // named even when it is not there, so that the log says what is missing
    (Some("/etc/ssl/cert.pem".into()), dirs)
}

/// Unix trusts nothing beyond [`system_roots`].
pub(crate) fn ask(_: &Shown<'_>) -> Result<(), Error> {
    Err(CertificateError::UnknownIssuer.into())
}

/// The places of an `openssldir`.
fn openssl_dir_locations(dir: &Path) -> (Option<PathBuf>, Vec<PathBuf>) {
    // OpenSSL says nothing about a place that is not there
    (
        Some(dir.join("cert.pem")).filter(|file| file.exists()),
        Some(dir.join("certs"))
            .into_iter()
            .filter(|certs| certs.is_dir())
            .collect(),
    )
}

fn load_roots(file: Option<&Path>, dirs: &[PathBuf]) -> Vec<CertificateDer<'static>> {
    let (certs, problems) = read_roots(file, dirs);
    for problem in problems {
        tracing::warn!("{problem}");
    }
    certs
}

/// [`load_roots`], with what to say in the log.
fn read_roots(
    file: Option<&Path>,
    dirs: &[PathBuf],
) -> (Vec<CertificateDer<'static>>, Vec<String>) {
    #[cfg(target_os = "macos")]
    let named = file;
    let file = file
        .iter()
        .map(|f| rustls_native_certs::load_certs_from_paths(Some(f), None));
    let dirs = dirs
        .iter()
        .map(|d| rustls_native_certs::load_certs_from_paths(None, Some(d)));
    let mut certs = Vec::new();
    let mut problems = Vec::new();
    for loaded in file.chain(dirs) {
        for error in &loaded.errors {
            problems.push(format!("cannot load a system certificate: {error}"));
        }
        certs.extend(loaded.certs);
    }
    // a file of other text gives no error of its own, and an error of its content does not name it
    #[cfg(target_os = "macos")]
    if let Some(file) = named.filter(|_| certs.is_empty()) {
        problems.push(format!(
            "no certificate of an authority in '{}' or beside it: no server will be believed",
            file.display()
        ));
    }
    (each_once(certs), problems)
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

#[cfg(test)]
mod tests {
    use super::*;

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
        // `:` on Unix, `;` on Windows
        let joined = std::env::join_paths(["/a", "", "/b"])
            .unwrap()
            .into_string()
            .unwrap();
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
            locations(None, Some(&joined)),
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

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_has_authorities() {
        let (file, dirs) = default_locations(None);
        assert!(!load_roots(file.as_deref(), &dirs).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_missing_or_damaged_file_is_named_in_the_log() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let missing = dir.path().join("missing.pem");
        let other = dir.path().join("other.pem");
        let cut = dir.path().join("cut.pem");
        std::fs::write(&other, "no certificate here")?;
        std::fs::write(&cut, "-----BEGIN CERTIFICATE-----\nMIIB")?;
        for file in [missing, other, cut] {
            let (certs, problems) = read_roots(Some(&file), &[]);
            assert!(certs.is_empty());
            let name = file.display().to_string();
            assert!(
                problems.iter().any(|problem| problem.contains(&name)),
                "{problems:?}"
            );
        }
        Ok(())
    }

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
