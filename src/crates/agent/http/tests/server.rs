//! A running server over real sockets. The redirect and host selection tables are those of
//! `web_client-unittest.c`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nd_http::route::{self, Api, ApiVersion, McpTransport};
use nd_http::{
    AccessPattern, Acl, Bearer, CloudScope, Completed, Config, Connection, Handler, Message,
    Protocol, Request, Response, Sender, Server, Session, StaticFiles, StreamReply, TlsConfig,
    execute_cloud,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Target, code, size, sent and wire bytes of a finished request.
type Record = (String, u16, usize, usize, usize);

struct Endpoints;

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

struct Echo;

impl Session for Echo {
    fn on_message(&mut self, ws: &Sender, message: Message) {
        ws.send(message);
    }
}

const KEY: &str = "0b6f3c1a-5d2e-4f7a-9c41-2a8d6e9b0f13";

struct Greet(String);

impl Session for Greet {
    fn on_connect(&mut self, ws: &Sender) {
        ws.send(Message::Text(self.0.clone()));
    }
    fn on_message(&mut self, _: &Sender, _: Message) {}
}

struct App {
    files: StaticFiles,
    protected: bool,
    log: Arc<Mutex<Vec<u16>>>,
    records: Arc<Mutex<Vec<Record>>>,
}

impl Handler for App {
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

struct Fixture {
    runtime: tokio::runtime::Runtime,
    dir: tempfile::TempDir,
    tcp: SocketAddr,
    forced: SocketAddr,
    #[cfg(unix)]
    unix: PathBuf,
    log: Arc<Mutex<Vec<u16>>>,
    records: Arc<Mutex<Vec<Record>>>,
    certificate: Vec<u8>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    done: Option<tokio::task::JoinHandle<usize>>,
}

fn start(change: impl FnOnce(&mut Config)) -> Fixture {
    start_app(false, change)
}

/// `protected` turns bearer protection on.
fn start_app(protected: bool, change: impl FnOnce(&mut Config)) -> Fixture {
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
    let runtime = tokio::runtime::Runtime::new().unwrap();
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
        dir,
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
        let done = self.done.take().unwrap();
        self.runtime.block_on(done).unwrap();
    }
}

fn connect(address: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
}

/// Sends a request and reads until the server closes.
fn exchange(address: SocketAddr, request: &[u8]) -> Vec<u8> {
    let mut stream = connect(address);
    stream.write_all(request).unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    reply
}

fn split(reply: &[u8]) -> (String, &[u8]) {
    let end = reply
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("no header end")
        + 4;
    (
        String::from_utf8_lossy(&reply[..end]).into_owned(),
        &reply[end..],
    )
}

fn get(address: SocketAddr, target: &str) -> (String, String) {
    let reply = exchange(address, format!("GET {target} HTTP/1.1\r\n\r\n").as_bytes());
    let (header, body) = split(&reply);
    (header, String::from_utf8_lossy(body).into_owned())
}

fn status(header: &str) -> u16 {
    header[9..12].parse().unwrap()
}

/// Reads one response of a kept connection.
fn read_response(stream: &mut impl Read) -> (String, Vec<u8>) {
    let mut reply = Vec::new();
    let mut byte = [0];
    while !reply.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        reply.push(byte[0]);
    }
    let header = String::from_utf8(reply).unwrap();
    let length = header
        .split("Content-Length: ")
        .nth(1)
        .map_or(0, |v| v.split("\r\n").next().unwrap().parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    (header, body)
}

#[test]
fn response_headers() {
    let server = start(|_| {});
    let reply = exchange(
        server.tcp,
        b"GET /api/v1/info?x=1 HTTP/1.1\r\nOrigin: http://a\r\n\
          X-Transaction-ID: 5a3e7b1c9d244f6a8b0e2c71d9f4a6e3\r\n\r\n",
    );
    let (header, body) = split(&reply);
    let body = std::str::from_utf8(body).unwrap();
    assert_eq!(body, "local V1 Some(\"info\") ?x=1 ");
    let date = header
        .split("Date: ")
        .nth(1)
        .unwrap()
        .split("\r\n")
        .next()
        .unwrap();
    // the header block of web_client_build_http_header()
    let expected = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nServer: Netdata Embedded HTTP Server v1\r\n\
         Access-Control-Allow-Origin: http://a\r\nAccess-Control-Allow-Credentials: true\r\n\
         Date: {date}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Cache-Control: no-cache, no-store, must-revalidate\r\nPragma: no-cache\r\n\
         Expires: {date}\r\nContent-Length: {}\r\n\
         X-Transaction-ID: 5a3e7b1c9d244f6a8b0e2c71d9f4a6e3\r\n\r\n",
        body.len()
    );
    assert_eq!(header, expected);
}

