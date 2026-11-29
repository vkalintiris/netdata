//! Checks 62 to 67 (task 5c): a link on a network that delays packets, loses
//! them and goes silent. Two link managers run in this process: P accepts on
//! a loopback listener, C dials P through its own dial loop; both serve the
//! lab service and use the library's default configuration, so the keepalive,
//! the setup limit and the dial loop's delays are the library's own.
//!
//! The caller (`run-net-checks.sh`) runs the probe inside a private network
//! namespace and puts the network profile on that namespace's loopback. For
//! the blackhole it gives the probe the two commands that start and end it;
//! the probe runs them itself, so every time it prints is on its own clock.
//!
//! One check per run, one line: `PASS <number> <name>: <measurements>` or
//! `FAIL <number> <name>: <measurements>; failed: <what>`. The check `idle`
//! is one step of the search for the loss at which a link takes a slow
//! network for a dead one: it prints `SEARCH <profile>: ...` and judges
//! nothing.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tracing_subscriber::Layer;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use netdata_engine_link::lab::pb as lab;

const PARENT_GUID: &str = "00000000-0000-4000-8000-0000000000aa";
const CHILD_GUID: &str = "00000000-0000-4000-8000-0000000000cc";

/// The largest payload of a lab `Count` message a link allows: a chunk adds
/// at most 15 bytes to its payload, and a message on a link is at most
/// 65 536 bytes (decision 22).
const LARGEST_COUNT_PAYLOAD: u32 = 65_521;

/// For the first link under a profile; the dial loop retries within it.
/// At 50 % loss a first link took 39 s.
const LINK_WAIT: Duration = Duration::from_secs(120);
/// How often the checks look at the managers' links.
const POLL: Duration = Duration::from_millis(5);
/// A call that ends later than its deadline by more than this is late.
const LATE: Duration = Duration::from_millis(250);
/// An outer bound on every call, far beyond its own deadline, so a call
/// the library never ends cannot hang the check; such a call is late.
const SAFETY: Duration = Duration::from_secs(10);

/// net-setup: links brought up per profile.
const SETUP_RUNS: usize = 5;

/// net-calls.
const ECHOES: usize = 1000;
const ECHOES_IN_FLIGHT: usize = 8;
const ECHO_DEADLINE: Duration = Duration::from_secs(10);
const ECHO_PAYLOAD: usize = 1024;

const MIB: u64 = 1024 * 1024;

/// net-blackhole.
const BLACKHOLE_FOR: Duration = Duration::from_secs(40);
const KEEPALIVE_MARGIN: Duration = Duration::from_secs(5);
const DEADLINE_CALL: Duration = Duration::from_secs(5);
const REPEATED_WITHIN: Duration = Duration::from_secs(120);
/// The stream in flight: small messages at a slow pace, read as they come.
const IN_FLIGHT_SIZE: u32 = 1024;
const IN_FLIGHT_PAUSE_MS: u32 = 20;
const IN_FLIGHT_READ: Duration = Duration::from_secs(1);
/// For the new link and the echo after the blackhole.
const AFTER_WAIT: Duration = Duration::from_secs(60);

/// net-flap.
const FLAPS: usize = 10;
const FLAP_ON: Duration = Duration::from_secs(5);
const FLAP_OFF: Duration = Duration::from_secs(5);
const FLAP_DEADLINE: Duration = Duration::from_secs(2);
const FLAP_IN_FLIGHT: usize = 8;

#[derive(clap::Args)]
pub(crate) struct NetCheckArgs {
    /// net-setup, net-calls, net-stream, net-quiet, net-blackhole, net-flap, or idle (a step of
    /// the search).
    #[arg(long)]
    check: String,
    /// The network profile on the loopback, for the printed line.
    #[arg(long, default_value = "clean")]
    profile: String,
    /// TLS on the link: P's certificate (PEM), which C trusts. With --key.
    #[arg(long, requires = "key")]
    cert: Option<PathBuf>,
    /// P's private key (PEM). With --cert.
    #[arg(long, requires = "cert")]
    key: Option<PathBuf>,
    /// The command that starts the blackhole, run with `sh -c`.
    #[arg(long)]
    blackhole_on: Option<String>,
    /// The command that ends the blackhole, run with `sh -c`.
    #[arg(long)]
    blackhole_off: Option<String>,
    /// net-quiet and idle: how long the link stays idle, seconds.
    #[arg(long, default_value_t = 300)]
    quiet_secs: u64,
    /// net-stream: the time limit of each stream, seconds.
    #[arg(long, default_value_t = 1800)]
    stream_limit_secs: u64,
    /// net-stream: the size of the stream, MiB, in messages of the largest
    /// payload.
    #[arg(long, default_value_t = 100)]
    stream_mib: u64,
}

