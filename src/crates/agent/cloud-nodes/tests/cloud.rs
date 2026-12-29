// SPDX-License-Identifier: GPL-3.0-or-later
//! The nodes over a real connection to a fake Cloud, with the real contexts. The clock is the real one.

#[path = "../../cloud/tests/common/mod.rs"]
mod common;

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use common::{FakeCloud, Order, Seen, field_number, field_text, topic};
use nd_api::Control;
use nd_base::{ChartType, DbMode, Seconds};
use nd_cloud::proto::to_json;
use nd_cloud::{ClaimRequest, Cloud};
use nd_cloud_nodes::{Contexts, Daemon, Joined, Nodes, Queries, Serve, Settings};
use nd_contexts::{
    Backend, Catalogue, ChartRow, ContextRecord, DimensionRow, Identity, Span, Stored, Unreadable,
};
use nd_http::{Bearer, Completed, Gzip, GzipStrategy, Handler, HeaderSettings, Request, Response};
use nd_metadata::Write;
use nd_model::{
    Backfill, Chart, ChartSpec, Dimension, DimensionSpec, Hooks, Host, HostData, HostSpec, Hosts,
    Labels,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

const GUID: &str = "11111111-2222-3333-4444-555555555555";
const NODE: &str = "99999999-2222-3333-4444-555555555555";

#[derive(Default)]
struct FakeDaemon(Mutex<Vec<Write>>);

impl Daemon for FakeDaemon {
    fn ml_capable(&self) -> bool {
        false
    }
    fn ml_enabled(&self, _: &Host) -> bool {
        false
    }
    fn child_has_functions(&self, _: &Host) -> bool {
        false
    }
    fn store(&self, write: Write) {
        self.0.lock().push(write);
    }
    fn tell_child(&self, _: &Arc<Host>) {}
}

/// Contexts of metrics that all have samples, for Cloud.
struct Database(Arc<Nodes>);

impl Backend for Database {
    fn read_contexts(&self, _: &Uuid, _: &mut dyn FnMut(ContextRecord)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_charts(&self, _: &Uuid, _: &mut dyn FnMut(ChartRow<'_>)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_dimensions(
        &self,
        _: &Uuid,
        _: &mut dyn FnMut(DimensionRow<'_>),
    ) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_labels(&self, _: &Uuid) -> Result<Labels, Unreadable> {
        Ok(Labels::default())
    }
    fn stored(&self, _: &Uuid, _: &Uuid) -> Option<Stored> {
        Some(Stored {
            retention: nd_storage::Retention {
                first: 1000,
                last: 1001,
            },
            in_tier0: true,
        })
    }
    fn forget_samples(&self, _: &Uuid, _: &Uuid) {}
    fn store_context(&self, _: &Uuid, _: &ContextRecord) {}
    fn delete_context(&self, _: &Uuid, _: &str) {}
    fn delete_metric(&self, _: &Uuid) {}
    fn send_updates(&self, host: &Uuid, updates: Vec<ContextRecord>, version_hash: u64) {
        self.0.send_context_updates(host, &updates, version_hash);
    }
    fn send_snapshot(&self, host: &Uuid, contexts: Vec<ContextRecord>, version_hash: u64) {
        self.0.send_contexts(host, &contexts, version_hash);
    }
    fn host_surveyed(&self, _: &Uuid) {}
    fn host_retention_changed(&self, _: &Uuid, _: Option<Span>) {}
}

#[derive(Default)]
struct Subsystems(OnceLock<Arc<Nodes>>);

impl Hooks for Subsystems {
    fn host_changed(&self, host: &Arc<Host>) {
        if let Some(nodes) = self.0.get() {
            nodes.host_changed(host);
        }
    }
    fn host_data(&self, host: &Host) -> HostData {
        nd_contexts::model::host_data(host)
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        nd_contexts::model::chart_changed(chart);
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        nd_contexts::model::chart_removed(chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        nd_contexts::model::dimension_changed(chart, dimension);
    }
    fn dimension_removed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>, _: bool) {
        nd_contexts::model::dimension_removed(chart, dimension);
    }
}

/// `/wait` answers when nobody waits any more, `/big` can be compressed.
#[derive(Default)]
struct Site {
    is_waiting: AtomicBool,
}

impl Serve for Site {
    fn serve(&self, request: &Request, control: Control<'_>, response: &mut Response) {
        response.body = match &*request.path {
            "/api/v1/wait" => {
                self.is_waiting.store(true, SeqCst);
                response.code = 499;
                while !control.gone.is_some_and(|gone| gone()) {
                    if control
                        .deadline
                        .is_some_and(|at| at < std::time::Instant::now())
                    {
                        response.code = 504;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Vec::new()
            }
            "/api/v1/big" => vec![b'x'; 100_000],
            _ => format!("{:#x}", request.auth.access).into_bytes(),
        };
    }
}

#[derive(Default)]
struct WebServer(Mutex<Vec<u16>>);

impl Handler for WebServer {
    fn handle(&self, _: &Request, _: &mut Response) {
        panic!("the queries of Cloud do not come here");
    }
    fn bearer(&self, _: &str) -> Bearer {
        Bearer::Unknown
    }
    fn completed(&self, _: &Request, done: &Completed) {
        self.0.lock().push(done.code);
    }
}

struct World {
    seen: Vec<(String, Vec<u8>)>,
    fake: FakeCloud,
    cloud: Cloud,
    claim: Uuid,
    nodes: Arc<Nodes>,
    hosts: Arc<Hosts>,
    contexts: Arc<Catalogue<Chart>>,
    daemon: Arc<FakeDaemon>,
    site: Arc<Site>,
    web: Arc<WebServer>,
    has_ended: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

async fn world() -> World {
    let fake = FakeCloud::start().await;
    let dir = tempfile::tempdir().unwrap();
    common::prepare(dir.path(), &fake);
    let daemon = Arc::new(FakeDaemon::default());
    let nodes = Nodes::new(
        Settings {
            version: "v2.0".into(),
            started: 900,
            ..Settings::default()
        },
        daemon.clone(),
    );
    let hooks = Arc::new(Subsystems::default());
    let _ = hooks.0.set(nodes.clone());
    let hosts = Hosts::new(
        nd_model::Settings {
            gap_when_lost: 3,
            backfill: Backfill::New,
            cleanup_obsolete_charts_after: 100,
            cleanup_orphan_hosts_after: 200,
            cleanup_ephemeral_hosts_after: 300,
        },
        hooks,
    );
    let spec = HostSpec {
        machine_guid: GUID,
        hostname: "here",
        registry_hostname: "",
        os: "linux",
        timezone: "UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v2",
        update_every: 1,
        ephemeral: false,
        system: Arc::default(),
        mode: DbMode::Ram,
        history: 3600,
        tiers: Box::new([]),
    };
    let local = hosts.define_localhost(&spec, 1000).unwrap();
    let backend = Box::new(Database(nodes.clone()));
    let contexts = Arc::new(Catalogue::new(Default::default(), backend, 1000));
    let identity = Identity {
        hostname: "here".into(),
        node_id: None,
    };
    let of_local = contexts.add_host(local.machine_guid, identity, false);
    nd_contexts::model::attach_host(&local, of_local);
    define_chart(&local, "one");

    let (site, web) = (Arc::new(Site::default()), Arc::new(WebServer::default()));
    let queries = Queries {
        site: site.clone(),
        handler: web.clone(),
        headers: HeaderSettings::default(),
        gzip: Some(Gzip {
            level: 3,
            strategy: GzipStrategy::Default,
        }),
    };
    let config = common::config(dir.path(), &fake);
    let (cloud, commands) = Cloud::new(config, nodes.clone(), Arc::new(queries));
    let as_contexts: Arc<dyn Contexts> = contexts.clone();
    nodes.join(Joined {
        hosts: &hosts,
        cloud: cloud.clone(),
        contexts: as_contexts,
        alerts: None,
    });
    let request = ClaimRequest {
        url: fake.url(),
        token: "tok".into(),
        rooms: String::new(),
        proxy: "none".into(),
        insecure: false,
    };
    let claim = cloud.claim(&request).await.unwrap();
    assert!(cloud.load_claiming_state().await);

    let has_ended = Arc::new(AtomicBool::new(false));
    let runtime = tokio::runtime::Handle::current();
    let threads = vec![
        std::thread::spawn({
            let nodes = nodes.clone();
            move || nodes.run(&runtime, commands)
        }),
        // time goes faster for the contexts, which wait a while before they publish
        std::thread::spawn({
            let (contexts, nodes, has_ended) = (contexts.clone(), nodes.clone(), has_ended.clone());
            move || {
                let mut now: Seconds = 1001;
                while !has_ended.load(SeqCst) {
                    now += 1;
                    contexts.tick(now, nodes.contexts_state());
                    while contexts.work() {}
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }),
    ];
    tokio::spawn({
        let cloud = cloud.clone();
        async move { cloud.run().await }
    });
    World {
        seen: Vec::new(),
        fake,
        cloud,
        claim,
        nodes,
        hosts,
        contexts,
        daemon,
        site,
        web,
        has_ended,
        threads,
        _dir: dir,
    }
}

fn define_chart(host: &Arc<Host>, name: &str) {
    let context = format!("test.{name}");
    let spec = ChartSpec {
        type_id: "test",
        id: name,
        name: "",
        title: "Title",
        units: "x",
        family: "f",
        context: &context,
        plugin: "p",
        module: "m",
        priority: 77,
        update_every: 1,
        chart_type: ChartType::Area,
        obsolete: false,
        hidden: false,
        store_first: false,
    };
    let chart = host.define_chart(&spec, 1000).unwrap();
    let dimension = DimensionSpec {
        id: "d",
        ..DimensionSpec::default()
    };
    let dimension = chart.define_dimension(&dimension, 1000).unwrap();
    nd_contexts::model::collect_sample(&dimension);
}

impl World {
    fn command(&self, name: &str, payload: Vec<u8>) {
        let inbox = topic("inbox-cmd-v1", self.claim);
        self.fake
            .order(Order::Publish(format!("{inbox}/{name}"), payload));
    }

    fn query(&self, msg_id: &str, path: &str, headers: &str, timeout_ms: u64) {
        let head = json!({"type": "http", "msg-id": msg_id, "version": 2, "timeout": timeout_ms,
                          "callback-topic": format!("/replies/{msg_id}")});
        let payload = format!("{head}\r\n\r\nGET {path} HTTP/1.1\r\nHost: x\r\n{headers}\r\n");
        let inbox = topic("cmd", self.claim);
        self.fake.order(Order::Publish(inbox, payload.into_bytes()));
    }

    /// The code that Cloud sees, and the HTTP answer.
    async fn reply(&mut self, msg_id: &str) -> (u64, Vec<u8>) {
        let payload = self.fake.publication(msg_id).await;
        let at = payload.windows(4).position(|w| w == b"\r\n\r\n");
        let (head, rest) = payload.split_at(at.unwrap_or(payload.len()));
        let head: Value = serde_json::from_slice(head).unwrap();
        let code = head["http-code"].as_u64().unwrap();
        (code, rest.get(4..).unwrap_or_default().to_vec())
    }

    async fn said(&mut self, topic: &str, message: &str) -> Value {
        let suffix = format!("/{topic}");
        loop {
            // the messages of one node come in no fixed order
            if let Some(at) = self
                .seen
                .iter()
                .position(|(name, _)| name.ends_with(&suffix))
            {
                let (_, payload) = self.seen.remove(at);
                return serde_json::from_str(&to_json(message, &payload)).unwrap();
            }
            let next = self.fake.expect(topic, |seen| match seen {
                Seen::Publish { topic, payload } => Some((topic, payload)),
                _ => None,
            });
            let next = next.await;
            self.seen.push(next);
        }
    }

    async fn end(mut self) {
        self.nodes.stop();
        self.cloud.stop();
        self.has_ended.store(true, SeqCst);
        for thread in self.threads.drain(..) {
            tokio::task::spawn_blocking(|| thread.join().unwrap())
                .await
                .unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn from_the_claim_to_the_contexts() {
    let mut world = world().await;
    let claim = world.claim.to_string();
    world.fake.publication("agent-connection").await;
    world.command("SendNodeInstances", Vec::new());
    let created = world
        .said("create-node-instance", "CreateNodeInstance")
        .await;
    assert!(created.to_string().contains(GUID), "{created}");
    assert!(created.to_string().contains(&claim), "{created}");

    let result = [field_text(1, NODE), field_text(2, GUID)].concat();
    world.command("CreateNodeInstanceResult", result);
    let state = world
        .said("node-instance-connection", "UpdateNodeInstanceConnection")
        .await;
    assert!(state.to_string().contains(NODE), "{state}");
    assert!(state.to_string().contains("\"liveness\":true"), "{state}");
    let node = Uuid::parse_str(NODE).unwrap();
    let writes = world.daemon.0.lock().clone();
    assert!(
        writes
            .iter()
            .any(|w| matches!(w, Write::NodeId { node_id: Some(id), .. } if *id == node))
    );

    // what Cloud has of the contexts is not what is here
    let check = |claim: &str, hash| {
        [
            field_text(1, claim),
            field_text(2, NODE),
            field_number(3, hash),
        ]
        .concat()
    };
    world.command("ContextsCheckpoint", check(&Uuid::nil().to_string(), 9));
    world.command("ContextsCheckpoint", check(&claim, 9));
    let snapshot = world.said("contexts-snapshot", "ContextsSnapshot").await;
    let local = world.hosts.localhost().unwrap();
    let hash = || {
        world
            .contexts
            .host(&local.machine_guid)
            .unwrap()
            .version_hash()
    };
    let now = hash();
    assert!(snapshot.to_string().contains("test.one"), "{snapshot}");
    assert!(
        snapshot.to_string().contains(&now.to_string()),
        "{snapshot}"
    );

    define_chart(&local, "two");
    let updated = world.said("contexts-updated", "ContextsUpdated").await;
    assert!(updated.to_string().contains("test.two"), "{updated}");

    // the info goes out five seconds after the start
    let info = world.said("node-instance-info", "UpdateNodeInfo").await;
    assert!(info.to_string().contains("_aclk_available"), "{info}");
    assert!(info.to_string().contains("v2.0"), "{info}");

    let shown: Value = serde_json::from_str(&world.cloud.state_json()).unwrap();
    assert!(shown.to_string().contains(NODE), "{shown}");
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn queries_have_the_rights_of_a_member_a_deadline_and_can_be_cancelled() {
    let mut world = world().await;
    world.fake.publication("agent-connection").await;

    world.query("rights", "/api/v1/x", "", 0);
    let (code, answer) = world.reply("rights").await;
    let answer = String::from_utf8(answer).unwrap();
    assert_eq!(code, 200);
    assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
    assert!(answer.ends_with("\r\n\r\n0x1b"), "{answer}");

    world.query("big", "/api/v1/big", "Accept-Encoding: gzip\r\n", 0);
    let (code, answer) = world.reply("big").await;
    assert_eq!(code, 200);
    assert!(answer.len() < 5000, "{}", answer.len());
    let head = String::from_utf8_lossy(&answer).to_lowercase();
    assert!(head.contains("content-encoding: gzip"));

    world.query("late", "/api/v1/wait", "", 200);
    assert_eq!(world.reply("late").await.0, 504);

    world.site.is_waiting.store(false, SeqCst);
    world.query("cancelled", "/api/v1/wait", "", 60_000);
    while !world.site.is_waiting.load(SeqCst) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    world.command("CancelPendingRequest", field_text(1, "cancelled"));
    assert_eq!(world.reply("cancelled").await.0, 499);
    assert_eq!(*world.web.0.lock(), [200, 200, 504, 499]);

    // what is not HTTP gets an answer all the same
    world.query("invalid", "/api/v1/%zz", "", 0);
    let _ = world.reply("invalid").await;
    world.fake.drain();
    world.end().await;
}
