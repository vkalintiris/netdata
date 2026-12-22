// SPDX-License-Identifier: GPL-3.0-or-later

//! A registry whose behaviour each test decides, and releases for it.

#![allow(dead_code)]

use nd_fetch::*;
use nd_release::builder::Builder;
use nd_release::document::{Artifact, Component, Document, FORMAT, Install, TYPE};
use nd_release::{Channel, Digest, Platform, SignedDocument};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub const TAG: &str = "stable";
/// It must never show up anywhere but in the header for its owner.
pub const PASSWORD: &str = "s3cr3t-passw0rd";
/// `user:s3cr3t-passw0rd`
pub const BASIC: &str = "Basic dXNlcjpzM2NyM3QtcGFzc3cwcmQ=";

pub struct Release {
    pub index: Vec<u8>,
    pub blobs: BTreeMap<String, Vec<u8>>,
    pub signed: SignedDocument,
    /// Two of them.
    pub archives: Vec<Artifact>,
}

/// Bytes that no server could mix up without being noticed.
pub fn noise(size: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    let next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as u8
    };
    std::iter::repeat_with(next).take(size).collect()
}

pub fn build(
    layout: &Path,
    archives: &[&[u8]],
    sign: impl FnOnce(&[u8]) -> Vec<u8>,
) -> Vec<Artifact> {
    let mut builder = Builder::new(layout).unwrap();
    let platform = Platform::of_this_system().remove(0);
    let mut components = BTreeMap::new();
    let mut artifacts = Vec::new();
    for (i, archive) in archives.iter().enumerate() {
        let name = format!("part{i}");
        let artifact = builder
            .archive(&name, &platform, archive, 1 << 30, 100)
            .unwrap();
        artifacts.push(artifact.clone());
        let component = Component {
            description: name.clone(),
            install: Install::Required,
            requires: Default::default(),
            replaces: Default::default(),
            platforms: [(platform.clone(), artifact)].into(),
        };
        components.insert(name, component);
    }
    let document = Document {
        r#type: TYPE.into(),
        format: FORMAT,
        version: "v2.14.0".parse().unwrap(),
        channel: Channel::Stable,
        created: 1_700_000_000,
        oldest_rollback: "v2.14.0".parse().unwrap(),
        minimum_manager: "v2.14.0".parse().unwrap(),
        components,
        retired: Default::default(),
        policy: serde_json::value::RawValue::from_string("{}".into()).unwrap(),
        annotations: Default::default(),
    };
    builder.finish(&document, |data| Ok(sign(data))).unwrap();
    artifacts
}

impl Release {
    pub fn new(sizes: [usize; 2]) -> Self {
        let archives = [noise(sizes[0], 1), noise(sizes[1], 2)];
        let temp = tempfile::tempdir().unwrap();
        let archives = build(temp.path(), &[&archives[0], &archives[1]], |_| {
            noise(300, 3)
        });
        let mut blobs = BTreeMap::new();
        for entry in fs::read_dir(temp.path().join("blobs/sha256")).unwrap() {
            let entry = entry.unwrap();
            let name = format!("sha256:{}", entry.file_name().to_str().unwrap());
            blobs.insert(name, fs::read(entry.path()).unwrap());
        }
        let layout: serde_json::Value =
            serde_json::from_slice(&fs::read(temp.path().join("index.json")).unwrap()).unwrap();
        let index = blobs[layout["manifests"][0]["digest"].as_str().unwrap()].clone();
        let layout = nd_release::Layout::open(temp.path()).unwrap();
        Release {
            index,
            blobs,
            signed: layout.signed_document(None).unwrap(),
            archives,
        }
    }

    pub fn archive(&self, number: usize) -> &[u8] {
        &self.blobs[&self.archives[number].digest.to_string()]
    }

