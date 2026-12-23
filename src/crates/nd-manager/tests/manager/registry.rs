// SPDX-License-Identifier: GPL-3.0-or-later

//! A registry with the releases of the tests, that behaves as a test says.

use super::releases::layout;
use super::system::{CONFIG, end_downloaders};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

/// What becomes of one request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fate {
    Answer,
    Status(u16),
    /// The connection ends after so many bytes of the body.
    Cut(usize),
    /// Nothing more comes after so many bytes.
    Stall(usize),
    /// The downloader is killed after so many bytes.
    Kill(usize),
}

#[derive(Clone, Debug)]
pub struct Request {
    pub path: String,
    /// How much of the file it already has.
    pub from: usize,
}

type Judge = Box<dyn FnMut(&Request) -> Fate + Send>;

#[derive(Default)]
struct State {
    /// The names of the releases.
    tags: BTreeMap<String, String>,
    log: Vec<Request>,
    judge: Option<Judge>,
    /// How many judges there were.
    judges: usize,
}

/// Its thread lives until the driver ends, but does not answer any more once this is dropped.
pub struct Registry {
    port: u16,
    state: Arc<Mutex<State>>,
}

impl Registry {
    /// Has this release as the newest one, and the configuration names it as the only source.
    pub fn with(name: &str) -> Self {
        let registry = Self::empty();
        registry.publish("stable", name);
        registry.configure("");
        registry
    }

    pub fn empty() -> Self {
        Self::at("127.0.0.1:0")
    }

    fn at(address: &str) -> Self {
        let listener = TcpListener::bind(address).unwrap();
        let port = listener.local_addr().unwrap().port();
        let state: Arc<Mutex<State>> = Arc::default();
        let shared = Arc::downgrade(&state);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Some(state) = shared.upgrade() else {
                    return;
                };
                thread::spawn(move || _ = serve(stream.unwrap(), &state));
            }
        });
        Registry { port, state }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn publish(&self, tag: &str, name: &str) {
        self.state().tags.insert(tag.into(), name.into());
    }

    pub fn repository(&self) -> String {
        format!("127.0.0.1:{}/netdata/agent", self.port)
    }

    /// Writes a configuration with this registry as the only source, and other lines.
    pub fn configure(&self, lines: &str) {
        configure_sources(&[self], lines);
    }

    pub fn judge(&self, judge: impl FnMut(&Request) -> Fate + Send + 'static) {
        let mut state = self.state();
        state.judge = Some(Box::new(judge));
        state.judges += 1;
    }

    pub fn be_good(&self) {
        let mut state = self.state();
        state.judge = None;
        state.judges += 1;
    }

    /// The requests since the last call.
    pub fn log(&self) -> Vec<Request> {
        std::mem::take(&mut self.state().log)
    }

    /// Of those, the ones for archives of this release.
    pub fn archives(&self, name: &str) -> Vec<Request> {
        let archives = archives_of(name);
        let log = self.log().into_iter();
        log.filter(|r| archives.iter().any(|digest| r.path.ends_with(digest)))
            .collect()
    }
}

/// Serves a release to the service of another container test, until it is killed.
pub fn main(name: &str) {
    let _registry = Registry::with(name);
    loop {
        thread::park();
    }
}

/// The same with tags such as `stable=r1`, and without a configuration.
pub fn serve_at(address: &str, tags: &[String]) {
    let registry = Registry::at(address);
    for tag in tags {
        let (tag, name) = tag.split_once('=').unwrap();
        registry.publish(tag, name);
    }
    loop {
        thread::park();
    }
}

/// Serves the files of a directory, until it is killed.
pub fn serve_files(address: &str, directory: &str) {
    for stream in TcpListener::bind(address).unwrap().incoming() {
        let _ = serve_file(stream.unwrap(), directory);
    }
}

fn serve_file(mut stream: TcpStream, directory: &str) -> io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    while lines
        .next()
        .is_some_and(|line| line.is_ok_and(|l| !l.is_empty()))
    {}
    let name = first.split(' ').nth(1).unwrap_or("/");
    let (status, body) = match fs::read(format!("{directory}{name}")) {
        Ok(body) => ("200 OK", body),
        Err(_) => ("404 Not Found", b"<html>".to_vec()),
    };
    let length = body.len();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
    )?;
    stream.write_all(&body)
}

pub fn configure_sources(sources: &[&Registry], lines: &str) {
    configure_repositories(sources.iter().map(|s| s.repository()), lines);
}

/// A source that does not exist. The one of a system without a configuration needs certificate authorities, which some
/// images do not have.
pub fn configure_nowhere() {
    configure_repositories(["registry.invalid/x".to_owned()].into_iter(), "");
}

