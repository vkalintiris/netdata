// SPDX-License-Identifier: GPL-3.0-or-later
//! What the requests of all clients together may use, over real sockets.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

use nd_http::{
    Completed, Config, Handler, Lane, Later, Limits, Load, Message, Protocol, Request, Response,
    Room, Sender, Server, Session,
};

const MIB: usize = 1024 * 1024;

#[derive(Default)]
struct App {
    release: AtomicBool,
    /// Lets the large answers that were waited for arrive.
    arrive: Arc<AtomicBool>,
    slow: AtomicUsize,
    acted: AtomicUsize,
    pending: Arc<AtomicUsize>,
    clients: AtomicIsize,
    received: AtomicUsize,
    completed: AtomicUsize,
}

struct Pending(Arc<AtomicUsize>);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

/// Asks for room for each answer that a message wants, and says whether it got it.
struct Asks(Room);

impl Session for Asks {
    fn on_message(&mut self, ws: &Sender, _: Message) {
        let reply = if self.0.grow(MIB) { "yes" } else { "no" };
        ws.send(Message::Text(reply.into()));
    }
}

impl Handler for App {
    fn lane(&self, req: &Request) -> Lane {
        match req.path.as_str() {
            "/me" | "/later" | "/table" | "/panic" | "/panic-later" => Lane::Light,
            _ => Lane::Heavy,
        }
    }

    fn handle(&self, req: &Request, resp: &mut Response) {
        match req.path.as_str() {
            "/big" => {
                if !req.room().grow(4 * MIB) {
                    return;
                }
                resp.code = 200;
                resp.body = vec![b'x'; 4 * MIB];
            }
            "/growing" => {
                let room = req.room();
                let mut body = Vec::new();
                while body.len() < 64 * MIB && room.grow(body.len()) {
                    body.resize(body.len() + MIB, b'x');
                }
                resp.text(200, body.len().to_string());
            }
            "/slow" => {
                self.slow.fetch_add(1, SeqCst);
                while !self.release.load(SeqCst) && !req.cancelled() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                self.slow.fetch_sub(1, SeqCst);
                resp.text(200, "slow");
            }
            "/acts" => {
                self.acted.fetch_add(1, SeqCst);
                resp.text(200, "done");
            }
            // looks after nothing and nobody
            "/deaf" => {
                while !self.release.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                resp.text(200, vec![b'd'; 2 * MIB]);
            }
            // a function: it acts, and has a large answer
            "/table" => {
                let (pending, arrive) = (self.pending.clone(), self.arrive.clone());
                let body = req.body.clone();
                resp.later = Some(Later::new(async move {
                    pending.fetch_add(1, SeqCst);
                    let _pending = Pending(pending);
                    while !arrive.load(SeqCst) {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    drop(body);
                    let mut resp = Response::default();
                    resp.text(200, vec![b't'; 4 * MIB]);
                    resp
                }));
            }
            "/panic" => panic!("on purpose"),
            "/panic-later" => {
                resp.later = Some(Later::new(async { panic!("on purpose") }));
            }
            "/waited" => {
                let waited = req.received().unwrap().elapsed();
                resp.text(200, waited.as_millis().to_string());
            }
            "/later" => {
                let pending = self.pending.clone();
                resp.later = Some(Later::new(async move {
                    pending.fetch_add(1, SeqCst);
                    let _pending = Pending(pending);
                    std::future::pending().await
                }));
            }
            "/soon" => {
                resp.later = Some(Later::new(async {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    let mut resp = Response::default();
                    resp.text(200, vec![b'y'; 200_000]);
                    resp
                }));
            }
            _ => {
                resp.text(200, "me");
            }
        }
    }

    fn websocket(&self, req: &Request, _: Protocol) -> Option<Box<dyn Session>> {
        Some(Box::new(Asks(req.room())))
    }

    fn completed(&self, _: &Request, done: &Completed) {
        self.received.fetch_add(done.received, SeqCst);
        self.completed.fetch_add(1, SeqCst);
    }

    fn connected(&self) {
        self.clients.fetch_add(1, SeqCst);
    }

    fn disconnected(&self) {
        self.clients.fetch_sub(1, SeqCst);
    }
}

struct Fixture {
    app: Arc<App>,
    address: SocketAddr,
    load: Load,
    runtime: tokio::runtime::Runtime,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    done: Option<tokio::task::JoinHandle<usize>>,
}

fn start(limits: Limits) -> Fixture {
    start_with(limits, |_| ())
}

fn start_with(limits: Limits, change: impl FnOnce(&mut Config)) -> Fixture {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        // none of this is for the pool that others use
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let mut config = Config {
        bind_to: "127.0.0.1:0=dashboard".into(),
        max_sockets: 256,
        ..Config::default()
    };
    change(&mut config);
    let app = Arc::new(App::default());
    let guard = runtime.enter();
    let server = Server::bind(config, app.clone())
        .unwrap()
        .with_limits(limits);
    let (address, load) = (server.listeners()[0].address.unwrap(), server.load());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let done = runtime.spawn(server.run(async {
        let _ = stopped.await;
    }));
    drop(guard);
    Fixture {
        app,
        address,
        load,
        runtime,
        stop: Some(stop),
        done: Some(done),
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.app.release.store(true, SeqCst);
        if self.stop.is_some() {
            self.stop();
        }
    }
}

impl Fixture {
    /// Stops the server and returns how many handlers still run.
    fn stop(&mut self) -> usize {
        let _ = self.stop.take().unwrap().send(());
        let done = self.done.take().unwrap();
        self.runtime.block_on(done).unwrap()
    }

