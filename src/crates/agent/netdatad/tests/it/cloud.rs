// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon with a fake Netdata Cloud on the loopback interface.

use std::{fs, net::TcpListener};

use nd_cloud::proto::to_json;
use nd_cloud_test::{FakeCloud, Seen, field_number, field_text, parse_reply};
use nd_test::{wait_for, wait_until};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    agent::{Agent, PLUGIN, Running},
    alerts::{self, TEST_HIGH},
    streaming,
};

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
    agent.write("lib/cloud.d/trusted.pem", &fake.ca_pem);
    agent.trusted = agent.at("lib/cloud.d/trusted.pem");
    agent
}

fn claim_conf(agent: &Agent, fake: &FakeCloud) {
    let conf = format!("[global]\n url = {}\n token = tok\n", fake.url());
    agent.write("etc/claim.conf", &conf);
}

/// The fake Cloud, as these tests talk with it. The messages of a daemon come in no fixed order.
struct Line {
    fake: FakeCloud,
}

impl Line {
    async fn start() -> Self {
        Self {
            fake: FakeCloud::start().await,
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
        self.fake.command(claim, name, payload);
    }

    fn ask_for_alerts(&self, claim: Uuid, node: &str) {
        let stream = [field_text(1, node), field_number(2, 0)].concat();
        self.command(claim, "StartAlarmStreaming", stream);
    }

    /// The message that has `wanted` in it.
    async fn said(&mut self, topic: &str, message: &str, wanted: &str) -> Value {
        let text = self.fake.message(topic, |payload| {
            Some(to_json(message, payload)).filter(|text| text.contains(wanted))
        });
        serde_json::from_str(&text.await).unwrap()
    }

    /// Waits until Cloud hears of an alert that is raised. Usually a snapshot tells it. But the API shows an alert a moment before
    /// it is noted for Cloud: if Cloud asks in between, no snapshot is due, and the alert comes as an event.
    /// What came before is dropped, as by `expect`.
    async fn hears_of(&mut self, alert: &str) {
        self.fake
            .expect(alert, |seen| {
                let Seen::Publish { topic, payload } = seen else {
                    return None;
                };
                let (_, name) = topic.rsplit_once('/')?;
                let text = match name {
                    "alarm-snapshot-v2" => to_json("AlarmSnapshot", &payload),
                    "alarm-log-v2" => to_json("AlarmLogEntry", &payload),
                    _ => return None,
                };
                (text.contains(alert) && text.contains("WARNING")).then_some(())
            })
            .await;
    }

    async fn online(&mut self) {
        self.fake.message("agent-connection", |_| Some(())).await;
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
        let text = self.fake.message("node-instance-connection", |payload| {
            let text = to_json("UpdateNodeInstanceConnection", payload);
            // what is false is left out
            let says_live = text.contains("\"liveness\":true");
            (text.contains(node) && says_live == is_live).then_some(())
        });
        text.await;
    }

    /// What Cloud gets for a request of an admin, with its code.
    async fn ask(&mut self, claim: Uuid, id: &str, path: &str) -> (u64, String) {
        let request = format!("GET {path} HTTP/1.1\r\nHost: x\r\n{ADMIN}\r\n");
        self.request(claim, id, &request).await
    }

    async fn request(&mut self, claim: Uuid, id: &str, request: &str) -> (u64, String) {
        self.fake.query(claim, id, request, 10_000);
        let reply = |payload: &[u8]| Some(parse_reply(payload));
        let (head, answer) = self.fake.message(id, reply).await;
        let answer = String::from_utf8(answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 "), "{answer}");
        let (_, body) = answer.split_once("\r\n\r\n").unwrap();
        (head["http-code"].as_u64().unwrap(), body.to_owned())
    }
}

fn state(agent: &Agent) -> Value {
    serde_json::from_str(&agent.told("aclk-state json")).unwrap()
}

/// Starts an agent that claims itself, and makes it known to Cloud as [`NODE`]. With its claim id.
async fn introduced<'a>(line: &mut Line, agent: &'a Agent) -> (Running<'a>, Uuid) {
    claim_conf(agent, &line.fake);
    let running = block(|| agent.start());
    let claim = line.claimed().await;
    line.introduce(claim, &agent.guid()).await;
    (running, claim)
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_gets_the_contexts_the_alerts_and_the_facts_of_a_node() {
    let mut line = Line::start().await;
    let agent = agent(&line.fake);
    agent.configure("[health]\n run at least every = 1s\n[cloud]\n conversation log = yes\n");
    agent.write("etc/health.d/test.conf", TEST_HIGH);
    agent.program("test.plugin", PLUGIN);
    let (running, claim) = introduced(&mut line, &agent).await;

    let check = [
        field_text(1, &claim.to_string()),
        field_text(2, NODE),
        field_number(3, 9),
    ];
    line.command(claim, "ContextsCheckpoint", check.concat());
    line.said("contexts-snapshot", "ContextsSnapshot", "test.context")
        .await;

    let info = "UpdateNodeInfo";
    let shown = line
        .said("node-instance-info", info, "_aclk_available")
        .await;
    assert!(shown.to_string().contains("tester"), "{shown}");

    line.ask_for_alerts(claim, NODE);
    line.hears_of("test_high").await;

    let conversation = agent.text("log/aclk.log");
    for (direction, message) in [
        ("INCOMING", "StartAlarmStreaming"),
        ("OUTGOING", "ContextsSnapshot"),
    ] {
        let mut lines = conversation.lines();
        let found = lines.any(|line| line.contains(direction) && line.contains(message));
        assert!(found, "{direction} {message}\n{conversation}");
    }
    block(|| running.stop());
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_asks_the_api_of_an_agent() {
    let mut line = Line::start().await;
    let agent = agent(&line.fake);
    agent.program("test.plugin", PLUGIN);
    let (running, claim) = introduced(&mut line, &agent).await;

    let (code, body) = line.ask(claim, "info", "/api/v3/info").await;
    let info: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(code, 200, "{body}");
    let cloud = &info["agents"][0]["cloud"];
    assert_eq!(cloud["status"], "online", "{info}");
    assert_eq!(cloud["claim_id"], claim.to_string(), "{info}");

    block(|| agent.wait_for_samples());
    let path = format!("/host/{NODE}/api/v1/data?chart=test.chart&after=-10&format=json");
    let (code, body) = line.ask(claim, "data", &path).await;
    assert!(code == 200 && body.contains("42.5"), "{body}");
    // files are for browsers
    assert_ne!(line.ask(claim, "file", "/index.html").await.0, 200);
    block(|| running.stop());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_shows_everywhere_that_it_is_online() {
    let mut line = Line::start().await;
    let agent = agent(&line.fake);
    let (running, claim) = introduced(&mut line, &agent).await;
    block(|| {
        let shown = state(&agent);
        assert_eq!(shown["online"], true, "{shown}");
        assert_eq!(shown["claimed-id"], claim.to_string(), "{shown}");
        assert!(shown.to_string().contains(NODE), "{shown}");
        for (command, answer) in [
            ("aclk-state", "Online: Yes"),
            ("update-node-info", "scheduled for \"tester\""),
            ("reload-claiming-state", "currently online"),
            ("read-config cloud|global|url", &line.fake.url()),
            ("dyncfg-tree", NODE),
        ] {
            let told = agent.told(command);
            assert!(told.contains(answer), "{command}: {told}");
        }
        let v1 = agent.json("/api/v1/info");
        assert_eq!(v1["agent-claimed"], true, "{v1}");
        assert_eq!(v1["aclk-available"], true, "{v1}");
        let hello = agent.json("/api/v1/registry?action=hello");
        assert_eq!(hello["cloud_status"], "online", "{hello}");
        assert_eq!(hello["agent"]["claim_id"], claim.to_string(), "{hello}");
        running.stop();
    });
    let saved = agent.status();
    assert_eq!(saved["agent"]["aclk"], "online", "{saved}");
    assert_eq!(saved["agent"]["claim_id"], claim.to_string(), "{saved}");
    assert_eq!(saved["agent"]["node_id"], NODE, "{saved}");
}

/// Nobody claims again, and no node asks for an id.
#[tokio::test(flavor = "multi_thread")]
async fn it_is_the_same_node_after_a_restart() {
    let mut line = Line::start().await;
    let agent = agent(&line.fake);
    let (running, claim) = introduced(&mut line, &agent).await;
    block(|| running.stop());

    line.fake.drain();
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
    block(|| running.stop());
}

#[tokio::test(flavor = "multi_thread")]
async fn it_is_claimed_from_its_dashboard() {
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
    line.claimed().await;
    block(|| running.stop());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_protected_agent_answers_who_has_a_token_of_cloud() {
    let mut line = Line::start().await;
    let agent = agent(&line.fake);
    let (running, claim) = introduced(&mut line, &agent).await;
    let guid = agent.guid();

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
        let (head, _) = agent.request("GET /api/v1/charts", &header, "");
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        running.stop();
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
        running.stop();
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_hears_of_a_virtual_node_that_comes_and_goes() {
    const VIRTUAL: &str = "22222222-2222-3333-4444-555555555555";
    let mut line = Line::start().await;
    let agent = agent(&line.fake);
    // it is there until somebody takes its file away
    agent.write("there", "");
    let there = agent.at("there");
    let plugin = format!(
        "echo 'HOST_DEFINE {VIRTUAL} virtual'\necho HOST_DEFINE_END\n\
         echo \"CHART virtual.chart '' 'A title' things family virtual.context line 100 1\"\n\
         echo \"DIMENSION one '' absolute 1 10\"\n\
         while [ -e '{}' ]; do echo BEGIN virtual.chart; echo SET one = 5; echo END; sleep 1; done\necho DISABLE",
        there.display()
    );
    agent.program("virtual.plugin", &plugin);
    let (running, claim) = introduced(&mut line, &agent).await;
    let node = "99999999-2222-3333-4444-666666666666";
    line.name(claim, VIRTUAL, node).await;
    fs::remove_file(there).unwrap();
    line.becomes(node, false).await;
    block(|| running.stop());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_hears_from_its_parent_about_cloud() {
    let mut line = Line::start().await;
    let agent = trusting(streaming::parent(""), &line.fake);
    let (running, claim) = introduced(&mut line, &agent).await;
    let child = streaming::child("child", &agent);
    let sending = block(|| child.start());
    let node = "99999999-2222-3333-4444-777777777777";
    line.name(claim, &child.guid(), node).await;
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
        let told = agent.told("reload-claiming-state");
        assert!(told.contains("is not claimed"), "{told}");
        assert_eq!(state(&agent)["agent-claimed"], false);
        let hello = wait_for("the child hears that the claim is gone", || {
            let hello = child.json("/api/v1/registry?action=hello");
            (hello["cloud_status"] == "available").then_some(hello)
        });
        assert_ne!(hello["agent"]["claim_id"], claim.to_string(), "{hello}");
        assert_eq!(hello["agent"]["node_id"], node, "{hello}");
        sending.stop();
    });
    block(|| running.stop());
}

#[test]
fn a_cloud_that_does_not_answer_holds_neither_the_start_nor_the_end_up() {
    // it takes the connection and says nothing
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}", silent.local_addr().unwrap());
    let agent = Agent::new();
    let conf = format!("[global]\n url = {url}\n token = tok\n proxy = none\n");
    agent.write("etc/claim.conf", &conf);
    let running = agent.start();
    let state = state(&agent);
    assert_eq!(state["agent-claimed"], false, "{state}");
    running.stop();
    let log = agent.log();
    // its limit for Cloud is over, and the start went on
    assert!(log.contains("the start goes on without it"), "{log}");
    assert!(!log.contains("giving up"), "{log}");
}

/// Rules made on the dashboard are for the first run after a restart too, so their alerts go on.
#[tokio::test(flavor = "multi_thread")]
async fn a_rule_made_over_cloud_stays_over_a_restart() {
    let mut line = Line::start().await;
    let agent = trusting(alerts::with_rules(), &line.fake);
    let (running, claim) = introduced(&mut line, &agent).await;

    line.ask_for_alerts(claim, NODE);
    line.hears_of("promql_high").await;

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
        wait_until("its notification", || {
            agent.text("notified").contains(" mine ")
        });
        wait_until("the end of the old one", || {
            alerts::raised(&agent, "promql_high").is_none()
        });
        running.stop();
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
        running.stop();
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
    let running = agent.spawn(&mut agent.in_foreground());
    runtime.block_on(async {
        line.claimed().await;
        line.online().await;
    });
    wait_until("the daemon to be ready", || agent.is_ready());
    assert_eq!(state(&agent)["online"], true);
    running.stop();
    let log = agent.log();
    assert!(!log.contains("giving up"), "{log}");
}

/// What `health.d` has to say of a node that is away waits until it is back, as in C. Cloud hears that the node left.
#[tokio::test(flavor = "multi_thread")]
async fn cloud_hears_that_a_child_with_alerts_left() {
    let mut line = Line::start().await;
    let agent = streaming::parent(" postpone alerts on connect = 0\n");
    let agent = trusting(agent, &line.fake);
    agent.write("etc/health.d/test.conf", TEST_HIGH);
    let (running, claim) = introduced(&mut line, &agent).await;
    let child = streaming::child("child", &agent);
    let sending = block(|| child.start());
    let node = "99999999-2222-3333-4444-888888888888";
    line.name(claim, &child.guid(), node).await;
    block(|| {
        let child = child.guid();
        wait_until("the alert", || {
            let alarms = agent.json(&format!("/host/{child}/api/v1/alarms"));
            alarms.to_string().contains("WARNING")
        });
    });
    line.ask_for_alerts(claim, node);
    line.hears_of("test_high").await;
    block(|| sending.stop());
    line.becomes(node, false).await;
    block(|| {
        let child = child.guid();
        wait_for("the end of the alert", || {
            let alarms = agent.json(&format!("/host/{child}/api/v1/alarms?all"));
            alarms["alarms"].as_object()?.is_empty().then_some(())
        });
    });
    let is_removed = |seen: &Seen| {
        matches!(seen, Seen::Publish { topic, payload }
            if topic.ends_with("/alarm-log-v2") && to_json("AlarmLogEntry", payload).contains("REMOVED"))
    };
    block(|| running.stop());
    assert!(!line.fake.drain().iter().any(is_removed));
}
