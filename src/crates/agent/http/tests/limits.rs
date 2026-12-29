// SPDX-License-Identifier: GPL-3.0-or-later
//! What the requests of all clients together may use, over real sockets.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

use nd_http::{Completed, Config, Handler, Lane, Later, Limits, Load, Request, Response, Server};

const MIB: usize = 1024 * 1024;

#[derive(Default)]
struct App {
    release: AtomicBool,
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

impl Handler for App {
    fn lane(&self, req: &Request) -> Lane {
        match req.path.as_str() {
            "/me" | "/later" => Lane::Light,
            _ => Lane::Heavy,
        }
    }

    fn handle(&self, req: &Request, resp: &mut Response) {
        match req.path.as_str() {
            "/big" => {
                // as a handler does that knows nothing of memory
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
                while !self.release.load(SeqCst) && !req.cancelled() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                resp.text(200, "slow");
            }
            "/later" => {
                self.pending.fetch_add(1, SeqCst);
                let pending = Pending(self.pending.clone());
                resp.later = Some(Later::new(async move {
                    let _pending = pending;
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
    done: Option<tokio::task::JoinHandle<()>>,
}

fn start(limits: Limits) -> Fixture {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        // none of this is for the pool that others use
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let config = Config {
        bind_to: "127.0.0.1:0=dashboard".into(),
        max_sockets: 256,
        ..Config::default()
    };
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
        let _ = self.stop.take().unwrap().send(());
        let done = self.done.take().unwrap();
        self.runtime.block_on(done).unwrap();
    }
}

impl Fixture {
    fn ask(&self, path: &str) -> TcpStream {
        let mut stream = TcpStream::connect(self.address).unwrap();
        let limit = Some(Duration::from_secs(20));
        stream.set_read_timeout(limit).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\n\r\n").unwrap();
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
fn a_client_has_to_read_at_a_pace() {
    let server = start(Limits {
        send_grace: Duration::from_millis(400),
        send_pace: 100 * MIB,
        ..Limits::default()
    });
    let mut slow = server.ask("/big");
    let started = Instant::now();
    let mut byte = [0; 512];
    // a read now and then does not hold the answer for ever
    while server.app.completed.load(SeqCst) == 0 {
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = slow.read(&mut byte);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(started.elapsed() >= Duration::from_millis(400));
    assert_eq!(server.load.figures().answer_bytes, 0);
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
    assert!(is_refusal(&read(open)));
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