    fn post(&self, path: &str, body: &[u8]) -> TcpStream {
        let mut stream = TcpStream::connect(self.address).unwrap();
        let limit = Some(Duration::from_secs(20));
        stream.set_read_timeout(limit).unwrap();
        let length = body.len();
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nContent-Length: {length}\r\n\r\n"
        )
        .unwrap();
        // who is refused early may close before all of it is written
        let _ = stream.write_all(body);
        stream
    }

    fn ask(&self, path: &str) -> TcpStream {
        let mut stream = TcpStream::connect(self.address).unwrap();
        let limit = Some(Duration::from_secs(20));
        stream.set_read_timeout(limit).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\n\r\n").unwrap();
        stream
    }

    /// Asks as a proxy does, for the user at `address`.
    fn ask_for(&self, address: &str, path: &str) -> TcpStream {
        let mut stream = TcpStream::connect(self.address).unwrap();
        let limit = Some(Duration::from_secs(20));
        stream.set_read_timeout(limit).unwrap();
        // what the user wrote comes first
        let users = format!("X-Forwarded-For: 198.51.100.7, {address}");
        write!(stream, "GET {path} HTTP/1.1\r\n{users}\r\n\r\n").unwrap();
        stream
    }

    fn get(&self, path: &str) -> String {
        read(self.ask(path))
    }
}

fn read(mut stream: TcpStream) -> String {
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    String::from_utf8(reply).unwrap()
}

