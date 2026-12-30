// SPDX-License-Identifier: GPL-3.0-or-later
//! What the API, the functions and the charts of the daemon show of streaming.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use nd_api::endpoints::{
    AlertFacts, ChildStatus, HealthFacts, HealthState, Link, Sender as Shown, StreamFacts,
    StreamState,
};
use nd_base::Seconds;
use nd_introspect::Facts;
use nd_model::Host;
use nd_pulse::{Child, ChildSession, Outbound, ParentLink};
use nd_stream_proto::Capabilities;
use nd_stream_proto::handshake::HandshakeReason;
use nd_streaming::Environment;
use nd_streaming::receive::Daemon;
use nd_streaming::send::{Ban, Ends, ParentStatus, State};
use nd_text::JsonWriter;

use super::Streaming;
use crate::parts::ml;
use crate::status::now_s;

fn link(ends: Option<Ends>, tls: bool, capabilities: Capabilities) -> Link {
    let show = |end: Option<SocketAddr>| match end {
        Some(end) => {
            let secure = if tls { ":SSL" } else { "" };
            format!("[{}]:{}{secure}", end.ip(), end.port())
        }
        None => "[not connected]:0".to_owned(),
    };
    Link {
        local: show(ends.map(|ends| ends.local)),
        remote: show(ends.map(|ends| ends.peer)),
        capabilities: capabilities.names().collect(),
    }
}

fn microseconds(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_micros()).unwrap_or(u64::MAX)
}

/// One of `parents`, as `rrdhost_stream_parents_to_json()` writes it.
fn write_parent(json: &mut JsonWriter, parent: &ParentStatus, now: u64) {
    json.add_array_item_object();
    json.member_add_uint64("attempts", u64::from(parent.attempts) + 1);
    json.member_add_string("destination", &parent.destination);
    let since = parent.since.map_or(0, microseconds);
    json.member_add_datetime_rfc3339("since", since, false);
    let duration = |us: u64| i64::try_from(us).unwrap_or(i64::MAX);
    json.member_add_duration_ut("age", duration(now.saturating_sub(since)));
    let ban = match parent.ban {
        Some(Ban::Origin) => Some("it is the localhost"),
        Some(Ban::BeforeUs) => Some("it is our parent"),
        None => parent.is_blocked.then_some("it is erroneous"),
    };
    match ban {
        Some(ban) => json.member_add_string("ban", ban),
        None => {
            json.member_add_string("last_handshake", parent.last_handshake.name());
            if let Some(next) = parent.next_check.map(microseconds).filter(|at| *at > now) {
                json.member_add_datetime_rfc3339("next_check", next, false);
                json.member_add_duration_ut("next_in", duration(next - now));
            }
            if let Some(rank) = parent.rank {
                json.member_add_uint64("batch", rank.batch as u64);
                json.member_add_uint64("order", rank.order as u64);
                json.member_add_boolean("random", rank.random);
            }
            json.member_add_boolean("info", parent.has_info);
            json.member_add_boolean("skipped", parent.is_skipped);
        }
    }
    json.object_close();
}

impl StreamFacts for Streaming {
    fn source(&self, host: &Arc<Host>) -> Option<Link> {
        let child = self.receivers()?.status(host)?.connection?;
        Some(link(child.ends, child.tls, child.capabilities))
    }

    fn offline_reason(&self, host: &Arc<Host>) -> Option<&'static str> {
        Some(self.receivers()?.status(host)?.reason.name())
    }

    fn sender(&self, host: &Arc<Host>) -> Option<Shown> {
        let status = Streaming::sender(self)?.status(host)?;
        if status.state == State::Disabled {
            return None;
        }
        let traffic = status.traffic;
        Some(Shown {
            id: status.connections,
            hops: status.hops,
            status: status.state.api_name(),
            since: match status.since {
                0 => self.needs.started,
                since => since,
            },
            reason: (!status.state.is_connected()).then(|| status.reason.name()),
            link: link(status.ends, status.tls, status.capabilities),
            compression: status.capabilities.intersects(Capabilities::COMPRESSIONS),
            data: traffic.data,
            metadata: traffic.metadata,
            functions: traffic.functions,
            replication: traffic.replication,
        })
    }

    fn write_parents(&self, host: &Arc<Host>, json: &mut JsonWriter) {
        let status = Streaming::sender(self).and_then(|sender| sender.status(host));
        let now = microseconds(SystemTime::now());
        for parent in status.iter().flat_map(|status| &status.parents) {
            write_parent(json, parent, now);
        }
    }

    fn write_path(&self, host: &Arc<Host>, json: &mut JsonWriter) {
        let Some(sender) = Streaming::sender(self) else {
            return;
        };
        let agent = self.agent();
        let link = sender.link(host);
        let message = link.path_json(host, &agent, self.features(host), now_s());
        // it is the message of the protocol, whose one member the API shows
        let array = message
            .find('[')
            .zip(message.rfind(']'))
            .and_then(|(from, to)| message.get(from..=to));
        if let Some(array) = array {
            json.member_add_key_only("streaming_path");
            json.raw(array);
        }
    }
}