fn configure_repositories(sources: impl Iterator<Item = String>, lines: &str) {
    let list = sources
        .map(|repository| format!("    - {{repository: '{repository}', plain_http: true}}\n"));
    let list: String = list.collect();
    let text = format!("{lines}\ndownload:\n  stall_timeout: 2\n  sources:\n{list}");
    let _ = fs::create_dir(CONFIG);
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    fs::set_permissions(CONFIG, mode).unwrap();
    fs::write(format!("{CONFIG}/config.yaml"), text).unwrap();
}

fn blob(name: &str, digest: &str) -> Option<Vec<u8>> {
    let hex = digest.strip_prefix("sha256:")?;
    fs::read(format!("{}/blobs/sha256/{hex}", layout(name))).ok()
}

fn json(data: &[u8]) -> Value {
    serde_json::from_slice(data).unwrap()
}

fn index(name: &str) -> String {
    let index = json(&fs::read(format!("{}/index.json", layout(name))).unwrap());
    index["manifests"][0]["digest"].as_str().unwrap().to_owned()
}

/// The digests of the archives of a release.
pub fn archives_of(name: &str) -> Vec<String> {
    let index = json(&blob(name, &index(name)).unwrap());
    let manifests = index["manifests"].as_array().unwrap().iter();
    let layers = manifests.flat_map(|manifest| {
        let manifest = json(&blob(name, manifest["digest"].as_str().unwrap()).unwrap());
        manifest["layers"].as_array().unwrap().clone()
    });
    layers
        .filter(|layer| layer["mediaType"].as_str().unwrap().ends_with("tar+zstd"))
        .map(|layer| layer["digest"].as_str().unwrap().to_owned())
        .collect()
}

fn serve(stream: TcpStream, state: &Mutex<State>) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut stream = stream;
    while let Some(request) = read_request(&mut reader)? {
        let (mut judge, number, data) = {
            let mut state = state.lock().unwrap();
            state.log.push(request.clone());
            let name = request.path.rsplit('/').next().unwrap();
            let data = match state.tags.get(name) {
                Some(release) => blob(release, &index(release)),
                None => state.tags.values().find_map(|release| blob(release, name)),
            };
            (state.judge.take(), state.judges, data)
        };
        // Without the lock, because a judge may wait for something.
        let fate = judge.as_mut().map_or(Fate::Answer, |judge| judge(&request));
        {
            let mut state = state.lock().unwrap();
            // Unless the test does not want it any more.
            if state.judges == number {
                state.judge = judge;
            }
        }
        let refuse = |status| format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\n\r\n");
        let data = match (fate, data) {
            (Fate::Status(status), _) => {
                stream.write_all(refuse(status).as_bytes())?;
                continue;
            }
            (_, None) => {
                stream.write_all(refuse(404).as_bytes())?;
                continue;
            }
            (_, Some(data)) => data,
        };
        let rest = &data[request.from.min(data.len())..];
        let mut head = format!("Content-Length: {}\r\n\r\n", rest.len());
        head = match request.from {
            0 => format!("HTTP/1.1 200 X\r\n{head}"),
            from => format!(
                "HTTP/1.1 206 X\r\nContent-Range: bytes {from}-{}/{}\r\n{head}",
                data.len() - 1,
                data.len()
            ),
        };
        stream.write_all(head.as_bytes())?;
        let end = match fate {
            Fate::Cut(n) | Fate::Stall(n) | Fate::Kill(n) => n.min(rest.len()),
            _ => rest.len(),
        };
        stream.write_all(&rest[..end])?;
        stream.flush()?;
        match fate {
            Fate::Cut(_) => return Ok(()),
            Fate::Stall(_) => {
                thread::sleep(Duration::from_secs(5));
                return Ok(());
            }
            Fate::Kill(_) => {
                // It should have written what it got.
                thread::sleep(Duration::from_millis(30));
                end_downloaders();
                return Ok(());
            }
            _ => {}
        }
    }
    Ok(())
}

fn read_request(stream: &mut impl BufRead) -> io::Result<Option<Request>> {
    let (mut path, mut from) = (None, 0);
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim_end().to_ascii_lowercase();
        if line.is_empty() {
            return Ok(path.map(|path| Request { path, from }));
        }
        if path.is_none() {
            path = line.split(' ').nth(1).map(str::to_owned);
        }
        if let Some(range) = line.strip_prefix("range: bytes=") {
            from = range.trim_end_matches('-').parse().unwrap();
        }
    }
}