#[test]
fn options_and_errors() {
    let server = start(|_| {});
    let reply = exchange(server.tcp, b"OPTIONS /mcp HTTP/1.1\r\n\r\n");
    let (header, body) = split(&reply);
    assert_eq!(body, b"OK");
    assert!(
        header.contains(", authorization, mcp-protocol-version, mcp-session-id, last-event-id\r\n")
    );
    assert!(header.contains("Access-Control-Max-Age: 1209600\r\n"));
    assert!(!header.contains("Cache-Control"));

    let reply = exchange(server.tcp, b"HEAD / HTTP/1.1\r\n\r\n");
    let (header, body) = split(&reply);
    assert_eq!(status(&header), 400);
    assert_eq!(body, b"HTTP method requested is not supported...\r\n");

    let (header, body) = get(server.tcp, "/api/v9/x");
    assert_eq!(
        (status(&header), body.as_str()),
        (404, "Unsupported API version: v9")
    );
    let (header, body) = get(server.tcp, "/api");
    assert_eq!(
        (status(&header), body.as_str()),
        (400, "Which API version?")
    );
    let (header, body) = get(server.tcp, "/host/<x>/y");
    assert_eq!(status(&header), 404);
    assert_eq!(
        body,
        "This netdata does not maintain a database for host: &lt;x&gt;"
    );
}

#[test]
fn keep_alive() {
    let server = start(|_| {});
    let mut stream = connect(server.tcp);
    for n in 0..3 {
        write!(
            stream,
            "GET /api/v2/{n} HTTP/1.1\r\nConnection: keep-alive\r\n\r\n"
        )
        .unwrap();
        let (header, body) = read_response(&mut stream);
        assert!(header.contains("Connection: keep-alive\r\n"));
        assert_eq!(body, format!("local V2 Some(\"{n}\")  ").as_bytes());
    }
    stream
        .write_all(b"POST /api/v3/p HTTP/1.1\r\nContent-Length: 4\r\n\r\n")
        .unwrap();
    std::thread::sleep(Duration::from_millis(50));
    stream.write_all(b"body").unwrap();
    let (header, body) = read_response(&mut stream);
    assert!(header.contains("Connection: close\r\n"));
    assert_eq!(body, b"local V3 Some(\"p\")  body");
    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
}

#[test]
fn gzip_in_chunks() {
    let server = start(|_| {});
    let reply = exchange(
        server.tcp,
        b"GET /api/v1/big HTTP/1.1\r\nAccept-Encoding: deflate, gzip\r\n\r\n",
    );
    let (header, mut body) = split(&reply);
    assert!(header.contains("Content-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n"));
    assert!(!header.contains("Content-Length"));
    let mut compressed = Vec::new();
    loop {
        let line = body.windows(2).position(|w| w == b"\r\n").unwrap();
        let hex = std::str::from_utf8(&body[..line]).unwrap();
        let size = usize::from_str_radix(hex, 16).unwrap();
        body = &body[line + 2..];
        if size == 0 {
            break;
        }
        assert!(size <= 16 * 1024);
        compressed.extend_from_slice(&body[..size]);
        body = &body[size + 2..];
    }
    assert_eq!(body, b"\r\n");
    let mut plain = Vec::new();
    flate2::read::GzDecoder::new(&compressed[..])
        .read_to_end(&mut plain)
        .unwrap();
    assert_eq!(plain, b"0123456789".repeat(20_000));
}

