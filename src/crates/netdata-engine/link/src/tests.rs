//! Two ends of a link in one process, over loopback TCP. Certificates are made
//! with rcgen at test time; no key material is committed.

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[cfg(feature = "lab")]
mod calls;
#[cfg(feature = "lab")]
mod census;
#[cfg(feature = "lab")]
mod dials;
#[cfg(feature = "lab")]
mod link;
#[cfg(feature = "lab")]
mod liveness;
#[cfg(feature = "lab")]
mod manager;
#[cfg(feature = "lab")]
mod messages;
#[cfg(feature = "lab")]
mod relay;
#[cfg(feature = "lab")]
mod repeats;
#[cfg(feature = "lab")]
mod services;

use crate::setup::{accept_with_versions, dial_with_versions, read_opening, starts_tls};
use crate::*;

const KEY: &str = "11111111-2222-3333-4444-555555555555";
const CLIENT_IP: &str = "127.0.0.1";
const CHILD_GUID: &str = "00000000-0000-4000-8000-00000000c0de";
const PARENT_GUID: &str = "00000000-0000-4000-8000-00000000fade";

/// The largest payload of a lab `Count` message that fits the default
/// largest message of a link: a chunk adds at most 15 bytes to its payload
/// (the sequence number's tag and varint, 11; the payload's tag and length,
/// 4).
#[cfg(feature = "lab")]
const LARGEST_COUNT_PAYLOAD: usize = 65_521;

fn child() -> LocalNode {
    LocalNode {
        machine_guid: CHILD_GUID.into(),
        hostname: "child-host".into(),
    }
}

fn parent() -> LocalNode {
    LocalNode {
        machine_guid: PARENT_GUID.into(),
        hostname: "parent-host".into(),
    }
}

/// Admits every node and remembers what it was asked.
#[derive(Default)]
struct AdmitAll {
    asked: Mutex<Vec<(String, String, String, String)>>,
}

impl Admission for AdmitAll {
    async fn admit(
        &self,
        machine_guid: &str,
        hostname: &str,
        api_key: &ApiKey,
        client_ip: &str,
    ) -> Result<(), Refusal> {
        let asked = (
            machine_guid.to_owned(),
            hostname.to_owned(),
            api_key.expose().to_owned(),
            client_ip.to_owned(),
        );
        self.asked.lock().unwrap().push(asked);
        Ok(())
    }
}

struct RefuseAll;

impl Admission for RefuseAll {
    async fn admit(&self, _: &str, _: &str, _: &ApiKey, _: &str) -> Result<(), Refusal> {
        Err(Refusal::new("api key disabled"))
    }
}

/// A connected pair: (dialler's end, acceptor's end).
async fn tcp_pair() -> (tokio::net::TcpStream, tokio::net::TcpStream) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (dialled, accepted) = tokio::join!(tokio::net::TcpStream::connect(addr), listener.accept());

    (dialled.unwrap(), accepted.unwrap().0)
}

async fn run_pair<A: Admission>(
    dial_tls: DialTls,
    accept_tls: AcceptTls,
    admission: &A,
    config: &LinkConfig,
    dial_versions: RangeInclusive<u32>,
) -> (
    Result<Established, DialError>,
    Result<Established, AcceptError>,
) {
    let (d, a) = tcp_pair().await;
    let (child, parent, key) = (child(), parent(), ApiKey::new(KEY));

    tokio::join!(
        dial_with_versions(d, dial_tls, &child, &key, config, dial_versions),
        accept_with_versions(
            a,
            CLIENT_IP,
            accept_tls,
            &parent,
            admission,
            config,
            VERSION..=VERSION
        ),
    )
}

async fn plain(
    admission: &AdmitAll,
) -> (
    Result<Established, DialError>,
    Result<Established, AcceptError>,
) {
    run_pair(
        DialTls::Off,
        AcceptTls::None,
        admission,
        &LinkConfig::default(),
        VERSION..=VERSION,
    )
    .await
}

// Certificates.

struct Authority {
    issuer: rcgen::CertifiedIssuer<'static, rcgen::KeyPair>,
}

impl Authority {
    fn new(name: &str) -> Authority {
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);