    /// What a good registry answers.
    pub fn answer(&self, request: &Request) -> Reply {
        let Some((_, name)) = request
            .path
            .split_once("/manifests/")
            .or_else(|| request.path.split_once("/blobs/"))
        else {
            return Reply::status(404);
        };
        let data = match name {
            TAG => &self.index,
            name => match self.blobs.get(name) {
                Some(data) => data,
                None => return Reply::status(404),
            },
        };
        let digest = ("Docker-Content-Digest".into(), Digest::of(data).to_string());
        match request.range() {
            Some(from) => Reply {
                status: 206,
                headers: vec![
                    digest,
                    (
                        "Content-Range".into(),
                        format!("bytes {from}-{}/{}", data.len() - 1, data.len()),
                    ),
                ],
                ..Reply::ok(&data[from as usize..])
            },
            None => Reply {
                headers: vec![digest],
                ..Reply::ok(data)
            },
        }
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub path: String,
    pub headers: Vec<(String, String)>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        let mut all = self.headers.iter();
        all.find(|(n, _)| n == name).map(|(_, v)| &v[..])
    }

    pub fn range(&self) -> Option<u64> {
        let range = self.header("range")?;
        Some(
            range
                .strip_prefix("bytes=")?
                .strip_suffix('-')?
                .parse()
                .unwrap(),
        )
    }

    pub fn is_for(&self, artifact: &Artifact) -> bool {
        self.path.ends_with(&artifact.digest.to_string())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Without a length, so the client learns the size only at the end.
    pub chunked: bool,
    /// Close the connection after so many bytes of the body.
    pub cut: Option<usize>,
    /// Send nothing more after so many bytes, but stay connected.
    pub stall: Option<usize>,
    /// Pause after each piece of this size.
    pub trickle: Option<(usize, Duration)>,
}

impl Reply {
    pub fn ok(body: &[u8]) -> Self {
        Reply {
            status: 200,
            body: body.to_vec(),
            ..Default::default()
        }
    }

    pub fn status(status: u16) -> Self {
        Reply {
            status,
            ..Default::default()
        }
    }

    pub fn with(mut self, name: &str, value: impl ToString) -> Self {
        self.headers.push((name.into(), value.to_string()));
        self
    }

    fn send(&self, to: &mut impl Write) -> io::Result<bool> {
        let mut head = format!("HTTP/1.1 {} X\r\n", self.status);
        for (name, value) in &self.headers {
            head += &format!("{name}: {value}\r\n");
        }
        head += &match self.chunked {
            true => "Transfer-Encoding: chunked\r\n\r\n".into(),
            false => format!("Content-Length: {}\r\n\r\n", self.body.len()),
        };
        to.write_all(head.as_bytes())?;
        let end = self.cut.or(self.stall).unwrap_or(self.body.len());
        let (piece, pause) = self.trickle.unwrap_or((64 << 10, Duration::ZERO));
        for piece in self.body[..end.min(self.body.len())].chunks(piece) {
            if self.chunked {
                write!(to, "{:x}\r\n", piece.len())?;
            }
            to.write_all(piece)?;
            if self.chunked {
                write!(to, "\r\n")?;
            }
            to.flush()?;
            thread::sleep(pause);
        }
        if self.stall.is_some() {
            thread::sleep(Duration::from_secs(20));
        }
        if self.cut.is_some() || self.stall.is_some() {
            return Ok(false);
        }
        if self.chunked {
            write!(to, "0\r\n\r\n")?;
        }
        to.flush()?;
        Ok(true)
    }
}

type Handler = dyn Fn(&Request) -> Reply + Send + Sync;

/// Lives until the test program ends.
pub struct Server {
    pub port: u16,
    log: Arc<Mutex<Vec<Request>>>,
}

impl Server {
    pub fn new(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Self {
        Self::start(None, Box::new(handler))
    }

    pub fn tls(
        certificate: &Certified,
        handler: impl Fn(&Request) -> Reply + Send + Sync + 'static,
    ) -> Self {
        Self::start(Some(certificate.server()), Box::new(handler))
    }

    fn start(tls: Option<Arc<rustls::ServerConfig>>, handler: Box<Handler>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let (handler, shared): (Arc<Handler>, _) = (handler.into(), log.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (handler, log, tls) = (handler.clone(), shared.clone(), tls.clone());
                thread::spawn(move || {
                    let stream = stream.unwrap();
                    let _ = match tls {
                        Some(tls) => {
                            let connection = rustls::ServerConnection::new(tls).unwrap();
                            let mut stream = rustls::StreamOwned::new(connection, stream);
                            let result = serve(&mut stream, &*handler, &log);
                            stream.conn.send_close_notify();
                            let _ = stream.flush();
                            result
                        }
                        None => serve(stream, &*handler, &log),
                    };
                });
            }
        });
        Server { port, log }
    }

