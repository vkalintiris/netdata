// SPDX-License-Identifier: GPL-3.0-or-later
//! The request of a child: may it stream, and to which host.

use std::{sync::Arc, time::Duration};

use nd_functions::Remote;
use nd_http::{Request, StreamReply};
use nd_log::msgid;
use nd_model::{Host, HostError, HostFlags, HostSpec};
use nd_stream_proto::{
    Capabilities,
    compression::select_receiver_compression,
    conf::{HealthMode, ReceiverConf, ReceiverDefaults},
    handshake::{HandshakeReason, ParentRequest, Refusal, accept_reply},
};
use nd_system_info::SystemInfo;
use nd_text::{PrefixMode, SimplePattern, pattern::Separators};

use super::{
    Shared,
    connection::{self, Attached},
    daemon::Health,
    live::{ChildLink, Live, Received},
    settings::route,
    wall_seconds,
};

/// How long the end of a stale connection may take.
const STALE_END: Duration = Duration::from_secs(2);

/// What the child gets, and what only the log says.
pub(super) struct Refused {
    refusal: Refusal,
    why: String,
}

fn refuse(refusal: Refusal, why: impl Into<String>) -> Refused {
    Refused {
        refusal,
        why: why.into(),
    }
}

fn http_code(refusal: &Refusal) -> u16 {
    match refusal.reason {
        HandshakeReason::DENIED => 401,
        HandshakeReason::ALREADY_CONNECTED => 409,
        HandshakeReason::PARENT_IS_LOCALHOST | HandshakeReason::VNODE_IS_LOCAL => 200,
        HandshakeReason::INTERNAL_ERROR => 500,
        _ => 503,
    }
}

/// Of a request that says who sends it.
struct Wanted<'a> {
    request: &'a ParentRequest,
    key: &'a str,
    hostname: &'a str,
    guid: &'a str,
}

/// Runs on a thread that may wait.
pub(super) fn accept(shared: &Arc<Shared>, http: &Request) -> StreamReply {
    shared
        .requests
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ours = Capabilities::ours(Capabilities::empty());
    let request = ParentRequest::parse(&http.query, http.user_agent.as_deref(), ours);
    let client = &http.client;
    let peer = format!("[{}]:{}", client.ip, client.port);
    let log = |refused: &Refused| {
        let node = request.hostname.as_deref().unwrap_or_default();
        let guid = request.machine_guid.as_deref().unwrap_or_default();
        let reason = refused.refusal.reason;
        let why = &refused.why;
        // the journal is searched by the id and the code; the access log has a line of its own
        macro_rules! tell {
            ($level:ident) => {{
                tracing::$level!(
                    msg_id = msgid::STREAMING_FROM_CHILD,
                    code = reason.http_status(),
                    node,
                    guid,
                    peer,
                    "rejecting streaming connection; {why} ({})",
                    reason.name()
                );
                tracing::$level!(
                    source = "access",
                    msg_id = msgid::STREAMING_FROM_CHILD,
                    code = reason.http_status(),
                    node,
                    src_ip = client.ip,
                    src_port = client.port,
                    "machine_guid:'{guid}' node:'{node}' msg:'{why}' reason:'{}'",
                    reason.name()
                );
            }};
        }
        // children that are refused by design ask again and again
        if matches!(
            reason,
            HandshakeReason::PARENT_IS_LOCALHOST | HandshakeReason::VNODE_IS_LOCAL
        ) {
            tell!(debug);
        } else {
            tell!(warn);
        }
    };
    let accepted = admit(shared, &request, &client.ip)
        .and_then(|wanted| attach(shared, &wanted, peer.clone(), client.tls));
    match accepted {
        Ok(attached) => {
            let reply = accept_reply(attached.live.capabilities);
            // When the web server drops this instead of calling it, the connection ends as every other one.
            StreamReply::Takeover(Box::new(move |connection| {
                let runtime = attached.shared.runtime.clone();
                runtime.spawn(connection::run(attached, connection, reply));
            }))
        }
        Err(refused) => {
            log(&refused);
            shared.reasons.count(refused.refusal.reason);
            StreamReply::Refuse {
                code: http_code(&refused.refusal),
                body: refused.refusal.reply.as_bytes().to_vec(),
            }
        }
    }
}

