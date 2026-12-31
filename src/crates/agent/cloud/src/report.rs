// SPDX-License-Identifier: GPL-3.0-or-later
//! What users see of the connection: the `cloud` object of the APIs (`cloud-status.c`) and
//! `netdatacli aclk-state` (`aclk_state`, `aclk_state_json`).

use nd_base::lock;
use nd_text::JsonWriter;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::Cloud;
use crate::agent::NodeReport;
use crate::state::STABLE_PUBACKS;
use crate::status::CloudStatus;

/// `%Y-%m-%d %H:%M:%S`.
fn timestamp(seconds: i64, utc: bool) -> Option<String> {
    let seconds = u64::try_from(seconds).ok().filter(|s| *s > 0)?;
    let text = nd_text::datetime::rfc3339(seconds.saturating_mul(1_000_000), 0, utc);
    Some(text.get(..19)?.replace('T', " "))
}

fn uuid_or_null(id: Option<Uuid>) -> String {
    id.map_or_else(|| "null".into(), |id| id.to_string())
}

impl Cloud {
    /// `banned`, `online`, `indirect`, `offline` (claimed) or `available`.
    pub fn status(&self) -> CloudStatus {
        let (banned, online, claimed) = {
            let state = lock(&self.0.state);
            (state.banned, state.online(), state.claim_id.is_some())
        };
        if banned {
            return CloudStatus::Banned;
        }
        // after unclaiming, the session of the old claim still says goodbye
        if online && claimed {
            return CloudStatus::Online;
        }
        let parent = self.0.agent.parent();
        if parent.indirect && parent.claim_id.is_some() {
            CloudStatus::Indirect
        } else if claimed {
            CloudStatus::Offline
        } else {
            CloudStatus::Available
        }
    }

