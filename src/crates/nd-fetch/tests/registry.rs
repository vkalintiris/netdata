// SPDX-License-Identifier: GPL-3.0-or-later

//! A real registry, and faults between it and us. See run-registry.sh, which starts both and tells us where they are.

mod common;

use common::*;
use nd_fetch::*;
use nd_release::{Layout, SignedDocument};
use serde_json::{Value, json};
use std::convert::Infallible;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

const SIZES: [usize; 2] = [45_000_000, 100_000];

struct Context {
    dir: PathBuf,
    open: String,
    guarded: String,
    fault: u16,
    signed: SignedDocument,
}

type Test = fn(&Context);

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let [command, dir] = &args[..]
        && command == "make"
    {
        return make(Path::new(dir));
    }
    let Ok(place) = std::env::var("ND_FETCH_TEST") else {
        println!("not run: use tests/run-registry.sh");
        return;
    };
    let place: Vec<_> = place.split(' ').collect();
    let dir = PathBuf::from(place[0]);
    let context = Context {
        signed: Layout::open(&dir.join("layout"))
            .unwrap()
            .signed_document(None)
            .unwrap(),
        open: format!("localhost:{}", place[1]),
        guarded: format!("localhost:{}", place[2]),
        fault: place[3].parse().unwrap(),
        dir,
    };
    let tests: &[(&str, Test)] = &[
        ("a_release_that_skopeo_copied", a_release_that_skopeo_copied),
        ("a_registry_with_passwords", a_registry_with_passwords),
        ("faults_that_pass", faults_that_pass),
        ("faults_that_stay", faults_that_stay),
        ("damage", damage),
        ("a_slow_mirror", a_slow_mirror),
        ("killed_at_any_point", killed_at_any_point),
        ("killed_and_cut_at_any_point", killed_and_cut_at_any_point),
    ];
    for (name, test) in tests {
        if args.is_empty() || args.iter().any(|a| a == name) {
            let start = Instant::now();
            context.faults(json!([]));
            test(&context);
            println!("{name} ... ok ({:.1?})", start.elapsed());
        }
    }
}

/// Everything the registry needs: a release, a certificate, and the authority that made it.
fn make(dir: &Path) {
    let archives = SIZES.map(|size| noise(size, size as u64));
    build(&dir.join("layout"), &[&archives[0], &archives[1]], |_| {
        noise(300, 3)
    });
    let authority = Authority::new();
    let (certificate, key) = authority.certify("localhost", false).pem();
    for (name, content) in [
        ("tls/server.pem", certificate),
        ("tls/server.key", key),
        ("trust/ca.crt", authority.pem),
    ] {
        fs::create_dir_all(dir.join(name).parent().unwrap()).unwrap();
        fs::write(dir.join(name), content).unwrap();
    }
}

impl Context {
    fn source(&self, host: &str) -> Source {
        Source {
            repository: format!("{host}/netdata/agent").parse().unwrap(),
            plain_http: false,
            token_service: None,
        }
    }

    fn faulty(&self) -> Source {
        self.source(&format!("localhost:{}", self.fault))
    }

    fn config(&self, sources: Vec<Source>) -> Config {
        Config {
            ca_file: Some(self.dir.join("trust/ca.crt")),
            ..config(sources)
        }
    }

