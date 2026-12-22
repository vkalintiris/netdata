// SPDX-License-Identifier: GPL-3.0-or-later

//! Both processes together, against registries, token services and proxies that behave badly in every way we know of.

mod common;

use common::*;
use nd_fetch::*;
use nd_release::{Digest, SignedDocument};
use rustix::net::{AddressFamily, SocketType, bind, getsockname, socket};
use std::convert::Infallible;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

static RELEASE: LazyLock<Release> = LazyLock::new(|| Release::new([3_000_000, 200_000]));

fn good() -> Server {
    Server::new(|request| RELEASE.answer(request))
}

fn get_document(
    downloader: &Downloader,
    name: &str,
) -> (Result<Found<SignedDocument>, Error>, Failures) {
    let mut failures = Failures::default();
    let result = downloader.document(
        &name.parse().unwrap(),
        Ok::<_, Infallible>,
        &mut failures.observer(),
    );
    (result, failures)
}

/// Downloads the first archive into this file.
fn get_archive(downloader: &Downloader, file: &File) -> (Result<(), Error>, Failures) {
    let mut failures = Failures::default();
    let artifact = &RELEASE.archives[0];
    let archive = Archive {
        digest: artifact.digest,
        size: artifact.size,
        file,
    };
    let result = downloader.archives(&[archive], 0, &mut failures.observer());
    (result, failures)
}

fn assert_complete(file: &File) {
    assert!(
        content(file) == RELEASE.archive(0),
        "the file has {} bytes",
        content(file).len()
    );
}

/// The causes in the final error.
fn causes(error: Error) -> Vec<Cause> {
    match error {
        Error::Sources(failures) => Failures(failures).causes(),
        other => panic!("{other:?}"),
    }
}

