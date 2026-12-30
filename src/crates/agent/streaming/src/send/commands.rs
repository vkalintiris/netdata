// SPDX-License-Identifier: GPL-3.0-or-later
//! What the parent asks of the child.

use std::sync::{Arc, atomic::Ordering};

use nd_functions::{Caller, Request, parse_transaction};
use nd_plugin_proto::{
    LineBuffer, ParentCommand, ParentEvent, ParentParser, command::JsonKind, parent::Call, write,
};
use nd_stream_proto::Capabilities;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    host::{HostStream, Session},
    outbox::Traffic,
    replicate::Range,
};
use crate::{HostCalls, News};

/// The parent broke the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BadCommand;

pub(crate) struct Commands {
    host: Arc<HostStream>,
    session: Session,
    lines: LineBuffer,
    parser: ParentParser,
    /// Ends the calls when the connection does: nobody waits for the results any more.
    calls: CancellationToken,
}

impl Drop for Commands {
    fn drop(&mut self) {
        self.calls.cancel();
    }
}

impl Commands {
    pub fn new(host: Arc<HostStream>, session: Session) -> Self {
        Self {
            host,
            session,
            lines: LineBuffer::new(),
            parser: ParentParser::new(),
            calls: CancellationToken::new(),
        }
    }

    pub fn receive(&mut self, mut input: &[u8]) -> Result<(), BadCommand> {
        loop {
            let limit = self.parser.line_limit();
            let line = match self.lines.next_line_within(&mut input, limit) {
                Ok(Some(line)) => line,
                Ok(None) => return Ok(()),
                Err(error) => return Err(bad(&error)),
            };
            let event = self.parser.parse(line).map_err(|error| bad(&error))?;
            if let Some(event) = event {
                execute(&self.host, self.session, &self.calls, event);
            }
        }
    }
}

fn execute(
    host: &Arc<HostStream>,
    session: Session,
    calls: &CancellationToken,
    event: ParentEvent<'_>,
) {
    match event {
        ParentEvent::Command(ParentCommand::ReplayChart(request)) => {
            let Ok(chart) = std::str::from_utf8(request.chart) else {
                return;
            };
            let range = Range {
                after: request.after,
                before: request.before,
                start_streaming: request.start_streaming,
            };
            host.shared.replicator.add(host, session, chart, range);
        }
        ParentEvent::Command(ParentCommand::Function(call)) => {
            start(host, session, calls, &call, None);
        }
        ParentEvent::Payload { header, payload } => match header.call() {
            Some(call) => start(host, session, calls, &call, Some(payload)),
            None => tracing::error!("a function call of the parent lacks words"),
        },
        ParentEvent::Command(ParentCommand::Cancel { transaction }) => {
            if let (Some(calls), Some(id)) = (calls_of(host), parse_transaction(transaction)) {
                calls.service.cancel(id);
            }
        }
        ParentEvent::Command(ParentCommand::Progress { transaction }) => {
            if let (Some(calls), Some(id)) = (calls_of(host), parse_transaction(transaction)) {
                calls.service.request_progress(id);
            }
        }
        ParentEvent::Command(ParentCommand::NodeId {
            claim_id,
            node_id,
            url,
        }) => adopt_node_id(host, session, claim_id, node_id, url),
        ParentEvent::Json {
            kind: JsonKind::StreamPath,
            payload,
        } => apply_path(host, &payload),
        ParentEvent::Json { .. } | ParentEvent::Ignored => {
            tracing::debug!("ignoring a command of the parent");
        }
    }
}

fn bad(error: &nd_plugin_proto::Error) -> BadCommand {
    tracing::error!("cannot read a command of the parent: {error}");
    BadCommand
}

fn calls_of(stream: &HostStream) -> Option<HostCalls> {
    let host = stream.host.upgrade()?;
    stream.shared.environment.calls(&host)
}

/// The parent, waiting for one result.
struct Waiting {
    host: Arc<HostStream>,
    session: Session,
    transaction: Vec<u8>,
    gone: CancellationToken,
}

impl Waiting {
    /// It fails when the connection ended, and then nobody waits.
    fn send(&self, text: Vec<u8>) {
        let outbox = &self.host.outbox;
        let _ = outbox.commit_long(self.session.id, Traffic::Functions, text);
    }
}

impl Caller for Waiting {
    fn progress(&self, done: u64, all: u64) {
        if self.session.has(Capabilities::PROGRESS) {
            let mut out = Vec::new();
            write::progress(&mut out, &self.transaction, done, all);
            self.send(out);
        }
    }
    async fn gone(&self) {
        self.gone.cancelled().await;
    }
}