    /// Talks to the control interface of the fault injector.
    fn control(&self, method: &str, path: &str, body: &str) -> Value {
        let mut roots = rustls::RootCertStore::empty();
        let pem = fs::read(self.dir.join("trust/ca.crt")).unwrap();
        for certificate in ureq::tls::parse_pem(&pem) {
            if let ureq::tls::PemItem::Certificate(c) = certificate.unwrap() {
                roots.add(c.der().to_vec().into()).unwrap();
            }
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = "localhost".try_into().unwrap();
        let connection = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
        let mut answer = Vec::new();
        for _ in 0..50 {
            // It may still be starting.
            match TcpStream::connect(("127.0.0.1", self.fault)) {
                Ok(stream) => {
                    let mut stream = rustls::StreamOwned::new(connection, stream);
                    write!(
                        stream,
                        "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    // The other side may leave out the end of TLS.
                    let _ = stream.read_to_end(&mut answer);
                    break;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        let start = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        serde_json::from_slice(&answer[start..]).unwrap()
    }

    /// Forgets what was, and sets these.
    fn faults(&self, rules: Value) {
        self.control("DELETE", "/_fault", "");
        self.control("PUT", "/_fault", &rules.to_string());
    }

    /// Where the requests for the first archive started.
    fn ranges(&self) -> Vec<u64> {
        let wanted = format!("/blobs/{}", self.digests()[0]);
        let log = self.control("GET", "/_log", "");
        let log = log.as_array().unwrap().iter();
        log.filter(|r| r["req"].as_str().unwrap().ends_with(&wanted))
            .map(|r| match r["range"].as_str() {
                Some(range) => range[6..range.len() - 1].parse().unwrap(),
                None => 0,
            })
            .collect()
    }

    fn document(
        &self,
        config: &Config,
        reference: &str,
    ) -> (Result<SignedDocument, Error>, Failures) {
        let mut failures = Failures::default();
        let reference = reference.parse().unwrap();
        let found =
            downloader(config).document(&reference, Ok::<_, Infallible>, &mut failures.observer());
        (found.map(|f| f.value), failures)
    }

    fn digests(&self) -> [nd_release::Digest; 2] {
        SIZES.map(|size| nd_release::Digest::of(&noise(size, size as u64)))
    }

    fn archives(&self, config: &Config, files: &[File; 2]) -> (Result<(), Error>, Failures) {
        let mut failures = Failures::default();
        let digests = self.digests();
        let archives = [0, 1].map(|i| Archive {
            digest: digests[i],
            size: SIZES[i] as u64,
            file: &files[i],
        });
        let result = downloader(config).archives(&archives, 0, &mut failures.observer());
        (result, failures)
    }

    fn assert_complete(&self, files: &[File; 2]) {
        for (file, digest) in files.iter().zip(self.digests()) {
            assert_eq!(nd_release::Digest::of(&content(file)), digest);
        }
    }
}

fn files() -> [File; 2] {
    [file(b""), file(b"")]
}

fn a_release_that_skopeo_copied(context: &Context) {
    let config = context.config(vec![context.source(&context.open)]);
    let (document, _) = context.document(&config, TAG);
    assert_eq!(document.unwrap(), context.signed);
    let files = files();
    context.archives(&config, &files).0.unwrap();
    context.assert_complete(&files);
    let (missing, _) = context.document(&config, "v0.0.0");
    let Err(Error::Sources(failures)) = missing else {
        panic!()
    };
    assert_eq!(Failures(failures).causes(), [Cause::NotFound]);
}

fn a_registry_with_passwords(context: &Context) {
    let config = context.config(vec![context.source(&context.guarded)]);
    let cause = |config: &Config| match context.document(config, TAG).0 {
        Ok(document) => {
            assert_eq!(document, context.signed);
            None
        }
        Err(Error::Sources(failures)) => Some(Failures(failures).causes()[0]),
        Err(other) => panic!("{other:?}"),
    };
    assert_eq!(cause(&config), Some(Cause::Denied { credentials: false }));
    let credentials_file = Some(credentials(&context.dir, &[&context.guarded]));
    let config = Config {
        credentials_file,
        ..config
    };
    assert_eq!(cause(&config), None);
    let files = files();
    context.archives(&config, &files).0.unwrap();
    context.assert_complete(&files);
    let path = context.dir.join("auth.json");
    let wrong = fs::read_to_string(&path)
        .unwrap()
        .replace(PASSWORD, "wrong");
    fs::write(&path, wrong).unwrap();
    assert_eq!(cause(&config), Some(Cause::Denied { credentials: true }));
}

fn faults_that_pass(context: &Context) {
    let config = context.config(vec![context.faulty()]);
    for path in ["manifests/stable", "manifests/sha256", "blobs/"] {
        for fault in [
            json!({"status": 503, "times": 2}),
            json!({"status": 429, "headers": {"Retry-After": "1"}, "times": 1}),
            json!({"reset": true, "times": 2}),
            json!({"truncate": 100, "times": 1}),
            json!({"delay": 3, "times": 1}),
        ] {
            let mut rule = fault.clone();
            rule["match"] = json!(format!("GET .*{path}"));
            context.faults(json!([rule]));
            let (document, failures) = context.document(&config, TAG);
            let document = document.unwrap_or_else(|e| panic!("{path} {fault}: {e}"));
            assert_eq!(document, context.signed);
            assert!(failures.0.is_empty());
        }
    }
    context.faults(json!([{"match": "GET .*blobs/", "truncate": 20_000_000, "times": 2}]));
    let files = files();
    context.archives(&config, &files).0.unwrap();
    context.assert_complete(&files);
    assert_eq!(context.ranges(), [0, 20_000_000, 40_000_000]);
}

fn faults_that_stay(context: &Context) {
    let config = context.config(vec![context.faulty(), context.source(&context.open)]);
    for (fault, cause) in [
        (json!({"status": 503}), Cause::Status(503)),
        (json!({"status": 403}), Cause::Denied { credentials: false }),
        (json!({"status": 401}), Cause::Login),
        (json!({"reset": true}), Cause::Interrupted),
        (json!({"delay": 9}), Cause::Stalled),
    ] {
        let mut rule = fault;
        rule["match"] = json!("GET /v2");
        context.faults(json!([rule]));
        let (document, failures) = context.document(&config, TAG);
        assert_eq!(document.unwrap(), context.signed);
        assert_eq!(failures.causes(), [cause]);
    }
}

fn damage(context: &Context) {
    let config = context.config(vec![context.faulty(), context.source(&context.open)]);
    context.faults(json!([{"match": "GET .*/blobs/", "corrupt": true}]));
    let (document, failures) = context.document(&config, TAG);
    assert_eq!(document.unwrap(), context.signed);
    assert_eq!(failures.causes(), [Cause::Digest]);
    let files = files();
    let (result, failures) = context.archives(&config, &files);
    result.unwrap();
    context.assert_complete(&files);
    // The second archive comes from the other one at once.
    assert_eq!(failures.causes(), [Cause::Digest]);
}

fn a_slow_mirror(context: &Context) {
    context.faults(json!([{"match": "GET .*/blobs/", "rate": 2_000_000}]));
    let config = Config {
        total_timeout: 12,
        ..context.config(vec![context.faulty(), context.source(&context.open)])
    };
    let files = files();
    let (result, failures) = context.archives(&config, &files);
    result.unwrap();
    context.assert_complete(&files);
    assert_eq!(failures.causes(), [Cause::TooSlow]);
}

/// The children of this process that are downloaders.
fn children() -> Vec<i32> {
    let me = std::process::id().to_string();
    let entries = fs::read_dir("/proc").unwrap().flatten();
    entries
        .filter_map(|entry| {
            let stat = fs::read_to_string(entry.path().join("stat")).ok()?;
            let mine = stat.contains("(nd-fetch)") && stat.split(' ').nth(3) == Some(&me);
            mine.then(|| entry.file_name().to_str()?.parse().ok())?
        })
        .collect()
}

/// Downloads with a downloader that is killed again and again. Returns how often.
fn killed(context: &Context, config: &Config, files: &[File; 2]) -> usize {
    let mut kills = 0;
    let random = noise(4000, std::process::id().into());
    for round in 0.. {
        let done = AtomicBool::new(false);
        let time = u64::from(random[2 * round]) + u64::from(random[2 * round + 1] % 64);
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(time));
                while !done.load(SeqCst) {
                    for pid in children() {
                        let pid = rustix::process::Pid::from_raw(pid).unwrap();
                        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            let result = context.archives(config, files).0;
            done.store(true, SeqCst);
            result
        });
        match result {
            Ok(()) => return kills,
            Err(Error::Sources(failures)) => {
                assert!(
                    matches!(failures[0].reason, Reason::Downloader(Some(_))),
                    "{failures:?}"
                );
                kills += 1;
            }
            Err(other) => panic!("{other:?}"),
        }
    }
    unreachable!()
}

fn killed_at_any_point(context: &Context) {
    let config = context.config(vec![context.faulty()]);
    for _ in 0..3 {
        context.faults(json!([{"match": "GET .*/blobs/", "rate": 30_000_000}]));
        let files = files();
        let kills = killed(context, &config, &files);
        assert!(kills > 3, "{kills} kills");
        context.assert_complete(&files);
        // Nothing was thrown away: every request starts where the one before had got to.
        let ranges = context.ranges();
        assert!(ranges.is_sorted(), "{ranges:?}");
        println!("  {kills} kills, {} requests", ranges.len());
    }
}

fn killed_and_cut_at_any_point(context: &Context) {
    let config = context.config(vec![context.faulty()]);
    context.faults(json!([
        {"match": "GET .*/blobs/", "truncate": 3_333_333, "times": 6},
        {"match": "GET .*/blobs/", "rate": 30_000_000}
    ]));
    let files = files();
    let kills = killed(context, &config, &files);
    context.assert_complete(&files);
    println!("  {kills} kills, ranges {:?}", context.ranges());
}