fn wait(what: &str, until: impl Fn() -> bool) {
    let started = Instant::now();
    while !until() {
        assert!(started.elapsed() < Duration::from_secs(15), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn is_refusal(reply: &str) -> bool {
    reply.starts_with("HTTP/1.1 503 ") && reply.contains("\r\nRetry-After: 5\r\n")
}

#[test]
fn clients_that_never_read_do_not_fill_the_memory() {
    let server = start(Limits {
        answer_memory: 10 * MIB,
        ..Limits::default()
    });
    let mut silent = Vec::new();
    for n in 0..12 {
        silent.push(server.ask("/big"));
        // one by one, so that what is refused does not depend on time
        wait("an answer", || {
            let figures = server.load.figures();
            figures.refused as usize + figures.answer_bytes / (4 * MIB) > n
        });
    }
    let figures = server.load.figures();
    // two fit, and one may go beyond the limit
    assert_eq!(figures.refused, 9);
    assert!(figures.answer_bytes < 13 * MIB, "{figures:?}");
    assert!(is_refusal(&read(silent.pop().unwrap())));
    // a handler that asks for room stops early
    assert!(is_refusal(&server.get("/growing")));
    // small answers are never refused
    assert!(server.get("/me").ends_with("me"));

    drop(silent);
    wait("the memory comes back", || {
        server.load.figures().answer_bytes == 0
    });
    // alone, an answer may be larger than the limit
    assert!(server.get("/growing").ends_with(&(64 * MIB).to_string()));
}

#[test]
fn a_slow_client_gets_everything_and_a_silent_one_is_dropped() {
    let server = start_with(Limits::default(), |config| {
        config.idle_timeout = Duration::from_millis(500);
    });
    let silent = server.ask("/big");
    let mut slow = server.ask("/big");
    let started = Instant::now();
    let (mut got, mut buf) = (0, vec![0; 128 * 1024]);
    loop {
        match slow.read(&mut buf).unwrap() {
            0 => break,
            n => got += n,
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(got > 4 * MIB, "{got}");
    assert!(started.elapsed() > Duration::from_millis(600));
    wait("the silent one is dropped", || {
        server.load.figures().answer_bytes == 0
    });
    drop(silent);
}

/// Takes the only thread that one client can have.
fn take_thread(server: &Fixture) -> TcpStream {
    let slow = server.ask("/slow");
    wait("the thread is taken", || server.load.figures().running == 1);
    slow
}

fn narrow() -> Limits {
    Limits {
        threads: 1,
        answer_memory: 8 * MIB,
        ..Limits::default()
    }
}

#[test]
fn answers_that_arrive_are_counted() {
    let server = start(narrow());
    let slow = take_thread(&server);
    let asked: Vec<_> = (0..5).map(|_| server.ask("/table")).collect();
    wait("all started", || server.app.pending.load(SeqCst) == 5);
    server.app.arrive.store(true, SeqCst);
    // none is refused any more, and they count while they wait for a thread
    wait("the answers count", || {
        server.load.figures().answer_bytes >= 5 * 4 * MIB
    });
    assert_eq!(server.load.figures().refused, 0);
    drop((slow, asked));
}

#[test]
fn waiting_requests_of_one_client_take_half_of_the_memory() {
    let server = start(narrow());
    let _asked: Vec<_> = (0..100).map(|_| server.ask("/table")).collect();
    let started = || server.app.pending.load(SeqCst);
    wait("all started or refused", || {
        started() + server.load.figures().refused as usize == 100
    });
    // 64 KiB each, and a little for the request
    assert_eq!(started(), 63);
    // others have the rest
    let _other = server.ask_for("192.0.2.1", "/table");
    wait("another started", || started() == 64);
}

#[test]
fn a_client_that_leaves_before_its_answer_is_encoded_holds_nothing() {
    let server = start(narrow());
    let slow = take_thread(&server);
    let asked: Vec<_> = (0..5).map(|_| server.ask("/table")).collect();
    wait("all started", || server.app.pending.load(SeqCst) == 5);
    server.app.arrive.store(true, SeqCst);
    wait("they wait for the thread", || {
        server.load.figures().waiting == 5
    });
    drop(asked);
    wait("only the slow one is left", || {
        server.load.figures().waiting == 0 && server.app.clients.load(SeqCst) == 1
    });
    drop(slow);
}

#[test]
fn what_has_acted_is_answered_without_memory() {
    let server = start(Limits {
        threads: 2,
        ..narrow()
    });
    let act = server.ask("/table");
    wait("it started", || server.app.pending.load(SeqCst) == 1);
    let deaf = server.ask("/deaf");
    wait("it runs", || server.load.figures().running == 1);
    let silent: Vec<_> = (0..4).map(|_| server.ask("/big")).collect();
    wait("the memory is full", || {
        server.load.figures().refused > 0 && server.load.figures().running == 1
    });
    server.app.arrive.store(true, SeqCst);
    server.app.release.store(true, SeqCst);
    let (act, deaf) = (read(act), read(deaf));
    let ok = |reply: &str, size| reply.starts_with("HTTP/1.1 200 ") && reply.len() > size;
    assert_eq!((ok(&act, 4 * MIB), ok(&deaf, 2 * MIB)), (true, true));
    drop(silent);
}

#[test]
fn the_bodies_of_requests_count() {
    let server = start(narrow());
    let body = vec![b'b'; MIB - 100];
    let asked: Vec<_> = (0..30).map(|_| server.post("/table", &body)).collect();
    let started = || server.app.pending.load(SeqCst);
    wait("all started or refused", || {
        started() + server.load.figures().refused as usize == 30
    });
    // they are of one client, which gets half
    assert!((3..=4).contains(&started()), "{}", started());
    let figures = server.load.figures();
    assert!(
        figures.answer_bytes >= started() * (MIB - 100),
        "{figures:?}"
    );
    assert!(figures.answer_bytes < 5 * MIB, "{figures:?}");
    server.app.arrive.store(true, SeqCst);
    let replies: Vec<_> = asked.into_iter().map(read).collect();
    let refused = replies.iter().filter(|reply| is_refusal(reply)).count();
    assert_eq!(refused as u64, figures.refused);
}

#[test]
fn every_handler_ends_with_the_server() {
    let mut server = start(narrow());
    let slow = take_thread(&server);
    let begun = Instant::now();
    assert_eq!(server.stop(), 0);
    assert!(begun.elapsed() < Duration::from_secs(2));
    assert_eq!(server.app.slow.load(SeqCst), 0);
    drop(slow);

    // one that does not ask is reported
    let mut server = start(narrow());
    let deaf = server.ask("/deaf");
    wait("it runs", || server.load.figures().running == 1);
    assert_eq!(server.stop(), 1);
    drop(deaf);
}

#[test]
fn the_time_in_the_queue_counts() {
    let server = start(narrow());
    let slow = take_thread(&server);
    let waited = server.ask("/waited");
    wait("it waits", || server.load.figures().waiting == 1);
    std::thread::sleep(Duration::from_millis(100));
    drop(slow);
    let reply = read(waited);
    let ms: u64 = reply.rsplit("\r\n").next().unwrap().parse().unwrap();
    assert!(ms >= 100, "{ms}");
}

const KEEP: &str = "GET /me HTTP/1.1\r\nConnection: keep-alive\r\n\r\n";

#[test]
fn every_request_has_to_arrive_in_time() {
    let server = start_with(Limits::default(), |config| {
        config.first_request_timeout = Duration::from_millis(500);
    });
    let mut stream = TcpStream::connect(server.address).unwrap();
    let mut buf = [0; 4096];
    // to be idle for longer is allowed
    for _ in 0..2 {
        write!(stream, "{KEEP}").unwrap();
        assert!(stream.read(&mut buf).unwrap() > 0);
        std::thread::sleep(Duration::from_millis(700));
    }
    write!(stream, "GET /").unwrap();
    let begun = Instant::now();
    while stream.write_all(b"x").is_ok() {
        assert!(begun.elapsed() < Duration::from_secs(5), "still open");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(begun.elapsed() >= Duration::from_millis(450));
}

#[test]
fn a_handler_that_panics_is_answered() {
    let server = start(Limits::default());
    for path in ["/panic", "/panic-later"] {
        let reply = server.get(path);
        assert!(reply.starts_with("HTTP/1.1 500 "), "{path}: {reply}");
    }
}

#[test]
fn a_second_request_in_one_write_is_not_lost() {
    let server = start(Limits::default());
    let post = "POST /me HTTP/1.1\r\nConnection: keep-alive\r\nContent-Length: 2\r\n\r\nab";
    for first in [KEEP, post] {
        let mut stream = TcpStream::connect(server.address).unwrap();
        let limit = Some(Duration::from_secs(5));
        stream.set_read_timeout(limit).unwrap();
        let both = [first, KEEP].concat();
        stream.write_all(both.as_bytes()).unwrap();
        // the first is answered, and the client is told to ask again for the second
        let reply = read(stream);
        assert_eq!(reply.matches("HTTP/1.1 200 ").count(), 1, "{reply}");
        assert!(reply.contains("\r\nConnection: close\r\n"), "{reply}");
    }
}

#[test]
fn slow_requests_do_not_stall_light_ones() {
    let server = start(Limits {
        threads: 2,
        queue_wait: Duration::from_millis(300),
        ..Limits::default()
    });
    let slow: Vec<_> = (0..20).map(|_| server.ask("/slow")).collect();
    wait("the threads are taken", || {
        server.load.figures().running == 2
    });
    let started = Instant::now();
    assert!(server.get("/me").ends_with("me"));
    assert!(started.elapsed() < Duration::from_millis(250));
    // who waits too long is told so
    wait("refusals", || server.load.figures().refused == 18);
    server.app.release.store(true, SeqCst);
    let replies: Vec<_> = slow.into_iter().map(read).collect();
    let refused = replies.iter().filter(|reply| is_refusal(reply)).count();
    assert_eq!(refused, 18);
}

#[test]
fn a_client_that_leaves_the_queue_costs_nothing() {
    let server = start(Limits {
        threads: 1,
        ..Limits::default()
    });
    let slow = server.ask("/slow");
    wait("it runs", || server.load.figures().running == 1);
    let queued: Vec<_> = (0..5).map(|_| server.ask("/slow")).collect();
    wait("they wait", || server.load.figures().waiting == 5);
    drop(queued);
    wait("they are gone", || server.load.figures().waiting == 0);
    drop(slow);
    wait("it stops", || server.load.figures().running == 0);
}

#[test]
fn waiting_for_others_takes_no_thread() {
    let server = start(Limits {
        threads: 1,
        ..Limits::default()
    });
    let waiting: Vec<_> = (0..100).map(|_| server.ask("/later")).collect();
    wait("all wait", || server.app.pending.load(SeqCst) == 100);
    assert!(server.get("/me").ends_with("me"));
    // a large one is compressed and sent like any other
    let soon = server.get("/soon");
    assert!(soon.starts_with("HTTP/1.1 200 ") && soon.ends_with(&"y".repeat(200_000)));
    // and nothing goes on for a client that left
    drop(waiting);
    wait("all ended", || server.app.pending.load(SeqCst) == 0);
    // nor does it hold up the end of the server
    let open = server.ask("/later");
    wait("it waits", || server.app.pending.load(SeqCst) == 1);
    drop(server);
    let reply = read(open);
    assert!(reply.starts_with("HTTP/1.1 503 ") && !is_refusal(&reply));
}

#[test]
fn clients_and_bytes_are_counted() {
    let server = start(Limits::default());
    let idle = TcpStream::connect(server.address).unwrap();
    wait("a client", || server.app.clients.load(SeqCst) == 1);
    server.get("/me");
    drop(idle);
    wait("nobody", || server.app.clients.load(SeqCst) == 0);
    let request = "GET /me HTTP/1.1\r\n\r\n";
    assert_eq!(server.app.received.load(SeqCst), request.len());
}

#[test]
fn a_websocket_keeps_its_place_among_the_connections() {
    // one listener, one connection
    let server = start_with(Limits::default(), |config| config.max_sockets = 2);
    let mut ws = TcpStream::connect(server.address).unwrap();
    let handshake = "GET /echo HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                     Sec-WebSocket-Key: x\r\nSec-WebSocket-Version: 13\r\n\r\n";
    ws.write_all(handshake.as_bytes()).unwrap();
    let mut answer = [0; 12];
    ws.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"HTTP/1.1 101");
    let mut next = server.ask("/me");
    let short = Some(Duration::from_millis(200));
    next.set_read_timeout(short).unwrap();
    assert!(next.read_exact(&mut answer).is_err());
    drop(ws);
    next.set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    assert!(read(next).ends_with("me"));
}

#[test]
fn a_websocket_that_was_refused_room_gets_it_when_there_is_some() {
    let server = start(narrow());
    let mut ws = TcpStream::connect(server.address).unwrap();
    ws.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let handshake = "GET /echo HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                     Sec-WebSocket-Key: x\r\nSec-WebSocket-Version: 13\r\n\r\n";
    ws.write_all(handshake.as_bytes()).unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        ws.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    let ask = |ws: &mut TcpStream| {
        // a text frame with a mask that changes nothing
        ws.write_all(&[0x81, 0x81, 0, 0, 0, 0, b'?']).unwrap();
        let mut frame = [0; 2];
        ws.read_exact(&mut frame).unwrap();
        let mut text = vec![0; usize::from(frame[1])];
        ws.read_exact(&mut text).unwrap();
        String::from_utf8(text).unwrap()
    };

    // two answers that nobody reads fill the memory, the second one beyond the limit
    let silent: Vec<_> = (0..2).map(|_| server.ask("/big")).collect();
    wait("the memory is full", || {
        server.load.figures().answer_bytes > 8 * MIB
    });
    assert_eq!(ask(&mut ws), "no");
    drop(silent);
    wait("the memory comes back", || {
        server.load.figures().answer_bytes < MIB
    });
    assert_eq!(ask(&mut ws), "yes");
}

#[test]
fn slow_readers_give_their_memory_to_others() {
    let server = start(narrow());
    let slow: Vec<_> = (0..2).map(|_| server.ask("/big")).collect();
    wait("the memory is full", || {
        server.load.figures().answer_bytes > 8 * MIB
    });
    // each takes 20 KB a second
    let stop = Arc::new(AtomicBool::new(false));
    let readers: Vec<_> = slow
        .into_iter()
        .map(|mut stream| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut buf = [0; 2000];
                while !stop.load(SeqCst) && matches!(stream.read(&mut buf), Ok(1..)) {
                    std::thread::sleep(Duration::from_millis(100));
                }
            })
        })
        .collect();
    assert!(is_refusal(&server.get("/big")));
    let begun = Instant::now();
    while is_refusal(&server.get("/big")) {
        assert!(begun.elapsed() < Duration::from_secs(40), "still full");
        std::thread::sleep(Duration::from_millis(500));
    }
    stop.store(true, SeqCst);
    readers.into_iter().for_each(|r| r.join().unwrap());
}

#[test]
fn bodies_that_do_not_end_leave_half_of_the_memory() {
    let server = start(narrow());
    let mut open = Vec::new();
    for _ in 0..12 {
        let mut stream = TcpStream::connect(server.address).unwrap();
        write!(stream, "POST /me HTTP/1.1\r\nContent-Length: {MIB}\r\n\r\n").unwrap();
        let _ = stream.write_all(&vec![b'b'; MIB - 1000]);
        open.push(stream);
    }
    wait("refusals", || server.load.figures().refused > 0);
    std::thread::sleep(Duration::from_millis(300));
    let figures = server.load.figures();
    // what is small is not refused
    assert!(figures.answer_bytes < 9 * MIB / 2, "{figures:?}");
    assert!(server.get("/big").len() > 4 * MIB);
}

#[test]
fn users_behind_a_local_proxy_share_the_threads() {
    let server = start(narrow());
    let _slow: Vec<_> = (0..5)
        .map(|_| server.ask_for("192.0.2.1", "/slow"))
        .collect();
    wait("others wait", || {
        let figures = server.load.figures();
        (figures.running, figures.waiting) == (1, 4)
    });
    let reply = read(server.ask_for("192.0.2.2", "/waited"));
    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    assert_eq!(server.load.figures().waiting, 4);
}

#[test]
fn a_body_in_chunks_is_refused_at_once() {
    let server = start(Limits::default());
    let mut stream = TcpStream::connect(server.address).unwrap();
    let limit = Some(Duration::from_secs(5));
    stream.set_read_timeout(limit).unwrap();
    let request = "POST /me HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n";
    stream.write_all(request.as_bytes()).unwrap();
    assert!(read(stream).starts_with("HTTP/1.1 411 Length Required\r\n"));
}

#[test]
fn a_client_that_asks_is_told_to_go_on() {
    let server = start(Limits::default());
    let mut stream = TcpStream::connect(server.address).unwrap();
    let limit = Some(Duration::from_secs(5));
    stream.set_read_timeout(limit).unwrap();
    let request = "POST /me HTTP/1.1\r\nExpect: 100-continue\r\nContent-Length: 2\r\n\r\n";
    stream.write_all(request.as_bytes()).unwrap();
    let mut word = [0; 25];
    stream.read_exact(&mut word).unwrap();
    assert_eq!(&word, b"HTTP/1.1 100 Continue\r\n\r\n");
    stream.write_all(b"ab").unwrap();
    let reply = read(stream);
    assert!(reply.starts_with("HTTP/1.1 200 ") && reply.ends_with("me"));
}

#[test]
fn what_waits_when_the_server_stops_is_not_started() {
    let mut server = start(narrow());
    let deaf = server.ask("/deaf");
    wait("it runs", || server.load.figures().running == 1);
    let queued: Vec<_> = (0..3).map(|_| server.ask("/acts")).collect();
    wait("they wait", || server.load.figures().waiting == 3);
    let replies = std::thread::spawn(move || queued.into_iter().map(read).collect::<Vec<_>>());
    server.stop();
    for reply in replies.join().unwrap() {
        assert!(is_refusal(&reply), "{reply}");
    }
    server.app.release.store(true, SeqCst);
    drop(deaf);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(server.app.acted.load(SeqCst), 0);
}