    /// `HOST:PORT`
    pub fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    pub fn log(&self) -> Vec<Request> {
        self.log.lock().unwrap().clone()
    }

    pub fn paths(&self) -> Vec<String> {
        self.log().into_iter().map(|r| r.path).collect()
    }

    pub fn source(&self) -> Source {
        Source {
            repository: format!("{}/netdata/agent", self.host()).parse().unwrap(),
            plain_http: true,
            token_service: None,
        }
    }

    pub fn tls_source(&self) -> Source {
        Source {
            plain_http: false,
            ..self.source()
        }
    }
}

fn serve(
    stream: impl Read + Write,
    handler: &Handler,
    log: &Mutex<Vec<Request>>,
) -> io::Result<()> {
    let mut stream = BufReader::new(stream);
    while let Some(request) = read_request(&mut stream)? {
        log.lock().unwrap().push(request.clone());
        if !handler(&request).send(stream.get_mut())? {
            break;
        }
    }
    Ok(())
}

fn read_request(stream: &mut impl BufRead) -> io::Result<Option<Request>> {
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        match line.trim_end() {
            "" => break,
            line => lines.push(line.to_owned()),
        }
    }
    let headers = lines[1..].iter().filter_map(|l| l.split_once(':'));
    Ok(Some(Request {
        path: lines[0].split(' ').nth(1).unwrap().to_owned(),
        headers: headers
            .map(|(n, v)| (n.to_ascii_lowercase(), v.trim().to_owned()))
            .collect(),
    }))
}

/// A proxy for CONNECT. It knows its own addresses for names, and logs what it was asked.
pub struct Tunnel {
    pub port: u16,
    pub log: Arc<Mutex<Vec<Request>>>,
}

impl Tunnel {
    /// Everything leads to the local port `to`. Without the right `login` the answer is 407.
    pub fn new(to: u16, login: Option<&'static str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let shared = log.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let log = shared.clone();
                thread::spawn(move || tunnel(stream.unwrap(), to, login, &log));
            }
        });
        Tunnel { port, log }
    }
}