/// The checks that change nothing, but for a stale connection that they end.
fn admit<'a>(
    shared: &Shared,
    request: &'a ParentRequest,
    client_ip: &str,
) -> Result<Wanted<'a>, Refused> {
    if shared.is_stopping() || !shared.daemon.accepts_children() {
        return Err(refuse(Refusal::BUSY, "the daemon starts or stops"));
    }
    let allowed = |list: &str, ip: &str| {
        SimplePattern::new(list, Separators::Whitespace, PrefixMode::Exact, true).matches(ip)
    };
    request
        .admit(&shared.settings.conf, client_ip, allowed)
        .map_err(|rejection| refuse(Refusal::NOT_PERMITTED, rejection.0))?;
    let (Some(key), Some(hostname), Some(guid)) = (
        request.api_key.as_deref(),
        request.hostname.as_deref(),
        request.machine_guid.as_deref(),
    ) else {
        return Err(refuse(
            Refusal::NOT_PERMITTED,
            "the request is not complete",
        ));
    };
    let wanted = Wanted {
        request,
        key,
        hostname,
        guid,
    };
    let known = nd_model::machine_guid(guid).and_then(|guid| shared.hosts.by_guid(&guid));
    if known.as_ref().is_some_and(|host| host.is_localhost) {
        return Err(refuse(Refusal::SAME_LOCALHOST, "machine UUID is my own"));
    }
    if known.as_ref().is_some_and(|host| host.is_virtual()) {
        return Err(refuse(
            Refusal::LOCAL_VNODE,
            "this is a locally collected vnode",
        ));
    }
    shared.pace()?;
    if let Some(host) = known {
        replace_stale(&host, hostname, shared.times.stale)?;
    }
    Ok(wanted)
}

impl Shared {
    fn pace(&self) -> Result<(), Refused> {
        let every = self.settings.accept_every;
        let Ok(every) = u64::try_from(every) else {
            return Ok(());
        };
        let every = Duration::from_secs(every);
        let mut last = self.last_accepted.lock();
        if let Some(since) = last.map(|last| last.elapsed())
            && since < every
        {
            let left = (every - since).as_secs() + 1;
            return Err(refuse(
                Refusal::BUSY,
                format!("rate limit, will accept new connection in {left} secs"),
            ));
        }
        *last = Some(std::time::Instant::now());
        Ok(())
    }
}

/// A child that connects again while its old connection still seems to live.
fn replace_stale(host: &Host, hostname: &str, stale: Duration) -> Result<(), Refused> {
    let Some(old) = super::live::live(host) else {
        return Ok(());
    };
    let idle = old.idle();
    if idle < stale {
        return Err(refuse(
            Refusal::ALREADY_STREAMING,
            format!(
                "multiple connections for the same host, old connection was last used {} secs ago",
                idle.as_secs()
            ),
        ));
    }
    if &*host.info().hostname != hostname {
        return Err(refuse(
            Refusal::NOT_PERMITTED,
            "machine GUID is connected with a different hostname",
        ));
    }
    old.end(HandshakeReason::STALE_RECEIVER);
    if !old.wait_until_gone(STALE_END) {
        return Err(refuse(
            Refusal::ALREADY_STREAMING,
            "the stale connection of the same host does not end in time",
        ));
    }
    tracing::info!(
        msg_id = msgid::STREAMING_FROM_CHILD,
        node = %host.info().hostname,
        "stopped the stale connection of a child that connects again"
    );
    Ok(())
}

