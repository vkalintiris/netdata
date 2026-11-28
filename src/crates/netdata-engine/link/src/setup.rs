//! Everything before the lanes: the opening, the TLS decision and handshake,
//! and the setup exchange with admission.

use std::fmt;
use std::future::Future;
use std::io;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::link::LaneError;
use crate::pb::link_answer::Answer;
use crate::pb::link_refused::Reason;
use crate::{
    ApiKey, Direction, LinkConfig, LinkIo, LocalNode, MAX_SETUP_MESSAGE, OPENING, PeerNode,
    VERSION, pb,
};

// The first byte of a TLS record carrying a handshake.
const TLS_HANDSHAKE: u8 = 0x16;

/// What the accepting side offers, from the agent's certificate and the port
/// the connection arrived on.
#[derive(Clone)]
pub enum AcceptTls {
    /// No certificate: plaintext only.
    None,
    /// A certificate on a port that does not force TLS: either.
    Available(Arc<rustls::ServerConfig>),
    /// A port that forces TLS: TLS only.
    Required(Arc<rustls::ServerConfig>),
}

/// Whether the dialler speaks TLS to this parent.
#[derive(Clone)]
pub enum DialTls {
    Off,
    On {
        config: Arc<rustls::ClientConfig>,
        /// The destination's host as configured.
        server_name: rustls::pki_types::ServerName<'static>,
    },
}

/// Why a node is not admitted. The reason stays on the accepting side, for
/// its log; the dialler only learns the kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    kind: RefusalKind,
    reason: String,
}

/// What the dialler is told about a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalKind {
    /// `REASON_NOT_ADMITTED`: deliberately without detail.
    NotAdmitted,
    /// `REASON_BUSY`: the acceptor already has a link with this node, or is
    /// at its limit. Only given to a node that passed the key check.
    Busy,
}

impl Refusal {
    /// A node that is not admitted.
    pub fn new(reason: impl Into<String>) -> Refusal {
        Refusal {
            kind: RefusalKind::NotAdmitted,
            reason: reason.into(),
        }
    }

    /// An admitted node that must not link now.
    pub fn busy(reason: impl Into<String>) -> Refusal {
        Refusal {
            kind: RefusalKind::Busy,
            reason: reason.into(),
        }
    }