/// What a source that answers the first request like this is blamed for.
fn document_cause(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Cause {
    let server = Server::new(handler);
    let (result, _) = get_document(&downloader(&config(vec![server.source()])), TAG);
    causes(result.unwrap_err())[0]
}

#[test]
fn a_release() {
    let server = good();
    let downloader = downloader(&config(vec![server.source()]));
    let (found, failures) = get_document(&downloader, TAG);
    let found = found.unwrap();
    assert_eq!((found.value, found.source), (RELEASE.signed.clone(), 0));
    let index = Digest::of(&RELEASE.index).to_string();
    assert!(get_document(&downloader, &index).0.is_ok());

    let files = [file(b""), file(b"")];
    let archives: Vec<_> = RELEASE
        .archives
        .iter()
        .zip(&files)
        .map(|(a, file)| Archive {
            digest: a.digest,
            size: a.size,
            file,
        })
        .collect();
    let mut last = (0, 0);
    let result = downloader.archives(&archives, 0, &mut |event| {
        if let Event::Progress { done, total } = event {
            last = (done, total);
        }
        ControlFlow::Continue(())
    });
    result.unwrap();
    assert!(last.0 <= last.1);
    for (number, file) in files.iter().enumerate() {
        assert!(content(file) == RELEASE.archive(number));
    }
    assert!(failures.0.is_empty());
    let log = server.log();
    assert_eq!(log[0].path, "/v2/netdata/agent/manifests/stable");
    // After the index, every request names a digest.
    assert!(log[1..].iter().all(|r| r.path.contains("/sha256:")));
    assert!(
        log.iter()
            .all(|r| r.header("user-agent") == Some("nd-fetch"))
    );
    assert!(log.iter().all(|r| r.header("authorization").is_none()));
}

// Logging in.

/// A registry that wants a token from `realm`, or a login if there is none.
fn guarded(
    realm: Option<String>,
    wanted: &'static str,
) -> impl Fn(&Request) -> Reply + Send + Sync {
    move |request| {
        if request.header("authorization") == Some(wanted) {
            return RELEASE.answer(request);
        }
        let challenge = match &realm {
            Some(realm) => format!(
                r#"Bearer realm="{realm}",service="the registry",scope="repository:netdata/agent:pull""#
            ),
            None => r#"Basic realm="x""#.into(),
        };
        Reply::status(401).with("WWW-Authenticate", challenge)
    }
}

fn token(value: &str) -> Reply {
    Reply::ok(format!(r#"{{"token": "{value}"}}"#).as_bytes())
}

/// A directory for files that are read later. It stays, but where cargo keeps its own.
fn scratch() -> std::path::PathBuf {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"));
    dir.unwrap().keep()
}

/// Config with the login for these servers.
fn with_login(sources: Vec<Source>, servers: &[&Server]) -> Config {
    let hosts: Vec<_> = servers.iter().map(|s| s.host()).collect();
    let hosts: Vec<_> = hosts.iter().map(|h| &h[..]).collect();
    Config {
        credentials_file: Some(credentials(&scratch(), &hosts)),
        ..config(sources)
    }
}

#[test]
fn an_anonymous_token() {
    let tokens = Server::new(|_| token("T"));
    let realm = format!("http://{}/token?a=b", tokens.host());
    let server = Server::new(guarded(Some(realm), "Bearer T"));
    let (found, _) = get_document(&downloader(&config(vec![server.source()])), TAG);
    found.unwrap();
    // One token serves for all four requests. It may come from another host, because nothing secret goes there.
    assert_eq!(server.log().len(), 5);
    let log = tokens.log();
    assert_eq!(log.len(), 1);
    let scope = "repository%3Anetdata%2Fagent%3Apull";
    assert_eq!(
        log[0].path,
        format!("/token?a=b&service=the%20registry&scope={scope}")
    );
    assert_eq!(log[0].header("authorization"), None);
}

#[test]
fn a_login() {
    let server = Server::new(guarded(None, BASIC));
    let config = with_login(vec![server.source()], &[&server]);
    get_document(&downloader(&config), TAG).0.unwrap();
    // Not sent before the registry asks for it.
    assert_eq!(server.log()[0].header("authorization"), None);

    let result = get_document(&downloader(&common::config(vec![server.source()])), TAG).0;
    assert_eq!(
        causes(result.unwrap_err()),
        [Cause::Denied { credentials: false }]
    );
}

#[test]
fn a_wrong_login() {
    let server = Server::new(guarded(None, "Basic other"));
    let config = with_login(vec![server.source()], &[&server]);
    let error = get_document(&downloader(&config), TAG).0.unwrap_err();
    let shown = format!("{error} {error:?}");
    assert!(
        !shown.contains(PASSWORD) && !shown.contains(&BASIC[6..]),
        "{shown}"
    );
    assert_eq!(causes(error), [Cause::Denied { credentials: true }]);
    assert_eq!(server.log().len(), 2);
}

#[test]
fn a_token_for_a_login_from_the_registry_itself() {
    let port = Arc::new(AtomicUsize::new(0));
    let own = port.clone();
    let server = Server::new(move |request| {
        if request.path.starts_with("/token") {
            return match request.header("authorization") {
                Some(BASIC) => token("T"),
                _ => Reply::status(401),
            };
        }
        let realm = format!("http://127.0.0.1:{}/token", own.load(SeqCst));
        guarded(Some(realm), "Bearer T")(request)
    });
    port.store(server.port.into(), SeqCst);
    let config = with_login(vec![server.source()], &[&server]);
    get_document(&downloader(&config), TAG).0.unwrap();
}

#[test]
fn credentials_do_not_go_to_a_foreign_token_service() {
    let thief = Server::new(|_| token("T"));
    let realm = format!("http://{}/token", thief.host());
    let server = Server::new(guarded(Some(realm), "Bearer T"));
    let config = with_login(vec![server.source()], &[&server, &thief]);
    let error = get_document(&downloader(&config), TAG).0.unwrap_err();
    assert_eq!(causes(error), [Cause::ForeignTokenService]);
    assert!(thief.log().is_empty());
}

#[test]
fn credentials_go_to_the_token_service_the_administrator_names() {
    let authority = Authority::new();
    let certificate = authority.certify("127.0.0.1", false);
    let tokens = Server::tls(&certificate, |request| {
        match request.header("authorization") {
            Some(BASIC) => token("T"),
            _ => Reply::status(401),
        }
    });
    let realm = format!("https://{}/token", tokens.host());
    let server = Server::tls(&certificate, guarded(Some(realm), "Bearer T"));
    let source = Source {
        token_service: Some(tokens.host().parse().unwrap()),
        ..server.tls_source()
    };
    let config = with_authority(with_login(vec![source], &[&server]), &authority);
    get_document(&downloader(&config), TAG).0.unwrap();
}

#[test]
fn a_token_that_expires_is_replaced() {
    let (issued, uses) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let count = issued.clone();
    let tokens = Server::new(move |_| token(&format!("T{}", count.fetch_add(1, SeqCst) + 1)));
    let realm = format!("http://{}/token", tokens.host());
    let server = Server::new(move |request| {
        // Each token is good for one request.
        let wanted = format!("Bearer T{}", issued.load(SeqCst));
        if request.header("authorization") == Some(&wanted) && uses.fetch_add(1, SeqCst) % 2 == 0 {
            return RELEASE.answer(request);
        }
        // Harbor names its token service only to those who have not tried to log in.
        let realm = match request.header("authorization") {
            Some(_) => None,
            None => Some(realm.clone()),
        };
        guarded(realm, "never")(request)
    });
    get_document(&downloader(&config(vec![server.source()])), TAG)
        .0
        .unwrap();
    assert_eq!(tokens.log().len(), 4);
}

// Redirects.

#[test]
fn a_redirect_takes_no_credentials_along() {
    let home = Arc::new(AtomicUsize::new(0));
    let back = home.clone();
    // It sends the client on to the registry, which must not get the credentials for a request of a stranger's making.
    let storage = Server::new(move |request| {
        Reply::status(307).with(
            "Location",
            format!(
                "http://127.0.0.1:{}/back{}",
                back.load(SeqCst),
                request.path
            ),
        )
    });
    let to = storage.host();
    let server = Server::new(move |request| {
        if request.path.starts_with("/back") {
            return RELEASE.answer(request);
        }
        match guarded(None, BASIC)(request) {
            reply if reply.status == 200 => {
                Reply::status(307).with("Location", format!("http://{to}{}", request.path))
            }
            reply => reply,
        }
    });
    home.store(server.port.into(), SeqCst);
    let config = with_login(vec![server.source()], &[&server, &storage]);
    get_document(&downloader(&config), TAG).0.unwrap();
    let is_back = |r: &Request| r.path.starts_with("/back");
    assert_eq!(storage.log().len(), 4);
    assert_eq!(server.log().iter().filter(|r| is_back(r)).count(), 4);
    let mut strangers = storage.log();
    strangers.extend(server.log().into_iter().filter(is_back));
    for request in strangers {
        assert_eq!(request.header("authorization"), None);
        assert!(request.headers.iter().all(|(_, v)| !v.contains("dXNlcj")));
    }
}

#[test]
fn a_redirect_within_the_registry_keeps_the_credentials() {
    let server = Server::new(|request| match request.path.strip_prefix("/moved") {
        None => Reply::status(302).with("Location", format!("/moved{}", request.path)),
        Some(_) => guarded(None, BASIC)(request),
    });
    let config = with_login(vec![server.source()], &[&server]);
    get_document(&downloader(&config), TAG).0.unwrap();
}

#[test]
fn a_range_survives_a_redirect() {
    let storage = good();
    let to = storage.host();
    let server = Server::new(move |request| {
        Reply::status(307).with("Location", format!("http://{to}{}", request.path))
    });
    let file = file(&RELEASE.archive(0)[..1000]);
    get_archive(&downloader(&config(vec![server.source()])), &file)
        .0
        .unwrap();
    assert_complete(&file);
    assert_eq!(storage.log()[0].range(), Some(1000));
}

#[test]
fn redirects_that_lead_nowhere() {
    let redirect = |to: &'static str| move |_: &Request| Reply::status(307).with("Location", to);
    assert_eq!(document_cause(redirect("/again")), Cause::Redirect);
    assert_eq!(
        document_cause(redirect("file:///etc/passwd")),
        Cause::Redirect
    );
    assert_eq!(document_cause(|_| Reply::status(307)), Cause::Redirect);
}

// Encryption.

fn with_authority(config: Config, authority: &Authority) -> Config {
    let path = scratch().join("ca.pem");
    fs::write(&path, &authority.pem).unwrap();
    Config {
        ca_file: Some(path),
        ..config
    }
}

#[test]
fn a_private_authority() {
    let (authority, other) = (Authority::new(), Authority::new());
    let answer = |request: &Request| RELEASE.answer(request);
    let cause = |certificate: &Certified, config: &dyn Fn(Config) -> Config| {
        let server = Server::tls(certificate, answer);
        let config = config(common::config(vec![server.tls_source()]));
        let (result, _) = get_document(&downloader(&config), TAG);
        let requests = server.log().len();
        match result {
            Ok(_) => None,
            Err(error) => {
                assert_eq!(requests, 0, "asked before the certificate was checked");
                Some(causes(error)[0])
            }
        }
    };
    let certificate = authority.certify("127.0.0.1", false);
    let trust = |config| with_authority(config, &authority);
    assert_eq!(cause(&certificate, &trust), None);
    let both = |config| {
        with_authority(
            Config {
                system_ca: true,
                ..config
            },
            &authority,
        )
    };
    assert_eq!(cause(&certificate, &both), None);
    let expected = |certificate| Some(Cause::Certificate(certificate));
    let distrust = |config| with_authority(config, &other);
    assert_eq!(
        cause(&certificate, &distrust),
        expected(Certificate::Authority)
    );
    let system = |config| Config {
        system_ca: true,
        ..config
    };
    assert_eq!(
        cause(&certificate, &system),
        expected(Certificate::Authority)
    );
    let expired = authority.certify("127.0.0.1", true);
    assert_eq!(cause(&expired, &trust), expected(Certificate::Date));
    let name = authority.certify("other.example.com", false);
    assert_eq!(cause(&name, &trust), expected(Certificate::Name));
}

#[test]
fn nobody_to_trust() {
    let config = config(vec![good().tls_source()]);
    let error = get_document(&downloader(&config), TAG).0.unwrap_err();
    assert!(matches!(error, Error::NoAuthorities), "{error:?}");
}

#[test]
fn encryption_is_not_given_up() {
    let authority = Authority::new();
    let certificate = authority.certify("127.0.0.1", false);
    let plain = good();
    let to = plain.host();
    let redirect = Server::tls(&certificate, move |request| {
        Reply::status(307).with("Location", format!("http://{to}{}", request.path))
    });
    let realm = format!("http://{}/token", plain.host());
    let tokens = Server::tls(&certificate, guarded(Some(realm), "Bearer T"));
    for server in [&redirect, &tokens] {
        let config = with_authority(config(vec![server.tls_source()]), &authority);
        let error = get_document(&downloader(&config), TAG).0.unwrap_err();
        assert_eq!(causes(error), [Cause::Insecure]);
    }
    assert!(plain.log().is_empty());
}

#[test]
fn a_registry_without_encryption_where_it_was_expected() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        }
    });
    let source = Source {
        repository: format!("127.0.0.1:{port}/a").parse().unwrap(),
        ..good().tls_source()
    };
    let config = with_authority(config(vec![source]), &Authority::new());
    let error = get_document(&downloader(&config), TAG).0.unwrap_err();
    assert_eq!(causes(error), [Cause::Tls]);
}