fn tunnel(client: TcpStream, to: u16, login: Option<&str>, log: &Mutex<Vec<Request>>) {
    let mut reader = BufReader::new(client.try_clone().unwrap());
    let request = read_request(&mut reader).unwrap().unwrap();
    log.lock().unwrap().push(request.clone());
    let mut client = client;
    if request.header("proxy-authorization") != login {
        client
            .write_all(b"HTTP/1.1 407 X\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        return;
    }
    client.write_all(b"HTTP/1.1 200 X\r\n\r\n").unwrap();
    let mut server = TcpStream::connect(("127.0.0.1", to)).unwrap();
    let (mut back_from, mut back_to) = (server.try_clone().unwrap(), client.try_clone().unwrap());
    thread::spawn(move || {
        let _ = io::copy(&mut back_from, &mut back_to);
        let _ = back_to.shutdown(std::net::Shutdown::Write);
    });
    let _ = io::copy(&mut reader, &mut server);
    let _ = server.shutdown(std::net::Shutdown::Write);
}

pub struct Authority {
    issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
    pub pem: String,
}

pub struct Certified {
    chain: Vec<rustls::pki_types::CertificateDer<'static>>,
    key: Vec<u8>,
    pem: String,
}

impl Authority {
    pub fn new() -> Self {
        let mut parameters = rcgen::CertificateParams::new(vec![]).unwrap();
        // Different ones, or a certificate would be looked up at the wrong one.
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let number = COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let name = format!("Test authority {number}");
        parameters
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        parameters.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let key = rcgen::KeyPair::generate().unwrap();
        let pem = parameters.self_signed(&key).unwrap().pem();
        Authority {
            issuer: rcgen::Issuer::new(parameters, key),
            pem,
        }
    }

    pub fn certify(&self, name: &str, expired: bool) -> Certified {
        let mut parameters = rcgen::CertificateParams::new(vec![name.to_owned()]).unwrap();
        if expired {
            parameters.not_before = rcgen::date_time_ymd(2020, 1, 1);
            parameters.not_after = rcgen::date_time_ymd(2021, 1, 1);
        }
        let key = rcgen::KeyPair::generate().unwrap();
        let certificate = parameters.signed_by(&key, &self.issuer).unwrap();
        Certified {
            chain: vec![certificate.der().clone()],
            key: key.serialize_der(),
            pem: certificate.pem(),
        }
    }
}

impl Certified {
    /// The certificate and its key.
    pub fn pem(&self) -> (String, String) {
        let key = rcgen::KeyPair::try_from(&self.key[..]).unwrap();
        (self.pem.clone(), key.serialize_pem())
    }

    fn server(&self) -> Arc<rustls::ServerConfig> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(self.key.clone().into());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(self.chain.clone(), key)
            .unwrap();
        Arc::new(config)
    }
}

/// Short limits, no trust in the system.
pub fn config(sources: Vec<Source>) -> Config {
    Config {
        sources,
        system_ca: false,
        connect_timeout: 5,
        stall_timeout: 2,
        total_timeout: 60,
        ..Default::default()
    }
}

pub fn downloader(config: &Config) -> Downloader {
    Downloader {
        program: env!("CARGO_BIN_EXE_nd-fetch").into(),
        args: vec![],
        user: User {
            uid: 65534,
            gid: 65534,
        },
        settings: Settings::load(config).unwrap(),
    }
}

/// A file with this login for these hosts.
pub fn credentials(dir: &Path, hosts: &[&str]) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let auths: BTreeMap<_, _> = hosts
        .iter()
        .map(|h| {
            (
                h,
                serde_json::json!({"username": "user", "password": PASSWORD}),
            )
        })
        .collect();
    let path = dir.join("auth.json");
    fs::write(&path, serde_json::json!({"auths": auths}).to_string()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

pub fn file(content: &[u8]) -> File {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(content).unwrap();
    file
}

pub fn content(file: &File) -> Vec<u8> {
    use std::os::unix::fs::FileExt;
    let mut data = vec![0; file.metadata().unwrap().len() as usize];
    file.read_exact_at(&mut data, 0).unwrap();
    data
}

/// What failed on the way, as "SOURCE NUMBER: CAUSE".
#[derive(Default)]
pub struct Failures(pub Vec<Failure>);

impl Failures {
    pub fn observer(&mut self) -> impl FnMut(Event) -> ControlFlow<()> + '_ {
        |event| {
            if let Event::Failed(failure) = event {
                self.0.push(failure);
            }
            ControlFlow::Continue(())
        }
    }

    pub fn causes(&self) -> Vec<Cause> {
        let cause = |f: &Failure| match &f.reason {
            Reason::Cause(cause) => *cause,
            other => panic!("{other:?}"),
        };
        self.0.iter().map(cause).collect()
    }
}
