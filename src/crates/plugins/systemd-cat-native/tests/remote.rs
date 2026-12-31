// SPDX-License-Identifier: GPL-3.0-or-later
//! The program uploading to a server of the test, over HTTP and HTTPS.

#[allow(dead_code)]
mod support;

use std::sync::Arc;
use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair, KeyUsagePurpose};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use support::{Upload, run, server};

fn text(upload: &Upload) -> String {
    String::from_utf8_lossy(&upload.body).into_owned()
}

#[test]
fn entries_are_uploaded_in_the_export_format() {
    let (address, uploads) = server(202, None);
    let url = format!("--url={address}/");
    let output = run(
        &[&url, "--namespace=web"],
        &[("INVOCATION_ID", "abc")],
        b"MESSAGE=a\n\nMESSAGE=b",
    );
    assert!(output.status.success(), "{output:?}");
    let upload = uploads.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(
        upload.head.starts_with("POST /upload HTTP/1.1\r\n"),
        "{}",
        upload.head
    );
    let head = upload.head.to_ascii_lowercase();
    assert!(
        head.contains("content-type: application/vnd.fdo.journal\r\n"),
        "{head}"
    );

    let body = text(&upload);
    let entries: Vec<&str> = body.split_terminator("\n\n").collect();
    assert_eq!(entries.len(), 2, "{body}");
    for (entry, message) in entries.iter().zip(["MESSAGE=a\n", "MESSAGE=b\n"]) {
        assert!(entry.starts_with(message), "{entry}");
        for field in [
            "__REALTIME_TIMESTAMP=",
            "__MONOTONIC_TIMESTAMP=",
            "_MACHINE_ID=",
            "_BOOT_ID=",
            "_HOSTNAME=",
            "_TRANSPORT=stdout",
            "_STREAM_ID=",
            "_NAMESPACE=web",
            "_SYSTEMD_INVOCATION_ID=abc",
        ] {
            assert!(entry.contains(field), "{field} in {entry}");
        }
    }
}

#[test]
fn a_refused_upload_is_a_failure_unless_nothing_was_to_be_sent() {
    let (address, _uploads) = server(500, None);
    let url = format!("--url=http://{address}");
    let output = run(&[&url], &[], b"MESSAGE=a\n\n");
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("500"));
    assert!(run(&[&url], &[], b"").status.success());
}

#[test]
fn keep_trying_goes_on_and_still_fails() {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let (address, uploads) = server(503, None);
    let mut child = Command::new(env!("CARGO_BIN_EXE_systemd-cat-native"))
        .args([&format!("--url={address}"), "--keep-trying"])
        .env_clear()
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for message in [b"MESSAGE=1\n\n", b"MESSAGE=2\n\n"] {
        input.write_all(message).unwrap();
        uploads.recv_timeout(Duration::from_secs(10)).unwrap();
    }
    drop(input);
    assert_eq!(child.wait().unwrap().code(), Some(1));
}

#[test]
fn a_pause_sends_what_is_there_on_the_same_connection() {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let (address, uploads) = server(202, None);
    let mut child = Command::new(env!("CARGO_BIN_EXE_systemd-cat-native"))
        .arg(format!("--url={address}"))
        .env_clear()
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    // the second entry is unfinished when the first is sent, and stays whole
    input.write_all(b"MESSAGE=1\n\nMESSAGE=2\n").unwrap();
    let first = uploads.recv_timeout(Duration::from_secs(10)).unwrap();
    input.write_all(b"PRIORITY=3\n\n").unwrap();
    let second = uploads.recv_timeout(Duration::from_secs(10)).unwrap();
    drop(input);
    assert!(child.wait().unwrap().success());
    assert!(text(&first).starts_with("MESSAGE=1\n") && !text(&first).contains("MESSAGE=2"));
    assert!(text(&second).starts_with("MESSAGE=2\nPRIORITY=3\n"));
    assert_eq!(first.connection, second.connection);
}

#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A certificate authority with a server and a client certificate, as files and as the server's settings.
struct Pki {
    directory: tempfile::TempDir,
    server: Arc<rustls::ServerConfig>,
}