fn of_host(shared: &Shared, wanted: &Wanted<'_>, error: HostError) -> Refused {
    let refusal = match error {
        HostError::Online => Refusal::ALREADY_STREAMING,
        HostError::Local => Refusal::LOCAL_VNODE,
        HostError::InvalidMachineGuid => Refusal::NOT_PERMITTED,
        HostError::Busy | HostError::Archived | HostError::Unconnected => {
            let is_loading = nd_model::machine_guid(wanted.guid)
                .and_then(|guid| shared.hosts.by_guid(&guid))
                .is_some_and(|host| host.flags().contains(HostFlags::PENDING_CONTEXT_LOAD));
            if is_loading {
                Refusal::INITIALIZING
            } else {
                Refusal::BUSY
            }
        }
    };
    refuse(refusal, error.to_string())
}

fn system_info(request: &ParentRequest) -> SystemInfo {
    let mut system = SystemInfo::default();
    for (name, value) in &request.system_info {
        if !system.set_by_name(name, value) {
            tracing::debug!(name, "a child sends a parameter that is not used");
        }
    }
    system.hops = request.hops;
    system.ml_capable = request.ml_capable.is_some_and(|value| value != 0);
    system.ml_enabled = request.ml_enabled.is_some_and(|value| value != 0);
    system.mc_version = request.mc_version.unwrap_or_default();
    system
}

/// Finds or makes the host and gives it to this child.
fn attach(
    shared: &Arc<Shared>,
    wanted: &Wanted<'_>,
    peer: String,
    tls: bool,
) -> Result<Attached, Refused> {
    let settings = &shared.settings;
    let request = wanted.request;
    let defaults = ReceiverDefaults {
        update_every: request
            .update_every
            .unwrap_or(settings.defaults.update_every),
        ..settings.defaults
    };
    let conf = settings
        .stream
        .receiver(&settings.conf, wanted.key, wanted.guid, &defaults);
    if conf.dbengine_unavailable {
        tracing::warn!(
            host = wanted.hostname,
            "dbengine is not running, the child gets the default database mode"
        );
    }
    let text = |value: &'_ Option<String>| value.clone().unwrap_or_default();
    let update_every = u32::try_from(conf.update_every).unwrap_or(1).max(1);
    let history = u32::try_from(conf.history_entries).unwrap_or(0);
    let known = nd_model::machine_guid(wanted.guid).and_then(|guid| shared.hosts.by_guid(&guid));
    let spec = HostSpec {
        machine_guid: wanted.guid,
        hostname: wanted.hostname,
        registry_hostname: &text(&request.registry_hostname),
        os: &text(&request.os),
        timezone: &text(&request.timezone),
        abbreviated_timezone: &text(&request.abbrev_timezone),
        utc_offset: request.utc_offset,
        program_name: &text(&request.program_name),
        program_version: &text(&request.program_version),
        update_every,
        // its labels say so later; until then it stays what it was
        ephemeral: known.is_some_and(|host| host.info().ephemeral),
        system: Arc::new(system_info(request)),
        mode: conf.db_mode,
        history,
        tiers: shared.daemon.tiers(conf.db_mode, history, update_every),
    };
    let now = wall_seconds();
    let failed = |error| of_host(shared, wanted, error);
    let pin = shared.hosts.define_host(&spec, now).map_err(failed)?;
    let host = Arc::clone(&pin);
    let received = Received::of_or_new(&host);
    // the last connection may still be telling others that it is over
    let turn = received
        .turn
        .try_lock()
        .ok_or_else(|| failed(HostError::Busy))?;
    let attachment = pin.attach(now).map_err(failed)?;
    drop(pin);

    let capabilities = select_receiver_compression(
        request.capabilities,
        conf.compression_enabled,
        &conf.compression_order,
    );
    let live = Arc::new(Live::new(attachment, capabilities, now, peer, tls));
    let link = shared.sender.link(&host);
    // from here on dropping it ends the connection
    let attached = Attached {
        shared: shared.clone(),
        remote: Arc::new(Remote::new(ChildLink(live.clone()))),
        received: received.clone(),
        link,
        host,
        live,
        handshake_interval: request
            .update_every
            .and_then(|every| u32::try_from(every).ok())
            .filter(|every| *every > 0),
        conf,
        session: None,
    };
    {
        // In a panic too it is released before `attached` is dropped, because the end of a connection takes it.
        let _turn = turn;
        begin(&attached, now);
    }
    if shared.is_stopping() {
        attached.live.end(HandshakeReason::SHUTDOWN);
    }
    Ok(attached)
}