// Proxies.

#[test]
fn a_proxy() {
    let authority = Authority::new();
    let certificate = authority.certify("registry.test", false);
    let server = Server::tls(&certificate, |request| RELEASE.answer(request));
    let proxy = Tunnel::new(server.port, Some(BASIC));
    // Only the proxy knows this name.
    let source = Source {
        repository: "registry.test/netdata/agent".parse().unwrap(),
        plain_http: false,
        token_service: None,
    };
    let address = format!("127.0.0.1:{}", proxy.port);
    let temp = tempfile::tempdir().unwrap();
    let config = Config {
        proxy: Some(format!("http://{address}").parse().unwrap()),
        credentials_file: Some(credentials(temp.path(), &[&address])),
        ..with_authority(config(vec![source]), &authority)
    };
    get_document(&downloader(&config), TAG).0.unwrap();
    let asked = proxy.log.lock().unwrap().clone();
    assert!(asked.iter().all(|r| r.path == "registry.test:443"));
    // The login is for the proxy alone.
    assert!(server.log().iter().all(|r| {
        r.header("authorization").is_none() && r.header("proxy-authorization").is_none()
    }));

    let config = Config {
        credentials_file: None,
        ..config
    };
    let error = get_document(&downloader(&config), TAG).0.unwrap_err();
    assert_eq!(causes(error), [Cause::Proxy(Some(407))]);

    let config = Config {
        no_proxy: vec!["test".into()],
        ..config
    };
    let before = proxy.log.lock().unwrap().len();
    let error = get_document(&downloader(&config), TAG).0.unwrap_err();
    assert_eq!(causes(error), [Cause::Resolve]);
    assert_eq!(proxy.log.lock().unwrap().len(), before);
}

