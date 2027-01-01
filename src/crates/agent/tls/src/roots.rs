// SPDX-License-Identifier: GPL-3.0-or-later
//! The certificates that the system trusts: how files and variables name them. Where a system keeps them is in
//! `unix.rs` and `windows.rs`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rustls::pki_types::CertificateDer;
#[cfg(any(windows, test))]
use rustls::pki_types::pem::PemObject;

use crate::system;

/// What every TLS client of the daemon trusts: `SSL_CTX_set_default_verify_paths()`. It reads files, so call it outside
/// a busy async context.
pub fn system_roots() -> Vec<CertificateDer<'static>> {
    system::system_roots()
}

/// The places of an `openssldir`.
pub(crate) fn openssl_dir_locations(dir: &Path) -> (Option<PathBuf>, Vec<PathBuf>) {
    // OpenSSL says nothing about a place that is not there
    (
        Some(dir.join("cert.pem")).filter(|file| file.exists()),
        Some(dir.join("certs"))
            .into_iter()
            .filter(|certs| certs.is_dir())
            .collect(),
    )
}

pub(crate) fn load_roots(file: Option<&Path>, dirs: &[PathBuf]) -> Vec<CertificateDer<'static>> {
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
    each_once(certs)
}

pub(crate) fn each_once(mut certs: Vec<CertificateDer<'static>>) -> Vec<CertificateDer<'static>> {
    certs.sort_unstable_by(|a, b| a.cmp(b));
    certs.dedup();
    certs
}

/// The certificate file and directories to load: each variable, when set, stands in for its own
/// default only.
pub(crate) fn system_locations(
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

/// The directory in which an agent is installed on Windows: the one that holds `usr`, where its programs are.
#[cfg(any(windows, test))]
pub(crate) fn install_root(program: &Path) -> Option<&Path> {
    program.ancestors().skip(1).find_map(|dir| {
        let is_usr = dir.file_name()?.eq_ignore_ascii_case("usr");
        if is_usr { dir.parent() } else { None }
    })
}

/// The certificates of a directory where an administrator puts those of private authorities, each file in PEM or in
/// DER. A directory that is not there has none.
#[cfg(any(windows, test))]
pub(crate) fn anchors(dir: &Path) -> Vec<CertificateDer<'static>> {
    let mut certs = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return certs;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if !path.is_file() {
            continue;
        }
        match std::fs::read(&path) {
            // the first byte of every certificate in DER, which PEM and notes do not start with
            Ok(bytes) if bytes.starts_with(&[0x30, 0x82]) => certs.push(bytes.into()),
            Ok(bytes) => certs.extend(CertificateDer::pem_slice_iter(&bytes).flatten()),
            Err(error) => tracing::warn!("cannot read '{}': {error}", path.display()),
        }
    }
    certs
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

    #[test]
    fn the_agent_of_windows_is_below_its_directory() {
        let root = Path::new("/opt/netdata");
        for program in [
            "usr/bin/netdata.exe",
            "Usr/libexec/netdata/plugins.d/a.plugin.exe",
        ] {
            assert_eq!(install_root(&root.join(program)), Some(root));
        }
        assert_eq!(install_root(Path::new("/opt/netdata/bin/netdata")), None);
    }

    #[test]
    fn anchors_are_read_in_both_forms() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let pem = rcgen::generate_simple_self_signed(["pem.test".to_string()])?.cert;
        let der = rcgen::generate_simple_self_signed(["der.test".to_string()])?.cert;
        std::fs::write(dir.path().join("a.pem"), pem.pem())?;
        std::fs::write(dir.path().join("b.cer"), der.der())?;
        std::fs::write(dir.path().join("README"), "put certificates here")?;
        std::fs::create_dir(dir.path().join("more"))?;
        let found = anchors(dir.path());
        assert_eq!(found.len(), 2);
        assert!(found.contains(pem.der()) && found.contains(der.der()));
        assert!(anchors(&dir.path().join("none")).is_empty());
        Ok(())
    }
}
