//! The log of the dial loop, tests 72 to 76: a failed dial, a reason that
//! changes, the link after failures, a new target, and the key in no line.
//!
//! Each test installs a subscriber as the default of its own thread. The
//! tests run on a current-thread runtime (checked when the subscriber is
//! installed), so every task the manager spawns, the dial loop among them,
//! runs on that thread and logs to that subscriber; the lines each test
//! expects from the dial loop show that it does.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::Level;

use super::manager::{follow, manager, node, quick, target, until};
use super::*;
use crate::lab::LabService;

const NOT_ADMITTED: &str = "not admitted by the far node";

/// One line a test expects, or a line captured from this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    level: Level,
    message: String,
    fields: BTreeMap<String, String>,
}

fn line(level: Level, message: &str, fields: &[(&str, &str)]) -> Line {
    let mut map = BTreeMap::new();
    for (name, value) in fields {
        map.insert((*name).to_owned(), (*value).to_owned());
    }

    Line {
        level,
        message: message.to_owned(),
        fields: map,
    }
}

/// The warning of a failure that starts a streak or changes its reason.
fn failed(address: SocketAddr, reason: &str, error: &str) -> Line {
    let address = address.to_string();
    let fields = [
        ("address", address.as_str()),
        ("reason", reason),
        ("error", error),
    ];
    line(Level::WARN, "link dial failed", &fields)
}

fn adopted(peer: &str) -> Line {
    let hostname = node(peer).hostname;
    let fields = [
        ("peer", peer),
        ("hostname", hostname.as_str()),
        ("direction", "Dialled"),
    ];
    line(Level::INFO, "link adopted", &fields)
}

/// The line of a link after a streak, without the time since the first
/// failure, which differs from run to run.
fn up_after(address: SocketAddr, failed_dials: u64) -> Line {
    let (address, failed_dials) = (address.to_string(), failed_dials.to_string());
    let fields = [
        ("address", address.as_str()),
        ("failed_dials", failed_dials.as_str()),
    ];
    line(Level::INFO, "link up after failed dials", &fields)
}

/// Every event, and the fields of every span, logged on the thread of the
/// test while the subscriber was its default.
#[derive(Clone, Default)]
struct Capture {
    events: Arc<Mutex<Vec<(String, Line)>>>,
    spans: Arc<Mutex<Vec<String>>>,
    next_span: Arc<AtomicU64>,
}

impl Capture {
    /// Installs a new capture as the default of this thread, for as long as
    /// the guard lives.
    fn install() -> (Capture, tracing::subscriber::DefaultGuard) {
        let flavor = tokio::runtime::Handle::current().runtime_flavor();
        assert_eq!(
            flavor,
            tokio::runtime::RuntimeFlavor::CurrentThread,
            "the manager's tasks must run on the thread of the capture"
        );

        let capture = Capture::default();
        let guard = tracing::subscriber::set_default(capture.clone());
        (capture, guard)
    }

    /// The warning and info lines of this crate, in order. The time since
    /// the first failure is checked for presence and left out.
    fn told(&self) -> Vec<Line> {
        let events = self.events.lock().unwrap();
        let mut told = Vec::new();

        for (target, line) in events.iter() {
            if !target.starts_with("netdata_engine_link") {
                continue;
            }
            if line.level != Level::WARN && line.level != Level::INFO {
                continue;
            }
            let mut line = line.clone();
            if line.message == "link up after failed dials" {
                let since = line.fields.remove("since_first_failure");
                assert!(since.is_some(), "no time since the first failure: {line:?}");
            }
            told.push(line);
        }
        told
    }

    /// The level and the reason of every failed dial, in order.
    fn dials(&self) -> Vec<(Level, String)> {
        let events = self.events.lock().unwrap();
        let mut dials = Vec::new();

        for (_, line) in events.iter() {
            if line.message != "link dial failed" {
                continue;
            }
            let reason = line.fields.get("reason").cloned().unwrap_or_default();
            dials.push((line.level, reason));
        }
        dials
    }

    /// Waits until `n` failed dials are captured.
    async fn failed_dials(&self, n: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        while self.dials().len() < n {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{} failed dials, not {n}: {:?}",
                self.dials().len(),
                self.dials()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Every captured text: the target, message and fields of each event,
    /// and the name and fields of each span.
    fn texts(&self) -> Vec<String> {
        let mut texts = Vec::new();

        for (target, line) in self.events.lock().unwrap().iter() {
            texts.push(format!("{target} {line:?}"));
        }
        for span in self.spans.lock().unwrap().iter() {
            texts.push(span.clone());
        }
        texts
    }
}

/// The message and the other fields of an event or a span.
#[derive(Default)]
struct Fields {
    message: String,
    fields: BTreeMap<String, String>,
}

impl Fields {
    fn put(&mut self, field: &tracing::field::Field, value: String) {
        match field.name() {
            "message" => self.message = value,
            name => {
                self.fields.insert(name.to_owned(), value);
            }
        }
    }
}

impl tracing::field::Visit for Fields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.put(field, value.to_owned());
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.put(field, format!("{value:?}"));
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let mut fields = Fields::default();
        span.record(&mut fields);
        let text = format!(
            "{} {} {:?}",
            span.metadata().name(),
            fields.message,
            fields.fields
        );
        self.spans.lock().unwrap().push(text);

        tracing::span::Id::from_u64(self.next_span.fetch_add(1, Ordering::Relaxed) + 1)
    }

    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        let mut fields = Fields::default();
        values.record(&mut fields);
        let text = format!("{} {:?}", fields.message, fields.fields);
        self.spans.lock().unwrap().push(text);
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields::default();
        event.record(&mut fields);