        let key = rcgen::KeyPair::generate().unwrap();
        Authority {
            issuer: rcgen::CertifiedIssuer::self_signed(params, key).unwrap(),
        }
    }

    fn pem(&self) -> String {
        self.issuer.pem()
    }

    /// A server certificate for `names`: (certificate PEM, key PEM).
    fn sign(&self, names: &[&str]) -> (String, String) {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        let params = rcgen::CertificateParams::new(names).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.signed_by(&key, &self.issuer).unwrap();

        (cert.pem(), key.serialize_pem())
    }
}

/// A self-signed certificate marked as an authority, as
/// `openssl req -x509` makes it: (certificate PEM, key PEM).
fn self_signed_authority(names: &[&str]) -> (String, String) {
    let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    let mut params = rcgen::CertificateParams::new(names).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();

    (cert.pem(), key.serialize_pem())
}

fn write(dir: &Path, name: &str, content: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path
}

fn server_tls(dir: &Path, cert_pem: &str, key_pem: &str) -> std::sync::Arc<rustls::ServerConfig> {
    let cert = write(dir, "server-cert.pem", cert_pem);
    let key = write(dir, "server-key.pem", key_pem);
    server_config(&cert, &key).unwrap()
}

fn dial_tls(policy: &TrustPolicy, name: &str) -> DialTls {
    DialTls::On {
        config: client_config(policy).unwrap(),
        server_name: rustls::pki_types::ServerName::try_from(name.to_owned()).unwrap(),
    }
}

fn verifying(
    ca_file: Option<PathBuf>,
    ca_path: Option<PathBuf>,
    verify_server_name: bool,
) -> TrustPolicy {
    TrustPolicy {
        verify_certificate: true,
        verify_server_name,
        ca_file,
        ca_path,
    }
}

/// Runs a TLS setup against a server certificate; the dialler's result.
async fn tls_setup(
    dir: &Path,
    cert_pem: &str,
    key_pem: &str,
    policy: &TrustPolicy,
    name: &str,
) -> Result<(), DialError> {
    let accept = AcceptTls::Available(server_tls(dir, cert_pem, key_pem));
    let (dialled, accepted) = run_pair(
        dial_tls(policy, name),
        accept,
        &AdmitAll::default(),
        &LinkConfig::default(),
        VERSION..=VERSION,
    )
    .await;

    match dialled {
        Ok(link) => {
            assert!(link.io.is_tls());
            assert!(accepted.unwrap().io.is_tls());
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// The dialler refused the certificate during the handshake.
fn assert_certificate_refused(result: Result<(), DialError>) {
    let Err(DialError::TlsHandshake(err)) = result else {
        panic!("expected a TLS handshake error, got {result:?}");
    };
    let inner = err
        .get_ref()
        .and_then(|e| e.downcast_ref::<rustls::Error>());
    assert!(
        matches!(inner, Some(rustls::Error::InvalidCertificate(_))),
        "got {err:?}"
    );
}

// Test 1.
#[tokio::test]
async fn plaintext_setup_succeeds() {
    let admission = AdmitAll::default();
    let (dialled, accepted) = plain(&admission).await;
    let (dialled, accepted) = (dialled.unwrap(), accepted.unwrap());

    assert_eq!(
        dialled.peer,
        PeerNode {
            machine_guid: PARENT_GUID.into(),
            hostname: "parent-host".into()
        }
    );
    assert_eq!(
        accepted.peer,
        PeerNode {
            machine_guid: CHILD_GUID.into(),
            hostname: "child-host".into()
        }
    );
    assert_eq!((dialled.version, accepted.version), (1, 1));
    assert_eq!(
        (dialled.direction, accepted.direction),
        (Direction::Dialled, Direction::Accepted)
    );
    assert!(!dialled.io.is_tls() && !accepted.io.is_tls());

    let asked = admission.asked.lock().unwrap().clone();
    let expected = vec![(
        CHILD_GUID.into(),
        "child-host".into(),
        KEY.into(),
        CLIENT_IP.into(),
    )];
    assert_eq!(asked, expected);
}

// The stream is positioned right after the answer on both sides.
#[tokio::test]
async fn stream_continues_after_the_answer() {
    let admission = AdmitAll::default();
    let (dialled, accepted) = plain(&admission).await;
    let (mut dialled, mut accepted) = (dialled.unwrap(), accepted.unwrap());

    dialled.io.write_all(b"ping").await.unwrap();
    let mut got = [0u8; 4];
    accepted.io.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"ping");
}

// Test 2.
#[tokio::test]
async fn tls_setup_succeeds_with_authority_in_ca_file() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new("test authority");
    let (cert, key) = ca.sign(&["localhost"]);
    let ca_file = write(dir.path(), "ca.pem", &ca.pem());

    let accept = AcceptTls::Required(server_tls(dir.path(), &cert, &key));
    let dial = dial_tls(&verifying(Some(ca_file), None, true), "localhost");
    let admission = AdmitAll::default();
    let (dialled, accepted) = run_pair(
        dial,
        accept,
        &admission,
        &LinkConfig::default(),
        VERSION..=VERSION,
    )
    .await;
    let (mut dialled, mut accepted) = (dialled.unwrap(), accepted.unwrap());

    assert!(dialled.io.is_tls() && accepted.io.is_tls());
    assert_eq!(dialled.peer.machine_guid, PARENT_GUID);
    assert_eq!(accepted.peer.machine_guid, CHILD_GUID);
    assert_eq!(admission.asked.lock().unwrap()[0].2, KEY);

    accepted.io.write_all(b"pong").await.unwrap();
    accepted.io.flush().await.unwrap();
    let mut got = [0u8; 4];
    dialled.io.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"pong");
}