    /// Why the Agent is offline: `banned`, or the state of the connection.
    pub fn offline_reason(&self) -> &'static str {
        let state = lock(&self.0.state);
        match state.banned {
            true => "banned",
            false => state.reason().as_str(),
        }
    }

    /// Adds the `cloud` member of the APIs.
    pub fn write_cloud_status(&self, wb: &mut JsonWriter, now: i64) {
        let status = self.status();
        let conf_url = lock(&self.0.conf).url().to_string();
        let claim_id = self.claim_id();
        let effective = self.effective_claim_id();
        let reason = self.offline_reason();
        let state = lock(&self.0.state);
        let history = &state.history;
        let since = match history.last_connect.max(history.last_disconnect) {
            0 => self.0.started,
            t => t,
        };
        let base_url = history.base_url.clone().unwrap_or_else(|| conf_url.clone());
        let text = |id: Option<Uuid>| id.map_or_else(String::new, |id| id.to_string());

        wb.member_add_object("cloud");
        wb.member_add_uint64("id", history.connections);
        wb.member_add_string("status", status.as_str());
        wb.member_add_time_t("since", since);
        wb.member_add_time_t("age", now - since);
        match status {
            CloudStatus::Available => {
                wb.member_add_string("url", &conf_url);
                wb.member_add_string("reason", self.claim_failure_of(&state));
            }
            CloudStatus::Banned => {
                wb.member_add_string("claim_id", text(claim_id));
                wb.member_add_string("url", &conf_url);
                wb.member_add_string("reason", "Agent is banned from Netdata Cloud");
            }
            CloudStatus::Offline => {
                wb.member_add_string("claim_id", text(effective));
                wb.member_add_string("url", &base_url);
                wb.member_add_string("reason", reason);
                if history.next_attempt > now {
                    wb.member_add_time_t("next_check", history.next_attempt);
                    wb.member_add_time_t("next_in", history.next_attempt - now);
                }
            }
            CloudStatus::Online => {
                wb.member_add_string("claim_id", text(claim_id));
                wb.member_add_string("url", &base_url);
                wb.member_add_string("reason", "");
            }
            CloudStatus::Indirect => {
                wb.member_add_string("claim_id", text(effective));
                wb.member_add_string("url", &conf_url);
                wb.member_add_string("reason", reason);
            }
        }
        wb.object_close();
    }

    /// The text of `netdatacli aclk-state`.
    pub fn state_text(&self) -> String {
        let claim_id = self.claim_id();
        let url = lock(&self.0.conf).url().to_string();
        let proxy = self.0.proxy().display().to_string();
        let stats = self.0.client.stats();
        let nodes = self.0.agent.nodes();
        let parent = self.0.agent.parent();
        let state = lock(&self.0.state);
        let history = &state.history;

        let mut out = String::from(
            "ACLK Available: Yes\nACLK Version: 2\nProtocols Supported: Protobuf\n\
             Protocol Used: Protobuf\nMQTT Version: 5\nClaimed: ",
        );
        match claim_id {
            None => out.push_str("No\n"),
            Some(id) => {
                let latency =
                    i64::try_from(history.publish_latency.as_micros()).unwrap_or(i64::MAX);
                let latency = nd_text::duration::format(latency, "us", true).unwrap_or_default();
                out.push_str(&format!(
                    "Yes\nClaimed Id: {id}\nCloud URL: {url}\nACLK Proxy: {proxy}\n\
                     Publish Latency: {latency}\n"
                ));
            }
        }
        let yes = |b| if b { "Yes" } else { "No" };
        out.push_str(&format!(
            "Online: {}\nReconnect count: {}\nBanned By Cloud: {}\n",
            yes(state.online()),
            history.connections.saturating_sub(1),
            yes(state.banned)
        ));
        let mut time = |label: &str, seconds: i64| {
            if let Some(t) = timestamp(seconds, false) {
                out.push_str(&format!("{label}: {t}\n"));
            }
        };
        time("Last Connection Time", history.last_connect);
        time(
            &format!("Last Connection Time + {STABLE_PUBACKS} PUBACKs received"),
            history.last_connect_puback,
        );
        time("Last Disconnect Time", history.last_disconnect);

        if !state.online() {
            if let Some(t) = timestamp(history.next_attempt, false) {
                out.push_str(&format!(
                    "Next Connection Attempt At: {t}\nLast Backoff: {:.3}\n",
                    history.last_backoff.as_secs_f64()
                ));
            }
            out.push_str(&format!(
                "MQTT Messages Dropped Without a PUBACK (since start): {}\n",
                stats.packets_timed_out
            ));
            return out;
        }

        out.push_str(&format!(
            "Received Cloud MQTT Messages: {}\n\
             MQTT Messages Confirmed by Remote Broker (PUBACKs): {}\n\
             Pending PUBACKS: {}\n\
             MQTT Messages Dropped Without a PUBACK (since start): {}\n\
             Server Receive Maximum: {}\n",
            history.received,
            history.pubacks,
            stats.packets_waiting_puback,
            stats.packets_timed_out,
            stats.rx_maximum,
        ));
        for node in &nodes {
            let claimed = node_claim_id(node, claim_id, parent.claim_id, state.online());
            out.push_str(&format!(
                "\n\n> Node Instance for mGUID: \"{}\" hostname \"{}\"\n\
                 \tClaimed ID: {}\n\tNode ID: {}\n\tStreaming Hops: {}\n\tRelationship: {}",
                node.machine_guid,
                node.hostname,
                uuid_or_null(claimed),
                uuid_or_null(node.node_id),
                node.hops,
                if node.local { "self" } else { "child" },
            ));
            if !node.local {
                out.push_str(&format!(
                    "\n\tStreaming Connection Live: {}",
                    node.receiver_connected
                ));
            }
            out.push_str("\n\tAlert Streaming Status:");
            if let Some(a) = &node.alerts {
                out.push_str(&format!(
                    "\n\t\tUpdates: {}\n\t\tCheckpoints: {}\n\t\tAlert count: {}\n\
                     \t\tAlert snapshot count: {}",
                    u8::from(a.updates),
                    a.checkpoints,
                    a.alerts,
                    a.snapshots
                ));
            }
        }
        out.push('\n');
        out
    }

    /// The text of `netdatacli aclk-state json`.
    pub fn state_json(&self) -> String {
        let claim_id = self.claim_id();
        let url = lock(&self.0.conf).url().to_string();
        let proxy = self.0.proxy().display().to_string();
        let stats = self.0.client.stats();
        let nodes = self.0.agent.nodes();
        let parent = self.0.agent.parent();
        let state = lock(&self.0.state);
        let history = &state.history;
        let online = state.online();
        // what describes a connection is zero without one
        let gauge = |value: u64| if online { value } else { 0 };
        let next = (!online).then_some(history.next_attempt);
        let backoff = Some(history.last_backoff.as_secs_f64()).filter(|b| !online && *b > 0.0);

        let instances: Vec<Value> = nodes
            .iter()
            .map(|node| {
                let claimed = node_claim_id(node, claim_id, parent.claim_id, online);
                let alerts = node.alerts.map_or_else(
                    || json!({}),
                    |a| {
                        json!({
                            "updates": u8::from(a.updates),
                            "checkpoint-count": a.checkpoints,
                            "alert-count": a.alerts,
                            "alert-snapshot-count": a.snapshots,
                            "alert-version": a.version,
                        })
                    },
                );
                json!({
                    "hostname": node.hostname,
                    "mguid": node.machine_guid,
                    "claimed_id": claimed.map(|id| id.to_string()),
                    "node-id": node.node_id.map(|id| id.to_string()),
                    "streaming-hops": node.hops,
                    "relationship": if node.local { "self" } else { "child" },
                    "streaming-online": node.receiver_connected || node.local,
                    "alert-sync-status": alerts,
                })
            })
            .collect();

        json!({
            "aclk-available": true,
            "aclk-version": 2,
            "protocols-supported": ["Protobuf"],
            "agent-claimed": claim_id.is_some(),
            "claimed-id": claim_id.map(|id| id.to_string()),
            "cloud-url": url,
            "aclk_proxy": proxy,
            "publish_latency_us": history.publish_latency.as_micros() as u64,
            "online": online,
            "used-cloud-protocol": "Protobuf",
            "mqtt-version": 5,
            "received-app-layer-msgs": history.received,
            "received-mqtt-pubacks": history.pubacks,
            "pending-mqtt-pubacks": gauge(stats.packets_waiting_puback),
            "timed-out-mqtt-pubacks-since-start": stats.packets_timed_out,
            "server-receive-maximum": gauge(u64::from(stats.rx_maximum)),
            "reconnect-count": history.connections.saturating_sub(1),
            "last-connect-time-utc": timestamp(history.last_connect, true),
            "last-connect-time-puback-utc": timestamp(history.last_connect_puback, true),
            "last-disconnect-time-utc": timestamp(history.last_disconnect, true),
            "next-connection-attempt-utc": next.and_then(|t| timestamp(t, true)),
            "last-backoff-value": backoff,
            "banned-by-cloud": state.banned,
            "node-instances": instances,
        })
        .to_string()
    }
}

/// `rrdhost_claim_id_get()`.
fn node_claim_id(
    node: &NodeReport,
    own: Option<Uuid>,
    parent: Option<Uuid>,
    online: bool,
) -> Option<Uuid> {
    if !node.local {
        return node.claim_id;
    }
    match (own, parent) {
        (None, parent) => parent,
        (Some(_), Some(parent)) if !online => Some(parent),
        (own, _) => own,
    }
}