/// The `netcheck` command.
pub(crate) fn netcheck(args: &NetCheckArgs) -> std::process::ExitCode {
    // The library's own lines (links adopted and lost, every failed dial
    // with its delay) go to standard error, which the script keeps in a log
    // beside the output.
    let filter = tracing_subscriber::filter::Targets::new()
        .with_default(tracing_subscriber::filter::LevelFilter::WARN)
        .with_target(
            "netdata_engine_link",
            tracing_subscriber::filter::LevelFilter::INFO,
        )
        .with_target(
            "netdata_engine_link::manager",
            tracing_subscriber::filter::LevelFilter::DEBUG,
        );
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .with_filter(filter),
        )
        .init();

    let (number, name) = match args.check.as_str() {
        "net-setup" => ("62", "net-setup"),
        "net-calls" => ("63", "net-calls"),
        "net-stream" => ("64", "net-stream"),
        "net-quiet" => ("65", "net-quiet"),
        "net-blackhole" => ("66", "net-blackhole"),
        "net-flap" => ("67", "net-flap"),
        "idle" => ("-", "idle"),
        other => {
            eprintln!("unknown check {other}");
            return std::process::ExitCode::FAILURE;
        }
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("build the tokio runtime");

    let outcome = runtime.block_on(async {
        let net = Net::new(args)?;
        match name {
            "net-setup" => net.setup().await,
            "net-calls" => net.calls().await,
            "net-stream" => net.stream().await,
            "net-quiet" => net.quiet().await,
            "net-blackhole" => net.blackhole().await,
            "net-flap" => net.flap().await,
            _ => net.idle().await,
        }
    });
    // Tasks of the managers may still be closing links.
    runtime.shutdown_timeout(Duration::from_secs(2));

    let label = format!(
        "profile {}, {}",
        args.profile,
        if args.cert.is_some() {
            "TLS"
        } else {
            "plaintext"
        }
    );
    match (name, outcome) {
        ("idle", Ok(detail)) => {
            println!("SEARCH {}: {detail}", args.profile);
            std::process::ExitCode::SUCCESS
        }
        ("idle", Err(e)) => {
            println!("SEARCH {}: error: {e}", args.profile);
            std::process::ExitCode::FAILURE
        }
        (_, Ok(detail)) => {
            println!("PASS {number} {name}: {label}: {detail}");
            std::process::ExitCode::SUCCESS
        }
        (_, Err(detail)) => {
            println!("FAIL {number} {name}: {label}: {detail}");
            std::process::ExitCode::FAILURE
        }
    }
}

// --------------------------------------------------------------------------------------------------------------------
// the two managers

/// Admits the one key of this run.
#[derive(Clone)]
struct KeyCheck {
    key: netdata_engine_link::ApiKey,
}

impl netdata_engine_link::Admission for KeyCheck {
    async fn admit(
        &self,
        _machine_guid: &str,
        _hostname: &str,
        api_key: &netdata_engine_link::ApiKey,
        _client_ip: &str,
    ) -> Result<(), netdata_engine_link::Refusal> {
        match api_key == &self.key {
            true => Ok(()),
            false => Err(netdata_engine_link::Refusal::new("unknown api key")),
        }
    }
}

/// P: a manager fed by a loopback listener.
struct Parent {
    manager: netdata_engine_link::Manager,
    address: std::net::SocketAddr,
    listener: tokio::task::JoinHandle<()>,
}

impl Drop for Parent {
    fn drop(&mut self) {
        self.listener.abort();
        self.manager.shutdown();
    }
}

/// C: a manager that follows P.
struct Child {
    manager: netdata_engine_link::Manager,
}

impl Drop for Child {
    fn drop(&mut self) {
        self.manager.shutdown();
    }
}

/// A change of the link a manager holds with the other one.
#[derive(Debug, Clone, Copy)]
enum Change {
    Up,
    Lost,
}

/// Every change of one manager's link with the other one, as it was seen.
struct Recorder {
    events: Arc<Mutex<Vec<(Instant, Change)>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Recorder {
    fn events(&self) -> Vec<(Instant, Change)> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The first loss at or after `from`.
    fn first_lost(&self, from: Instant) -> Option<Instant> {
        for (at, change) in self.events() {
            if at >= from && matches!(change, Change::Lost) {
                return Some(at);
            }
        }
        None
    }

    /// The first link up at or after `from`.
    fn first_up(&self, from: Instant) -> Option<Instant> {
        for (at, change) in self.events() {
            if at >= from && matches!(change, Change::Up) {
                return Some(at);
            }
        }
        None
    }

    fn losses(&self) -> usize {
        let mut losses = 0;
        for (_, change) in self.events() {
            if matches!(change, Change::Lost) {
                losses += 1;
            }
        }
        losses
    }

    fn ups(&self) -> usize {
        let mut ups = 0;
        for (_, change) in self.events() {
            if matches!(change, Change::Up) {
                ups += 1;
            }
        }
        ups
    }
}

/// The `since` of the link `manager` holds with `peer` in `direction`.
fn since_of(
    manager: &netdata_engine_link::Manager,
    peer: &str,
    direction: netdata_engine_link::Direction,
) -> Option<Instant> {
    for link in manager.links() {
        if link.direction == direction && link.peer.machine_guid == peer {
            return Some(link.since);
        }
    }
    None
}

/// Records the changes of the link `manager` holds with `peer`.
fn record(
    manager: &netdata_engine_link::Manager,
    peer: &'static str,
    direction: netdata_engine_link::Direction,
) -> Recorder {
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut changes = manager.changes();
    let manager = manager.clone();
    let kept = events.clone();

    let task = tokio::spawn(async move {
        let mut current = since_of(&manager, peer, direction);
        while changes.changed().await.is_ok() {
            let at = Instant::now();
            let next = since_of(&manager, peer, direction);
            if next == current {
                continue;
            }

            let mut events = kept.lock().unwrap_or_else(|e| e.into_inner());
            if current.is_some() {
                events.push((at, Change::Lost));
            }
            if next.is_some() {
                events.push((at, Change::Up));
            }
            current = next;
        }
    });
    Recorder { events, task }
}

/// What names the link between P and C: its `since` on C and on P. A new
/// link has new values.
type Identity = (Instant, Instant);

struct Net<'a> {
    args: &'a NetCheckArgs,
    accept: netdata_engine_link::AcceptTls,
    dial: netdata_engine_link::DialTls,
    key: netdata_engine_link::ApiKey,
    // The start of the run; the identities are printed from it.
    started: Instant,
}