// Test 3.
#[tokio::test]
async fn plaintext_where_tls_is_required_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new("test authority");
    let (cert, key) = ca.sign(&["localhost"]);

    let accept = AcceptTls::Required(server_tls(dir.path(), &cert, &key));
    let (dialled, accepted) = run_pair(
        DialTls::Off,
        accept,
        &AdmitAll::default(),
        &LinkConfig::default(),
        VERSION..=VERSION,
    )
    .await;

    assert!(
        matches!(accepted, Err(AcceptError::TlsRequired)),
        "{accepted:?}"
    );
    assert!(matches!(dialled, Err(DialError::Closed)), "{dialled:?}");
}

// Test 4.
#[tokio::test]
async fn tls_where_acceptor_has_no_certificate_fails() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new("test authority");
    let ca_file = write(dir.path(), "ca.pem", &ca.pem());

    let dial = dial_tls(&verifying(Some(ca_file), None, false), "localhost");
    let (dialled, accepted) = run_pair(
        dial,
        AcceptTls::None,
        &AdmitAll::default(),
        &LinkConfig::default(),
        VERSION..=VERSION,
    )
    .await;

    assert!(
        matches!(accepted, Err(AcceptError::TlsUnavailable)),
        "{accepted:?}"
    );
    assert!(
        matches!(dialled, Err(DialError::TlsHandshake(_))),
        "{dialled:?}"
    );
}

// Test 5: the acceptor gives up after eight bytes, without waiting for more.
#[tokio::test]
async fn wrong_opening_fails_after_eight_bytes() {
    let (mut d, a) = tcp_pair().await;
    d.write_all(b"GET / HT").await.unwrap();

    let accepted = accept_setup(
        a,
        CLIENT_IP,
        AcceptTls::None,
        &parent(),
        &AdmitAll::default(),
        &LinkConfig::default(),
    )
    .await;
    assert!(
        matches!(accepted, Err(AcceptError::WrongOpening { got }) if &got == b"GET / HT"),
        "{accepted:?}"
    );
    drop(d);
}

// Test 5: the opening reader and the TLS decision consume exactly eight
// bytes, so what follows is still there.
#[tokio::test]
async fn opening_and_tls_decision_read_nothing_more() {
    let (mut d, mut a) = tcp_pair().await;
    d.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
    assert!(matches!(
        read_opening(&mut a).await,
        Err(AcceptError::WrongOpening { .. })
    ));
    let mut rest = [0u8; 10];
    a.read_exact(&mut rest).await.unwrap();
    assert_eq!(&rest, b"TP/1.1\r\n\r\n");

    let (mut d, mut a) = tcp_pair().await;
    d.write_all(&OPENING).await.unwrap();
    d.write_all(&[0x16, 0x03, 0x01]).await.unwrap();
    read_opening(&mut a).await.unwrap();
    assert!(starts_tls(&a).await.unwrap());
    let mut rest = [0u8; 3];
    a.read_exact(&mut rest).await.unwrap();
    assert_eq!(rest, [0x16, 0x03, 0x01]);
}

