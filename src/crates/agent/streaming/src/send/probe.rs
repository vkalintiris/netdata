// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v3/stream_info`: what a possible parent has of a host.

use std::time::Duration;

use nd_base::Seconds;
use nd_stream_proto::handshake::HandshakeReason;
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};
use uuid::Uuid;

use super::{
    address::Address,
    connect::{ConnectError, Connection, Connector},
};

/// The longest answer, with its headers.
const ANSWER_MAX: usize = 8191;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IngestType {
    /// The parent is where the samples of the host come from.
    Localhost,
    Virtual,
    /// It gets them from a child, or did.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IngestStatus {
    Initializing,
    /// Somebody sends the host to this parent now.
    Receiving,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StreamInfo {
    pub host_id: Uuid,
    pub nodes: u64,
    pub last_time: Seconds,
    pub ingest_type: IngestType,
    pub ingest_status: IngestStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProbeError {
    Connect(ConnectError),
    /// It answered, but does not know the host or this request. It may still take the host.
    NoInfo {
        reason: HandshakeReason,
        nodes: u64,
    },
    /// It did not answer in time, or closed the connection. It may still take the host.
    Silent(HandshakeReason),
}

/// `limit` is for all of it.
pub(crate) async fn fetch(
    connector: &Connector,
    address: &Address,
    machine_guid: &str,
    user_agent: &str,
    limit: Duration,
) -> Result<StreamInfo, ProbeError> {
    // a longer limit, so that it is always the outer one that ends it
    let connection = connector.connect(address, limit * 2);
    timeout(limit, ask(connection, address, machine_guid, user_agent))
        .await
        .unwrap_or(Err(ProbeError::Silent(HandshakeReason::CONNECT_TIMEOUT)))
}

async fn ask(
    connection: impl Future<Output = Result<Connection, ConnectError>>,
    address: &Address,
    machine_guid: &str,
    user_agent: &str,
) -> Result<StreamInfo, ProbeError> {
    let closed = |_| ProbeError::Silent(HandshakeReason::INTERNAL_ERROR);
    let mut stream = match connection.await {
        Ok(connection) => connection.stream,
        // the connection for the samples may wait longer
        Err(ConnectError::Timeout) => {
            return Err(ProbeError::Silent(HandshakeReason::CONNECT_TIMEOUT));
        }
        Err(error) => return Err(ProbeError::Connect(error)),
    };
    let request = format!(
        "GET /api/v3/stream_info?machine_guid={machine_guid} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {user_agent}\r\n\
         Accept: */*\r\nAccept-Encoding: identity\r\nTE: identity\r\nPragma: no-cache\r\nCache-Control: no-cache\r\n\
         Connection: close\r\n\r\n",
        address.text
    );
    stream.write_all(request.as_bytes()).await.map_err(closed)?;
    stream.flush().await.map_err(closed)?;

    let broken = ProbeError::NoInfo {
        reason: HandshakeReason::INTERNAL_ERROR,
        nodes: 0,
    };
    let mut answer = Vec::with_capacity(1024);
    loop {
        match body(&answer) {
            Body::Complete(body) => return parse(body),
            Body::Invalid => return Err(broken),
            Body::Partial if answer.len() >= ANSWER_MAX => return Err(broken),
            Body::Partial => {}
        }
        let room = ANSWER_MAX - answer.len();
        let mut limited = (&mut stream).take(room as u64);
        if limited.read_buf(&mut answer).await.map_err(closed)? == 0 {
            return Err(ProbeError::Silent(HandshakeReason::INTERNAL_ERROR));
        }
    }
}

enum Body<'a> {
    Complete(&'a [u8]),
    Partial,
    Invalid,
}

fn body(answer: &[u8]) -> Body<'_> {
    const END: &[u8] = b"\r\n\r\n";
    let Some(end) = answer.windows(END.len()).position(|part| part == END) else {
        return Body::Partial;
    };
    let (headers, rest) = answer.split_at(end);
    let body = rest.get(END.len()..).unwrap_or_default();
    let length = String::from_utf8_lossy(headers)
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .filter(|length| *length > 0);
    match length {
        None => Body::Invalid,
        Some(length) => body.get(..length).map_or(Body::Partial, Body::Complete),
    }
}

fn parse(body: &[u8]) -> Result<StreamInfo, ProbeError> {
    let json: Value = serde_json::from_slice(body).unwrap_or_default();
    let number = |name| json.get(name).and_then(Value::as_u64);
    let text = |name| json.get(name).and_then(Value::as_str);
    let nodes = number("nodes").unwrap_or(0);
    let info = || {
        // the other statuses say that the parent does not know the host
        (number("status") == Some(200)).then_some(())?;
        Some(StreamInfo {
            host_id: Uuid::parse_str(text("host_id")?).ok()?,
            nodes: number("nodes")?,
            last_time: Seconds::try_from(number("last_time_s")?).ok()?,
            ingest_type: match text("ingest_type")? {
                "localhost" => IngestType::Localhost,
                "virtual" => IngestType::Virtual,
                _ => IngestType::Other,
            },
            ingest_status: match text("ingest_status")? {
                "initializing" => IngestStatus::Initializing,
                "replicating" | "online" => IngestStatus::Receiving,
                _ => IngestStatus::Other,
            },
        })
    };
    info().ok_or(ProbeError::NoInfo {
        reason: HandshakeReason::NO_STREAM_INFO,
        nodes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer of the C daemon 5e09cda807.
    const KNOWN: &str = r#"{"version":1,"status":200,"host_id":"11111111-1111-1111-1111-111111111111","nodes":2,"receivers":1,"nonce":7,"db_status":"online","db_liveness":"live","ingest_type":"child","ingest_status":"online","first_time_s":100,"last_time_s":200}"#;

    #[test]
    fn an_answer_gives_what_the_parent_knows_of_the_host() {
        let info = parse(KNOWN.as_bytes()).unwrap();
        assert_eq!(info.last_time, 200);
        assert_eq!(info.nodes, 2);
        assert_eq!(info.ingest_type, IngestType::Other);
        assert_eq!(info.ingest_status, IngestStatus::Receiving);
        let unknown = r#"{"version":1,"status":404,"host_id":"11111111-1111-1111-1111-111111111111","nodes":12,"receivers":1,"nonce":7}"#;
        let none = |nodes| {
            Err(ProbeError::NoInfo {
                reason: HandshakeReason::NO_STREAM_INFO,
                nodes,
            })
        };
        assert_eq!(parse(unknown.as_bytes()), none(12));
        assert_eq!(parse(b"<html>"), none(0));
    }

    #[test]
    fn the_body_of_an_answer_is_complete_at_its_content_length() {
        let complete = |answer: &[u8]| matches!(body(answer), Body::Complete(b"abc"));
        assert!(complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcd"
        ));
        assert!(complete(b"HTTP/1.1 200 OK\r\ncontent-length:3\r\n\r\nabc"));
        let partial = |answer: &[u8]| matches!(body(answer), Body::Partial);
        assert!(partial(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n"));
        assert!(partial(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nab"));
        assert!(matches!(body(b"HTTP/1.1 200 OK\r\n\r\nabc"), Body::Invalid));
    }
}