#[test]
fn static_files_and_redirects() {
    let server = start(|_| {});
    let cases: [(&str, u16, Option<&str>); 13] = [
        ("/v3", 301, Some("./v3/")),
        ("/v3?a=1", 301, Some("./v3/?a=1")),
        ("/docs", 301, Some("./docs/")),
        ("/docs?a=1&b=2", 301, Some("./docs/?a=1&b=2")),
        (
            "/v3%3F/https:evil.example",
            301,
            Some("./https:evil.example/"),
        ),
        (
            "/v3%3F/https:evil.example?a=1",
            301,
            Some("./https:evil.example/?a=1"),
        ),
        (
            "/docs%3F/http:evil.example",
            301,
            Some("./http:evil.example/"),
        ),
        ("/v3%3F", 301, Some("./v3%3F/")),
        ("/v3%3F/", 400, None),
        ("/v3%3F/?a=1", 400, None),
        ("/docs%3F/", 400, None),
        ("/v3%3F/https:evil.example/", 400, None),
        ("/docs/", 200, None),
    ];
    for (target, code, location) in cases {
        let (header, _) = get(server.tcp, target);
        assert_eq!(status(&header), code, "{target}");
        match location {
            Some(l) => assert!(
                header.contains(&format!("\r\nLocation: {l}\r\n")),
                "{target}"
            ),
            None => assert!(!header.contains("\r\nLocation:"), "{target}"),
        }
        if code == 400 {
            assert!(header.contains("\r\nContent-Type: text/plain"), "{target}");
        }
    }

    let (header, body) = get(server.tcp, "/app.js");
    assert_eq!(body, "x()");
    assert!(header.contains("Content-Type: application/javascript; charset=utf-8\r\n"));
    assert!(header.contains("Cache-Control: public\r\n"));
    assert_eq!(get(server.tcp, "/").1, "<p></p>");
    assert_eq!(get(server.tcp, "/v1/app.js").1, "x()");
    assert_eq!(get(server.tcp, "/v3/nothing").1, "<p>v3</p>");
    assert_eq!(status(&get(server.tcp, "/nothing.js").0), 404);
    assert_eq!(status(&get(server.tcp, "/%2E%2E/key.pem").0), 400);
    assert_eq!(status(&get(server.tcp, "/a%20b").0), 400);
    assert_eq!(
        get(server.tcp, "/v1/v2/x").1,
        "Multiple dashboard versions given at the URL."
    );
}