// Test 6.
#[tokio::test]
async fn no_common_version_is_refused_with_the_range() {
    let (dialled, accepted) = run_pair(
        DialTls::Off,
        AcceptTls::None,
        &AdmitAll::default(),
        &LinkConfig::default(),
        2..=3,
    )
    .await;

    assert!(
        matches!(dialled, Err(DialError::NoCommonVersion { min: 1, max: 1 })),
        "{dialled:?}"
    );
    assert!(
        matches!(
            accepted,
            Err(AcceptError::NoCommonVersion { min: 2, max: 3 })
        ),
        "{accepted:?}"
    );
}

// Test 7.
#[tokio::test]
async fn admission_refusal_stays_on_the_acceptor_and_the_key_is_never_printed() {
    let (dialled, accepted) = run_pair(
        DialTls::Off,
        AcceptTls::None,
        &RefuseAll,
        &LinkConfig::default(),
        VERSION..=VERSION,
    )
    .await;

    assert!(
        matches!(dialled, Err(DialError::NotAdmitted)),
        "{dialled:?}"
    );
    let Err(AcceptError::NotAdmitted(refusal)) = &accepted else {
        panic!("expected NotAdmitted, got {accepted:?}");
    };
    assert_eq!(refusal.reason(), "api key disabled");

    let hello = pb::LinkHello {
        version_min: 1,
        version_max: 1,
        machine_guid: CHILD_GUID.into(),
        hostname: "child-host".into(),
        api_key: KEY.into(),
    };
    let key = ApiKey::new(KEY);
    let printed = [
        format!("{hello:?}"),
        format!("{key:?}"),
        format!("{key}"),
        format!("{:?}", dialled.unwrap_err()),
        format!("{:?}", accepted.unwrap_err()),
    ];
    for text in printed {
        assert!(!text.contains(KEY), "the key leaks in {text}");
    }
}

// Test 8.
#[tokio::test]
async fn silent_peer_after_the_opening_times_out() {
    let (mut d, a) = tcp_pair().await;
    d.write_all(&OPENING).await.unwrap();

    let config = LinkConfig {
        setup_timeout: Duration::from_millis(300),
        ..LinkConfig::default()
    };
    let started = Instant::now();
    let accepted = accept_setup(
        a,
        CLIENT_IP,
        AcceptTls::None,
        &parent(),
        &AdmitAll::default(),
        &config,
    )
    .await;
    let elapsed = started.elapsed();

    assert!(
        matches!(accepted, Err(AcceptError::Timeout(t)) if t == Duration::from_millis(300)),
        "{accepted:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(300) && elapsed < Duration::from_secs(2),
        "{elapsed:?}"
    );
    drop(d);
}

// Test 9: the verifier matrix.
#[tokio::test]
async fn verifier_refuses_an_unknown_authority() {
    let dir = tempfile::tempdir().unwrap();
    let (trusted, other) = (Authority::new("trusted"), Authority::new("other"));
    let (cert, key) = other.sign(&["localhost"]);
    let ca_file = write(dir.path(), "ca.pem", &trusted.pem());

    let policy = verifying(Some(ca_file), None, false);
    assert_certificate_refused(tls_setup(dir.path(), &cert, &key, &policy, "localhost").await);
}

#[tokio::test]
async fn verifier_accepts_a_certificate_signed_by_the_authority() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new("trusted");
    let (cert, key) = ca.sign(&["localhost"]);
    let ca_file = write(dir.path(), "ca.pem", &ca.pem());

    let policy = verifying(Some(ca_file), None, true);
    tls_setup(dir.path(), &cert, &key, &policy, "localhost")
        .await
        .unwrap();
}