impl<'a> Net<'a> {
    fn new(args: &'a NetCheckArgs) -> Result<Net<'a>, String> {
        let (accept, dial) = match (&args.cert, &args.key) {
            (Some(cert), Some(key)) => {
                let server = netdata_engine_link::server_config(cert, key)
                    .map_err(|e| format!("TLS server configuration: {e}"))?;
                // C trusts P's certificate itself, as streaming trusts a
                // configured certificate.
                let policy = netdata_engine_link::TrustPolicy {
                    verify_certificate: true,
                    verify_server_name: false,
                    ca_file: Some(cert.clone()),
                    ca_path: None,
                };
                let client = netdata_engine_link::client_config(&policy)
                    .map_err(|e| format!("TLS client configuration: {e}"))?;
                let server_name = rustls::pki_types::ServerName::try_from("localhost".to_string())
                    .map_err(|e| format!("server name: {e}"))?;
                (
                    netdata_engine_link::AcceptTls::Required(server),
                    netdata_engine_link::DialTls::On {
                        config: client,
                        server_name,
                    },
                )
            }
            _ => (
                netdata_engine_link::AcceptTls::None,
                netdata_engine_link::DialTls::Off,
            ),
        };

        Ok(Net {
            args,
            accept,
            dial,
            key: netdata_engine_link::ApiKey::new(crate::parents::random_uuid()?),
            started: Instant::now(),
        })
    }

    async fn parent(&self) -> Result<Parent, String> {
        let manager = netdata_engine_link::Manager::new(
            netdata_engine_link::LocalNode {
                machine_guid: PARENT_GUID.to_string(),
                hostname: "net-parent".to_string(),
            },
            netdata_engine_link::lab::LabService::new().services(),
            Arc::new(netdata_engine_link::NoRoutes),
            netdata_engine_link::ManagerConfig::default(),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("cannot listen on the loopback: {e}"))?;
        let address = socket
            .local_addr()
            .map_err(|e| format!("the listener's address: {e}"))?;

        let accepting = manager.clone();
        let tls = self.accept.clone();
        let admission = KeyCheck {
            key: self.key.clone(),
        };
        let listener = tokio::spawn(async move {
            loop {
                let tcp = match socket.accept().await {
                    Ok((tcp, _)) => tcp,
                    Err(e) => {
                        eprintln!("accept on the loopback listener: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let manager = accepting.clone();
                let tls = tls.clone();
                let admission = admission.clone();
                tokio::spawn(async move {
                    let _ = manager.accept(tcp, "127.0.0.1", tls, &admission).await;
                });
            }
        });

        Ok(Parent {
            manager,
            address,
            listener,
        })
    }

    fn child(&self, parent: &Parent) -> Child {
        let manager = netdata_engine_link::Manager::new(
            netdata_engine_link::LocalNode {
                machine_guid: CHILD_GUID.to_string(),
                hostname: "net-child".to_string(),
            },
            netdata_engine_link::lab::LabService::new().services(),
            Arc::new(netdata_engine_link::NoRoutes),
            netdata_engine_link::ManagerConfig::default(),
        );
        let target = netdata_engine_link::DialTarget {
            address: parent.address,
            tls: self.dial.clone(),
            api_key: self.key.clone(),
            expect: Some(PARENT_GUID.to_string()),
        };
        // The sender is dropped: the manager then keeps this target.
        let (_, targets) = tokio::sync::watch::channel(Some(target));
        manager.follow(targets);
        Child { manager }
    }

    /// P, C, and their first link.
    async fn pair(&self) -> Result<(Parent, Child, Identity), String> {
        let parent = self.parent().await?;
        let child = self.child(&parent);
        let first = linked(&parent, &child, LINK_WAIT).await?;
        Ok((parent, child, first))
    }

    fn name(&self, identity: Identity) -> String {
        let (c, p) = identity;
        format!(
            "(C {:.3} s, P {:.3} s)",
            c.saturating_duration_since(self.started).as_secs_f64(),
            p.saturating_duration_since(self.started).as_secs_f64()
        )
    }

    fn blackhole_commands(&self) -> Result<(&str, &str), String> {
        match (&self.args.blackhole_on, &self.args.blackhole_off) {
            (Some(on), Some(off)) => Ok((on, off)),
            _ => Err("--blackhole-on and --blackhole-off are required".to_string()),
        }
    }

    // ----------------------------------------------------------------------------------------------------------------
    // 62

    async fn setup(&self) -> Result<String, String> {
        let limit = netdata_engine_link::LinkConfig::default().setup_timeout;
        let mut times = Vec::with_capacity(SETUP_RUNS);
        let mut failures = Vec::new();

        for run in 0..SETUP_RUNS {
            let parent = self.parent().await?;
            let started = Instant::now();
            let child = self.child(&parent);
            match linked(&parent, &child, LINK_WAIT).await {
                Ok(_) => times.push(started.elapsed()),
                Err(e) => failures.push(format!("run {}: {e}", run + 1)),
            }
            drop(child);
            drop(parent);
        }

        let mut listed = Vec::new();
        for time in &times {
            listed.push(format!("{:.1}", millis(*time)));
        }
        let mut sorted = times.clone();
        sorted.sort();
        let detail = format!(
            "from the start of C's manager to the link held by both: {} ms; median {}, highest {}; limit \
             {} (the setup limit)",
            listed.join(" "),
            rank_ms(&sorted, 0.5),
            rank_ms(&sorted, 1.0),
            secs(limit)
        );
        for (run, time) in times.iter().enumerate() {
            if *time > limit {
                failures.push(format!("run {}: {} is above the limit", run + 1, ms(*time)));
            }
        }
        verdict(detail, failures)
    }

    // ----------------------------------------------------------------------------------------------------------------
    // 63

    async fn calls(&self) -> Result<String, String> {
        let (parent, child, _) = self.pair().await?;
        let channel = child
            .manager
            .channel(PARENT_GUID, Duration::ZERO)
            .await
            .map_err(|e| format!("no channel to P: {e}"))?;

        let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut workers = tokio::task::JoinSet::new();
        for _ in 0..ECHOES_IN_FLIGHT {
            let channel = channel.clone();
            let next = next.clone();
            workers.spawn(async move {
                let mut done = Vec::new();
                while next.fetch_add(1, Ordering::Relaxed) < ECHOES {
                    let started = Instant::now();
                    let outcome = echo(channel.clone(), ECHO_DEADLINE).await;
                    done.push((started.elapsed(), outcome));
                }
                done
            });
        }

        let mut latencies = Vec::with_capacity(ECHOES);
        let mut others = std::collections::BTreeMap::new();
        while let Some(joined) = workers.join_next().await {
            let done = joined.map_err(|e| format!("a worker failed: {e}"))?;
            for (latency, outcome) in done {
                match outcome {
                    Ok(()) => latencies.push(latency),
                    Err(err) => *others.entry(crate::engine::call_outcome(&err)).or_insert(0) += 1,
                }
            }
        }
        latencies.sort();
        drop(child);
        drop(parent);

        let detail = format!(
            "{} echoes of {ECHO_PAYLOAD} bytes, {ECHOES_IN_FLIGHT} at a time, deadline {} each: ok {}{}; \
             latency median {}, p99 {}, highest {}",
            ECHOES,
            ms(ECHO_DEADLINE),
            latencies.len(),
            counts_text(&others),
            rank_ms(&latencies, 0.5),
            rank_ms(&latencies, 0.99),
            rank_ms(&latencies, 1.0)
        );
        let mut failures = Vec::new();
        if latencies.len() != ECHOES {
            failures.push(format!(
                "{} of {ECHOES} echoes failed",
                ECHOES - latencies.len()
            ));
        }
        verdict(detail, failures)
    }

    // ----------------------------------------------------------------------------------------------------------------
    // 64

    async fn stream(&self) -> Result<String, String> {
        let (parent, child, first) = self.pair().await?;
        let c_side = record(
            &child.manager,
            PARENT_GUID,
            netdata_engine_link::Direction::Dialled,
        );
        let p_side = record(
            &parent.manager,
            CHILD_GUID,
            netdata_engine_link::Direction::Accepted,
        );
        let channel = child
            .manager
            .channel(PARENT_GUID, Duration::ZERO)
            .await
            .map_err(|e| format!("no channel to P: {e}"))?;
        let limit = Duration::from_secs(self.args.stream_limit_secs);
        let count = (self.args.stream_mib * MIB).div_ceil(u64::from(LARGEST_COUNT_PAYLOAD));

        let started = Instant::now();
        let mut got = Arrived {
            messages: 0,
            bytes: 0,
            in_order: true,
            sizes: true,
        };
        let read = async {
            let request = lab::CountRequest {
                count,
                size: LARGEST_COUNT_PAYLOAD,
                pause_ms: 0,
            };
            let mut stream = lab::lab_client::LabClient::new(channel)
                .count(request)
                .await?
                .into_inner();
            while let Some(chunk) = stream.message().await? {
                got.in_order &= chunk.seq == got.messages;
                got.sizes &= chunk.payload.len() == LARGEST_COUNT_PAYLOAD as usize;
                got.messages += 1;
                got.bytes += chunk.payload.len() as u64;
            }
            Ok::<_, tonic::Status>(())
        };
        let outcome = tokio::time::timeout(limit, read).await;
        let elapsed = started.elapsed();
        let last = identity(&parent, &child);
        let (c_losses, p_losses) = (c_side.losses(), p_side.losses());
        drop(child);
        drop(parent);

        let mib = got.bytes as f64 / MIB as f64;
        let same = match last {
            Some(last) if last == first => format!("the same link at the end {}", self.name(last)),
            Some(last) => format!(
                "link {} at the start, {} at the end",
                self.name(first),
                self.name(last)
            ),
            None => "no link at the end".to_string(),
        };
        let arrived = format!(
            "{} of {count} messages of {LARGEST_COUNT_PAYLOAD} bytes, {mib:.1} MiB in {}: {:.3} MiB/s; {}, {}; \
             limit {}; {same}, links lost on C {c_losses}, on P {p_losses}",
            got.messages,
            secs(elapsed),
            mib / elapsed.as_secs_f64(),
            if got.in_order {
                "in order"
            } else {
                "out of order"
            },
            if got.sizes {
                "every payload whole"
            } else {
                "payloads of a wrong size"
            },
            secs(limit)
        );
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(status)) => {
                return Err(format!(
                    "{arrived}; failed: the stream ended with {}",
                    netdata_engine_link::CallError::from(status)
                ));
            }
            Err(_) => {
                return Err(format!(
                    "{arrived}; failed: the stream did not end within its limit"
                ));
            }
        }

        let mut failures = Vec::new();
        if got.messages != count || got.bytes != count * u64::from(LARGEST_COUNT_PAYLOAD) {
            failures.push("incomplete".to_string());
        }
        if !got.in_order {
            failures.push("out of order".to_string());
        }
        if !got.sizes {
            failures.push("payloads of a wrong size".to_string());
        }
        // a slow link that is busy stays
        if last != Some(first) {
            failures.push("the link at the end is not the one at the start".to_string());
        }
        if c_losses + p_losses > 0 {
            failures.push("a link was lost during the stream".to_string());
        }
        verdict(arrived, failures)
    }

    // ----------------------------------------------------------------------------------------------------------------
    // 65 and the search

    /// An idle link for the quiet time: its losses on each side, the first
    /// one, and whether the first link is still the one held at the end.
    async fn stay_idle(&self) -> Result<Idle, String> {
        let (parent, child, first) = self.pair().await?;
        let quiet = Duration::from_secs(self.args.quiet_secs);
        let c_side = record(
            &child.manager,
            PARENT_GUID,
            netdata_engine_link::Direction::Dialled,
        );
        let p_side = record(
            &parent.manager,
            CHILD_GUID,
            netdata_engine_link::Direction::Accepted,
        );

        let began = Instant::now();
        tokio::time::sleep(quiet).await;

        let last = identity(&parent, &child);
        let echo = call_echo(
            &child.manager,
            ECHO_DEADLINE,
            netdata_engine_link::Repeat::NotDelivered,
        )
        .await;
        let first_lost = match (c_side.first_lost(began), p_side.first_lost(began)) {
            (Some(c), Some(p)) => Some(c.min(p)),
            (c, p) => c.or(p),
        };

        Ok(Idle {
            quiet,
            first: self.name(first),
            last: last.map(|last| (last == first, self.name(last))),
            c_losses: c_side.losses(),
            p_losses: p_side.losses(),
            c_ups: c_side.ups(),
            first_lost: first_lost.map(|at| at.duration_since(began)),
            echo,
        })
    }

    async fn quiet(&self) -> Result<String, String> {
        let idle = self.stay_idle().await?;
        let detail = idle.text();

        let mut failures = Vec::new();
        if idle.c_losses + idle.p_losses > 0 {
            failures.push("the link was lost while idle".to_string());
        }
        match &idle.last {
            Some((true, _)) => {}
            Some((false, _)) => failures.push("the link at the end is another one".to_string()),
            None => failures.push("no link at the end".to_string()),
        }
        if idle.echo.is_err() {
            failures.push("the echo at the end failed".to_string());
        }
        verdict(detail, failures)
    }

    /// Fields first, for the script's table, then the same text as net-quiet.
    async fn idle(&self) -> Result<String, String> {
        let idle = self.stay_idle().await?;
        let first = match idle.first_lost {
            Some(after) => format!("{:.3}", after.as_secs_f64()),
            None => "-".to_string(),
        };
        let end = match &idle.last {
            Some((true, _)) => "same",
            Some((false, _)) => "other",
            None => "none",
        };
        let echo = match &idle.echo {
            Ok(()) => "ok",
            Err(err) => crate::engine::call_outcome(err),
        };
        Ok(format!(
            "lost-c {} lost-p {} first {first} new-c {} end {end} echo {echo}; {}",
            idle.c_losses,
            idle.p_losses,
            idle.c_ups,
            idle.text()
        ))
    }

    // ----------------------------------------------------------------------------------------------------------------
    // 66

    async fn blackhole(&self) -> Result<String, String> {
        let (on, off) = self.blackhole_commands()?;
        let config = netdata_engine_link::LinkConfig::default();
        let notice_bound = config.keepalive_interval + config.keepalive_timeout + KEEPALIVE_MARGIN;

        let (parent, child, first) = self.pair().await?;
        let c_side = record(
            &child.manager,
            PARENT_GUID,
            netdata_engine_link::Direction::Dialled,
        );
        let p_side = record(
            &parent.manager,
            CHILD_GUID,
            netdata_engine_link::Direction::Accepted,
        );
        let channel = child
            .manager
            .channel(PARENT_GUID, Duration::ZERO)
            .await
            .map_err(|e| format!("no channel to P: {e}"))?;

        // The call in flight: a stream from P that C reads as it comes.
        let request = lab::CountRequest {
            count: u64::MAX,
            size: IN_FLIGHT_SIZE,
            pause_ms: IN_FLIGHT_PAUSE_MS,
        };
        let mut stream = lab::lab_client::LabClient::new(channel.clone())
            .count(request)
            .await
            .map_err(|e| format!("the stream in flight did not start: {e}"))?
            .into_inner();
        match stream.message().await {
            Ok(Some(_)) => {}
            other => return Err(format!("the stream in flight gave no message: {other:?}")),
        }
        let reader = tokio::spawn(async move {
            let mut messages = 1u64;
            loop {
                match stream.message().await {
                    Ok(Some(_)) => messages += 1,
                    Ok(None) => return (Instant::now(), messages, Ok(())),
                    Err(status) => {
                        let err = netdata_engine_link::CallError::from(status);
                        return (Instant::now(), messages, Err(err));
                    }
                }
            }
        });

        // read for a while first, so the stream is one that is being read
        tokio::time::sleep(IN_FLIGHT_READ).await;
        let (began, on_took) = run_command("start", on).await?;

        // A call with its own deadline on the link held now.
        let deadline_call = tokio::spawn(async move {
            let started = Instant::now();
            let outcome = echo(channel, DEADLINE_CALL).await;
            (started, Instant::now(), outcome)
        });
        // A call through the manager, safe to repeat, with time to outlast
        // the blackhole.
        let manager = child.manager.clone();
        let repeated = tokio::spawn(async move {
            let started = Instant::now();
            let outcome =
                call_echo(&manager, REPEATED_WITHIN, netdata_engine_link::Repeat::Safe).await;
            (started, Instant::now(), outcome)
        });

        tokio::time::sleep_until((began + BLACKHOLE_FOR).into()).await;
        let (ended, off_took) = run_command("end", off).await?;

        let joined = tokio::time::timeout(REPEATED_WITHIN + SAFETY, repeated).await;
        let (r_start, r_end, r_outcome) = match joined {
            Ok(Ok(done)) => done,
            Ok(Err(e)) => return Err(format!("the repeated call's task failed: {e}")),
            Err(_) => return Err("the repeated call did not end".to_string()),
        };
        let (d_start, d_end, d_outcome) = match deadline_call.await {
            Ok(done) => done,
            Err(e) => return Err(format!("the deadline call's task failed: {e}")),
        };
        let in_flight = match tokio::time::timeout(SAFETY, reader).await {
            Ok(Ok(done)) => Some(done),
            Ok(Err(e)) => return Err(format!("the reader's task failed: {e}")),
            Err(_) => None,
        };

        let after = linked(&parent, &child, AFTER_WAIT).await;
        let last_echo = call_echo(
            &child.manager,
            ECHO_DEADLINE,
            netdata_engine_link::Repeat::NotDelivered,
        )
        .await;

        let c_lost = c_side.first_lost(began);
        let p_lost = p_side.first_lost(began);
        let c_up = c_side.first_up(began);
        let mut failures = Vec::new();
        let mut parts = vec![format!(
            "blackhole {} (start command took {}, end command {})",
            secs(ended.duration_since(began)),
            ms(on_took),
            ms(off_took)
        )];

        // both sides drop the link within the keepalive's bound
        for (side, lost) in [("C", c_lost), ("P", p_lost)] {
            match lost {
                Some(at) if at <= ended => {
                    let after = at.duration_since(began);
                    parts.push(format!("{side} dropped the link at +{}", secs(after)));
                    if after > notice_bound {
                        failures.push(format!(
                            "{side} dropped the link later than {}",
                            secs(notice_bound)
                        ));
                    }
                }
                Some(at) => {
                    parts.push(format!(
                        "{side} dropped the link only after the blackhole, at +{}",
                        secs(at.duration_since(began))
                    ));
                    failures.push(format!("{side} did not drop the link during the blackhole"));
                }
                None => {
                    parts.push(format!("{side} never dropped the link"));
                    failures.push(format!("{side} never dropped the link"));
                }
            }
        }
        parts.push(format!(
            "bound {} (keepalive interval + timeout + {})",
            secs(notice_bound),
            secs(KEEPALIVE_MARGIN)
        ));

        // the stream in flight ends as link lost, not after the link dropped
        match in_flight {
            Some((at, messages, outcome)) => {
                let text = match &outcome {
                    Ok(()) => "ended without an error".to_string(),
                    Err(err) => format!("{} ({err})", crate::engine::call_outcome(err)),
                };
                parts.push(format!(
                    "the stream in flight ({messages} messages read) ended at +{}: {text}",
                    secs_signed(at, began)
                ));
                if !matches!(outcome, Err(netdata_engine_link::CallError::LinkLost)) {
                    failures.push("the stream in flight did not end as link lost".to_string());
                }
                if let Some(lost) = c_lost
                    && at > lost + LATE
                {
                    failures.push(format!(
                        "the stream in flight ended {} after C dropped the link",
                        ms(at - lost)
                    ));
                }
            }
            None => {
                parts.push("the stream in flight never ended".to_string());
                failures.push("the stream in flight never ended".to_string());
            }
        }

        // the call with a deadline of 5 s ends by it
        let took = d_end.duration_since(d_start);
        parts.push(format!(
            "the call with a deadline of {} started at +{}, ended after {}: {}",
            secs(DEADLINE_CALL),
            secs_signed(d_start, began),
            secs(took),
            outcome_text(&d_outcome)
        ));
        if took > DEADLINE_CALL + LATE {
            failures.push(format!(
                "the call with a deadline ended {} late",
                ms(took - DEADLINE_CALL)
            ));
        }

        // the repeated call completes after the blackhole
        parts.push(format!(
            "the call through Manager::call (Repeat::Safe, {}) started at +{}, ended {} after the blackhole: {}",
            secs(REPEATED_WITHIN),
            secs_signed(r_start, began),
            secs_signed(r_end, ended),
            outcome_text(&r_outcome)
        ));
        if r_outcome.is_err() {
            failures.push("the repeated call did not complete".to_string());
        } else if r_end < ended {
            failures.push("the repeated call completed during the blackhole".to_string());
        }
        match c_up {
            Some(at) => parts.push(format!(
                "C's new link up {} after the blackhole",
                secs_signed(at, ended)
            )),
            None => parts.push("no new link on C".to_string()),
        }

        // a new link, and an echo on it
        match after {
            Ok(last) if last != first => parts.push(format!(
                "link {} before, {} after",
                self.name(first),
                self.name(last)
            )),
            Ok(_) => failures.push("the link after the blackhole is the first one".to_string()),
            Err(e) => failures.push(format!("no link after the blackhole: {e}")),
        }
        parts.push(format!("an echo after it: {}", outcome_text(&last_echo)));
        if last_echo.is_err() {
            failures.push("the echo after the blackhole failed".to_string());
        }
        parts.push(format!(
            "links lost on C {}, on P {}",
            c_side.losses(),
            p_side.losses()
        ));

        drop(child);
        drop(parent);
        verdict(parts.join("; "), failures)
    }

    // ----------------------------------------------------------------------------------------------------------------
    // 67

    async fn flap(&self) -> Result<String, String> {
        let (on, off) = self.blackhole_commands()?;
        let config = netdata_engine_link::ManagerConfig::default();
        // After the last blackhole: a dial whose connect began during it may
        // fail at the connect limit; the next delay is at most the dial
        // loop's longest; then the connect and the setup.
        let recover_bound = config.connect_timeout + config.redial_max + config.link.setup_timeout;

        let (parent, child, first) = self.pair().await?;
        let c_side = record(
            &child.manager,
            PARENT_GUID,
            netdata_engine_link::Direction::Dialled,
        );
        let p_side = record(
            &parent.manager,
            CHILD_GUID,
            netdata_engine_link::Direction::Accepted,
        );

        let stop = Arc::new(AtomicBool::new(false));
        let mut workers = tokio::task::JoinSet::new();
        for _ in 0..FLAP_IN_FLIGHT {
            let stop = stop.clone();
            let manager = child.manager.clone();
            workers.spawn(async move {
                let mut done = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    let outcome = call_echo(
                        &manager,
                        FLAP_DEADLINE,
                        netdata_engine_link::Repeat::NotDelivered,
                    )
                    .await;
                    done.push((started.elapsed(), outcome));
                }
                done
            });
        }

        tokio::time::sleep(Duration::from_secs(1)).await;
        let began = Instant::now();
        let mut ended = began;
        let mut took = Duration::ZERO;
        for flap in 0..FLAPS {
            let (on_at, on_took) = run_command("start", on).await?;
            tokio::time::sleep_until((on_at + FLAP_ON).into()).await;
            let (off_at, off_took) = run_command("end", off).await?;
            took = took.max(on_took).max(off_took);
            ended = off_at;
            if flap + 1 < FLAPS {
                tokio::time::sleep_until((off_at + FLAP_OFF).into()).await;
            }
        }
        stop.store(true, Ordering::Relaxed);

        // linked again, and an echo succeeds
        let mut recovered = None;
        let mut last_error = String::new();
        while ended.elapsed() <= recover_bound + SAFETY {
            if identity(&parent, &child).is_some() {
                match call_echo(
                    &child.manager,
                    FLAP_DEADLINE,
                    netdata_engine_link::Repeat::NotDelivered,
                )
                .await
                {
                    Ok(()) => {
                        recovered = Some(ended.elapsed());
                        break;
                    }
                    Err(e) => last_error = e.to_string(),
                }
            } else {
                last_error = "not linked".to_string();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let last = identity(&parent, &child);

        let (mut ok, mut deadline, mut lost) = (0usize, 0usize, 0usize);
        let mut others = std::collections::BTreeMap::new();
        let mut latest: Option<f64> = None;
        while let Some(joined) = workers.join_next().await {
            let done = joined.map_err(|e| format!("a worker failed: {e}"))?;
            for (elapsed, outcome) in done {
                let past = (elapsed.as_secs_f64() - FLAP_DEADLINE.as_secs_f64()) * 1000.0;
                latest = Some(latest.map_or(past, |l: f64| l.max(past)));
                match outcome {
                    Ok(()) => ok += 1,
                    Err(netdata_engine_link::CallError::DeadlineExceeded) => deadline += 1,
                    Err(netdata_engine_link::CallError::LinkLost) => lost += 1,
                    Err(err) => *others.entry(crate::engine::call_outcome(&err)).or_insert(0) += 1,
                }
            }
        }
        let mut other_total = 0;
        for n in others.values() {
            other_total += n;
        }

        let mut failures = Vec::new();
        let latest_text = match latest {
            Some(l) => format!("{l:+.1} ms"),
            None => "-".to_string(),
        };
        let mut parts = vec![
            format!(
                "{FLAPS} blackholes of {} with {} between (each command took at most {})",
                secs(FLAP_ON),
                secs(FLAP_OFF),
                ms(took)
            ),
            format!(
                "echoes through Manager::call, deadline {}, {FLAP_IN_FLIGHT} at a time: ok {ok}, deadline {deadline}, \
                 link lost {lost}, other {other_total}{}",
                secs(FLAP_DEADLINE),
                counts_text(&others)
            ),
            format!(
                "the latest ending relative to its deadline {latest_text} (allowed {:+.1} ms)",
                millis(LATE)
            ),
        ];
        if latest.is_some_and(|l| l > millis(LATE)) {
            failures.push("a call ended later than its deadline allows".to_string());
        }
        match recovered {
            Some(after) => {
                parts.push(format!(
                    "linked and an echo ok {} after the last blackhole; bound {} (connect limit {} + the dial \
                     loop's longest delay {} + the setup limit {})",
                    secs(after),
                    secs(recover_bound),
                    secs(config.connect_timeout),
                    secs(config.redial_max),
                    secs(config.link.setup_timeout)
                ));
                if after > recover_bound {
                    failures.push("linked again later than the bound".to_string());
                }
            }
            None => {
                parts.push(format!(
                    "not linked with a working echo {} after the last blackhole: {last_error}",
                    secs(recover_bound + SAFETY)
                ));
                failures.push("no working link after the last blackhole".to_string());
            }
        }
        let replaced = match last {
            Some(last) if last == first => "the same link as before".to_string(),
            Some(last) => format!(
                "link {} before, {} after",
                self.name(first),
                self.name(last)
            ),
            None => "no link".to_string(),
        };
        parts.push(format!(
            "the link was replaced {} times ({replaced}); links lost on P {}",
            c_side.losses(),
            p_side.losses()
        ));
        // a silence of 5 s is shorter than the 20 s a link lives through
        if last != Some(first) || c_side.losses() + p_side.losses() > 0 {
            failures.push("the link was replaced".to_string());
        }
        if lost > 0 {
            failures.push(format!("{lost} calls ended as link lost"));
        }

        drop(child);
        drop(parent);
        verdict(parts.join("; "), failures)
    }
}

/// What a stream brought so far.
struct Arrived {
    messages: u64,
    bytes: u64,
    // Message `i` carried sequence number `i`, every one so far.
    in_order: bool,
    // Every payload so far had the size asked for.
    sizes: bool,
}

/// What an idle link went through.
struct Idle {
    quiet: Duration,
    first: String,
    // Whether the link at the end is the first one, and its name.
    last: Option<(bool, String)>,
    c_losses: usize,
    p_losses: usize,
    c_ups: usize,
    first_lost: Option<Duration>,
    echo: Result<(), netdata_engine_link::CallError>,
}

impl Idle {
    fn text(&self) -> String {
        let last = match &self.last {
            Some((true, _)) => "the same link at the end".to_string(),
            Some((false, name)) => format!("another link at the end {name}"),
            None => "no link at the end".to_string(),
        };
        let first_lost = match self.first_lost {
            Some(after) => format!("first after {}", secs(after)),
            None => "never".to_string(),
        };
        format!(
            "idle {}: link {} lost on C {} times, on P {} times ({first_lost}); new links on C {}; {last}; \
             an echo at the end: {}",
            secs(self.quiet),
            self.first,
            self.c_losses,
            self.p_losses,
            self.c_ups,
            outcome_text(&self.echo)
        )
    }
}

// --------------------------------------------------------------------------------------------------------------------
// helpers

fn identity(parent: &Parent, child: &Child) -> Option<Identity> {
    let c = since_of(
        &child.manager,
        PARENT_GUID,
        netdata_engine_link::Direction::Dialled,
    )?;
    let p = since_of(
        &parent.manager,
        CHILD_GUID,
        netdata_engine_link::Direction::Accepted,
    )?;
    Some((c, p))
}

/// Waits until both P and C hold their link.
async fn linked(parent: &Parent, child: &Child, within: Duration) -> Result<Identity, String> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(identity) = identity(parent, child) {
            return Ok(identity);
        }
        if Instant::now() >= deadline {
            return Err(format!("P and C not linked within {}", secs(within)));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// One `Echo` on `channel` with a deadline, as tonic and the link end it.
async fn echo(
    channel: netdata_engine_link::LinkChannel,
    deadline: Duration,
) -> Result<(), netdata_engine_link::CallError> {
    let payload = vec![0x5a; ECHO_PAYLOAD];
    let mut request = tonic::Request::new(lab::EchoRequest {
        payload: payload.clone().into(),
        delay_ms: 0,
    });
    request.set_timeout(deadline);
    let mut client = lab::lab_client::LabClient::new(channel);

    match tokio::time::timeout(deadline + SAFETY, client.echo(request)).await {
        Ok(Ok(reply)) if reply.get_ref().payload.as_ref() == payload.as_slice() => Ok(()),
        Ok(Ok(_)) => Err(netdata_engine_link::CallError::Service(
            tonic::Status::data_loss("the echo came back changed"),
        )),
        Ok(Err(status)) => Err(netdata_engine_link::CallError::from(status)),
        Err(_) => Err(netdata_engine_link::CallError::DeadlineExceeded),
    }
}

/// One `Echo` to P through `Manager::call`.
async fn call_echo(
    manager: &netdata_engine_link::Manager,
    within: Duration,
    repeat: netdata_engine_link::Repeat,
) -> Result<(), netdata_engine_link::CallError> {
    let outcome = manager
        .call(PARENT_GUID, within, repeat, |channel| async move {
            let request = lab::EchoRequest {
                payload: vec![0x5a; ECHO_PAYLOAD].into(),
                delay_ms: 0,
            };
            lab::lab_client::LabClient::new(channel).echo(request).await
        })
        .await;
    outcome.map(drop)
}

/// Runs a command of the blackhole; the moment it returned, and how long it
/// took.
async fn run_command(what: &str, command: &str) -> Result<(Instant, Duration), String> {
    let before = Instant::now();
    let status = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(command)
        .status()
        .await
        .map_err(|e| format!("cannot run the command that {what}s the blackhole: {e}"))?;
    let after = Instant::now();

    if !status.success() {
        return Err(format!(
            "the command that {what}s the blackhole failed: {status}"
        ));
    }
    Ok((after, after.duration_since(before)))
}

fn verdict(detail: String, failures: Vec<String>) -> Result<String, String> {
    match failures.is_empty() {
        true => Ok(detail),
        false => Err(format!("{detail}; failed: {}", failures.join("; "))),
    }
}

fn outcome_text(outcome: &Result<(), netdata_engine_link::CallError>) -> String {
    match outcome {
        Ok(()) => "ok".to_string(),
        Err(err) => format!("{} ({err})", crate::engine::call_outcome(err)),
    }
}

fn counts_text(counts: &std::collections::BTreeMap<&str, usize>) -> String {
    let mut text = String::new();
    for (name, n) in counts {
        text.push_str(&format!(", {name} {n}"));
    }
    text
}

fn millis(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", millis(d))
}

fn secs(d: Duration) -> String {
    format!("{:.3} s", d.as_secs_f64())
}

/// `at` from `from` in seconds, negative when it is earlier.
fn secs_signed(at: Instant, from: Instant) -> String {
    match at.checked_duration_since(from) {
        Some(after) => format!("{:.3} s", after.as_secs_f64()),
        None => format!("-{:.3} s", from.duration_since(at).as_secs_f64()),
    }
}

/// The value at `fraction` of `sorted` by the nearest rank, in milliseconds.
fn rank_ms(sorted: &[Duration], fraction: f64) -> String {
    if sorted.is_empty() {
        return "-".to_string();
    }
    let rank = (fraction * sorted.len() as f64).ceil() as usize;
    ms(sorted[rank.clamp(1, sorted.len()) - 1])
}
