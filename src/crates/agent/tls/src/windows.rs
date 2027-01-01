// SPDX-License-Identifier: GPL-3.0-or-later
//! Where an agent of Windows finds the certificates that it trusts; `unix.rs` has the same names.
//!
//! - The store of Windows, with the authorities that a company hands out to its machines.
//! - What the agent of C trusts: the OpenSSL directory of an installation, `usr\ssl`. It also has the public
//!   authorities, which a new Windows adds to its store only when one of its own programs first meets them.
//! - The directories `anchors` of an installation, where an administrator puts private authorities.

use rustls::pki_types::CertificateDer;

use crate::roots::{
    anchors, each_once, install_root, load_roots, openssl_dir_locations, system_locations,
};

const ANCHORS: [&str; 2] = [
    r"etc\pki\ca-trust\source\anchors",
    r"usr\share\pki\ca-trust-source\anchors",
];

/// The variables `SSL_CERT_FILE` and `SSL_CERT_DIR` replace the places that they name.
pub(crate) fn system_roots() -> Vec<CertificateDer<'static>> {
    let program = std::env::current_exe().ok();
    let root = program.as_deref().and_then(install_root);
    let (default_file, default_dirs) = root.map_or((None, Vec::new()), |root| {
        openssl_dir_locations(&root.join(r"usr\ssl"))
    });
    let (file, dirs) = system_locations(
        std::env::var_os("SSL_CERT_FILE"),
        std::env::var_os("SSL_CERT_DIR"),
        default_file,
        default_dirs,
    );
    let mut certs = load_roots(file.as_deref(), &dirs);

    // with one of the variables set, this gives what they name, and not the store
    let store = rustls_native_certs::load_native_certs();
    for error in &store.errors {
        tracing::warn!("cannot load a certificate of the store of Windows: {error}");
    }
    certs.extend(store.certs);
    for dir in ANCHORS {
        certs.extend(root.map_or(Vec::new(), |root| anchors(&root.join(dir))));
    }
    each_once(certs)
}
