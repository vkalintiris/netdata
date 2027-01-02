// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon around [`Cloud`]: its directories, what the connection asks it, and who answers the queries.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nd_cloud::*;
use nd_cloud_test::FakeCloud;
use nd_test::{LIMIT, wait_until_async};
use serde_json::Value;
use uuid::Uuid;

#[derive(Default)]
pub struct FakeAgent {
    pub claim_ids: Mutex<Vec<Option<Uuid>>>,
    pub acked: AtomicUsize,
    pub node_id: Mutex<Option<Uuid>>,
    pub parent: Mutex<Parent>,
    /// The next question for the capabilities panics.
    pub fails_once: AtomicBool,
    /// Called at each question for the capabilities, before it panics: the connection asks when it says hello and
    /// when it says goodbye.
    pub asked: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Agent for FakeAgent {
    fn capabilities(&self) -> AgentCapabilities {
        if let Some(asked) = &*self.asked.lock().unwrap() {
            asked();
        }
        assert!(
            !self.fails_once.swap(false, Ordering::SeqCst),
            "a fault on purpose"
        );
        AgentCapabilities {
            ml_capable: true,
            ml_enabled: true,
            metric_correlations_version: 1,
            health_enabled: true,
        }
    }
    fn local_node_id(&self) -> Option<Uuid> {
        *self.node_id.lock().unwrap()
    }
    fn parent(&self) -> Parent {
        *self.parent.lock().unwrap()
    }
    fn nodes(&self) -> Vec<NodeReport> {
        vec![
            NodeReport {
                hostname: "me".into(),
                machine_guid: "guid-me".into(),
                local: true,
                node_id: self.local_node_id(),
                ..NodeReport::default()
            },
            NodeReport {
                hostname: "child".into(),
                machine_guid: "guid-child".into(),
                hops: 1,
                alerts: Some(AlertSync {
                    updates: true,
                    checkpoints: 2,
                    alerts: 3,
                    snapshots: 4,
                    version: 5,
                }),
                ..NodeReport::default()
            },
        ]
    }
    fn claim_id_changed(&self, claim_id: Option<Uuid>) {
        self.claim_ids.lock().unwrap().push(claim_id);
    }
    fn message_acked(&self, _latency: Duration) {
        self.acked.fetch_add(1, Ordering::Relaxed);
    }
}

/// `GET /ok`, `/sleep/<ms>` (ends early when cancelled), `/big`, `/panic`.
pub struct Executor;

impl QueryExecutor for Executor {
    fn execute(&self, request: &[u8], control: &QueryControl) -> HttpReply {
        let line = String::from_utf8_lossy(request);
        let path = line.split(' ').nth(1).unwrap_or_default();
        let mut code = 200;
        let mut body = path.as_bytes().to_vec();
        if let Some(ms) = path.strip_prefix("/sleep/") {
            let end = Instant::now() + Duration::from_millis(ms.parse().unwrap());
            while Instant::now() < end {
                if control.cancelled() {
                    code = 499;
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(path != "/panic", "the executor fails on purpose");
        if path == "/big" {
            body = vec![b'x'; 4000];
        }
        HttpReply {
            code,
            data: [b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), body].concat(),
        }
    }
}

pub struct Daemon {
    pub cloud: Cloud,
    pub commands: Commands,
    pub agent: Arc<FakeAgent>,
    pub dir: tempfile::TempDir,
    pub task: Option<tokio::task::JoinHandle<()>>,
}

/// With short pauses, and without anything from the system that runs the test.
pub fn config(dir: &Path, fake: &FakeCloud) -> Config {
    let mut config = Config::new(
        dir.join("lib"),
        dir.join("etc"),
        "11111111-2222-3333-4444-555555555555".into(),
        "testhost".into(),
        "v2.1.0".into(),
    );
    config.proxy = Some("none".into());
    config.tls_roots = Roots::Custom(vec![fake.ca.clone()]);
    config.env = Arc::new(|_| None);
    config.query_workers = 1;
    config.timing = Timing {
        banned_retry: Duration::from_millis(100),
        bad_url: Duration::from_millis(100),
        claim_poll: Duration::from_millis(20),
        claim_retry: Duration::from_millis(3),
        https: Duration::from_secs(5),
        reload_wait: LIMIT * 10,
        restart: Duration::from_millis(50),
    };
    config
}

/// Makes the directories of a daemon that trusts the fake Cloud.
pub fn prepare(dir: &Path, fake: &FakeCloud) {
    std::fs::create_dir_all(dir.join("lib/cloud.d")).unwrap();
    std::fs::create_dir_all(dir.join("etc")).unwrap();
    std::fs::write(dir.join("lib/cloud.d/trusted.pem"), &fake.ca_pem).unwrap();
}

/// A daemon that does not run yet.
pub fn daemon(fake: &FakeCloud, change: impl FnOnce(&mut Config)) -> Daemon {
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path(), fake);
    let mut config = config(dir.path(), fake);
    change(&mut config);
    start(config, dir)
}

pub fn start(config: Config, dir: tempfile::TempDir) -> Daemon {
    let agent = Arc::new(FakeAgent::default());
    let (cloud, commands) = Cloud::new(config, agent.clone(), Arc::new(Executor));
    Daemon {
        cloud,
        commands,
        agent,
        dir,
        task: None,
    }
}

impl Daemon {
    /// With the separators of the system, as the agent shows its paths.
    pub fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join(path).components().collect()
    }

    pub fn put(&self, path: &str, content: &str) {
        std::fs::write(self.at(path), content).unwrap();
    }

    /// The content of a file of `cloud.d`, or nothing.
    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.at("lib/cloud.d").join(name)).unwrap_or_default()
    }

    /// A claim that succeeds.
    pub fn request(fake: &FakeCloud) -> ClaimRequest {
        ClaimRequest {
            url: fake.url(),
            token: "tok".into(),
            rooms: " a, b,,c ".into(),
            proxy: "none".into(),
            insecure: false,
        }
    }

    pub fn run(&mut self) {
        let cloud = self.cloud.clone();
        self.task = Some(tokio::spawn(async move { cloud.run().await }));
    }

    pub async fn claim_and_run(&mut self, fake: &FakeCloud) -> Uuid {
        let id = self.cloud.claim(&Self::request(fake)).await.unwrap();
        assert!(self.cloud.load_claiming_state().await);
        self.run();
        id
    }

    /// What `netdatacli reload-claiming-state` answers.
    pub async fn reload(&self) -> String {
        tokio::time::timeout(LIMIT, self.cloud.reload_claiming_state())
            .await
            .expect("the reload waits for something that does not come")
    }

    /// Waits until the connection is up, or not.
    pub async fn online(&self, online: bool) {
        let mut link = self.cloud.link();
        tokio::time::timeout(LIMIT, link.wait_for(|l| l.online == online))
            .await
            .unwrap_or_else(|_| panic!("never online={online}: {}", self.cloud.offline_reason()))
            .unwrap();
    }

    /// Waits until users are told this reason for being offline.
    pub async fn reason(&self, wanted: &str) {
        let what = format!("the reason {wanted:?}");
        wait_until_async(&what, || self.cloud.offline_reason() == wanted).await;
    }

    /// `aclk-state json`
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.cloud.state_json()).unwrap()
    }

    pub async fn stop(&mut self) {
        self.cloud.stop();
        tokio::time::timeout(LIMIT, self.task.take().unwrap())
            .await
            .unwrap()
            .unwrap();
    }
}