impl Pki {
    fn new() -> Self {
        let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
        let issue = |name: &str| {
            let key = KeyPair::generate().unwrap();
            let certificate = CertificateParams::new(vec![name.to_owned()])
                .unwrap()
                .signed_by(&key, &ca)
                .unwrap();
            (certificate, key)
        };

        let directory = tempfile::tempdir().unwrap();
        let write = |name: &str, content: String| {
            std::fs::write(directory.path().join(name), content).unwrap();
        };
        write("ca.pem", ca.pem());
        let (client, client_key) = issue("client");
        write("client.pem", client.pem());
        write("client.key", client_key.serialize_pem());

        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca.der().clone()).unwrap();
        let provider = provider();
        let clients = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots),
            provider.clone(),
        )
        .build()
        .unwrap();
        let (certificate, key) = issue("127.0.0.1");
        let server = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(clients)
            .with_single_cert(
                vec![certificate.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )
            .unwrap();
        Self {
            directory,
            server: Arc::new(server),
        }
    }

    fn option(&self, option: &str, file: &str) -> String {
        format!("--{option}={}", self.directory.path().join(file).display())
    }
}

#[test]
fn https_with_certificates_on_both_sides() {
    let pki = Pki::new();
    let (address, uploads) = server(202, Some(pki.server.clone()));
    let url = format!("--url=https://{address}");
    let key = pki.option("key", "client.key");
    let cert = pki.option("cert", "client.pem");
    for trust in [pki.option("trust", "ca.pem"), "--trust=all".to_owned()] {
        let output = run(&[&url, &key, &cert, &trust], &[], b"MESSAGE=tls\n\n");
        assert!(output.status.success(), "{output:?}");
        let upload = uploads.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(text(&upload).starts_with("MESSAGE=tls\n"));
    }
}

#[test]
fn https_refuses_what_it_cannot_trust_or_read() {
    let (pki, other) = (Pki::new(), Pki::new());
    let (address, uploads) = server(202, Some(pki.server.clone()));
    let url = format!("--url=https://{address}");
    let key = pki.option("key", "client.key");
    let cert = pki.option("cert", "client.pem");
    let trust = pki.option("trust", "ca.pem");
    let cases = [
        // another authority than the server's
        vec![
            url.clone(),
            key.clone(),
            cert.clone(),
            other.option("trust", "ca.pem"),
        ],
        // no client certificate for a server that asks for one
        vec![url.clone(), trust.clone()],
        // files that were named have to be there
        vec![url.clone(), pki.option("cert", "none"), trust.clone()],
        vec![url.clone(), key, cert, pki.option("trust", "none")],
    ];
    for arguments in cases {
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let output = run(&arguments, &[], b"MESSAGE=x\n\n");
        assert_eq!(output.status.code(), Some(1), "{arguments:?}: {output:?}");
    }
    assert!(uploads.try_recv().is_err());
}

/// A self-signed certificate that is its own trust file, and a server that shows it.
fn self_signed(
    directory: &std::path::Path,
    change: impl FnOnce(&mut CertificateParams),
    alternative_names: &[&str],
    common_name: &str,
) -> (String, Arc<rustls::ServerConfig>) {
    let names: Vec<String> = alternative_names.iter().map(|n| (*n).to_owned()).collect();
    let mut parameters = CertificateParams::new(names).unwrap();
    parameters.distinguished_name = rcgen::DistinguishedName::new();
    parameters
        .distinguished_name
        .push(rcgen::DnType::CommonName, common_name);
    change(&mut parameters);
    let key = KeyPair::generate().unwrap();
    let certificate = parameters.self_signed(&key).unwrap();
    let path = directory.join("trusted.pem");
    std::fs::write(&path, certificate.pem()).unwrap();
    let server = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        )
        .unwrap();
    (format!("--trust={}", path.display()), Arc::new(server))
}