#[test]
fn nothing_outside_the_web_directory_is_served() {
    let server = start(|_| {});
    // `key.pem` lies next to the web directory
    for target in [
        "/../key.pem",
        "/%2e%2e%2fkey.pem",
        "/v3/..%2F..%2Fkey.pem",
        "/..%5Ckey.pem",
        "/%5C..%5Ckey.pem",
        "/C:/Windows/win.ini",
        "/%5C%5Chost%5Cshare%5Cx",
        "//../key.pem",
        "/app.js::$DATA",
        "/app.js:stream",
        "/con",
        "/nul.js",
        "/v3/aux",
        "/app.js.",
        "/app.js%20",
        "/v3/../../key.pem",
        "/v3/.../.../key.pem",
        "/v3%2F..%5C..%5Ckey.pem",
        "/%252e%252e/key.pem",
        "/%c0%ae%c0%ae/key.pem",
        "/%EF%BC%8E%EF%BC%8E/key.pem",
        "/app.js%00/../../key.pem",
        "/v1/../key.pem",
        "/v9//../key.pem",
        // a short name of Windows, and its long forms for devices, shares and drives
        "/../KEY~1.PEM",
        "/V3~1/x.js",
        "/%5C%5C.%5CC:%5CWindows%5Cwin.ini",
        "/%5C%5C%3F%5CC:%5CWindows%5Cwin.ini",
        "//localhost/C$/Windows/win.ini",
        "/C:key.pem",
        "/COM1.js",
        "/CON/x.js",
        "/v3/::$INDEX_ALLOCATION/x.js",
    ] {
        let (header, body) = get(server.tcp, target);
        // a refusal, or an index of the dashboard for a name that no file has
        let code = status(&header);
        assert!(!body.contains("PRIVATE KEY"), "{target}");
        assert!(
            matches!(code, 400 | 404) || (code == 200 && body.starts_with("<p>")),
            "{target}: {code}"
        );
    }
    // names have no case on Windows, nor on most disks of macOS
    let (header, body) = get(server.tcp, "/APP.JS");
    if cfg!(windows) || cfg!(target_os = "macos") && status(&header) == 200 {
        assert_eq!(body, "x()");
    } else {
        assert_eq!(status(&header), 404);
    }
}

#[test]
fn a_second_server_on_the_port_fails() {
    let server = start(|_| {});
    let config = Config {
        bind_to: server.tcp.to_string(),
        ..Config::default()
    };
    let handler = Arc::new(|_: &Request, _: &mut Response| {});
    let error = Server::bind(config, handler).err().unwrap().to_string();
    assert!(error.contains("Is Netdata already running?"), "{error}");
}

