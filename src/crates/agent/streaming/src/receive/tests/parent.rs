// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon with a web server, that children stream to. Its storage is in memory.

use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    sync::{Arc, OnceLock, Weak},
    time::Duration,
};

use nd_base::{DbMode, Microseconds, Seconds};
use nd_functions::{Functions, HostFunctions};
use nd_http::{Handler, Request, Response, StreamReply, TlsConfig};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{
    Backfill, Chart, Hooks, Host, HostSpec, HostTier, Hosts, UpdateStream, machine_guid,
};
use nd_stream_proto::{
    conf::{ConfSections, ReceiverDefaults, Replication, StreamConf, StreamDefaults},
    handshake::HandshakeReason,
};
use parking_lot::Mutex;
use tokio::{runtime::Runtime, sync::Notify};
use uuid::Uuid;

use super::super::{Daemon, Departure, Health, Receivers, Settings, settings::Times};
use crate::{
    Agent, Environment, HostCalls, News,
    send::{self, Sender, tests::child},
};

pub const GUID: &str = "22222222-2222-2222-2222-222222222222";
pub const KEY: &str = child::KEY;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Connected(String, Health),
    Disconnected(String, Departure),
    Claimed(Option<Uuid>),
    Model(String),
}

/// All that the parts call each other for.
#[derive(Default)]
pub struct World {
    sender: OnceLock<Arc<Sender>>,
    receivers: OnceLock<Weak<Receivers>>,
    service: Arc<Functions>,
    functions: Mutex<HashMap<Uuid, Arc<HostFunctions>>>,
    pub events: Mutex<Vec<Event>>,
    pub claim_id: Mutex<Option<Uuid>>,
    /// The next claim of a child fails by a bug.
    pub panics: std::sync::atomic::AtomicBool,
}

impl World {
    pub fn functions(&self, host: &Host) -> Arc<HostFunctions> {
        let mut all = self.functions.lock();
        all.entry(host.machine_guid)
            .or_insert_with(|| self.service.host(()))
            .clone()
    }
    pub fn service(&self) -> &Functions {
        &self.service
    }
}

struct Model(Arc<World>);

impl Hooks for Model {
    fn chart_changed(&self, chart: &Arc<Chart>) {
        if let Some(sender) = self.0.sender.get() {
            sender.chart_changed(chart);
        }
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        if let Some(sender) = self.0.sender.get() {
            sender.chart_removed(chart);
        }
    }
    fn host_changed(&self, host: &Arc<Host>) {
        if let Some(sender) = self.0.sender.get() {
            sender.host_changed(host);
        }
    }
    fn update_stream(
        &self,
        chart: &Arc<Chart>,
        now: Microseconds,
    ) -> Option<Box<dyn UpdateStream>> {
        self.0.sender.get()?.update_stream(chart, now)
    }
    fn disconnect_child(&self, host: &Arc<Host>) {
        if let Some(receivers) = self.0.receivers.get().and_then(Weak::upgrade) {
            let reason = HandshakeReason::LOCAL_VNODE_CLAIMED;
            receivers.disconnect(host, reason, Duration::from_secs(20));
        }
    }
}

impl Environment for World {
    fn agent(&self) -> Agent {
        let claim_id = *self.claim_id.lock();
        Agent {
            claim_id,
            is_cloud_online: claim_id.is_some(),
            started: 1000,
            ..Agent::default()
        }
    }
    fn calls(&self, host: &Host) -> Option<HostCalls> {
        Some(HostCalls {
            service: self.service.clone(),
            host: self.functions(host),
        })
    }
    fn tell_child(&self, host: &Arc<Host>, news: News) {
        if let Some(receivers) = self.receivers.get().and_then(Weak::upgrade) {
            receivers.tell_child(host, news);
        }
    }
}

