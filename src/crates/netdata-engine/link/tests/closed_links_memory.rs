//! The memory of links: a parent manager accepts links from many child
//! managers in one process, then every child shuts down, in cycles. A counting
//! global allocator gives the bytes the program holds.
//!
//! Phase one: the links only come up and close. Phase two: on some of the
//! links the child asks for eight `Count` streams of large messages and never
//! reads them, then drops them, before the links close.
//!
//! What the test asserts, from the bytes held:
//! - after every cycle they come back to the same value: nothing of a closed
//!   link stays reachable;
//! - while the links are up, the bytes per link, and the extra bytes per
//!   stalled link, stay under a bound.
//!
//! It prints the resident memory (`VmRSS`) after each cycle and asserts
//! nothing on it. Resident memory follows the highest amount ever allocated
//! and wanders below it from cycle to cycle. What a link allocates is what the
//! allocator can keep after it closes, so that is what the test bounds.
//!
//! Its own binary, so the counting allocator and the process's memory belong
//! to this test only; run it alone:
//!
//!   cargo test -p netdata-engine-link --features lab --test closed_links_memory -- --nocapture
#![cfg(all(feature = "lab", target_os = "linux"))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use netdata_engine_link::lab::{LabService, pb};
use netdata_engine_link::{
    AcceptTls, Admission, ApiKey, DialTarget, DialTls, LocalNode, Manager, ManagerConfig, NoRoutes,
    Refusal, Services,
};

// ---------------------------------------------------------------------------
// the bytes the program holds

struct Counting;

static LIVE: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            LIVE.fetch_add(
                new_size as isize - layout.size() as isize,
                Ordering::Relaxed,
            );
        }
        p
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn live_bytes() -> i64 {
    LIVE.load(Ordering::Relaxed) as i64
}

fn live_kib() -> i64 {
    live_bytes() / 1024
}

fn rss_kib() -> i64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kib = rest.trim().trim_end_matches("kB").trim();
            return kib.parse().expect("VmRSS in kB");
        }
    }
    panic!("no VmRSS in /proc/self/status");
}

// ---------------------------------------------------------------------------
// the numbers

/// Links that come up and close in each cycle.
const LINKS: usize = 200;
/// Of those, the links with stalled calls in phase two.
const STALLED: usize = 20;
/// Streams per stalled link, and the size of each of their messages: the
/// largest `Count` payload a link allows with its default configuration.
const STREAMS: usize = 8;
const MESSAGE: u32 = 65_521;
const CYCLES: usize = 10;

/// The bytes held after the last cycle may exceed the bytes held after
/// cycle `FROM_CYCLE` by at most `BOUND_LIVE_GROWTH_KIB`, in each phase.
const FROM_CYCLE: usize = 6;
const BOUND_LIVE_GROWTH_KIB: i64 = 512;
/// The bytes held per link while the links are up and idle, above the bytes
/// held with no link. Both ends of each link live in this process, so this
/// is the cost of a link at both of its ends. Measured (2026-11-29, debug
/// build, 8 KiB lane buffers and 16 KiB below yamux): 273038 to 273152
/// bytes over five runs, the same in every cycle.
const BOUND_UP_BYTES_PER_LINK: i64 = 512 * 1024;
/// The extra bytes held per stalled link while its streams are stalled.
/// Measured as above: 3845469 to 3845603 bytes.
const BOUND_STALLED_BYTES_PER_LINK: i64 = 8 * 1024 * 1024;

const KEY: &str = "11111111-2222-3333-4444-555555555555";
const PARENT: &str = "00000000-0000-4000-8000-0000000000aa";
const WAIT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// the engines

struct KeyCheck;

impl Admission for KeyCheck {
    async fn admit(&self, _: &str, _: &str, api_key: &ApiKey, _: &str) -> Result<(), Refusal> {
        match api_key.expose() == KEY {
            true => Ok(()),
            false => Err(Refusal::new("unknown api key")),
        }
    }
}

