// SPDX-License-Identifier: GPL-3.0-or-later
//! A server with a dashboard, an API that says what it was asked for, and TLS.

use std::net::{SocketAddr, TcpStream};
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use nd_http::route::{self, Api, ApiVersion, McpTransport};
use nd_http::{
    Bearer, Completed, Config, Connection, Handler, Lane, Later, Message, Protocol, Request,
    Response, Sender, Server, Session, StaticFiles, StreamReply, TlsConfig,
};
use nd_test::in_time_async;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::{runtime::Runtime, task::JoinHandle};

use crate::client::connect;

/// Target, code, size, sent and wire bytes of a finished request.
pub(crate) type Record = (String, u16, usize, usize, usize);

pub(crate) struct Endpoints;

impl Api for Endpoints {
    type Host = String;

    fn localhost(&self) -> String {
        "local".into()
    }
    fn is_localhost(&self, host: &String) -> bool {
        host == "local"
    }
    fn host_by_guid(&self, _: &str) -> Option<String> {
        None
    }
    fn host_by_node_id(&self, _: &str) -> Option<String> {
        None
    }
    fn host_by_hostname(&self, name: &str) -> Option<String> {
        match name {
            "localhost" => Some("local".into()),
            "child" => Some("child".into()),
            _ => None,
        }
    }
    fn api(
        &self,
        host: &String,
        version: ApiVersion,
        path: Option<&str>,
        req: &Request,
        resp: &mut Response,
    ) {
        if path == Some("panic") {
            panic!("on purpose");
        }
        if path == Some("panic-later") {
            resp.later = Some(Later::new(async { panic!("on purpose") }));
            return;
        }
        if path == Some("big") {
            resp.code = 200;
            resp.body = b"0123456789".repeat(20_000);
            return;
        }
        let body = String::from_utf8_lossy(&req.body);
        resp.text(
            200,
            format!("{host} {version:?} {path:?} {} {body}", req.query),
        );
    }
    fn netdata_conf(&self, _: &Request, resp: &mut Response) {
        resp.body = b"[web]\n".to_vec();
    }
    fn mcp(&self, _: &String, transport: McpTransport, _: &Request, resp: &mut Response) {
        resp.text(200, format!("{transport:?}"));
    }
}

pub(crate) struct Echo;

impl Session for Echo {
    fn on_message(&mut self, ws: &Sender, message: Message) {
        ws.send(message);
    }
}

pub(crate) const KEY: &str = "0b6f3c1a-5d2e-4f7a-9c41-2a8d6e9b0f13";

pub(crate) struct Greet(String);

impl Session for Greet {
    fn on_connect(&mut self, ws: &Sender) {
        ws.send(Message::Text(self.0.clone()));
    }
    fn on_message(&mut self, _: &Sender, _: Message) {}
}

pub(crate) struct App {
    pub(crate) files: StaticFiles,
    pub(crate) protected: bool,
    pub(crate) log: Arc<Mutex<Vec<u16>>>,
    pub(crate) records: Arc<Mutex<Vec<Record>>>,
}

impl Handler for App {
    // so that a panic is also tried on the thread of the connection
    fn lane(&self, req: &Request) -> Lane {
        if req.path.starts_with("/api/v1/panic") {
            Lane::Light
        } else {
            Lane::Heavy
        }
    }
    fn handle(&self, req: &Request, resp: &mut Response) {
        route::dispatch(&Endpoints, &self.files, req, resp);
    }
    fn handle_cloud(&self, req: &Request, resp: &mut Response) {
        route::dispatch_cloud(&Endpoints, req, resp);
    }
    fn stream(&self, req: &Request) -> StreamReply {
        if req.query == "key=no" {
            return StreamReply::Refuse {
                code: 401,
                body: b"denied".to_vec(),
            };
        }
        let runtime = tokio::runtime::Handle::current();
        StreamReply::Takeover(Box::new(move |mut connection: Connection| {
            runtime.spawn(async move {
                connection.write_all(b"HELLO").await.unwrap();
                let mut buf = [0; 4];
                connection.read_exact(&mut buf).await.unwrap();
                connection.write_all(&buf).await.unwrap();
                connection.shutdown().await.unwrap();
            });
        }))
    }
    fn websocket(&self, req: &Request, protocol: Protocol) -> Option<Box<dyn Session>> {
        match protocol {
            Protocol::Echo => Some(Box::new(Echo)),
            // greets with the identity it was given
            Protocol::Mcp => Some(Box::new(Greet(format!(
                "{:?} {:?} {:#x}",
                req.auth.method, req.auth.role, req.auth.access
            )))),
            Protocol::JsonRpc => None,
        }
    }
    fn bearer(&self, token: &str) -> Bearer {
        if token == KEY {
            Bearer::McpPreviewKey
        } else {
            Bearer::Unknown
        }
    }
    fn bearer_protected(&self) -> bool {
        self.protected
    }
    fn completed(&self, req: &Request, done: &Completed) {
        self.log.lock().unwrap().push(done.code);
        self.records.lock().unwrap().push((
            String::from_utf8_lossy(&req.url_as_received).into_owned(),
            done.code,
            done.size,
            done.sent,
            done.wire,
        ));
    }
}