/// The daemon of [`restarts_under_load`], a program of its own: it serves until its input ends.
fn daemon(bind_to: String) {
    let handler = Arc::new(|_: &Request, resp: &mut Response| {
        resp.text(200, "x".repeat(256 * 1024));
    });
    let config = Config {
        bind_to,
        ..Config::default()
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _guard = runtime.enter();
    let server = Server::bind(config, handler).unwrap();
    println!("\nlistening {}", server.listeners()[0].address.unwrap());
    runtime.block_on(server.run(async {
        let rest = tokio::task::spawn_blocking(|| std::io::stdin().read_to_end(&mut Vec::new()));
        let _ = rest.await;
    }));
}

/// A daemon that ends, cleanly or not, while clients are connected is followed by one that gets its port, and no other
/// program gets it while one listens.
#[test]
fn restarts_under_load() {
    const DAEMON: &str = "ND_HTTP_TEST_DAEMON";
    if let Ok(bind_to) = std::env::var(DAEMON) {
        return daemon(bind_to);
    }
    let start_daemon = |bind_to: &str| {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "restarts_under_load", "--nocapture"])
            .env(DAEMON, bind_to)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let address = lines.find_map(|line| {
            let line = line.unwrap();
            let address = line.strip_prefix("listening ")?;
            Some(address.parse::<SocketAddr>().unwrap())
        });
        (child, address.expect("the daemon did not start"), lines)
    };

    let (mut child, address, mut lines) = start_daemon("127.0.0.1:0");
    let over = Arc::new(AtomicBool::new(false));
    // some read their answers, some leave them
    let clients: Vec<_> = (0..8)
        .map(|n| {
            let over = over.clone();
            std::thread::spawn(move || {
                let mut kept = Vec::new();
                while !over.load(Ordering::Relaxed) {
                    let limit = Duration::from_millis(200);
                    let Ok(mut stream) = TcpStream::connect_timeout(&address, limit) else {
                        continue;
                    };
                    let _ = stream.set_read_timeout(Some(limit));
                    let _ = stream.write_all(b"GET /api/v1/x HTTP/1.1\r\n\r\n");
                    if n % 2 == 0 {
                        let _ = stream.read_to_end(&mut Vec::new());
                    } else {
                        kept.push(stream);
                        if kept.len() > 4 {
                            kept.remove(0);
                        }
                    }
                }
            })
        })
        .collect();

    for round in 0..100 {
        assert_eq!(status(&get(address, "/api/v1/x").0), 200, "{round}");
        if round % 25 == 0 {
            let config = Config {
                bind_to: address.to_string(),
                ..Config::default()
            };
            let handler = Arc::new(|_: &Request, _: &mut Response| {});
            let error = Server::bind(config, handler).err().unwrap().to_string();
            assert!(error.contains("Is Netdata already running?"), "{error}");
        }
        if round % 2 == 0 {
            child.kill().unwrap();
        } else {
            drop(child.stdin.take());
        }
        // what it still says must be read for it to end
        lines.by_ref().for_each(drop);
        child.wait().unwrap();
        (child, _, lines) = start_daemon(&address.to_string());
    }
    over.store(true, Ordering::Relaxed);
    clients.into_iter().for_each(|c| c.join().unwrap());
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn host_selection() {
    let server = start(|_| {});
    let app = App {
        files: StaticFiles::new(server.dir.path()),
        protected: false,
        log: Arc::default(),
        records: Arc::default(),
    };
    // like the C unit test, which calls the API dispatch: the last component is no endpoint
    for (path, code) in [
        ("/host/localhost/x", 404),
        ("/node/localhost/x", 404),
        ("/host/localhost/host/localhost/x", 404),
        ("/node/localhost/node/localhost/x", 404),
        ("/host/localhost/node/localhost/x", 404),
        ("/host/localhost/host/localhost/host/localhost/x", 400),
        ("/node/localhost/node/localhost/node/localhost/x", 400),
        ("/host/localhost/node/localhost/host/localhost/x", 400),
        ("/host/child/host/localhost/x", 400),
    ] {
        let raw = format!("GET {path} HTTP/1.1\r\n\r\n");
        let reply = execute_cloud(
            raw.as_bytes(),
            &app,
            &Default::default(),
            None,
            CloudScope::Full,
        );
        assert_eq!(reply.code, code, "{path}");
        let body = split(&reply.data).1;
        assert_eq!(
            body == b"Nesting of hosts is not allowed.",
            code == 400,
            "{path}"
        );
    }
    let (header, _) = get(server.tcp, "/host/child");
    assert!(header.contains("Location: ./child/\r\n"));
}

#[test]
fn access_lists() {
    let server = start(|c| {
        c.access.dashboard = AccessPattern::new("10.*", "no");
        c.access.registry = AccessPattern::new("10.*", "no");
        c.access.badges = AccessPattern::new("10.*", "no");
        c.access.management = AccessPattern::new("10.*", "no");
        c.access.netdata_conf = AccessPattern::new("10.*", "no");
        c.access.streaming = AccessPattern::new("!localhost *", "no");
    });
    let (header, body) = get(server.tcp, "/api/v1/info");
    assert_eq!(status(&header), 451);
    assert_eq!(body, "You need to be authorized to access this resource");
    // STREAM refusals have no header at all
    let reply = exchange(server.tcp, b"STREAM key=1 HTTP/1.1\r\n\r\n");
    assert_eq!(reply, b"You need to be authorized to access this resource");

    let closed = start(|c| c.access.connections = AccessPattern::new("10.*", "no"));
    let mut stream = connect(closed.tcp);
    let _ = stream.write_all(b"GET / HTTP/1.1\r\n\r\n");
    assert!(matches!(stream.read(&mut [0]), Ok(0) | Err(_)));
}

#[cfg(unix)]
#[test]
fn unix_socket() {
    let server = start(|_| {});
    let mut stream = UnixStream::connect(&server.unix).unwrap();
    stream
        .write_all(b"GET /netdata.conf HTTP/1.1\r\n\r\n")
        .unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    assert_eq!(split(&reply).1, b"[web]\n");
}