#[tokio::test]
async fn verifier_accepts_an_authority_from_ca_path() {
    let dir = tempfile::tempdir().unwrap();
    let ca_dir = dir.path().join("certs");
    std::fs::create_dir(&ca_dir).unwrap();
    let ca = Authority::new("trusted");
    let (cert, key) = ca.sign(&["localhost"]);
    write(&ca_dir, "unrelated.txt", "not a certificate");
    write(&ca_dir, "trusted.pem", &ca.pem());

    let policy = verifying(None, Some(ca_dir), true);
    tls_setup(dir.path(), &cert, &key, &policy, "localhost")
        .await
        .unwrap();
}

#[tokio::test]
async fn verifier_accepts_a_self_signed_authority_only_when_configured() {
    let dir = tempfile::tempdir().unwrap();
    let (cert, key) = self_signed_authority(&["localhost"]);
    let other = Authority::new("other");

    let configured = write(dir.path(), "configured.pem", &cert);
    let policy = verifying(Some(configured.clone()), None, false);
    tls_setup(dir.path(), &cert, &key, &policy, "localhost")
        .await
        .unwrap();

    let policy = verifying(Some(configured), None, true);
    tls_setup(dir.path(), &cert, &key, &policy, "localhost")
        .await
        .unwrap();

    let unrelated = write(dir.path(), "unrelated.pem", &other.pem());
    let policy = verifying(Some(unrelated), None, false);
    assert_certificate_refused(tls_setup(dir.path(), &cert, &key, &policy, "localhost").await);
}

#[tokio::test]
async fn verifier_checks_the_name_only_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new("trusted");
    let (cert, key) = ca.sign(&["localhost"]);
    let ca_file = write(dir.path(), "ca.pem", &ca.pem());

    let lenient = verifying(Some(ca_file.clone()), None, false);
    tls_setup(dir.path(), &cert, &key, &lenient, "parent.invalid")
        .await
        .unwrap();

    let strict = verifying(Some(ca_file), None, true);
    assert_certificate_refused(tls_setup(dir.path(), &cert, &key, &strict, "parent.invalid").await);
}

#[tokio::test]
async fn verifier_off_accepts_an_unknown_authority() {
    let dir = tempfile::tempdir().unwrap();
    let other = Authority::new("other");
    let (cert, key) = other.sign(&["localhost"]);

    let policy = TrustPolicy {
        verify_certificate: false,
        verify_server_name: true,
        ca_file: None,
        ca_path: None,
    };
    tls_setup(dir.path(), &cert, &key, &policy, "parent.invalid")
        .await
        .unwrap();
}

// Test 10, on the acceptor.
#[tokio::test]
async fn oversized_hello_is_a_typed_error() {
    let (mut d, a) = tcp_pair().await;
    d.write_all(&OPENING).await.unwrap();
    d.write_all(&((MAX_SETUP_MESSAGE as u32) + 1).to_be_bytes())
        .await
        .unwrap();

    let accepted = accept_setup(
        a,
        CLIENT_IP,
        AcceptTls::None,
        &parent(),
        &AdmitAll::default(),
        &LinkConfig::default(),
    )
    .await;
    assert!(
        matches!(accepted, Err(AcceptError::MessageTooLarge { len: 65537 })),
        "{accepted:?}"
    );
    drop(d);
}

// Test 10, on the dialler.
#[tokio::test]
async fn oversized_answer_is_a_typed_error() {
    let (d, mut a) = tcp_pair().await;
    let far = async move {
        let mut opening = [0u8; 8];
        a.read_exact(&mut opening).await.unwrap();
        let len = a.read_u32().await.unwrap();
        let mut hello = vec![0u8; len as usize];
        a.read_exact(&mut hello).await.unwrap();
        a.write_all(&((MAX_SETUP_MESSAGE as u32) + 1).to_be_bytes())
            .await
            .unwrap();
        a
    };

    let (child, key, config) = (child(), ApiKey::new(KEY), LinkConfig::default());
    let (dialled, _a) = tokio::join!(dial_setup(d, DialTls::Off, &child, &key, &config), far);
    assert!(
        matches!(dialled, Err(DialError::MessageTooLarge { len: 65537 })),
        "{dialled:?}"
    );
}