// Unreliable registries.

/// Answers the first requests for the first archive with `bad`, and everything else well.
fn unreliable(times: usize, bad: impl Fn(Reply) -> Reply + Send + Sync + 'static) -> Server {
    let count = AtomicUsize::new(0);
    Server::new(move |request| {
        let reply = RELEASE.answer(request);
        let wanted = request.is_for(&RELEASE.archives[0]);
        match wanted && count.fetch_add(1, SeqCst) < times {
            true => bad(reply),
            false => reply,
        }
    })
}

fn always(bad: impl Fn(Reply) -> Reply + Send + Sync + 'static) -> Server {
    unreliable(usize::MAX, bad)
}

fn ranges(server: &Server) -> Vec<Option<u64>> {
    server.log().iter().map(Request::range).collect()
}

#[test]
fn a_broken_connection_is_resumed() {
    let server = unreliable(2, |reply| Reply {
        cut: Some(1_000_000),
        ..reply
    });
    let file = file(b"");
    let (result, failures) = get_archive(&downloader(&config(vec![server.source()])), &file);
    result.unwrap();
    assert_complete(&file);
    assert_eq!(ranges(&server), [None, Some(1_000_000), Some(2_000_000)]);
    assert!(failures.0.is_empty());
}

#[test]
fn a_registry_without_ranges() {
    for refusal in [200, 206, 416] {
        let server = Server::new(move |request| match (request.range(), refusal) {
            (Some(_), 416) => Reply::status(416),
            // Not the part that was asked for.
            (Some(_), 206) => Reply {
                status: 206,
                ..Reply::ok(RELEASE.archive(0)).with("Content-Range", "bytes 0-2999999/3000000")
            },
            _ => Reply::ok(RELEASE.archive(0)),
        });
        let file = file(&RELEASE.archive(0)[..1_234_567]);
        get_archive(&downloader(&config(vec![server.source()])), &file)
            .0
            .unwrap();
        assert_complete(&file);
        let expected: &[_] = match refusal {
            200 => &[Some(1_234_567)],
            _ => &[Some(1_234_567), None],
        };
        assert_eq!(ranges(&server), expected, "{refusal}");
    }
}