#[test]
fn an_incomplete_request_times_out() {
    let server = start(|c| c.first_request_timeout = Duration::from_millis(200));
    // an incomplete request does not outlive the first request timeout
    let reply = exchange(server.tcp, b"GET /");
    assert!(reply.is_empty());
}

fn tls_client(server: &Fixture) -> rustls::StreamOwned<rustls::ClientConnection, TcpStream> {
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

#[test]
fn tls_and_plain_on_one_port() {
    let server = start(|_| {});
    let reply = exchange(
        server.forced,
        b"GET /api/v1/x?q HTTP/1.1\r\nHost: h:1\r\n\r\n",
    );
    let (header, body) = split(&reply);
    assert!(header.starts_with("HTTP/1.1 399 Redirection\r\nLocation: https://h:1/api/v1/x?q\r\n"));
    assert!(!header.contains("Connection:"));
    assert!(body.starts_with(b"<!DOCTYPE html><!-- SPDX"));
    assert_eq!(server.log.lock().unwrap().as_slice(), [301]);

    let mut tls = tls_client(&server);
    tls.write_all(b"GET /api/v1/x HTTP/1.1\r\nConnection: keep-alive\r\n\r\n")
        .unwrap();
    let (header, body) = read_response(&mut tls);
    assert_eq!(status(&header), 200);
    assert_eq!(body, b"local V1 Some(\"x\")  ");
}

#[test]
fn stream_takeover() {
    let server = start(|_| {});
    assert_eq!(
        exchange(server.tcp, b"STREAM key=no HTTP/1.1\r\n\r\n"),
        b"denied"
    );
    {
        let mut stream = connect(server.tcp);
        stream
            .write_all(b"STREAM key=yes HTTP/1.1\r\n\r\n")
            .unwrap();
        let mut hello = [0; 5];
        stream.read_exact(&mut hello).unwrap();
        assert_eq!(&hello, b"HELLO");
        stream.write_all(b"ping").unwrap();
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"ping");
    }
    let mut tls = tls_client(&server);
    tls.write_all(b"STREAM key=yes HTTP/1.1\r\n\r\n").unwrap();
    let mut hello = [0; 5];
    tls.read_exact(&mut hello).unwrap();
    assert_eq!(&hello, b"HELLO");
}

#[test]
fn websocket() {
    let server = start(|_| {});
    let mut stream = connect(server.tcp);
    // the key and accept value of the example in RFC 6455
    stream
        .write_all(
            b"GET /echo HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
              Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
              Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n\r\n",
        )
        .unwrap();
    let (header, _) = read_response(&mut stream);
    assert_eq!(
        header,
        "HTTP/1.1 101 Switching Protocols\r\nServer: Netdata\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\
         Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits=15\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(b"\x81\x82\0\0\0\0hi").unwrap();
    let mut answer = [0; 4];
    stream.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"\x81\x02hi");
    stream.write_all(b"\x88\x82\0\0\0\0\x03\xe8").unwrap();
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"\x88\x02\x03\xe8");

    // as the reference daemon does, a broken handshake gets the request back
    let request = b"GET /nope HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
          Sec-WebSocket-Key: x\r\n\r\n";
    let refused = exchange(server.tcp, request);
    let (header, body) = split(&refused);
    assert_eq!(status(&header), 400);
    assert_eq!(body, request);
}

#[test]
fn shutdown_closes_websockets() {
    let server = start(|_| {});
    let mut stream = connect(server.tcp);
    stream
        .write_all(
            b"GET / HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
              Sec-WebSocket-Key: x\r\nSec-WebSocket-Protocol: echo\r\n\r\n",
        )
        .unwrap();
    let (header, _) = read_response(&mut stream);
    assert!(header.contains("Sec-WebSocket-Protocol: echo\r\n"));
    stream.write_all(b"\x81\x81\0\0\0\0a").unwrap();
    stream.read_exact(&mut [0; 3]).unwrap();
    drop(server);
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).unwrap();
    assert_eq!(&rest[2..4], 1001u16.to_be_bytes());
}