impl Daemon for World {
    fn tiers(&self, _: DbMode, _: u32, _: u32) -> Box<[HostTier]> {
        [1, 60]
            .map(|grouping| HostTier {
                engine: Arc::new(MemTier::new(MemoryMode::Alloc, child::HISTORY, 1)),
                grouping,
            })
            .into()
    }
    fn cloud_url(&self) -> String {
        "https://cloud.invalid".into()
    }
    fn connected(&self, host: &Arc<Host>, health: Health) {
        let id = host.machine_guid_text.to_string();
        self.events.lock().push(Event::Connected(id, health));
    }
    fn disconnected(&self, host: &Arc<Host>, departure: Departure) {
        assert!(!host.is_online());
        let id = host.machine_guid_text.to_string();
        self.events.lock().push(Event::Disconnected(id, departure));
    }
    fn claimed(&self, _: &Arc<Host>, claim_id: Option<Uuid>) {
        let told = self
            .panics
            .swap(false, std::sync::atomic::Ordering::Relaxed);
        assert!(!told, "a test makes this fail");
        self.events.lock().push(Event::Claimed(claim_id));
    }
    fn ml_model(&self, _: &Arc<Host>, json: &[u8]) {
        let json = String::from_utf8_lossy(json).into_owned();
        self.events.lock().push(Event::Model(json));
    }
}

struct Web {
    receivers: Arc<Receivers>,
    hosts: Arc<Hosts>,
}

impl Handler for Web {
    /// Only the question of a child that looks for a parent.
    fn handle(&self, request: &Request, response: &mut Response) {
        let known = request
            .query
            .split_once("machine_guid=")
            .and_then(|(_, guid)| machine_guid(guid.get(..36)?))
            .and_then(|guid| self.hosts.by_guid(&guid));
        let (kind, status, last) = known.map_or(("archived", "archived", 0), |host| {
            let last = host.charts().iter().map(|c| c.last_updated()).max();
            (
                "child",
                if host.is_online() {
                    "online"
                } else {
                    "offline"
                },
                last.unwrap_or(0),
            )
        });
        response.code = 200;
        response.body = format!(
            r#"{{"version":1,"status":200,"host_id":"{GUID}","nodes":1,"receivers":0,"nonce":1,"db_status":"online","db_liveness":"stale","ingest_type":"{kind}","ingest_status":"{status}","first_time_s":1,"last_time_s":{last}}}"#
        )
        .into_bytes();
    }
    fn stream(&self, request: &Request) -> StreamReply {
        self.receivers.accept(request)
    }
}

pub struct Parent {
    pub address: SocketAddr,
    pub world: Arc<World>,
    pub hosts: Arc<Hosts>,
    pub sender: Arc<Sender>,
    pub receivers: Arc<Receivers>,
    stop: Arc<Notify>,
    // last, because the tasks of the others run in it
    runtime: Option<Runtime>,
}

/// Everything that a test may want different.
pub struct Options {
    pub guid: &'static str,
    /// Of `stream.conf`: section, name and value.
    pub conf: Vec<(&'static str, &'static str, String)>,
    pub times: Times,
    pub accept_every: Seconds,
    pub tls: Option<TlsConfig>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            guid: GUID,
            conf: vec![(KEY, "enabled", "yes".into())],
            times: Times {
                check: Duration::from_millis(20),
                ..Times::default()
            },
            accept_every: 0,
            tls: None,
        }
    }
}

impl Options {
    pub fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.conf.push((KEY, name, value.into()));
        self
    }
}

impl Parent {
    pub fn new(options: Options) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let mut conf = ConfSections::new();
        for (section, name, value) in &options.conf {
            conf.set(section, name, value);
        }
        let stream = StreamConf::load(&conf, &StreamDefaults::default());
        let world = Arc::new(World::default());
        let sender = Sender::new(
            send::Settings {
                stream: stream.clone(),
                replication_threads: 2,
                anomaly_charts: false,
            },
            world.clone(),
            runtime.handle().clone(),
        );
        let sender = Arc::new(sender.unwrap());
        assert!(world.sender.set(sender.clone()).is_ok());
        let model = nd_model::Settings {
            gap_when_lost: 3,
            backfill: Backfill::New,
            cleanup_obsolete_charts_after: 100,
            cleanup_orphan_hosts_after: 200,
            cleanup_ephemeral_hosts_after: 300,
        };
        let hosts = Hosts::new(model, Arc::new(Model(world.clone())));
        let us = HostSpec {
            machine_guid: options.guid,
            ..child::host_spec(options.guid, "parent")
        };
        hosts.define_localhost(&us, child::wall()).unwrap();
        let settings = Settings {
            conf,
            stream,
            defaults: ReceiverDefaults {
                db_mode: DbMode::Alloc,
                dbengine_enabled: false,
                history_entries: child::HISTORY as i32,
                health_enabled: true,
                health_log_retention_s: 432_000,
                update_every: 1,
                replication: Replication {
                    enabled: true,
                    period: 86400,
                    step: 3600,
                },
            },
            accept_every: options.accept_every,
            threads: 2,
        };
        let receivers = Receivers::with_times(
            settings,
            options.times,
            hosts.clone(),
            sender.clone(),
            world.clone(),
            world.clone(),
        );
        let receivers = Arc::new(receivers.unwrap());
        assert!(world.receivers.set(Arc::downgrade(&receivers)).is_ok());