fn start(
    host: &Arc<HostStream>,
    session: Session,
    calls: &CancellationToken,
    call: &Call<'_>,
    payload: Option<Vec<u8>>,
) {
    let waiting = Waiting {
        host: host.clone(),
        session,
        transaction: call.transaction.to_vec(),
        gone: calls.clone(),
    };
    let Some(found) = calls_of(host) else {
        let mut out = Vec::new();
        let body = br#"{"status":404,"error_message":"No function with this name found."}"#;
        let format = b"application/json";
        write::function_result(&mut out, call.transaction, 404, format, 0, body);
        waiting.send(out);
        return;
    };
    let (command, access, timeout_s) = (call.function.to_vec(), call.access, call.timeout_s);
    let source = call.source.unwrap_or_default().to_vec();
    host.shared.runtime.spawn(async move {
        let request = Request {
            command: &command,
            source: &source,
            access,
            timeout_s,
            // the parent has checked who asks
            allow_restricted: true,
            transaction: parse_transaction(&waiting.transaction),
            payload,
        };
        let reply = found.service.call(&found.host, request, &waiting).await;
        let mut out = Vec::with_capacity(reply.body.len() + 256);
        write::function_result(
            &mut out,
            &waiting.transaction,
            i32::from(reply.status),
            reply.format.name().as_bytes(),
            reply.expires,
            &reply.body,
        );
        waiting.send(out);
    });
}

fn apply_path(stream: &HostStream, json: &[u8]) {
    let applied = stream
        .link
        .path(|path| path.apply(&String::from_utf8_lossy(json)));
    match applied {
        Ok(applied) if applied.changed => {
            if let Some(host) = stream.host.upgrade() {
                stream.shared.environment.tell_child(&host, News::Path);
            }
        }
        Ok(_) => {}
        Err(_) => tracing::error!("the stream path of the parent is not JSON"),
    }
}

/// The parent is not claimed any more. The node id stays, as at the end of a connection.
fn forget_claim(stream: &HostStream) {
    if stream.link.set_claim_of_parent(None)
        && let Some(host) = stream.host.upgrade()
    {
        tracing::info!("the parent has no claim any more");
        stream.shared.environment.tell_child(&host, News::NodeId);
    }
}

/// Cloud gives the node id to the agent that is connected to it, and that is often only the parent.
fn adopt_node_id(
    stream: &HostStream,
    session: Session,
    claim_id: Option<&[u8]>,
    node_id: Option<&[u8]>,
    url: Option<&[u8]>,
) {
    if claim_id
        .and_then(parse_transaction)
        .is_some_and(|id: Uuid| id.is_nil())
    {
        forget_claim(stream);
        return;
    }
    let uuid = |text: Option<&[u8]>| parse_transaction(text?).filter(|id: &Uuid| !id.is_nil());
    let url = String::from_utf8_lossy(url.unwrap_or_default());
    let (Some(claim_id), Some(node_id)) = (uuid(claim_id), uuid(node_id)) else {
        tracing::error!("the parent sent a node id or claim id that is not valid");
        return;
    };
    if url.is_empty() {
        tracing::error!("the parent sent a node id without the address of Cloud");
        return;
    }
    let Some(host) = stream.host.upgrade() else {
        return;
    };
    stream.link.set_claim_of_parent(Some(claim_id));
    let environment = &stream.shared.environment;
    let agent = environment.agent();
    let own = host.node_id.load_full().map(|id| *id);
    let is_claimed = agent.claim_id.is_some();
    if own.is_some_and(|own| own != node_id) && is_claimed {
        tracing::error!("the node id of the parent differs from ours, which stays");
        return;
    }
    if is_claimed && agent.is_cloud_online {
        return;
    }
    if own != Some(node_id) {
        host.node_id.store(Some(Arc::new(node_id)));
        environment.node_id_adopted(&host, &url);
    }
    environment.tell_child(&host, News::NodeId);
    stream.send_path(&host, session);
    environment.tell_child(&host, News::Path);
}

/// Requests and answers so far, to see whether replication goes on.
pub(crate) fn replication_steps(host: &HostStream) -> u32 {
    let counters = &host.replication;
    let requests = counters.requests.load(Ordering::Relaxed);
    requests.wrapping_add(counters.answers.load(Ordering::Relaxed))
}