// The serving side reads `grpc-timeout` as tonic does, so its own timer is
// never later than tonic's; a value that overflows a deadline is no timeout.
#[test]
fn grpc_timeout_is_read_as_tonic_reads_it() {
    let cases = [
        ("200m", Some(Duration::from_millis(200))),
        ("3S", Some(Duration::from_secs(3))),
        ("2M", Some(Duration::from_secs(120))),
        ("1H", Some(Duration::from_secs(3600))),
        ("7u", Some(Duration::from_micros(7))),
        ("9n", Some(Duration::from_nanos(9))),
        ("99999999H", Some(Duration::from_secs(99_999_999 * 3600))),
        ("123456789S", None),
        ("", None),
        ("m", None),
        ("10", None),
        ("10x", None),
        ("-1S", None),
    ];

    for (value, expected) in cases {
        let mut headers = tonic::codegen::http::HeaderMap::new();
        headers.insert("grpc-timeout", value.parse().unwrap());
        assert_eq!(crate::serve::grpc_timeout(&headers), expected, "{value:?}");
    }
    let none = tonic::codegen::http::HeaderMap::new();
    assert_eq!(crate::serve::grpc_timeout(&none), None);
}

// The value a manager's channel writes: the finest unit of at most eight
// digits, which the serving side reads back as written.
#[test]
fn grpc_timeout_is_written_as_tonic_writes_it() {
    let cases = [
        (Duration::from_nanos(9), "9n"),
        (Duration::from_millis(500), "500000u"),
        (Duration::from_secs(30), "30000000u"),
        (Duration::from_secs(3600), "3600000m"),
        (Duration::from_secs(200_000), "200000S"),
        (Duration::from_secs(99_999_999 * 60), "99999999M"),
        (Duration::MAX, "99999999H"),
    ];

    for (timeout, expected) in cases {
        let value = crate::call::grpc_timeout_value(timeout);
        assert_eq!(value, expected, "{timeout:?}");

        let mut headers = tonic::codegen::http::HeaderMap::new();
        headers.insert("grpc-timeout", value);
        let read = crate::serve::grpc_timeout(&headers).unwrap();
        // A time beyond the largest value is cut to it.
        if timeout != Duration::MAX {
            assert!(
                read <= timeout && timeout - read < Duration::from_secs(60),
                "{timeout:?}"
            );
        }
    }
}

/// Names the far side may not send, around a valid `machine_guid`:
/// (machine GUID, host name).
fn bad_names(machine_guid: &str) -> Vec<(String, String)> {
    vec![
        ("not-a-uuid".into(), "a-host".into()),
        (machine_guid.to_uppercase(), "a-host".into()),
        (format!("{{{machine_guid}}}"), "a-host".into()),
        (machine_guid.into(), "h".repeat(256)),
        (machine_guid.into(), "a\nhost".into()),
        (machine_guid.into(), "a\u{7f}host".into()),
    ]
}

// Test 36, the hello: the caller's admission is never asked.
#[tokio::test]
async fn bad_names_in_the_hello_are_not_admitted() {
    let (key, config) = (ApiKey::new(KEY), LinkConfig::default());
    let (parent, admit_all) = (parent(), AdmitAll::default());

    for (machine_guid, hostname) in bad_names(CHILD_GUID) {
        let node = LocalNode {
            machine_guid,
            hostname,
        };
        let admission = AdmitAll::default();
        let (d, a) = tcp_pair().await;
        let (dialled, accepted) = tokio::join!(
            dial_setup(d, DialTls::Off, &node, &key, &config),
            accept_setup(a, CLIENT_IP, AcceptTls::None, &parent, &admission, &config),
        );

        assert!(
            matches!(dialled, Err(DialError::NotAdmitted)),
            "{node:?}: {dialled:?}"
        );
        assert!(
            matches!(accepted, Err(AcceptError::NotAdmitted(_))),
            "{node:?}: {accepted:?}"
        );
        assert!(admission.asked.lock().unwrap().is_empty(), "{node:?}");
    }

    // At the limit of 255 bytes the name passes.
    let node = LocalNode {
        machine_guid: CHILD_GUID.into(),
        hostname: "h".repeat(255),
    };
    let (d, a) = tcp_pair().await;
    let (dialled, accepted) = tokio::join!(
        dial_setup(d, DialTls::Off, &node, &key, &config),
        accept_setup(a, CLIENT_IP, AcceptTls::None, &parent, &admit_all, &config),
    );
    dialled.unwrap();
    assert_eq!(accepted.unwrap().peer.hostname.len(), 255);
}