impl StreamState for Streaming {
    fn receivers(&self) -> usize {
        Streaming::receivers(self).map_or(0, |receivers| receivers.connected())
    }

    fn accepts_children(&self) -> bool {
        Daemon::accepts_children(self)
            && Streaming::receivers(self).is_some_and(|receivers| receivers.accepts_children())
    }

    fn status(&self, host: &nd_api::Host) -> Option<ChildStatus> {
        let host = self.hosts.get()?.by_guid(&host.machine_guid)?;
        let status = host.status(now_s(), self.needs.started);
        let time = |time: Seconds| u64::try_from(time).unwrap_or(0);
        Some(ChildStatus {
            db_status: if status.is_database_online {
                "online"
            } else {
                "initializing"
            },
            db_liveness: if status.is_live { "live" } else { "stale" },
            ingest_type: status.ingest_type.name(),
            ingest_status: status.ingest.name(),
            first: time(status.first_time),
            last: time(status.last_time),
        })
    }
}

impl nd_pulse::Streaming for Streaming {
    fn is_parent(&self) -> bool {
        self.is_parent
    }
    fn is_child(&self) -> bool {
        self.needs.settings.facts.stream_child
    }

    fn child(&self, host: &Host) -> Option<Child> {
        let status = Streaming::receivers(self)?.status(host)?;
        Some(Child {
            bytes_in: status.bytes_in,
            bytes_out: status.bytes_out,
            refused: nd_pulse::Refused {
                invalid_time: status.refused.invalid_time,
                clock_back: status.refused.clock_back,
                chart_removed: status.refused.chart_removed,
                collection_ended: status.refused.collection_ended,
                dimension_gone: status.refused.dimension_gone,
            },
            session: status.connection.map(|child| ChildSession {
                replicates: child.capabilities.contains(Capabilities::REPLICATION),
                replicating: child.replicating,
            }),
        })
    }

    fn parent(&self, host: &Host) -> Option<ParentLink> {
        let status = Streaming::sender(self)?.status(host)?;
        let traffic = status.traffic;
        Some(ParentLink {
            state: match status.state {
                State::Disabled => None,
                State::Offline => Some(Outbound::Offline),
                State::Pending => Some(Outbound::Pending),
                State::Connecting => Some(Outbound::Connecting),
                State::NoDestination => Some(Outbound::NoDestination),
                State::Failed => Some(Outbound::Failed),
                State::Waiting => Some(Outbound::Waiting),
                State::Replicating => Some(Outbound::Replicating),
                State::Running => Some(Outbound::Running),
            },
            connections: status.connections.into(),
            bytes_sent: traffic.data + traffic.metadata + traffic.functions + traffic.replication,
        })
    }

    fn inbound_endings(&self) -> (u64, Vec<(HandshakeReason, u64)>) {
        Streaming::receivers(self).map_or_else(Default::default, |r| r.endings())
    }
    fn outbound_endings(&self) -> Vec<(HandshakeReason, u64)> {
        Streaming::sender(self).map_or_else(Vec::new, |sender| sender.endings())
    }
}

/// For the functions about streaming.
impl Facts for Streaming {
    fn started(&self) -> Seconds {
        self.needs.started
    }

    fn health(&self, host: &Arc<Host>) -> nd_introspect::Health {
        let Some(hosts) = self.hosts.get() else {
            return nd_introspect::Health::Disabled;
        };
        let facts = HealthFacts {
            health: self.needs.health.clone(),
            hosts: hosts.clone(),
        };
        match facts.health(host) {
            HealthState::Disabled => nd_introspect::Health::Disabled,
            HealthState::Initializing(_) => nd_introspect::Health::Initializing,
            HealthState::Online(counts) => nd_introspect::Health::Online(nd_introspect::Alerts {
                critical: counts.critical,
                warning: counts.warning,
                clear: counts.clear,
            }),
        }
    }

    fn ml(&self, host: &Arc<Host>) -> Option<nd_introspect::MlMetrics> {
        let found = ml::metrics(host)?;
        Some(nd_introspect::MlMetrics {
            anomalous: found.anomalous,
            normal: found.normal,
            trained: found.trained,
            pending: found.pending,
            silenced: found.silenced,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_end_shows_whether_it_is_encrypted() {
        let ends = Ends {
            local: "10.0.0.1:19999".parse().unwrap(),
            peer: "[fe80::1]:40000".parse().unwrap(),
        };
        let shown = link(Some(ends), true, Capabilities::empty());
        assert_eq!(shown.local, "[10.0.0.1]:19999:SSL");
        assert_eq!(shown.remote, "[fe80::1]:40000:SSL");
        let none = link(None, false, Capabilities::empty());
        assert_eq!(none.remote, "[not connected]:0");
    }
}