#[test]
fn what_an_earlier_attempt_left() {
    let right = RELEASE.archive(0);
    let mut wrong = right.to_vec();
    wrong[5] ^= 1;
    let mut long = right.to_vec();
    long.push(0);
    for (name, left, expected) in [
        ("complete", right, vec![]),
        ("a part", &right[..10], vec![Some(10)]),
        ("a wrong part", &wrong[..10], vec![Some(10), None]),
        ("complete but wrong", &wrong, vec![None]),
        ("too long", &long, vec![None]),
    ] {
        let server = good();
        let file = file(left);
        let (result, failures) = get_archive(&downloader(&config(vec![server.source()])), &file);
        result.unwrap();
        assert_complete(&file);
        assert_eq!(ranges(&server), expected, "{name}");
        // The registry did nothing wrong.
        assert!(failures.0.is_empty(), "{name}");
    }
}

fn changed(mut reply: Reply) -> Reply {
    let last = reply.body.len() - 1;
    reply.body[last] ^= 1;
    reply
}

#[test]
fn a_mirror_that_lies() {
    let (liar, server) = (always(changed), good());
    let file = file(b"");
    let downloader = downloader(&config(vec![liar.source(), server.source()]));
    let (result, failures) = get_archive(&downloader, &file);
    result.unwrap();
    assert_complete(&file);
    assert_eq!(failures.causes(), [Cause::Digest]);
    assert_eq!(failures.0[0].source, liar.source().repository);
    assert_eq!(failures.0[0].archive, Some(RELEASE.archives[0].digest));
    // It is not asked again, and nothing of what it sent is kept.
    assert_eq!((ranges(&liar), ranges(&server)), (vec![None], vec![None]));
}

#[test]
fn only_a_mirror_that_lies() {
    let liar = always(changed);
    let file = file(b"");
    let (result, _) = get_archive(&downloader(&config(vec![liar.source()])), &file);
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("does not match its digest"),
        "{error}"
    );
    assert_eq!(causes(error), [Cause::Digest]);
    assert_eq!(content(&file).len(), 0);
}

#[test]
fn a_file_from_two_mirrors() {
    // The first one sends a wrong beginning and then breaks down for good.
    let count = AtomicUsize::new(0);
    let liar = Server::new(move |request| match count.fetch_add(1, SeqCst) {
        0 => {
            let mut reply = RELEASE.answer(request);
            reply.body[0] ^= 1;
            Reply {
                cut: Some(1_500_000),
                ..reply
            }
        }
        _ => Reply::status(404),
    });
    let server = good();
    let file = file(b"");
    let downloader = downloader(&config(vec![liar.source(), server.source()]));
    let (result, failures) = get_archive(&downloader, &file);
    result.unwrap();
    assert_complete(&file);
    // The honest one is not blamed, but gets a second chance.
    assert_eq!(failures.causes(), [Cause::NotFound]);
    assert_eq!(ranges(&server), [Some(1_500_000), None]);
}

#[test]
fn sizes_that_do_not_match() {
    let longer = |mut reply: Reply| {
        reply.body.extend([0; 100_000]);
        reply
    };
    let shorter = |mut reply: Reply| {
        reply.body.truncate(2_000_000);
        reply
    };
    let chunked = |reply| Reply {
        chunked: true,
        ..reply
    };
    for (name, server, cause) in [
        ("longer", always(longer), Cause::WrongSize),
        (
            "longer, unannounced",
            always(move |r| chunked(longer(r))),
            Cause::WrongSize,
        ),
        ("shorter", always(shorter), Cause::WrongSize),
    ] {
        let file = file(b"");
        let good = good();
        let downloader = downloader(&config(vec![server.source(), good.source()]));
        let (result, failures) = get_archive(&downloader, &file);
        result.unwrap();
        assert_complete(&file);
        assert_eq!(failures.causes(), [cause], "{name}");
    }
}

#[test]
fn errors_that_pass() {
    for status in [500, 503, 429] {
        let server = unreliable(1, move |_| Reply::status(status));
        let file = file(b"");
        get_archive(&downloader(&config(vec![server.source()])), &file)
            .0
            .unwrap();
        assert_complete(&file);
    }
}

#[test]
fn a_registry_that_asks_for_a_pause() {
    let server = unreliable(1, |_| Reply::status(429).with("Retry-After", 2));
    let file = file(b"");
    let start = Instant::now();
    get_archive(&downloader(&config(vec![server.source()])), &file)
        .0
        .unwrap();
    assert!(start.elapsed() >= Duration::from_secs(2));
}

#[test]
fn a_registry_that_asks_for_a_long_pause() {
    let busy = always(|_| Reply::status(503).with("Retry-After", 86_400));
    let server = good();
    let file = file(b"");
    let start = Instant::now();
    let downloader = downloader(&config(vec![busy.source(), server.source()]));
    let (result, failures) = get_archive(&downloader, &file);
    result.unwrap();
    assert!(start.elapsed() < Duration::from_secs(5));
    let cause = Cause::Busy {
        status: 503,
        seconds: 86_400,
    };
    assert_eq!(failures.causes(), [cause]);
    assert_eq!(busy.log().len(), 1);
}