/// Tells everybody that the child is here.
fn begin(attached: &Attached, now: i64) {
    let Attached {
        shared,
        host,
        live,
        conf,
        received,
        ..
    } = attached;
    *received.current.lock() = Some(live.clone());
    shared.add(live);
    shared.count_children();
    shared.daemon.connected(host, health(conf, now));
    if let Some(route) = route(conf) {
        shared.sender.start(host, route);
    }
    let newest = host.status(now, 0).data.retention.map(|has| has.last);
    let last_sample = newest.map_or_else(
        || "a new node".to_string(),
        |last| format!("last sample in the database {} s ago", (now - last).max(0)),
    );
    // C's code of an accepted child is that of "never", as nothing went wrong
    let code = HandshakeReason::NEVER.http_status();
    tracing::info!(
        source = "access",
        msg_id = msgid::STREAMING_FROM_CHILD,
        code,
        node = %host.info().hostname,
        "machine_guid:'{}' node:'{}' msg:'connected, {last_sample}' peer:'{}'",
        host.machine_guid_text,
        host.info().hostname,
        live.peer
    );
    tracing::info!(
        msg_id = msgid::STREAMING_FROM_CHILD,
        code,
        node = %host.info().hostname,
        peer = live.peer,
        tls = live.tls,
        capabilities = %live.capabilities,
        "a child is connected, {last_sample}"
    );
}

fn health(conf: &ReceiverConf, now: i64) -> Health {
    let enabled = conf.health != HealthMode::Disabled && conf.db_mode != nd_base::DbMode::None;
    Health {
        enabled,
        postponed_until: if enabled && conf.health_delay_s > 0 {
            now.saturating_add(conf.health_delay_s)
        } else {
            0
        },
        log_retention_s: conf.health_log_retention_s,
    }
}

#[cfg(test)]
mod tests {
    use nd_stream_proto::handshake::ChildRequest;
    use nd_system_info::{STREAMING_COLUMNS, SYSTEM_FIELDS, SystemField};

    use super::*;

    #[test]
    fn the_system_of_a_child_arrives_through_the_request() {
        // no `&`: the parent decodes the whole line before it splits it, as C does
        let value = |field: SystemField| format!("{field:?} a/b=c \"q\" é+~%");
        let flagged = || {
            let mut info = SystemInfo::default();
            info.hops = 3;
            info.ml_capable = true;
            info.ml_enabled = true;
            info.mc_version = 1;
            info
        };
        let mut child = flagged();
        for d in &SYSTEM_FIELDS {
            child.set(d.field, Some(&value(d.field)));
        }

        let text = ChildRequest {
            hops: child.hops,
            ..ChildRequest::default()
        }
        .render(&child);
        let query = text
            .strip_prefix("STREAM ")
            .and_then(|rest| rest.split_once(" HTTP/1.1"))
            .and_then(|(query, _)| nd_http::url_decode(query.as_bytes()))
            .unwrap();
        let ours = Capabilities::ours(Capabilities::empty());
        let parent = system_info(&ParentRequest::parse(&query, None, ours));

        // the streaming Function shows the same fields that a child sends
        let mut expected = flagged();
        for column in &STREAMING_COLUMNS {
            expected.set(column.field, Some(&value(column.field)));
        }
        // the parent cleans the name of the OS
        let name = value(SystemField::HostOsName).replace('"', "'");
        expected.set(SystemField::HostOsName, Some(&name));
        assert_eq!(parent, expected);
    }
}