#[test]
fn cloud_requests() {
    let server = start(|_| {});
    let records = Arc::new(Mutex::new(Vec::new()));
    let app = App {
        files: StaticFiles::new(server.dir.path()),
        protected: false,
        log: Arc::default(),
        records: records.clone(),
    };
    let run = |raw: &[u8]| {
        let gzip = Some(Default::default());
        execute_cloud(raw, &app, &Default::default(), gzip, CloudScope::Full)
    };
    let reply = run(b"GET /host/child/api/v2/data?a HTTP/1.1\r\n\r\n");
    assert_eq!(reply.code, 200);
    assert_eq!(split(&reply.data).1, b"child V2 Some(\"data\") ?a ");
    let reply = run(b"GET /index.html HTTP/1.1\r\n\r\n");
    assert_eq!(
        (reply.code, split(&reply.data).1),
        (404, &b"Unknown API endpoint."[..])
    );
    let reply = run(b"GET /api/v1/big HTTP/1.1\r\nAccept-Encoding: gzip\r\n\r\n");
    let (header, body) = split(&reply.data);
    assert!(header.contains(&format!(
        "Content-Encoding: gzip\r\nContent-Length: {}\r\n",
        body.len()
    )));
    // every request is reported, with the sizes C logs
    let sent = body.len();
    let wire = reply.data.len();
    let mut logged = records.lock().unwrap().clone();
    assert_eq!(logged.len(), 3);
    assert_eq!(
        logged.pop(),
        Some(("/api/v1/big".into(), 200, 200_000, sent, wire))
    );

    assert_eq!(run(b"BAD").code, 400);
    assert!(run(b"BAD").data.is_empty());
    // no target was seen in these
    assert_eq!(records.lock().unwrap().len(), 3);
    run(b"GET /%zz HTTP/1.1\r\n\r\n");
    assert_eq!(records.lock().unwrap()[3].1, 400);
}

#[test]
fn what_cloud_may_reach_depends_on_the_scope() {
    let seen = Arc::new(Mutex::new(Acl::NONE));
    let inside = seen.clone();
    let handler = move |req: &Request, resp: &mut Response| {
        *inside.lock().unwrap() = req.acl;
        resp.code = 200;
    };
    for (scope, acl) in [
        (CloudScope::Full, Acl::ACLK | Acl::ALL_FEATURES),
        (CloudScope::LicenseManager, Acl::ACLK | Acl::NODES),
    ] {
        let raw = b"GET /api/v3/data HTTP/1.1\r\n\r\n";
        execute_cloud(raw, &handler, &Default::default(), None, scope);
        assert_eq!(*seen.lock().unwrap(), acl, "{scope:?}");
    }
}

/// Accepts one token, and notes what each request says of it.
struct Tokens(Arc<Mutex<Option<String>>>);

impl Handler for Tokens {
    fn handle(&self, req: &Request, resp: &mut Response) {
        *self.0.lock().unwrap() = req.verified_bearer.clone();
        resp.code = 200;
    }
    fn bearer(&self, token: &str) -> Bearer {
        if token == "good" {
            Bearer::Identity(Default::default())
        } else {
            Bearer::Unknown
        }
    }
}