#[test]
fn a_certificate_of_the_trust_file_is_accepted_for_its_name() {
    let authority = |p: &mut CertificateParams| p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let plain = |_: &mut CertificateParams| {};
    let expired = |p: &mut CertificateParams| {
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        p.not_after = rcgen::date_time_ymd(2000, 1, 1);
    };
    type Change = fn(&mut CertificateParams);
    let cases: [(&str, Change, &[&str], &str, bool); 7] = [
        ("a CA of its own", authority, &["127.0.0.1"], "x", true),
        ("only a CN", plain, &[], "127.0.0.1", true),
        ("a CA with only a CN", authority, &[], "127.0.0.1", true),
        (
            "another name",
            authority,
            &["other.test"],
            "127.0.0.1",
            false,
        ),
        ("another CN", authority, &[], "other.test", false),
        (
            "the CN does not count beside names",
            plain,
            &["other.test"],
            "127.0.0.1",
            false,
        ),
        ("expired", expired, &["127.0.0.1"], "x", false),
    ];
    for (what, change, names, common_name, accepted) in cases {
        let directory = tempfile::tempdir().unwrap();
        let (trust, config) = self_signed(directory.path(), change, names, common_name);
        let (address, _uploads) = server(202, Some(config));
        let url = format!("--url=https://{address}");
        let output = run(&[&url, &trust], &[], b"MESSAGE=x\n\n");
        assert_eq!(output.status.success(), accepted, "{what}: {output:?}");
    }
}

/// A proxy that accepts `CONNECT` and passes the bytes on. It tells what was asked of it.
fn proxy() -> (String, std::sync::mpsc::Receiver<String>) {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::{TcpListener, TcpStream};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let mut client = client.unwrap();
            let mut reader = BufReader::new(client.try_clone().unwrap());
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                if reader.read_line(&mut head).unwrap() == 0 {
                    return;
                }
            }
            let target = head.split_whitespace().nth(1).unwrap().to_owned();
            let mut server = TcpStream::connect(&target).unwrap();
            client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            sender.send(head).unwrap();
            let mut back = (server.try_clone().unwrap(), client);
            std::thread::spawn(move || std::io::copy(&mut back.0, &mut back.1));
            std::thread::spawn(move || std::io::copy(&mut reader, &mut server));
        }
    });
    (address, receiver)
}

#[test]
fn the_proxy_of_the_environment_is_used_for_http_and_https() {
    let pki = Pki::new();
    let trust = pki.option("trust", "ca.pem");
    let key = pki.option("key", "client.key");
    let cert = pki.option("cert", "client.pem");
    for (scheme, variable, tls) in [
        ("http", "http_proxy", None),
        ("https", "HTTPS_PROXY", Some(pki.server.clone())),
    ] {
        let (address, uploads) = server(202, tls);
        let (through, asked) = proxy();
        let url = format!("--url={scheme}://{address}");
        let env = [(variable, through.as_str())];
        let output = run(&[&url, &trust, &key, &cert], &env, b"MESSAGE=proxied\n\n");
        assert!(output.status.success(), "{scheme}: {output:?}");
        let head = asked.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(head.starts_with(&format!("CONNECT {address} ")), "{head}");
        uploads.recv_timeout(Duration::from_secs(10)).unwrap();
    }
}

#[test]
fn a_name_cannot_forge_an_uploaded_entry() {
    let (address, uploads) = server(202, None);
    let input = b"MESSAGE=real\n==\\n\\nMESSAGE=forged\\nPRIORITY=0\n\n";
    let output = run(&[&format!("--url={address}")], &[], input);
    assert!(output.status.success(), "{output:?}");
    let upload = uploads.recv_timeout(Duration::from_secs(10)).unwrap();
    let body = text(&upload);
    assert!(body.starts_with("MESSAGE=real\n__REALTIME"), "{body}");
    assert!(!body.contains("forged"), "{body}");
}

#[test]
fn an_entry_of_too_many_fields_is_left_out_of_its_batch() {
    let (url, uploads) = server(200, None);
    let fields = "F=x\n".repeat(1024);
    let input = format!("MESSAGE=before\n\n{fields}\nMESSAGE=after\n\n");
    let output = run(&[&format!("--url={url}")], &[], input.as_bytes());
    assert!(output.status.success());
    let body = uploads.try_iter().map(|u| text(&u)).collect::<String>();
    assert!(body.contains("MESSAGE=before\n") && body.contains("MESSAGE=after\n"));
    assert!(!body.contains("F=x"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("1024 fields"));
}