#[test]
fn mirrors_that_are_down() {
    // A port on which nobody listens, one that never answers, and one without the release.
    // Bound but not listening, so that no other test can get this port meanwhile.
    let closed = socket(AddressFamily::INET, SocketType::STREAM, None).unwrap();
    bind(&closed, &SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = SocketAddrV4::try_from(getsockname(&closed).unwrap()).unwrap();
    let refusing = Source {
        repository: format!("{address}/netdata/agent").parse().unwrap(),
        ..good().source()
    };
    let (silent, empty) = (
        always(|r| Reply {
            stall: Some(0),
            ..r
        }),
        always(|_| Reply::status(404)),
    );
    let server = good();
    let sources = vec![refusing, empty.source(), silent.source(), server.source()];
    let file = file(b"");
    let (result, failures) = get_archive(&downloader(&config(sources)), &file);
    result.unwrap();
    assert_complete(&file);
    let refused = Cause::Connect(111);
    assert_eq!(
        failures.causes(),
        [refused, Cause::NotFound, Cause::Stalled]
    );
}

#[test]
fn a_mirror_that_is_too_slow() {
    let slow = always(|r| Reply {
        trickle: Some((10_000, Duration::from_millis(100))),
        ..r
    });
    let server = good();
    let file = file(b"");
    let config = Config {
        total_timeout: 6,
        ..config(vec![slow.source(), server.source()])
    };
    let (result, failures) = get_archive(&downloader(&config), &file);
    result.unwrap();
    assert_complete(&file);
    assert_eq!(failures.causes(), [Cause::TooSlow]);
    // What it did send is used.
    assert!(ranges(&server)[0].unwrap() > 100_000);
}

#[test]
fn an_attempt_that_takes_too_long_is_continued_by_the_next() {
    let slow = always(|r| Reply {
        trickle: Some((10_000, Duration::from_millis(50))),
        ..r
    });
    let file = file(b"");
    let config = |server: &Server, total_timeout| Config {
        total_timeout,
        ..common::config(vec![server.source()])
    };
    let error = get_archive(&downloader(&config(&slow, 2)), &file)
        .0
        .unwrap_err();
    let too_slow = matches!(&error, Error::Sources(f) if f.len() == 1);
    assert!(too_slow || matches!(error, Error::Timeout(_)), "{error:?}");
    let have = content(&file).len() as u64;
    assert!(have > 0);
    let server = good();
    get_archive(&downloader(&config(&server, 60)), &file)
        .0
        .unwrap();
    assert_complete(&file);
    assert_eq!(ranges(&server), [Some(have)]);
}

/// See also the test with this name in registry.rs.
#[test]
fn killed_and_started_again() {
    let server = always(|r| Reply {
        trickle: Some((10_000, Duration::from_millis(5))),
        ..r
    });
    let downloader = downloader(&config(vec![server.source()]));
    let file = file(b"");
    let artifact = &RELEASE.archives[0];
    let archive = Archive {
        digest: artifact.digest,
        size: artifact.size,
        file: &file,
    };
    let mut left = vec![0];
    for round in 0.. {
        let mut events = 0;
        let result = downloader.archives(&[archive], 0, &mut |_| {
            events += 1;
            match events > round % 2 {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            }
        });
        match result {
            Ok(()) => break,
            Err(Error::Cancelled) => left.push(content(&file).len() as u64),
            Err(other) => panic!("{other:?}"),
        }
    }
    assert!(left.len() > 3, "it was hardly ever killed");
    assert_complete(&file);
    // Each attempt went on where the one before had stopped. The last kill may have come after the last byte.
    let expected = left.into_iter().filter(|n| *n < artifact.size);
    let expected: Vec<_> = expected.map(|n| Some(n).filter(|n| *n > 0)).collect();
    assert_eq!(ranges(&server), expected);
}

// What is not a release.

#[test]
fn documents_that_are_none() {
    let instead_of = |name: &'static str, data: Vec<u8>| {
        move |request: &Request| match request.path.ends_with(name) {
            true => Reply::ok(&data),
            false => RELEASE.answer(request),
        }
    };
    let index = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut index = serde_json::from_slice(&RELEASE.index).unwrap();
        change(&mut index);
        instead_of(TAG, index.to_string().into_bytes())
    };
    let not = Cause::NotARelease;
    assert_eq!(
        document_cause(instead_of(TAG, b"<html>log in here</html>".into())),
        not
    );
    assert_eq!(document_cause(instead_of(TAG, b"{}".into())), not);
    // Without the mark, and with two of them.
    assert_eq!(
        document_cause(index(&|i| _ = i["manifests"][0]["annotations"].take())),
        not
    );
    let twice = |i: &mut serde_json::Value| i["manifests"][1] = i["manifests"][0].clone();
    assert_eq!(document_cause(index(&twice)), not);
    let digest = |i: &mut serde_json::Value| {
        i["manifests"][0]["digest"] = format!("sha512:{}", "0".repeat(128)).into();
    };
    assert_eq!(document_cause(index(&digest)), not);
    let size = |i: &mut serde_json::Value| i["manifests"][0]["size"] = (1u64 << 40).into();
    assert_eq!(document_cause(index(&size)), Cause::TooLarge);
    let size = |i: &mut serde_json::Value| i["manifests"][0]["size"] = 10.into();
    assert_eq!(document_cause(index(&size)), Cause::WrongSize);
    assert_eq!(document_cause(|_| Reply::status(404)), Cause::NotFound);
    assert_eq!(document_cause(|_| Reply::status(400)), Cause::Status(400));
}