fn node(machine_guid: &str) -> LocalNode {
    LocalNode {
        machine_guid: machine_guid.to_owned(),
        hostname: format!("host-{}", &machine_guid[24..]),
    }
}

fn child_guid(i: usize) -> String {
    format!("00000000-0000-4000-9000-{:012x}", i + 1)
}

/// The parent: a manager serving the lab service, fed by a listener loop.
async fn parent() -> (Manager, SocketAddr, tokio::task::JoinHandle<()>) {
    let manager = Manager::new(
        node(PARENT),
        LabService::new().services(),
        Arc::new(NoRoutes),
        ManagerConfig::default(),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();

    let accepting = manager.clone();
    let listener = tokio::spawn(async move {
        loop {
            let (tcp, _) = socket.accept().await.unwrap();
            let manager = accepting.clone();
            tokio::spawn(async move {
                let _ = manager
                    .accept(tcp, "127.0.0.1", AcceptTls::None, &KeyCheck)
                    .await;
            });
        }
    });

    (manager, addr, listener)
}

/// A child that dials the parent.
fn child(i: usize, parent: SocketAddr) -> Manager {
    let manager = Manager::new(
        node(&child_guid(i)),
        Services::new(),
        Arc::new(NoRoutes),
        ManagerConfig::default(),
    );
    let target = DialTarget {
        address: parent,
        tls: DialTls::Off,
        api_key: ApiKey::new(KEY),
        expect: Some(PARENT.to_owned()),
    };
    let (_, targets) = tokio::sync::watch::channel(Some(target));
    manager.follow(targets);
    manager
}

/// Waits until the parent holds `count` links.
async fn links(parent: &Manager, count: usize) {
    let mut changes = parent.changes();
    let deadline = tokio::time::Instant::now() + WAIT;

    while parent.links().len() != count {
        let changed = tokio::time::timeout_at(deadline, changes.changed()).await;
        assert!(
            changed.is_ok(),
            "the parent holds {} links, not {count}",
            parent.links().len()
        );
    }
}

/// Waits until the runtime runs only `tasks` tasks.
async fn tasks(tasks: usize) {
    let metrics = tokio::runtime::Handle::current().metrics();
    let deadline = tokio::time::Instant::now() + WAIT;

    while metrics.num_alive_tasks() > tasks {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} tasks are alive, not {tasks}",
            metrics.num_alive_tasks()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Eight unread `Count` streams from the child to the parent; returned so
/// the caller drops them.
async fn stall(child: &Manager) -> Vec<tonic::codec::Streaming<pb::CountChunk>> {
    let channel = child.channel(PARENT, WAIT).await.unwrap();
    let mut streams = Vec::with_capacity(STREAMS);

    for _ in 0..STREAMS {
        let mut client = pb::lab_client::LabClient::new(channel.clone());
        let request = pb::CountRequest {
            count: u64::MAX,
            size: MESSAGE,
            pause_ms: 0,
        };
        streams.push(client.count(request).await.unwrap().into_inner());
    }
    streams
}

/// What one cycle measured.
struct Sample {
    /// Resident memory after every link closed, KiB.
    rss: i64,
    /// Bytes held after every link closed, KiB.
    held: i64,
    /// Bytes held per link while the links were up, above the bytes held
    /// before the cycle.
    up_per_link: i64,
    /// Extra bytes held per stalled link while its streams were stalled, in
    /// phase two.
    stalled_per_link: Option<i64>,
}

/// One cycle: every child links, `stalled` of them stall and unstall, every
/// child shuts down. Samples the bytes held with every link up, while the
/// streams are stalled, and once every link is gone and its tasks have ended.
async fn cycle(parent: &Manager, addr: SocketAddr, base_tasks: usize, stalled: usize) -> Sample {
    let held_before = live_bytes();
    let mut children = Vec::with_capacity(LINKS);

    for i in 0..LINKS {
        children.push(child(i, addr));
    }
    links(parent, LINKS).await;
    // the children's ends finish their setup too
    tokio::time::sleep(Duration::from_millis(200)).await;
    let held_up = live_bytes();
    let up_per_link = (held_up - held_before) / LINKS as i64;

    let mut stalled_per_link = None;

    if stalled > 0 {
        let mut held = Vec::new();
        for child in &children[..stalled] {
            held.push(stall(child).await);
        }
        // the parent fills the windows of the unread streams
        tokio::time::sleep(Duration::from_millis(500)).await;
        stalled_per_link = Some((live_bytes() - held_up) / stalled as i64);
        drop(held);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    for child in &children {
        child.shutdown();
    }
    drop(children);
    links(parent, 0).await;
    tasks(base_tasks).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    Sample {
        rss: rss_kib(),
        held: live_kib(),
        up_per_link,
        stalled_per_link,
    }
}

/// Prints every value of a phase; returns the growth of the bytes held from
/// cycle `FROM_CYCLE` to the last, KiB.
fn report(name: &str, samples: &[Sample]) -> i64 {
    let mut rss = Vec::new();
    let mut held = Vec::new();
    let mut up = Vec::new();
    let mut stalled = Vec::new();

    for sample in samples {
        rss.push(sample.rss.to_string());
        held.push(sample.held.to_string());
        up.push(sample.up_per_link.to_string());
        if let Some(bytes) = sample.stalled_per_link {
            stalled.push(bytes.to_string());
        }
    }
    println!("{name}: resident KiB after each cycle: {}", rss.join(" "));
    println!("{name}: held KiB after each cycle: {}", held.join(" "));
    println!(
        "{name}: held bytes per link up, each cycle: {}",
        up.join(" ")
    );
    if !stalled.is_empty() {
        println!(
            "{name}: extra held bytes per stalled link, each cycle: {}",
            stalled.join(" ")
        );
    }

    samples[samples.len() - 1].held - samples[FROM_CYCLE - 1].held
}

#[test]
fn closed_links_leave_no_memory_behind() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let (idle, stalled) = runtime.block_on(async {
        let (parent, addr, listener) = parent().await;
        // this test's task and the listener
        let base_tasks = tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks();
        println!(
            "before the first cycle: resident {} KiB, held {} KiB",
            rss_kib(),
            live_kib()
        );

        let mut idle = Vec::with_capacity(CYCLES);

        for _ in 0..CYCLES {
            idle.push(cycle(&parent, addr, base_tasks, 0).await);
        }
        let mut stalled = Vec::with_capacity(CYCLES);

        for _ in 0..CYCLES {
            stalled.push(cycle(&parent, addr, base_tasks, STALLED).await);
        }

        parent.shutdown();
        listener.abort();
        (idle, stalled)
    });

    let idle_live = report("links that only came up", &idle);
    let stalled_live = report(
        &format!("{STALLED} of the links with {STREAMS} stalled streams"),
        &stalled,
    );

    let mut failures = Vec::new();

    for (name, live) in [
        ("links that only came up", idle_live),
        ("links with stalled streams", stalled_live),
    ] {
        if live > BOUND_LIVE_GROWTH_KIB {
            failures.push(format!(
                "{name}: the bytes held grew by {live} KiB from cycle {FROM_CYCLE} to cycle {CYCLES} \
                 (bound {BOUND_LIVE_GROWTH_KIB}): something of a closed link stays reachable"
            ));
        }
    }
    for (phase, samples) in [("phase one", &idle), ("phase two", &stalled)] {
        for (c, sample) in samples.iter().enumerate() {
            if sample.up_per_link > BOUND_UP_BYTES_PER_LINK {
                failures.push(format!(
                    "{phase}, cycle {}: a link up holds {} bytes per link at its two ends \
                     (bound {BOUND_UP_BYTES_PER_LINK})",
                    c + 1,
                    sample.up_per_link
                ));
            }
            if let Some(bytes) = sample.stalled_per_link
                && bytes > BOUND_STALLED_BYTES_PER_LINK
            {
                failures.push(format!(
                    "{phase}, cycle {}: a link with {STREAMS} stalled streams holds {bytes} more \
                     bytes per link (bound {BOUND_STALLED_BYTES_PER_LINK})",
                    c + 1
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