        let line = Line {
            level: *event.metadata().level(),
            message: fields.message,
            fields: fields.fields,
        };
        let target = event.metadata().target().to_owned();
        self.events.lock().unwrap().push((target, line));
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// What the scripted acceptor does with one connection.
#[derive(Debug, Clone, Copy)]
enum Act {
    /// Closes it unread, as an agent without an engine does.
    Close,
    /// Runs the setup and refuses the node as not admitted.
    Refuse,
    /// Runs the setup, admits any key and keeps the link.
    Admit,
}

/// An acceptor that is not a manager, as node `PARENT_GUID`: it does with
/// each connection what its script says, in order. A connection after the
/// script is held open and unread, so its dial neither fails nor succeeds
/// within a test (the setup limit is 10 s).
struct Scripted {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Scripted {
    async fn start(addr: SocketAddr, script: Vec<Act>) -> Scripted {
        let socket = tokio::net::TcpListener::bind(addr).await.unwrap();
        let addr = socket.local_addr().unwrap();

        let task = tokio::spawn(async move {
            let parent = node(PARENT_GUID);
            let config = LinkConfig::default();
            let mut kept = Vec::new();
            let mut held = Vec::new();

            for n in 0.. {
                let (tcp, _) = socket.accept().await.unwrap();
                let services = LabService::new().services();
                let tls = AcceptTls::None;

                match script.get(n) {
                    Some(Act::Close) => drop(tcp),
                    Some(Act::Refuse) => {
                        let refused =
                            accept(tcp, CLIENT_IP, tls, &parent, &RefuseAll, services, &config);
                        assert!(refused.await.is_err());
                    }
                    Some(Act::Admit) => {
                        let admit = AdmitAll::default();
                        let link = accept(tcp, CLIENT_IP, tls, &parent, &admit, services, &config);
                        kept.push(link.await.unwrap());
                    }
                    None => held.push(tcp),
                }
            }
        });

        Scripted { addr, task }
    }
}

impl Drop for Scripted {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// An address on which nothing listens, and the error a connect to it gets.
async fn closed_port() -> (SocketAddr, String) {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    drop(socket);

    let refused = tokio::net::TcpStream::connect(addr).await.unwrap_err();
    (addr, format!("connect failed: {refused}"))
}

async fn link_to_parent(manager: &Manager) {
    until(manager, Duration::from_secs(5), |links| {
        links.len() == 1
            && links[0].peer.machine_guid == PARENT_GUID
            && links[0].direction == Direction::Dialled
    })
    .await;
}

fn reasons(dials: &[(Level, &str)]) -> Vec<(Level, String)> {
    let mut owned = Vec::new();
    for (level, reason) in dials {
        owned.push((*level, (*reason).to_owned()));
    }
    owned
}

// Test 72. Ten dials refused as not admitted: one warning, then nine debug
// lines, and no info line.
#[tokio::test]
async fn ten_failures_of_one_reason_give_one_warning() {
    let (capture, _guard) = Capture::install();
    let child_manager = manager(CHILD_GUID, quick());
    let parent = Scripted::start("127.0.0.1:0".parse().unwrap(), vec![Act::Refuse; 10]).await;

    let _target = follow(&child_manager, Some(target(parent.addr, None)));
    capture.failed_dials(10).await;
    // A further dial is held, not failed; give it time to show otherwise.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let expected = vec![failed(parent.addr, "not admitted", NOT_ADMITTED)];
    assert_eq!(capture.told(), expected);
    let mut dials = vec![(Level::WARN, "not admitted")];
    dials.extend([(Level::DEBUG, "not admitted"); 9]);
    assert_eq!(capture.dials(), reasons(&dials));
}

// Test 73. Nothing listens at first; then the node is refused as not
// admitted twice, then the connection is closed unread twice: one warning
// per reason, and debug lines for the repeats.
#[tokio::test]
async fn a_reason_that_changes_twice_gives_three_warnings() {
    let (capture, _guard) = Capture::install();
    let child_manager = manager(CHILD_GUID, quick());
    let (addr, cannot_connect) = closed_port().await;

    let _target = follow(&child_manager, Some(target(addr, None)));
    capture.failed_dials(2).await;
    let script = vec![Act::Refuse, Act::Refuse, Act::Close, Act::Close];
    let parent = Scripted::start(addr, script).await;
    // A dial may still have met the closed port while the port was bound.
    let unanswered = capture.dials().len();
    capture.failed_dials(unanswered + 4).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let expected = vec![
        failed(addr, "cannot connect", &cannot_connect),
        failed(addr, "not admitted", NOT_ADMITTED),
        failed(
            addr,
            "closed before the answer",
            &DialError::Closed.to_string(),
        ),
    ];
    assert_eq!(capture.told(), expected);

    let mut dials = vec![(Level::WARN, "cannot connect")];
    for _ in 1..unanswered {
        dials.push((Level::DEBUG, "cannot connect"));
    }
    dials.extend([
        (Level::WARN, "not admitted"),
        (Level::DEBUG, "not admitted"),
        (Level::WARN, "closed before the answer"),
        (Level::DEBUG, "closed before the answer"),
    ]);
    assert_eq!(capture.dials(), reasons(&dials));
    drop(parent);
}

// Test 74. Three refusals, then the link: after the line of the link, one
// info line with the three failed dials.
#[tokio::test]
async fn the_link_after_failures_says_how_many() {
    let (capture, _guard) = Capture::install();
    let child_manager = manager(CHILD_GUID, quick());
    let script = vec![Act::Refuse, Act::Refuse, Act::Refuse, Act::Admit];
    let parent = Scripted::start("127.0.0.1:0".parse().unwrap(), script).await;

    let _target = follow(&child_manager, Some(target(parent.addr, None)));
    link_to_parent(&child_manager).await;

    let expected = vec![
        failed(parent.addr, "not admitted", NOT_ADMITTED),
        adopted(PARENT_GUID),
        up_after(parent.addr, 3),
    ];
    assert_eq!(capture.told(), expected);
    let dials = [
        (Level::WARN, "not admitted"),
        (Level::DEBUG, "not admitted"),
        (Level::DEBUG, "not admitted"),
    ];
    assert_eq!(capture.dials(), reasons(&dials));
}

// Test 74, the other half: a link with no failure before it has its line
// and no other.
#[tokio::test]
async fn the_link_with_no_failure_before_it_says_nothing_more() {
    let (capture, _guard) = Capture::install();
    let child_manager = manager(CHILD_GUID, quick());
    let parent = Scripted::start("127.0.0.1:0".parse().unwrap(), vec![Act::Admit]).await;

    let _target = follow(&child_manager, Some(target(parent.addr, None)));
    link_to_parent(&child_manager).await;

    assert_eq!(capture.told(), vec![adopted(PARENT_GUID)]);
    assert!(capture.dials().is_empty(), "{:?}", capture.dials());
}

// Test 75. Two refusals by the first target; the second target refuses for
// the same reason, which starts a new streak with its own warning, and its
// link counts only its own failures.
#[tokio::test]
async fn a_new_target_starts_a_new_streak() {
    let (capture, _guard) = Capture::install();
    let child_manager = manager(CHILD_GUID, quick());
    let any: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let first = Scripted::start(any, vec![Act::Refuse, Act::Refuse]).await;
    let second = Scripted::start(any, vec![Act::Refuse, Act::Refuse, Act::Admit]).await;

    let targets = follow(&child_manager, Some(target(first.addr, None)));
    capture.failed_dials(2).await;
    targets.send(Some(target(second.addr, None))).unwrap();
    link_to_parent(&child_manager).await;

    let expected = vec![
        failed(first.addr, "not admitted", NOT_ADMITTED),
        failed(second.addr, "not admitted", NOT_ADMITTED),
        adopted(PARENT_GUID),
        up_after(second.addr, 2),
    ];
    assert_eq!(capture.told(), expected);
    let dials = [
        (Level::WARN, "not admitted"),
        (Level::DEBUG, "not admitted"),
        (Level::WARN, "not admitted"),
        (Level::DEBUG, "not admitted"),
    ];
    assert_eq!(capture.dials(), reasons(&dials));
}

// Test 76. The key is a known marker. The target is set after the dial loop
// started (its change is logged), the node is refused twice, then linked,
// then the manager shuts down. No captured line of any level, and no span,
// has the marker.
#[tokio::test]
async fn the_key_is_in_no_line() {
    const MARKER: &str = "key-marker-5a7c19e2";

    let (capture, _guard) = Capture::install();
    let child_manager = manager(CHILD_GUID, quick());
    let script = vec![Act::Refuse, Act::Refuse, Act::Admit];
    let parent = Scripted::start("127.0.0.1:0".parse().unwrap(), script).await;

    let targets = follow(&child_manager, None);
    // The dial loop takes the first target when it starts; it must have.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let marked = DialTarget {
        api_key: ApiKey::new(MARKER),
        ..target(parent.addr, None)
    };
    targets.send(Some(marked)).unwrap();
    link_to_parent(&child_manager).await;

    let expected = vec![
        failed(parent.addr, "not admitted", NOT_ADMITTED),
        adopted(PARENT_GUID),
        up_after(parent.addr, 2),
    ];
    assert_eq!(capture.told(), expected);

    child_manager.shutdown();
    until(&child_manager, Duration::from_secs(1), |links| {
        links.is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let texts = capture.texts();
    assert!(
        texts
            .iter()
            .any(|text| text.contains("link target changed")),
        "the change of target was not captured"
    );
    for text in &texts {
        assert!(!text.contains(MARKER), "the key is in: {text}");
    }
}