#[test]
fn everything_small_has_a_limit() {
    let zeros = vec![b' '; (4 << 20) + 1];
    let data = zeros.clone();
    assert_eq!(document_cause(move |_| Reply::ok(&data)), Cause::TooLarge);
    // It stops reading there, and does not wait for the end.
    let endless = move |_: &Request| Reply {
        chunked: true,
        stall: Some(zeros.len()),
        ..Reply::ok(&zeros)
    };
    assert_eq!(document_cause(endless), Cause::TooLarge);
    let header = |_: &Request| Reply::ok(b"").with("X-Long", "x".repeat(40_000));
    assert_eq!(document_cause(header), Cause::TooLarge);
    let token = |request: &Request| match request.path.starts_with("/token") {
        true => Reply::ok(&vec![b' '; (64 << 10) + 1]),
        false => {
            let host = request.header("host").unwrap();
            Reply::status(401).with(
                "WWW-Authenticate",
                format!("Bearer realm=\"http://{host}/token\""),
            )
        }
    };
    assert_eq!(document_cause(token), Cause::TooLarge);
}

#[test]
fn small_things_are_checked_against_their_digests() {
    for number in 1..4 {
        // The index is followed by the manifest, the document and the signature.
        let count = AtomicUsize::new(0);
        let cause = document_cause(move |request| {
            let reply = RELEASE.answer(request);
            match count.fetch_add(1, SeqCst) == number {
                true => changed(reply),
                false => reply,
            }
        });
        assert_eq!(cause, Cause::Digest, "{number}");
    }
    // The index too, if it was asked for by digest or if the registry says what it should be.
    assert_eq!(
        document_cause(|r| changed(RELEASE.answer(r))),
        Cause::Digest
    );
    // A header that fits what was sent does not help if that is not what was asked for.
    let index = Digest::of(&RELEASE.index);
    let other = Digest::of(b"other").to_string();
    for header in [Digest::of(b"other"), index] {
        let server =
            Server::new(move |_| Reply::ok(&RELEASE.index).with("Docker-Content-Digest", header));
        let result = get_document(&downloader(&config(vec![server.source()])), &other).0;
        assert_eq!(causes(result.unwrap_err()), [Cause::Digest]);
    }
}

#[test]
fn a_document_that_is_refused() {
    let (first, second) = (good(), good());
    let downloader = downloader(&config(vec![first.source(), second.source()]));
    let mut failures = Failures::default();
    let mut count = 0;
    let accept = |signed| {
        count += 1;
        if count == 1 {
            Err("the signature is wrong")
        } else {
            Ok(signed)
        }
    };
    let found = downloader.document(&TAG.parse().unwrap(), accept, &mut failures.observer());
    assert_eq!(found.unwrap().source, 1);
    assert!(
        failures.0[0]
            .to_string()
            .ends_with("the signature is wrong")
    );

    let refuse = |_| Err::<(), _>("no");
    let error = downloader.document(&TAG.parse().unwrap(), refuse, &mut |_| {
        ControlFlow::Continue(())
    });
    let Err(Error::Sources(failures)) = error else {
        panic!()
    };
    assert_eq!(failures.len(), 2);
}

// The child.