    pub fn kind(&self) -> RefusalKind {
        self.kind
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

/// Decides whether a dialling node may link, from what it said in its hello
/// and the client address the agent recorded.
pub trait Admission: Sync {
    fn admit(
        &self,
        machine_guid: &str,
        hostname: &str,
        api_key: &ApiKey,
        client_ip: &str,
    ) -> impl Future<Output = Result<(), Refusal>> + Send;
}

/// A link whose setup exchange is complete.
#[derive(Debug)]
pub struct Established {
    /// The far node.
    pub peer: PeerNode,
    /// The agreed link version.
    pub version: u32,
    pub direction: Direction,
    /// The byte stream, TLS or plain, positioned after the answer.
    pub io: LinkIo,
}

#[derive(Debug, thiserror::Error)]
pub enum AcceptError {
    #[error("the connection does not start with the link opening (got {got:02x?})")]
    WrongOpening { got: [u8; 8] },
    #[error("the port requires TLS but the dialler sent plaintext")]
    TlsRequired,
    #[error("the dialler started TLS but this engine has no certificate")]
    TlsUnavailable,
    #[error("TLS handshake failed: {0}")]
    TlsHandshake(#[source] io::Error),
    #[error("setup message of {len} bytes is above the limit of {MAX_SETUP_MESSAGE}")]
    MessageTooLarge { len: usize },
    #[error("setup message cannot be decoded: {0}")]
    Undecodable(#[source] prost::DecodeError),
    #[error("no common link version: the dialler speaks {min} to {max}")]
    NoCommonVersion { min: u32, max: u32 },
    #[error("node not admitted: {0}")]
    NotAdmitted(Refusal),
    #[error("node refused as busy: {0}")]
    Busy(Refusal),
    #[error("setup not complete within {0:?}")]
    Timeout(Duration),
    #[error("the setup succeeded but the lanes did not start: {0}")]
    Lanes(#[from] LaneError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum DialError {
    #[error("TLS handshake failed: {0}")]
    TlsHandshake(#[source] io::Error),
    #[error("setup message of {len} bytes is above the limit of {MAX_SETUP_MESSAGE}")]
    MessageTooLarge { len: usize },
    #[error("setup message cannot be decoded: {0}")]
    Undecodable(#[source] prost::DecodeError),
    #[error("no common link version: the acceptor speaks {min} to {max}")]
    NoCommonVersion { min: u32, max: u32 },
    #[error("not admitted by the far node")]
    NotAdmitted,
    #[error("the far node already has a link with this node, or is at its limit")]
    Busy,
    #[error("refused by the far node with reason {reason}")]
    Refused { reason: i32 },
    #[error("invalid answer: {0}")]
    InvalidAnswer(&'static str),
    #[error(
        "the far node closed the connection before its answer; an agent that refuses a link does this, and its access log says why"
    )]
    Closed,
    #[error("setup not complete within {0:?}")]
    Timeout(Duration),
    #[error("the setup succeeded but the lanes did not start: {0}")]
    Lanes(#[from] LaneError),
    #[error(transparent)]
    Io(io::Error),
}

impl From<io::Error> for DialError {
    fn from(err: io::Error) -> DialError {
        match err.kind() {
            io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe => DialError::Closed,
            _ => DialError::Io(err),
        }
    }
}

enum FrameError {
    TooLarge(usize),
    Undecodable(prost::DecodeError),
    Io(io::Error),
}

impl From<FrameError> for AcceptError {
    fn from(err: FrameError) -> AcceptError {
        match err {
            FrameError::TooLarge(len) => AcceptError::MessageTooLarge { len },
            FrameError::Undecodable(err) => AcceptError::Undecodable(err),
            FrameError::Io(err) => AcceptError::Io(err),
        }
    }
}

impl From<FrameError> for DialError {
    fn from(err: FrameError) -> DialError {
        match err {
            FrameError::TooLarge(len) => DialError::MessageTooLarge { len },
            FrameError::Undecodable(err) => DialError::Undecodable(err),
            FrameError::Io(err) => DialError::from(err),
        }
    }
}

/// The acceptor's side, on a connection passed by the agent with the opening
/// still unread.
pub async fn accept_setup<A: Admission>(
    tcp: tokio::net::TcpStream,
    client_ip: &str,
    tls: AcceptTls,
    local: &LocalNode,
    admission: &A,
    config: &LinkConfig,
) -> Result<Established, AcceptError> {
    accept_with_versions(
        tcp,
        client_ip,
        tls,
        local,
        admission,
        config,
        VERSION..=VERSION,
    )
    .await
}

/// The dialler's side, on a connection it has just opened.
pub async fn dial_setup(
    tcp: tokio::net::TcpStream,
    tls: DialTls,
    local: &LocalNode,
    api_key: &ApiKey,
    config: &LinkConfig,
) -> Result<Established, DialError> {
    dial_with_versions(tcp, tls, local, api_key, config, VERSION..=VERSION).await
}

pub(crate) async fn accept_with_versions<A: Admission>(
    tcp: tokio::net::TcpStream,
    client_ip: &str,
    tls: AcceptTls,
    local: &LocalNode,
    admission: &A,
    config: &LinkConfig,
    versions: RangeInclusive<u32>,
) -> Result<Established, AcceptError> {
    let limit = config.setup_timeout;
    let setup = accept_steps(tcp, client_ip, tls, local, admission, versions);

    match tokio::time::timeout(limit, setup).await {
        Ok(result) => result,
        Err(_) => Err(AcceptError::Timeout(limit)),
    }
}

pub(crate) async fn dial_with_versions(
    tcp: tokio::net::TcpStream,
    tls: DialTls,
    local: &LocalNode,
    api_key: &ApiKey,
    config: &LinkConfig,
    versions: RangeInclusive<u32>,
) -> Result<Established, DialError> {
    let limit = config.setup_timeout;
    let setup = dial_steps(tcp, tls, local, api_key, versions);

    match tokio::time::timeout(limit, setup).await {
        Ok(result) => result,
        Err(_) => Err(DialError::Timeout(limit)),
    }
}

/// Reads exactly the eight bytes of the opening, nothing after them.
pub(crate) async fn read_opening(tcp: &mut tokio::net::TcpStream) -> Result<(), AcceptError> {
    let mut got = [0u8; 8];
    tcp.read_exact(&mut got).await?;
    if got != OPENING {
        return Err(AcceptError::WrongOpening { got });
    }
    Ok(())
}

/// Peeks at the next byte, without consuming it: true when a TLS handshake
/// starts there.
pub(crate) async fn starts_tls(tcp: &tokio::net::TcpStream) -> Result<bool, AcceptError> {
    let mut byte = [0u8; 1];
    if tcp.peek(&mut byte).await? == 0 {
        return Err(AcceptError::Io(io::ErrorKind::UnexpectedEof.into()));
    }
    Ok(byte[0] == TLS_HANDSHAKE)
}

async fn accept_steps<A: Admission>(
    mut tcp: tokio::net::TcpStream,
    client_ip: &str,
    tls: AcceptTls,
    local: &LocalNode,
    admission: &A,
    versions: RangeInclusive<u32>,
) -> Result<Established, AcceptError> {
    // Window updates and pings are small writes; with Nagle's algorithm they
    // wait for the far side's delayed ACK, which held a lane to about 12 MB/s
    // on loopback.
    tcp.set_nodelay(true)?;
    read_opening(&mut tcp).await?;

    let tls_offered = starts_tls(&tcp).await?;
    let server_config = match (tls, tls_offered) {
        (AcceptTls::None, true) => return Err(AcceptError::TlsUnavailable),
        (AcceptTls::Required(_), false) => return Err(AcceptError::TlsRequired),
        (AcceptTls::Available(c) | AcceptTls::Required(c), true) => Some(c),
        (_, false) => None,
    };

    let mut io = match server_config {
        Some(c) => {
            let stream = tokio_rustls::TlsAcceptor::from(c)
                .accept(tcp)
                .await
                .map_err(AcceptError::TlsHandshake)?;
            LinkIo::Tls(Box::new(tokio_rustls::TlsStream::Server(stream)))
        }
        None => LinkIo::Plain(tcp),
    };

    let hello: pb::LinkHello = read_message(&mut io).await?;
    let pb::LinkHello {
        version_min,
        version_max,
        machine_guid,
        hostname,
        api_key,
    } = hello;
    let api_key = ApiKey::new(api_key);

    // Nothing from the hello is logged before this check: the names are the
    // far side's text until then.
    if let Err(problem) = check_names(local, &machine_guid, &hostname) {
        let refused = pb::LinkRefused {
            reason: Reason::NotAdmitted as i32,
            version_min: 0,
            version_max: 0,
        };
        refuse(&mut io, refused).await;
        tracing::debug!(client_ip, "link refused: {problem}");
        return Err(AcceptError::NotAdmitted(Refusal::new(problem)));
    }

    let Some(version) = common_version(&versions, version_min, version_max) else {
        let refused = pb::LinkRefused {
            reason: Reason::Version as i32,
            version_min: *versions.start(),
            version_max: *versions.end(),
        };
        refuse(&mut io, refused).await;
        tracing::debug!(%machine_guid, %hostname, client_ip, "link refused: no common version");
        return Err(AcceptError::NoCommonVersion {
            min: version_min,
            max: version_max,
        });
    };

    if let Err(refusal) = admission
        .admit(&machine_guid, &hostname, &api_key, client_ip)
        .await
    {
        let reason = match refusal.kind() {
            RefusalKind::NotAdmitted => Reason::NotAdmitted,
            RefusalKind::Busy => Reason::Busy,
        };
        let refused = pb::LinkRefused {
            reason: reason as i32,
            version_min: 0,
            version_max: 0,
        };
        refuse(&mut io, refused).await;
        tracing::debug!(%machine_guid, %hostname, client_ip, %refusal, ?reason, "link refused");
        return match refusal.kind() {
            RefusalKind::NotAdmitted => Err(AcceptError::NotAdmitted(refusal)),
            RefusalKind::Busy => Err(AcceptError::Busy(refusal)),
        };
    }

    let accepted = pb::LinkAccepted {
        version,
        machine_guid: local.machine_guid.clone(),
        hostname: local.hostname.clone(),
    };
    let answer = pb::LinkAnswer {
        answer: Some(Answer::Accepted(accepted)),
    };
    write_message(&mut io, &answer).await?;

    Ok(Established {
        peer: PeerNode {
            machine_guid,
            hostname,
        },
        version,
        direction: Direction::Accepted,
        io,
    })
}

async fn dial_steps(
    mut tcp: tokio::net::TcpStream,
    tls: DialTls,
    local: &LocalNode,
    api_key: &ApiKey,
    versions: RangeInclusive<u32>,
) -> Result<Established, DialError> {
    // As on the accepting side: small writes must leave at once.
    tcp.set_nodelay(true)?;
    tcp.write_all(&OPENING).await?;

    let mut io = match tls {
        DialTls::Off => LinkIo::Plain(tcp),
        DialTls::On {
            config,
            server_name,
        } => {
            let stream = tokio_rustls::TlsConnector::from(config)
                .connect(server_name, tcp)
                .await
                .map_err(DialError::TlsHandshake)?;
            LinkIo::Tls(Box::new(tokio_rustls::TlsStream::Client(stream)))
        }
    };

    let hello = pb::LinkHello {
        version_min: *versions.start(),
        version_max: *versions.end(),
        machine_guid: local.machine_guid.clone(),
        hostname: local.hostname.clone(),
        api_key: api_key.expose().to_owned(),
    };
    write_message(&mut io, &hello).await?;

    let answer: pb::LinkAnswer = read_message(&mut io).await?;
    match answer.answer {
        None => Err(DialError::InvalidAnswer("the answer is empty")),
        Some(Answer::Accepted(accepted)) => {
            if !versions.contains(&accepted.version) {
                return Err(DialError::InvalidAnswer(
                    "the agreed version is outside the offered range",
                ));
            }
            check_names(local, &accepted.machine_guid, &accepted.hostname)
                .map_err(DialError::InvalidAnswer)?;
            Ok(Established {
                peer: PeerNode {
                    machine_guid: accepted.machine_guid,
                    hostname: accepted.hostname,
                },
                version: accepted.version,
                direction: Direction::Dialled,
                io,
            })
        }
        Some(Answer::Refused(refused)) => match Reason::try_from(refused.reason) {
            Ok(Reason::Version) => Err(DialError::NoCommonVersion {
                min: refused.version_min,
                max: refused.version_max,
            }),
            Ok(Reason::NotAdmitted) => Err(DialError::NotAdmitted),
            Ok(Reason::Busy) => Err(DialError::Busy),
            Ok(Reason::Unspecified) | Err(_) => Err(DialError::Refused {
                reason: refused.reason,
            }),
        },
    }
}

/// The longest host name the far side may send, as DNS allows.
const MAX_HOSTNAME: usize = 255;

/// Checks the names the far side sent, in a hello or an answer: the manager
/// keys links by the machine GUID and logs both. A node never links to
/// itself.
fn check_names(local: &LocalNode, machine_guid: &str, hostname: &str) -> Result<(), &'static str> {
    if !is_canonical_uuid(machine_guid) {
        return Err("the machine GUID is not a canonical lower-case UUID");
    }
    if machine_guid.eq_ignore_ascii_case(&local.machine_guid) {
        return Err("the far side has this node's machine GUID");
    }
    if hostname.len() > MAX_HOSTNAME {
        return Err("the host name is longer than 255 bytes");
    }
    if hostname.chars().any(char::is_control) {
        return Err("the host name has a control character");
    }
    Ok(())
}

/// True for the hyphenated lower-case form, `8-4-4-4-12` hex digits.
pub(crate) fn is_canonical_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 36 {
        return false;
    }

    for (i, byte) in bytes.iter().enumerate() {
        let ok = match i {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        };
        if !ok {
            return false;
        }
    }
    true
}

/// The highest version both ranges contain.
fn common_version(ours: &RangeInclusive<u32>, min: u32, max: u32) -> Option<u32> {
    let low = (*ours.start()).max(min);
    let high = (*ours.end()).min(max);

    if low <= high { Some(high) } else { None }
}

/// Sends a refusal and closes. A failure here changes nothing for the caller,
/// whose error is the refusal itself.
async fn refuse(io: &mut LinkIo, refused: pb::LinkRefused) {
    let answer = pb::LinkAnswer {
        answer: Some(Answer::Refused(refused)),
    };
    if let Err(FrameError::Io(err)) = write_message(io, &answer).await {
        tracing::debug!("sending a link refusal failed: {err}");
    }
    if let Err(err) = io.shutdown().await {
        tracing::debug!("closing a refused link failed: {err}");
    }
}

async fn write_message<M: prost::Message>(io: &mut LinkIo, message: &M) -> Result<(), FrameError> {
    let len = message.encoded_len();
    if len > MAX_SETUP_MESSAGE {
        return Err(FrameError::TooLarge(len));
    }

    let mut buf = Vec::with_capacity(4 + len);
    buf.extend_from_slice(&(len as u32).to_be_bytes());
    message
        .encode(&mut buf)
        .expect("the buffer has the encoded length reserved");
    io.write_all(&buf).await.map_err(FrameError::Io)?;
    io.flush().await.map_err(FrameError::Io)
}

async fn read_message<M: prost::Message + Default>(io: &mut LinkIo) -> Result<M, FrameError> {
    let mut prefix = [0u8; 4];
    io.read_exact(&mut prefix).await.map_err(FrameError::Io)?;

    let len = u32::from_be_bytes(prefix) as usize;
    if len > MAX_SETUP_MESSAGE {
        return Err(FrameError::TooLarge(len));
    }

    let mut buf = vec![0u8; len];
    io.read_exact(&mut buf).await.map_err(FrameError::Io)?;
    M::decode(buf.as_slice()).map_err(FrameError::Undecodable)
}