// Test 36, the answer.
#[tokio::test]
async fn bad_names_in_the_answer_are_an_invalid_answer() {
    let (key, config) = (ApiKey::new(KEY), LinkConfig::default());
    let (child, admit_all) = (child(), AdmitAll::default());

    for (machine_guid, hostname) in bad_names(PARENT_GUID) {
        let far = LocalNode {
            machine_guid,
            hostname,
        };
        let (d, a) = tcp_pair().await;
        let (dialled, _accepted) = tokio::join!(
            dial_setup(d, DialTls::Off, &child, &key, &config),
            accept_setup(a, CLIENT_IP, AcceptTls::None, &far, &admit_all, &config),
        );

        assert!(
            matches!(dialled, Err(DialError::InvalidAnswer(_))),
            "{far:?}: {dialled:?}"
        );
    }
}

// Test 38, the hello: a node that dials itself is not admitted.
#[tokio::test]
async fn hello_from_this_node_is_not_admitted() {
    let (key, config) = (ApiKey::new(KEY), LinkConfig::default());
    let parent = parent();
    let admission = AdmitAll::default();
    let (d, a) = tcp_pair().await;

    let (dialled, accepted) = tokio::join!(
        dial_setup(d, DialTls::Off, &parent, &key, &config),
        accept_setup(a, CLIENT_IP, AcceptTls::None, &parent, &admission, &config),
    );
    assert!(
        matches!(dialled, Err(DialError::NotAdmitted)),
        "{dialled:?}"
    );
    assert!(
        matches!(accepted, Err(AcceptError::NotAdmitted(_))),
        "{accepted:?}"
    );
    assert!(admission.asked.lock().unwrap().is_empty());
}

// Test 38, the answer: a far side that answers with the dialler's own
// machine GUID is an invalid answer.
#[tokio::test]
async fn answer_naming_this_node_is_invalid() {
    let (d, mut a) = tcp_pair().await;
    let far = async move {
        let mut opening = [0u8; 8];
        a.read_exact(&mut opening).await.unwrap();
        let len = a.read_u32().await.unwrap();
        let mut hello = vec![0u8; len as usize];
        a.read_exact(&mut hello).await.unwrap();

        let answer = pb::LinkAnswer {
            answer: Some(pb::link_answer::Answer::Accepted(pb::LinkAccepted {
                version: VERSION,
                machine_guid: CHILD_GUID.into(),
                hostname: "child-host".into(),
            })),
        };
        let encoded = prost::Message::encode_to_vec(&answer);
        a.write_u32(encoded.len() as u32).await.unwrap();
        a.write_all(&encoded).await.unwrap();
        a
    };

    let (child, key, config) = (child(), ApiKey::new(KEY), LinkConfig::default());
    let (dialled, _a) = tokio::join!(dial_setup(d, DialTls::Off, &child, &key, &config), far);
    assert!(
        matches!(dialled, Err(DialError::InvalidAnswer(_))),
        "{dialled:?}"
    );
}

// The busy answer: a refusal of that kind reaches the dialler as busy.
#[tokio::test]
async fn busy_refusal_reaches_the_dialler_as_busy() {
    struct Busy;

    impl Admission for Busy {
        async fn admit(&self, _: &str, _: &str, _: &ApiKey, _: &str) -> Result<(), Refusal> {
            Err(Refusal::busy("a link with this node is up"))
        }
    }

    let (key, config) = (ApiKey::new(KEY), LinkConfig::default());
    let (child, parent) = (child(), parent());
    let (d, a) = tcp_pair().await;
    let (dialled, accepted) = tokio::join!(
        dial_setup(d, DialTls::Off, &child, &key, &config),
        accept_setup(a, CLIENT_IP, AcceptTls::None, &parent, &Busy, &config),
    );

    assert!(matches!(dialled, Err(DialError::Busy)), "{dialled:?}");
    let Err(AcceptError::Busy(refusal)) = accepted else {
        panic!("expected Busy, got {accepted:?}");
    };
    assert_eq!(refusal.kind(), RefusalKind::Busy);
}
