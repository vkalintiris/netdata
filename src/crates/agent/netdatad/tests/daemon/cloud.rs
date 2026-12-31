// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon with a fake Netdata Cloud on the loopback interface.

use nd_cloud::proto::to_json;
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;

#[path = "../../../cloud/tests/common/mod.rs"]
mod common;

use common::{FakeCloud, Order, Seen, field_text, topic};

const NODE: &str = "99999999-2222-3333-4444-555555555555";

/// What Cloud says of a user who may do everything.
const ADMIN: &str = "X-Netdata-Role: admin\r\nX-Netdata-Permissions: 0xffffffffffffffff\r\n\
     X-Netdata-User-Name: somebody\r\n\
     X-Netdata-Account-Id: 88888888-2222-3333-4444-555555555555\r\n";

/// The daemon and its tools wait, and the fake Cloud works meanwhile.
fn block<T>(work: impl FnOnce() -> T) -> T {
    tokio::task::block_in_place(work)
}

/// It trusts the certificate of the fake Cloud and nobody else: neither the file nor the directory of the system is used.
fn agent(fake: &FakeCloud) -> Agent {
    trusting(Agent::new(), fake)
}

fn trusting(mut agent: Agent, fake: &FakeCloud) -> Agent {
    fs::create_dir_all(agent.at("lib/cloud.d")).unwrap();
    fs::write(agent.at("lib/cloud.d/trusted.pem"), &fake.ca_pem).unwrap();
    fs::write(agent.at("trusted.pem"), &fake.ca_pem).unwrap();
    agent.trusted = Some(agent.at("trusted.pem"));
    agent
}

fn claim_conf(agent: &Agent, fake: &FakeCloud) {
    let conf = format!("[global]\n url = {}\n token = tok\n", fake.url());
    fs::write(agent.at("etc/claim.conf"), conf).unwrap();
}

/// The fake Cloud, and what it saw that nobody asked for yet: messages come in no fixed order.
struct Line {
    fake: FakeCloud,
    kept: Vec<(String, Vec<u8>)>,
}

impl Line {
    async fn start() -> Self {
        Self {
            fake: FakeCloud::start().await,
            kept: Vec::new(),
        }
    }

    async fn claimed(&mut self) -> Uuid {
        let id = self.fake.expect("a claim", |seen| match seen {
            Seen::Claim { id, .. } => Some(id),
            _ => None,
        });
        Uuid::parse_str(&id.await).unwrap()
    }

    fn command(&self, claim: Uuid, name: &str, payload: Vec<u8>) {
        let inbox = topic("inbox-cmd-v1", claim);
        self.fake
            .order(Order::Publish(format!("{inbox}/{name}"), payload));
    }

    /// The first message on the topic that `pick` takes.
    async fn message<T>(&mut self, topic: &str, pick: impl Fn(&[u8]) -> Option<T>) -> T {
        let suffix = format!("/{topic}");
        let look =
            |name: &str, payload: &[u8]| name.ends_with(&suffix).then(|| pick(payload)).flatten();
        for at in 0..self.kept.len() {
            let (name, payload) = &self.kept[at];
            if let Some(found) = look(name, payload) {
                self.kept.remove(at);
                return found;
            }
        }
        let kept = &mut self.kept;
        let found = self.fake.expect(topic, |seen| {
            let Seen::Publish { topic, payload } = seen else {
                return None;
            };
            let found = look(&topic, &payload);
            if found.is_none() {
                kept.push((topic, payload));
            }
            found
        });
        found.await
    }

    /// The message that has `wanted` in it.
    async fn said(&mut self, topic: &str, message: &str, wanted: &str) -> Value {
        let text = self.message(topic, |payload| {
            Some(to_json(message, payload)).filter(|text| text.contains(wanted))
        });
        serde_json::from_str(&text.await).unwrap()
    }

    async fn online(&mut self) {
        self.message("agent-connection", |_| Some(())).await;
    }