#[test]
fn only_an_accepted_bearer_token_is_shown() {
    let seen = Arc::new(Mutex::new(None));
    let handler = Tokens(seen.clone());
    let cases = [
        ("Authorization: Bearer good", Some("good")),
        ("X-Netdata-Auth: Bearer good", Some("good")),
        ("Authorization: Bearer bad", None),
        ("Authorization: Basic good", None),
        ("X-Auth-Token: good", None),
    ];
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let guard = runtime.enter();
    let config = Config {
        bind_to: "127.0.0.1:0".into(),
        ..Config::default()
    };
    let server = Server::bind(config, Arc::new(Tokens(seen.clone()))).unwrap();
    let address = server.listeners()[0].address.unwrap();
    let serving = runtime.spawn(server.run(std::future::pending()));
    drop(guard);
    for (header, token) in cases {
        *seen.lock().unwrap() = None;
        let raw = format!("GET /api/v3/me HTTP/1.1\r\n{header}\r\n\r\n");
        // a request from Cloud identifies by its own headers only
        execute_cloud(
            raw.as_bytes(),
            &handler,
            &Default::default(),
            None,
            CloudScope::Full,
        );
        assert_eq!(*seen.lock().unwrap(), None, "{header}");
        exchange(address, raw.as_bytes());
        assert_eq!(seen.lock().unwrap().as_deref(), token, "{header}");
    }
    serving.abort();
}

#[test]
fn the_access_log_record() {
    let server = start(|_| {});
    let reply = exchange(
        server.tcp,
        b"GET /api/v1/big HTTP/1.1\r\nAccept-Encoding: gzip\r\n\r\n",
    );
    let (_, mut body) = split(&reply);
    let mut compressed = 0;
    loop {
        let line = body.windows(2).position(|w| w == b"\r\n").unwrap();
        let hex = std::str::from_utf8(&body[..line]).unwrap();
        let size = usize::from_str_radix(hex, 16).unwrap();
        if size == 0 {
            break;
        }
        compressed += size;
        body = &body[line + size + 4..];
    }
    for _ in 0..100 {
        if !server.records.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // `sent` is the compressed body alone, as in web_client_log_completed_request()
    let expected = ("/api/v1/big".into(), 200, 200_000, compressed, reply.len());
    assert_eq!(server.records.lock().unwrap()[0], expected);
}

#[test]
fn the_idle_timeout_covers_an_unfinished_first_request() {
    let server = start(|c| {
        c.first_request_timeout = Duration::ZERO;
        c.idle_timeout = Duration::from_millis(200);
    });
    // half a request line, and the start of a TLS handshake
    for (address, bytes) in [
        (server.tcp, &b"GET / HT"[..]),
        (server.forced, &b"\x16\x03\x01"[..]),
    ] {
        assert!(exchange(address, bytes).is_empty());
    }
}

#[test]
fn an_unusable_certificate_leaves_the_server_plain() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("broken.pem");
    std::fs::write(&file, "not a certificate").unwrap();
    let server = start(|c| {
        c.tls = Some(TlsConfig {
            key: file.clone(),
            certificate: file.clone(),
            version: "1.3".into(),
            ciphers: "none".into(),
        });
    });
    let (header, _) = get(server.tcp, "/api/v1/x");
    assert_eq!(status(&header), 200);
}

#[test]
fn mcp_preview_key_in_the_query() {
    let server = start_app(true, |_| {});
    let handshake = |query: &str| {
        let mut stream = connect(server.tcp);
        write!(
            stream,
            "GET /mcp{query} HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: x\r\n\r\n"
        )
        .unwrap();
        let (header, _) = read_response(&mut stream);
        (stream, status(&header))
    };
    assert_eq!(handshake("").1, 412);
    assert_eq!(handshake("?api_key=wrong").1, 412);
    // C takes these two as well
    for query in [format!("?api_key={KEY}zz"), format!("?xapi_key={KEY}")] {
        assert_eq!(handshake(&query).1, 412, "{query}");
    }
    for query in [format!("?api_key={KEY}&x=1"), format!("?a&api_key={KEY}")] {
        let (mut stream, code) = handshake(&query);
        assert_eq!(code, 101, "{query}");
        let expected = "God Admin 0x7ff";
        let mut frame = vec![0; 2 + expected.len()];
        stream.read_exact(&mut frame).unwrap();
        assert_eq!(&frame[2..], expected.as_bytes());
    }
}