        let config = nd_http::Config {
            bind_to: "127.0.0.1:0".into(),
            tls: options.tls,
            ..nd_http::Config::default()
        };
        let web = Web {
            receivers: receivers.clone(),
            hosts: hosts.clone(),
        };
        let server = {
            let _inside = runtime.enter();
            nd_http::Server::bind(config, Arc::new(web)).unwrap()
        };
        let address = server.listeners()[0].address.unwrap();
        let stop = Arc::new(Notify::new());
        let stopped = stop.clone();
        runtime.spawn(server.run(async move { stopped.notified().await }));
        Self {
            address,
            world,
            hosts,
            sender,
            receivers,
            stop,
            runtime: Some(runtime),
        }
    }
    pub fn host(&self, guid: &str) -> Option<Arc<Host>> {
        self.hosts.by_guid(&machine_guid(guid)?)
    }
    pub fn events(&self) -> Vec<Event> {
        self.world.events.lock().clone()
    }
    /// Why the connections ended.
    pub fn endings(&self) -> Vec<HandshakeReason> {
        let events = self.world.events.lock();
        events
            .iter()
            .filter_map(|event| match event {
                Event::Disconnected(_, departure) => Some(departure.reason),
                _ => None,
            })
            .collect()
    }
    pub fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> tokio::task::JoinHandle<T> {
        self.runtime.as_ref().unwrap().spawn(work)
    }
    pub fn block_on<T>(&self, work: impl Future<Output = T>) -> T {
        self.runtime.as_ref().unwrap().block_on(work)
    }
}

impl Drop for Parent {
    fn drop(&mut self) {
        self.stop.notify_one();
        self.receivers.shutdown();
        assert_eq!(self.receivers.connected(), 0);
        self.sender.shutdown();
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_secs(5));
        }
    }
}

/// A child that sends what a test gives it, without compression.
pub struct RawChild {
    pub socket: TcpStream,
    pub reply: String,
}

pub fn query(guid: &str) -> String {
    format!(
        "key={KEY}&hostname=raw&machine_guid={guid}&update_every=1&ver={}",
        raw_capabilities()
    )
}
/// Those of the test children: everything but compression.
pub fn raw_capabilities() -> u32 {
    use nd_stream_proto::Capabilities as C;
    let all = C::ours(C::ZSTD | C::LZ4 | C::GZIP | C::BROTLI);
    all.bits()
}

impl RawChild {
    pub fn new(parent: &Parent, query: &str) -> Self {
        let mut socket = TcpStream::connect(parent.address).unwrap();
        let limit = Some(Duration::from_secs(60));
        socket.set_read_timeout(limit).unwrap();
        write!(
            socket,
            "STREAM {query} HTTP/1.1\r\nUser-Agent: test/v1.0\r\nAccept: */*\r\n\r\n"
        )
        .unwrap();
        let mut reply = vec![0; 4096];
        let length = socket.read(&mut reply).unwrap();
        reply.truncate(length);
        Self {
            socket,
            reply: String::from_utf8(reply).unwrap(),
        }
    }
    pub fn accepted(parent: &Parent, guid: &str) -> Self {
        let child = Self::new(parent, &query(guid));
        assert!(child.is_accepted(), "{}", child.reply);
        child
    }
    pub fn is_accepted(&self) -> bool {
        self.reply.starts_with("Hit me baby, push them over")
    }
    pub fn send(&mut self, text: &str) {
        self.socket.write_all(text.as_bytes()).unwrap();
    }
    /// Reads until the text has come. Everything that was read is in the answer.
    pub fn expect(&mut self, text: &str) -> String {
        let mut all = Vec::new();
        loop {
            let so_far = String::from_utf8_lossy(&all).into_owned();
            if so_far.contains(text) {
                return so_far;
            }
            let mut buffer = [0; 4096];
            match self.socket.read(&mut buffer) {
                Ok(length) if length > 0 => all.extend_from_slice(&buffer[..length]),
                end => panic!("{end:?} instead of {text:?}, after {so_far:?}"),
            }
        }
    }
}