    /// Cloud gives this agent its node id.
    async fn introduce(&mut self, claim: Uuid, guid: &str) {
        self.online().await;
        self.command(claim, "SendNodeInstances", Vec::new());
        self.name(claim, guid, NODE).await;
    }

    /// Gives a node of the agent its node id, when the agent asks for one.
    async fn name(&mut self, claim: Uuid, guid: &str, node: &str) {
        self.said("create-node-instance", "CreateNodeInstance", guid)
            .await;
        let result = [field_text(1, node), field_text(2, guid)].concat();
        self.command(claim, "CreateNodeInstanceResult", result);
        self.becomes(node, true).await;
    }

    async fn becomes(&mut self, node: &str, is_live: bool) {
        let live = format!("\"liveness\":{is_live}");
        let text = self.message("node-instance-connection", |payload| {
            let text = to_json("UpdateNodeInstanceConnection", payload);
            (text.contains(node) && text.contains(&live)
                || !is_live && !text.contains("liveness") && text.contains(node))
            .then_some(())
        });
        text.await;
    }

    /// What Cloud gets for a request of an admin, with its code.
    async fn ask(&mut self, claim: Uuid, id: &str, path: &str) -> (u64, String) {
        let request = format!("GET {path} HTTP/1.1\r\nHost: x\r\n{ADMIN}\r\n");
        self.request(claim, id, &request).await
    }

    async fn request(&mut self, claim: Uuid, id: &str, request: &str) -> (u64, String) {
        let head = json!({"type": "http", "msg-id": id, "version": 2, "timeout": 10_000,
                          "callback-topic": format!("/replies/{id}")});
        let payload = format!("{head}\r\n\r\n{request}");
        let inbox = topic("cmd", claim);
        self.fake.order(Order::Publish(inbox, payload.into_bytes()));
        let answer = self.message(id, |payload| Some(payload.to_vec())).await;
        let answer = String::from_utf8(answer).unwrap();
        let mut parts = answer.splitn(3, "\r\n\r\n");
        let head: Value = serde_json::from_str(parts.next().unwrap()).unwrap();
        assert!(parts.next().unwrap().starts_with("HTTP/1.1 "), "{answer}");
        let body = parts.next().unwrap_or_default().to_owned();
        (head["http-code"].as_u64().unwrap(), body)
    }
}

fn guid(agent: &Agent) -> String {
    let text = agent.text("lib/registry/netdata.public.unique.id");
    text.trim().to_owned()
}

