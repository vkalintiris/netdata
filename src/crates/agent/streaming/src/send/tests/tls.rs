// SPDX-License-Identifier: GPL-3.0-or-later
//! Encrypted connections to parents.

use std::{sync::Arc, time::Duration};

use nd_stream_proto::handshake::HandshakeReason;
use nd_test::{wait_until, write_files};

use super::{assert_same, run_until_live};
use crate::send::tests::{
    child::{Child, chart, collect, conf, wall},
    parent::Parent,
};

/// The certificate has to be trusted, but may be for another name.
#[test]
fn encrypted_with_a_verified_certificate() {
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    let made = rcgen::generate_simple_self_signed(vec!["parent.example".into()]).unwrap();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![made.cert.der().clone()], key)
        .unwrap();
    let parent = Parent::with_tls(Some(Arc::new(config)));

    let mut settings = conf(&format!("{}:SSL", parent.text()));
    settings.verify_certificate = true;
    let child = Child::new(settings.clone());
    let unknown = chart(&child.local, "a", 1);
    wait_until("the certificate is refused", || {
        collect(&unknown, unknown.last_updated().max(wall() - 5000) + 1);
        std::thread::sleep(Duration::from_millis(1));
        let status = child.sender.status(&child.local);
        status.is_some_and(|status| {
            status.parents[0].last_handshake == HandshakeReason::INVALID_CERTIFICATE
        })
    });
    assert!(parent.seen.lock().requests.is_empty());

    let directory = tempfile::tempdir().unwrap();
    write_files(directory.path(), &[("ca.pem", &made.cert.pem())]);
    let file = directory.path().join("ca.pem");
    settings.ca_file = Some(file.to_string_lossy().into_owned());
    let child = Child::new(settings);
    let chart = chart(&child.local, "a", 2);
    run_until_live(&child, &chart, collect);
    for at in 1..100 {
        collect(&chart, chart.last_updated() + at % 3);
    }
    assert_same(&parent, &[chart]);
    assert!(child.sender.status(&child.local).unwrap().tls);
}