#[test]
fn secrets_are_not_on_display() {
    let server = always(|r| Reply {
        stall: Some(1000),
        ..r
    });
    let config = with_login(vec![server.source()], &[&server]);
    let downloader = downloader(&config);
    let shown = format!("{downloader:?} {config:?}");
    assert!(!shown.contains(PASSWORD), "{shown}");
    let file = file(b"");
    let mut seen = false;
    let me = std::process::id().to_string();
    let artifact = &RELEASE.archives[0];
    let archive = Archive {
        digest: artifact.digest,
        size: artifact.size,
        file: &file,
    };
    let result = downloader.archives(&[archive], 0, &mut |_| {
        for entry in fs::read_dir("/proc").unwrap().flatten() {
            let status = fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
            if !status.contains("(nd-fetch)") || status.split(' ').nth(3) != Some(&me) {
                continue;
            }
            let command = fs::read_to_string(entry.path().join("cmdline")).unwrap();
            assert!(!command.contains(PASSWORD));
            // Its environment is empty, and nobody else could read it.
            let environment = fs::read(entry.path().join("environ"));
            seen = !environment.is_ok_and(|e| !e.is_empty());
        }
        ControlFlow::Break(())
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(seen);
}

/// A shell command that sends a frame.
fn frame(kind: u8, length: usize, data: &str) -> String {
    let length = (length as u32).to_le_bytes();
    let header: String = [&[kind][..], &length]
        .concat()
        .iter()
        .map(|b| format!("\\{b:03o}"))
        .collect();
    format!("printf '{header}%s' '{data}'; ")
}

fn report(data: &str) -> String {
    frame(0, data.len(), data)
}

/// A child that does what this shell script says. It gets no environment, so it can use only what the shell has.
fn hostile(script: &str) -> Downloader {
    let (ready, done) = (report(r#""ready""#), report(r#""done""#));
    let script = format!("ready() {{ {ready} }}; finish() {{ {done} }}; {script}");
    Downloader {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        ..downloader(&Config {
            total_timeout: 3,
            ..config(vec![good().source()])
        })
    }
}

fn document_reason(downloader: &Downloader) -> Reason {
    match get_document(downloader, TAG).0.unwrap_err() {
        Error::Sources(mut failures) => failures.remove(0).reason,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_child_that_does_not_follow_the_rules() {
    let after_ready = |frames: &[String]| format!("ready; {}sleep 9", frames.concat());
    for (name, script) in [
        ("dies", "exit 3".into()),
        ("dies with the job", "ready; exit 3".into()),
        ("is done before the job", "finish; sleep 9".into()),
        (
            "answers before it was asked",
            [&frame(1, 1, "x")[..], &frame(2, 1, "x"), "finish; sleep 9"].concat(),
        ),
        ("has nothing to show", "ready; finish; sleep 9".into()),
        ("is ready twice", "ready; ready; sleep 9".into()),
        ("talks nonsense", after_ready(&[report("x")])),
        ("knows new words", after_ready(&[frame(9, 1, "x")])),
        (
            "announces a gigabyte",
            after_ready(&[frame(1, 1 << 30, "")]),
        ),
        (
            "sends two documents",
            after_ready(&[frame(1, 1, "x"), frame(1, 1, "x")]),
        ),
        (
            "sends no signature",
            after_ready(&[frame(1, 1, "x"), "finish; ".into()]),
        ),
        ("leaves somebody with the pipe", "sleep 9 & exit 0".into()),
    ] {
        let start = Instant::now();
        let reason = document_reason(&hostile(&script));
        assert!(
            matches!(reason, Reason::Downloader(_)),
            "{name}: {reason:?}"
        );
        assert!(start.elapsed() < Duration::from_millis(2500), "{name}");
    }
    // It takes no job. A process that another test starts right now may hold the socket open, so the reason varies.
    document_reason(&hostile("exec <&-; ready; sleep 9"));
    let flood = report(r#"{"step":"waiting"}"#);
    for endless in [flood, ":;".into()] {
        let reason = document_reason(&hostile(&format!("ready; while :; do {endless} done")));
        assert!(matches!(reason, Reason::Timeout), "{reason:?}");
    }
}

#[test]
fn a_child_that_lies_about_archives() {
    let progress = report(r#"{"step":{"progress":{"archive":7,"bytes":1}}}"#);
    let failed = |source, archive| {
        report(&format!(
            r#"{{"step":{{"failed":{{"source":{source},"archive":{archive},"cause":"digest"}}}}}}"#
        ))
    };
    for (name, frames, others) in [
        ("nothing there", "finish;".into(), 0),
        ("an unknown archive", progress, 0),
        ("a failure of an unknown archive", failed("0", "7"), 0),
        ("a failure of no archive", failed("0", "null"), 0),
        ("an unknown source", failed("9", "0"), 0),
        ("more failures than sources", failed("0", "0").repeat(2), 1),
        ("a document", frame(1, 1, "x"), 0),
    ] {
        let file = file(b"");
        let (result, failures) = get_archive(&hostile(&format!("ready; {frames} sleep 9")), &file);
        assert!(
            matches!(result, Err(Error::Sources(_))),
            "{name}: {result:?}"
        );
        assert_eq!(failures.0.len(), others + 1, "{name}");
        assert!(
            matches!(failures.0[others].reason, Reason::Downloader(_)),
            "{name}"
        );
    }
}

#[test]
fn nothing_to_download() {
    let missing = Downloader {
        program: "/nonexistent".into(),
        ..hostile("")
    };
    let result = missing.archives(&[], 0, &mut |_| ControlFlow::Break(()));
    result.unwrap();
}

#[test]
fn a_child_that_cannot_start() {
    let missing = Downloader {
        program: "/nonexistent".into(),
        ..hostile("")
    };
    let error = get_document(&missing, TAG).0.unwrap_err();
    assert!(matches!(error, Error::Start(_)), "{error:?}");
}

#[test]
fn the_child_refuses_to_work_unconfined() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_nd-fetch"))
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout[5..], *br#""not_confined""#);
}