fn state(agent: &Agent) -> Value {
    serde_json::from_slice(&agent.cli(&["aclk-state", "json"]).stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_knows_the_node_its_contexts_and_alerts_and_asks_it() {
    let mut line = Line::start().await;
    let agent = agent(&line.fake);
    claim_conf(&agent, &line.fake);
    agent.configure("[health]\n run at least every = 1s\n[cloud]\n conversation log = yes\n");
    fs::create_dir(agent.at("etc/health.d")).unwrap();
    fs::write(
        agent.at("etc/health.d/test.conf"),
        "template: test_high\n on: test.context\n calc: $one\n units: things\n every: 1s\n warn: $this > 10\n",
    )
    .unwrap();
    agent.program("test.plugin", streaming::PLUGIN);
    let running = block(|| agent.start());
    let claim = line.claimed().await;
    let guid = guid(&agent);
    line.introduce(claim, &guid).await;

    let hash = 9_u8;
    let check = [
        field_text(1, &claim.to_string()),
        field_text(2, NODE),
        common::field_number(3, hash.into()),
    ];
    line.command(claim, "ContextsCheckpoint", check.concat());
    line.said("contexts-snapshot", "ContextsSnapshot", "test.context")
        .await;

    let stream = [field_text(1, NODE), common::field_number(2, 0)].concat();
    line.command(claim, "StartAlarmStreaming", stream);
    let raised = line.said("alarm-snapshot-v2", "AlarmSnapshot", "test_high");
    let shown = raised.await;
    assert!(shown.to_string().contains("WARNING"), "{shown}");
    let conversation = agent.text("log/aclk.log");
    for (direction, message) in [
        ("INCOMING", "StartAlarmStreaming"),
        ("OUTGOING", "ContextsSnapshot"),
    ] {
        let mut lines = conversation.lines();
        let found = lines.any(|line| line.contains(direction) && line.contains(message));
        assert!(found, "{direction} {message}\n{conversation}");
    }

    let info = "UpdateNodeInfo";
    let shown = line
        .said("node-instance-info", info, "_aclk_available")
        .await;
    assert!(shown.to_string().contains("tester"), "{shown}");

    let (code, body) = line.ask(claim, "info", "/api/v3/info").await;
    let info: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(code, 200, "{body}");
    let cloud = &info["agents"][0]["cloud"];
    assert_eq!(cloud["status"], "online", "{info}");
    assert_eq!(cloud["claim_id"], claim.to_string(), "{info}");
    let path = format!("/host/{NODE}/api/v1/data?chart=test.chart&after=-10&format=json");
    let (code, body) = line.ask(claim, "data", &path).await;
    assert!(code == 200 && body.contains("42.5"), "{body}");
    // files are for browsers
    assert_ne!(line.ask(claim, "file", "/index.html").await.0, 200);

    block(|| {
        let shown = state(&agent);
        assert_eq!(shown["online"], true, "{shown}");
        assert_eq!(shown["claimed-id"], claim.to_string(), "{shown}");
        assert!(shown.to_string().contains(NODE), "{shown}");
        let text = agent.cli(&["aclk-state"]);
        assert!(stdout(&text).contains("Online: Yes"), "{text:?}");
        let scheduled = agent.cli(&["update-node-info"]);
        assert!(stdout(&scheduled).contains("scheduled for \"tester\""));
        let reloaded = agent.cli(&["reload-claiming-state"]);
        assert!(stdout(&reloaded).contains("currently online"));
        let url = agent.cli(&["read-config", "cloud|global|url"]);
        assert_eq!(stdout(&url).trim(), line.fake.url());
        let tree = agent.cli(&["dyncfg-tree"]);
        assert!(stdout(&tree).contains(NODE));
        let v1 = agent.json("/api/v1/info");
        assert_eq!(v1["agent-claimed"], true, "{v1}");
        assert_eq!(v1["aclk-available"], true, "{v1}");
        let hello = agent.json("/api/v1/registry?action=hello");
        assert_eq!(hello["cloud_status"], "online", "{hello}");
        assert_eq!(hello["agent"]["claim_id"], claim.to_string(), "{hello}");
        assert!(running.stop(Signal::SIGTERM).success());
    });
    let saved = agent.status();
    assert_eq!(saved["agent"]["aclk"], "online", "{saved}");
    assert_eq!(saved["agent"]["claim_id"], claim.to_string(), "{saved}");
    assert_eq!(saved["agent"]["node_id"], NODE, "{saved}");

    // it is the same node after a restart, and nobody claims again
    line.fake.drain();
    line.kept.clear();
    let running = block(|| agent.start());
    line.online().await;
    line.command(claim, "SendNodeInstances", Vec::new());
    let state = "UpdateNodeInstanceConnection";
    line.said("node-instance-connection", state, NODE).await;
    let seen = line.fake.drain();
    let again = |seen: &Seen| match seen {
        Seen::Claim { .. } => true,
        Seen::Publish { topic, .. } => topic.ends_with("create-node-instance"),
        _ => false,
    };
    assert!(!seen.iter().any(again), "{seen:?}");
    let kept = |(topic, _): &(String, Vec<u8>)| topic.ends_with("create-node-instance");
    assert!(!line.kept.iter().any(kept));
    block(|| assert!(running.stop(Signal::SIGTERM).success()));
}

#[tokio::test(flavor = "multi_thread")]
async fn it_is_claimed_from_its_dashboard_and_gives_tokens() {
    let mut line = Line::start().await;
    let agent = agent(&line.fake);
    let running = block(|| agent.start());
    let shown = block(|| agent.json("/api/v3/claim"));
    assert_eq!(shown["can_be_claimed"], true, "{shown}");
    assert_eq!(shown["cloud"]["status"], "available", "{shown}");
    let key = agent.text("lib/netdata_random_session_id");
    let key = key.trim();
    let claim_with = |key: &str| {
        let url = line.fake.url();
        agent.json(&format!("/api/v3/claim?key={key}&token=tok&url={url}"))
    };
    let refused = block(|| claim_with(NODE));
    assert_eq!(refused["success"], false, "{refused}");
    // the answer comes when the agent is online
    let answered = block(|| claim_with(key));
    assert_eq!(answered["success"], true, "{answered}");
    let logged = block(|| {
        wait_for("the access log", || {
            // the second is that with the right key
            let logged = agent.text("log/access.log");
            let masked = logged.matches("/api/v3/claim?key=XXX&token=XXX&url=");
            (masked.count() == 2).then_some(logged)
        })
    });
    assert!(
        !logged.contains(key) && !logged.contains("=tok"),
        "{logged}"
    );
    let claim = line.claimed().await;
    let guid = guid(&agent);
    line.introduce(claim, &guid).await;

    let ids = format!("claim_id={claim}&machine_guid={guid}&node_id={NODE}");
    let path = format!("/api/v3/bearer_protection?bearer_protection=on&{ids}");
    let (code, body) = line.ask(claim, "protect", &path).await;
    assert_eq!(code, 200, "{body}");
    let path = format!("/api/v3/bearer_get_token?{ids}");
    let (code, body) = line.ask(claim, "token", &path).await;
    assert_eq!(code, 200, "{body}");
    let given: Value = serde_json::from_str(&body).unwrap();
    let token = given["token"].as_str().unwrap();
    block(|| {
        let (head, _) = agent.get("/api/v1/charts");
        assert!(head.starts_with("HTTP/1.1 4"), "{head}");
        let header = format!("Authorization: Bearer {token}\r\n");
        let (head, _) = agent.get_with("/api/v1/charts", &header);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(running.stop(Signal::SIGTERM).success());
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_asks_an_agent_without_a_web_server() {
    let mut line = Line::start().await;
    let agent = agent(&line.fake);
    claim_conf(&agent, &line.fake);
    agent.configure("[web]\n mode = none\n");
    let running = block(|| agent.start());
    let claim = line.claimed().await;
    line.online().await;
    let (code, body) = line.ask(claim, "info", "/api/v1/info").await;
    assert_eq!(code, 200, "{body}");
    block(|| {
        assert!(!agent.at("run/web.sock").exists());
        assert!(running.stop(Signal::SIGTERM).success());
    });
}

/// It is a virtual node until somebody takes its file away.
const VIRTUAL: &str = "22222222-2222-3333-4444-555555555555";

#[tokio::test(flavor = "multi_thread")]
async fn cloud_hears_of_children_and_virtual_nodes_that_come_and_go() {
    let mut line = Line::start().await;
    let agent = streaming::parent("");
    let agent = trusting(agent, &line.fake);
    claim_conf(&agent, &line.fake);
    let there = agent.at("there");
    fs::write(&there, "").unwrap();
    let plugin = format!(
        "echo 'HOST_DEFINE {VIRTUAL} virtual'\necho HOST_DEFINE_END\n\
         echo \"CHART virtual.chart '' 'A title' things family virtual.context line 100 1\"\n\
         echo \"DIMENSION one '' absolute 1 10\"\n\
         while [ -e '{}' ]; do echo BEGIN virtual.chart; echo SET one = 5; echo END; sleep 1; done\necho DISABLE",
        there.display()
    );
    agent.program("virtual.plugin", &plugin);
    let running = block(|| agent.start());
    let claim = line.claimed().await;
    line.introduce(claim, &guid(&agent)).await;
    let node = "99999999-2222-3333-4444-666666666666";
    line.name(claim, VIRTUAL, node).await;
    fs::remove_file(there).unwrap();
    line.becomes(node, false).await;

    let child = streaming::child("child", &agent);
    let sending = block(|| child.start());
    let node = "99999999-2222-3333-4444-777777777777";
    line.name(claim, &guid(&child), node).await;
    block(|| {
        // an agent that is not claimed shows what its parent says
        let hello = wait_for("the node id of the child", || {
            let hello = child.json("/api/v1/registry?action=hello");
            (hello["agent"]["node_id"] == node).then_some(hello)
        });
        assert_eq!(hello["agent"]["claim_id"], claim.to_string(), "{hello}");
        assert_eq!(hello["cloud_status"], "indirect", "{hello}");
        assert_eq!(hello["cloud_base_url"], line.fake.url(), "{hello}");

        for name in [
            "etc/claim.conf",
            "lib/cloud.d/cloud.conf",
            "lib/cloud.d/claimed_id",
        ] {
            fs::remove_file(agent.at(name)).unwrap();
        }
        let reloaded = agent.cli(&["reload-claiming-state"]);
        assert!(stdout(&reloaded).contains("is not claimed"), "{reloaded:?}");
        assert_eq!(state(&agent)["agent-claimed"], false);
        let hello = wait_for("the child hears that the claim is gone", || {
            let hello = child.json("/api/v1/registry?action=hello");
            (hello["cloud_status"] == "available").then_some(hello)
        });
        assert_ne!(hello["agent"]["claim_id"], claim.to_string(), "{hello}");
        assert_eq!(hello["agent"]["node_id"], node, "{hello}");
        assert!(sending.stop(Signal::SIGTERM).success());
    });
    block(|| assert!(running.stop(Signal::SIGTERM).success()));
}

#[test]
fn a_cloud_that_does_not_answer_delays_the_start_only_a_little() {
    // it takes the connection and says nothing
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}", silent.local_addr().unwrap());
    let agent = Agent::new();
    let conf = format!("[global]\n url = {url}\n token = tok\n proxy = none\n");
    fs::write(agent.at("etc/claim.conf"), conf).unwrap();
    let begin = Instant::now();
    let running = agent.start();
    assert!(begin.elapsed() < Duration::from_secs(20));
    let state = state(&agent);
    assert_eq!(state["agent-claimed"], false, "{state}");
    let begin = Instant::now();
    assert!(running.stop(Signal::SIGTERM).success());
    assert!(begin.elapsed() < Duration::from_secs(10));
}

/// Rules made on the dashboard are for the first run after a restart too, so their alerts go on.
#[tokio::test(flavor = "multi_thread")]
async fn a_rule_made_over_cloud_stays_over_a_restart() {
    let mut line = Line::start().await;
    let agent = trusting(alerts::with_rules(), &line.fake);
    claim_conf(&agent, &line.fake);
    let running = block(|| agent.start());
    let claim = line.claimed().await;
    line.introduce(claim, &guid(&agent)).await;

    let stream = [field_text(1, NODE), common::field_number(2, 0)].concat();
    line.command(claim, "StartAlarmStreaming", stream);
    line.said("alarm-snapshot-v2", "AlarmSnapshot", "").await;

    let id = "health:alert:rule";
    let rule = json!({"expr": "max(test_context)", "warning": {"is": "above", "limit": 20}, "every": "1s"});
    let body = rule.to_string();
    let request = format!(
        "POST /api/v3/config?action=add&id={id}&name=mine HTTP/1.1\r\nHost: x\r\n{ADMIN}\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let (code, body) = line.request(claim, "add", &request).await;
    assert!((200..300).contains(&code), "{code} {body}");
    let told = line.said("alarm-log-v2", "AlarmLogEntry", "\"mine\"").await;
    assert!(told.to_string().contains("WARNING"), "{told}");
    let path = format!("/api/v3/config?action=disable&id={id}:promql_high");
    let (code, body) = line.ask(claim, "disable", &path).await;
    assert!((200..300).contains(&code), "{code} {body}");
    let before = block(|| {
        let raised = wait_for("the new alert", || alerts::raised(&agent, "mine"));
        wait_for("its notification", || {
            agent.text("notified").contains(" mine ").then_some(())
        });
        wait_for("the end of the old one", || {
            alerts::raised(&agent, "promql_high")
                .is_none()
                .then_some(())
        });
        assert!(running.stop(Signal::SIGTERM).success());
        raised
    });
    let told = agent.text("notified");

    let running = block(|| agent.start());
    line.online().await;
    block(|| {
        let after = wait_for("the alert after the restart", || {
            alerts::raised(&agent, "mine")
        });
        assert_eq!(after["transitionId"], before["transitionId"], "{after}");
        assert_eq!(alerts::raised(&agent, "promql_high"), None);
        assert_eq!(agent.text("notified"), told);
        assert!(running.stop(Signal::SIGTERM).success());
    });
}

#[test]
fn a_cloud_that_became_silent_does_not_hold_the_end_up() {
    // nothing of the fake Cloud runs outside of `block_on`
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut line = runtime.block_on(Line::start());
    let agent = agent(&line.fake);
    claim_conf(&agent, &line.fake);
    let running = agent.spawn();
    runtime.block_on(async {
        line.claimed().await;
        line.online().await;
    });
    wait_for("the daemon to be ready", || {
        (agent.cli(&["ping"]).status.code() == Some(0)).then_some(())
    });
    assert_eq!(state(&agent)["online"], true);
    let begin = Instant::now();
    assert!(running.stop(Signal::SIGTERM).success());
    assert!(begin.elapsed() < Duration::from_secs(10));
    let log = agent.log();
    assert!(!log.contains("giving up"), "{log}");
}

/// What `health.d` has to say of a node that is away waits until it is back, as in C. Cloud hears that the node left.
#[tokio::test(flavor = "multi_thread")]
async fn cloud_hears_that_a_child_with_alerts_left() {
    let mut line = Line::start().await;
    let agent = streaming::parent(" postpone alerts on connect = 0\n");
    let agent = trusting(agent, &line.fake);
    claim_conf(&agent, &line.fake);
    fs::create_dir(agent.at("etc/health.d")).unwrap();
    fs::write(
        agent.at("etc/health.d/test.conf"),
        "template: test_high\n on: test.context\n calc: $one\n units: things\n every: 1s\n warn: $this > 10\n",
    )
    .unwrap();
    let running = block(|| agent.start());
    let claim = line.claimed().await;
    line.introduce(claim, &guid(&agent)).await;
    let child = streaming::child("child", &agent);
    let sending = block(|| child.start());
    let node = "99999999-2222-3333-4444-888888888888";
    line.name(claim, &guid(&child), node).await;
    // an alert that is raised after Cloud asked is told as an event, and there is no snapshot
    block(|| {
        let child = guid(&child);
        wait_for("the alert", || {
            let alarms = agent.json(&format!("/host/{child}/api/v1/alarms"));
            alarms.to_string().contains("WARNING").then_some(())
        });
    });
    let stream = [field_text(1, node), common::field_number(2, 0)].concat();
    line.command(claim, "StartAlarmStreaming", stream);
    line.said("alarm-snapshot-v2", "AlarmSnapshot", "WARNING")
        .await;
    block(|| assert!(sending.stop(Signal::SIGTERM).success()));
    line.becomes(node, false).await;
    block(|| {
        let child = guid(&child);
        wait_for("the end of the alert", || {
            let alarms = agent.json(&format!("/host/{child}/api/v1/alarms?all"));
            alarms["alarms"].as_object()?.is_empty().then_some(())
        });
    });
    let is_removed = |topic: &str, payload: &[u8]| {
        topic.ends_with("/alarm-log-v2") && to_json("AlarmLogEntry", payload).contains("REMOVED")
    };
    let told = line.fake.drain().into_iter().any(
        |seen| matches!(seen, Seen::Publish { topic, payload } if is_removed(&topic, &payload)),
    );
    assert!(
        !told
            && !line
                .kept
                .iter()
                .any(|(topic, payload)| is_removed(topic, payload))
    );
    block(|| assert!(running.stop(Signal::SIGTERM).success()));
}