pub(crate) struct Fixture {
    runtime: Runtime,
    _dir: tempfile::TempDir,
    pub(crate) tcp: SocketAddr,
    pub(crate) forced: SocketAddr,
    #[cfg(unix)]
    pub(crate) unix: PathBuf,
    pub(crate) log: Arc<Mutex<Vec<u16>>>,
    pub(crate) records: Arc<Mutex<Vec<Record>>>,
    certificate: Vec<u8>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    done: Option<JoinHandle<usize>>,
}

pub(crate) fn start(change: impl FnOnce(&mut Config)) -> Fixture {
    start_app(false, change)
}

/// `protected` turns bearer protection on.
pub(crate) fn start_app(protected: bool, change: impl FnOnce(&mut Config)) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let web = dir.path().join("web");
    for sub in ["", "v3", "docs"] {
        std::fs::create_dir_all(web.join(sub)).unwrap();
        std::fs::write(web.join(sub).join("index.html"), format!("<p>{sub}</p>")).unwrap();
    }
    std::fs::write(web.join("app.js"), "x()").unwrap();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    std::fs::write(dir.path().join("cert.pem"), cert.cert.pem()).unwrap();
    std::fs::write(dir.path().join("key.pem"), cert.signing_key.serialize_pem()).unwrap();
    let unix = dir.path().join("netdata.sock");

    let mut config = Config {
        // two ports chosen by the kernel
        bind_to: format!(
            "127.0.0.1:0=dashboard^SSL=optional|registry|badges|management|netdata.conf|streaming|mcp [::1]:0=dashboard|streaming^SSL=force unix:{}",
            unix.display()
        ),
        max_sockets: 64,
        tls: Some(TlsConfig {
            key: dir.path().join("key.pem"),
            certificate: dir.path().join("cert.pem"),
            version: "1.3".into(),
            ciphers: "none".into(),
        }),
        ..Config::default()
    };
    config.headers.server_version = "v1".into();
    change(&mut config);

    let log = Arc::new(Mutex::new(Vec::new()));
    let records = Arc::new(Mutex::new(Vec::new()));
    let app = App {
        files: StaticFiles::new(web),
        protected,
        log: log.clone(),
        records: records.clone(),
    };
    let runtime = Runtime::new().unwrap();
    let _guard = runtime.enter();
    let server = Server::bind(config, Arc::new(app)).unwrap();
    let address = |i: usize| server.listeners()[i].address.unwrap();
    let (tcp, forced) = (address(0), address(1));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let done = runtime.spawn(server.run(async {
        let _ = stopped.await;
    }));
    drop(_guard);
    Fixture {
        runtime,
        _dir: dir,
        tcp,
        forced,
        #[cfg(unix)]
        unix,
        log,
        records,
        certificate: cert.cert.der().to_vec(),
        stop: Some(stop),
        done: Some(done),
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.stop.take().unwrap().send(());
        // a second panic would end all tests
        if !std::thread::panicking() {
            ended(&self.runtime, self.done.take().unwrap());
        }
    }
}

/// What a server returns that was told to stop.
#[track_caller]
pub(crate) fn ended(runtime: &Runtime, server: JoinHandle<usize>) -> usize {
    let end = in_time_async("the end of the server", server);
    runtime.block_on(end).unwrap()
}

pub(crate) fn tls_client(
    server: &Fixture,
) -> rustls::StreamOwned<rustls::ClientConnection, TcpStream> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(server.certificate.clone().into()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connection =
        rustls::ClientConnection::new(Arc::new(config), "localhost".try_into().unwrap()).unwrap();
    rustls::StreamOwned::new(connection, connect(server.forced))
}
