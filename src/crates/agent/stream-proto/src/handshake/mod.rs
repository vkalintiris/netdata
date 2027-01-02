// SPDX-License-Identifier: GPL-3.0-or-later
//! The opening of a stream: the child's request ([`ChildRequest`]), the parent's reply, and the codes that name how a
//! connection ended (`stream-handshake.[ch]`, `stream-connector.c`, `stream-receiver-connection.c`).

mod request;

pub use request::{ChildRequest, ParentRequest, Rejection};

use crate::capabilities::Capabilities;

/// Why there is no connection, or no working one. Logs and APIs show these, so the numbers may not change. In C a
/// positive number means connected; here that is no reason at all, see [`Self::shown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HandshakeReason(pub i32);

macro_rules! reasons {
    ($($(#[$doc:meta])* $name:ident = $value:literal, $text:literal, $http:literal;)*) => {
        impl HandshakeReason {
            $($(#[$doc])* pub const $name: Self = Self($value);)*

            fn entry(self) -> Option<(&'static str, u16)> {
                match self.0 {
                    $($value => Some(($text, $http)),)*
                    _ => None,
                }
            }
        }
    };
}

reasons! {
    NEVER = 0, "NEVER CONNECTED", 204;
    HANDSHAKE_FAILED = -1, "BAD HANDSHAKE", 400;
    PARENT_IS_LOCALHOST = -2, "LOCALHOST", 101;
    ALREADY_CONNECTED = -3, "ALREADY CONNECTED", 409;
    DENIED = -4, "DENIED", 403;
    SEND_TIMEOUT = -5, "SEND TIMEOUT", 408;
    RECEIVE_TIMEOUT = -6, "RECEIVE TIMEOUT", 504;
    INVALID_CERTIFICATE = -7, "INVALID CERTIFICATE", 495;
    SSL_ERROR = -8, "SSL ERROR", 525;
    CONNECTION_FAILED = -9, "CANT CONNECT", 502;
    BUSY_TRY_LATER = -10, "BUSY TRY LATER", 503;
    INTERNAL_ERROR = -11, "INTERNAL ERROR", 500;
    INITIALIZING = -12, "REMOTE IS INITIALIZING", 102;
    PARSER_FAILED = -13, "DISCONNECTED PARSE ERROR", 400;
    STALE_RECEIVER = -14, "DISCONNECTED STALE RECEIVER", 410;
    DECOMPRESSION_FAILED = -15, "DISCONNECTED DECOMPRESSION FAILED", 415;
    HOST_CLEANUP = -16, "DISCONNECTED HOST CLEANUP", 202;
    COMPRESSION_FAILED = -17, "DISCONNECTED SND COMPRESSION FAILED", 415;
    HTTP_UPGRADE_FAILED = -18, "HTTP UPGRADE ERROR", 426;
    RECEIVER_LEFT = -19, "RECEIVER LEFT", 498;
    VNODE_IS_STALE = -20, "VNODE STALE", 498;
    SIGNALED_TO_STOP = -21, "DISCONNECTED SIGNALED TO STOP", 499;
    SHUTDOWN = -22, "DISCONNECTED SHUTDOWN REQUESTED", 503;
    SOCKET_READ_FAILED = -23, "DISCONNECTED SOCKET READ FAILED", 502;
    SOCKET_WRITE_FAILED = -24, "DISCONNECTED SOCKET WRITE FAILED", 502;
    SOCKET_ERROR = -25, "DISCONNECT SOCKET ERROR", 500;
    TIMEOUT = -26, "DISCONNECTED TIMEOUT", 504;
    CLOSED_BY_REMOTE = -27, "DISCONNECTED SOCKET CLOSED BY REMOTE END", 499;
    BUFFER_OVERFLOW = -28, "DISCONNECTED NOT SUFFICIENT SEND BUFFER", 413;
    REPLICATION_STALLED = -29, "REPLICATION STALLED", 507;
    PREPARING = -30, "PREPARING", 102;
    NO_HOST_IN_DESTINATION = -31, "NO HOST IN DESTINATION - CONFIG ERROR", 404;
    CONNECT_TIMEOUT = -32, "CONNECT TIMEOUT", 408;
    CONNECTION_REFUSED = -33, "CONNECTION REFUSED", 403;
    CANT_RESOLVE_HOSTNAME = -34, "CANT RESOLVE HOSTNAME", 400;
    CONNECTING = -35, "CONNECTING", 102;
    CONNECTED = -36, "SOCKET CONNECTED", 200;
    NO_STREAM_INFO = -37, "NO STREAM INFO", 404;
    NO_DESTINATION = -38, "NO PARENT TO SEND TO", 502;
    VNODE_IS_LOCAL = -39, "LOCAL VNODE", 101;
    LOCAL_VNODE_CLAIMED = -40, "DISCONNECTED LOCAL VNODE CLAIMED", 409;
    VNODE_PLUGIN_EXIT = -41, "VNODE PLUGIN EXIT", 498;
}

impl HandshakeReason {
    pub fn name(self) -> &'static str {
        self.entry().map_or("UNKNOWN", |e| e.0)
    }

    /// How the APIs say it. There is no reason while the stream works.
    pub fn shown(reason: Option<Self>) -> &'static str {
        reason.map_or("CONNECTED", Self::name)
    }

    /// The HTTP status the logs attach to the reason.
    pub fn http_status(self) -> u16 {
        self.entry().map_or(404, |e| e.1)
    }
}

const PROMPT_V1: &str = "Hit me baby, push them over...";
const PROMPT_V2: &str = "Hit me baby, push them over and bring the host labels...";
const PROMPT_VN: &str = "Hit me baby, push them over with the version=";

/// The bytes a parent writes, in one write, when it accepts a child with these negotiated capabilities.
pub fn accept_reply(capabilities: Capabilities) -> String {
    if capabilities.contains(Capabilities::VCAPS) {
        format!("{PROMPT_VN}{}", capabilities.bits())
    } else if capabilities.contains(Capabilities::VN) {
        format!("{PROMPT_VN}{}", capabilities.old_version())
    } else if capabilities.contains(Capabilities::V2) {
        PROMPT_V2.to_string()
    } else {
        PROMPT_V1.to_string()
    }
}

/// How severe the child logs a refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LogPriority {
    Critical,
    Error,
    Notice,
    Info,
    Debug,
}

/// A refusal the parent can send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The whole reply.
    pub reply: &'static str,
    pub reason: HandshakeReason,
    /// How long the child waits before it tries this parent again.
    pub(crate) retry_after_s: u32,
    /// What the child logs.
    pub(crate) message: &'static str,
    pub(crate) priority: LogPriority,
}

macro_rules! refusals {
    ($($name:ident: $reason:ident, $retry:literal, $priority:ident, $reply:literal, $message:literal;)*) => {
        impl Refusal {
            $(pub const $name: Self = Self {
                reply: $reply,
                reason: HandshakeReason::$reason,
                retry_after_s: $retry,
                message: $message,
                priority: LogPriority::$priority,
            };)*

            const ALL: &'static [Self] = &[$(Self::$name),*];
        }
    };
}

refusals! {
    SAME_LOCALHOST: PARENT_IS_LOCALHOST, 3600, Debug,
        "Don't hit me baby, you are trying to stream my localhost back",
        "remote server rejected this stream, the host we are trying to stream is its localhost";
    LOCAL_VNODE: VNODE_IS_LOCAL, 3600, Debug,
        "Don't hit me baby, you are trying to stream my vnode back",
        "remote server rejected this stream, the vnode is collected locally on that server";
    ALREADY_STREAMING: ALREADY_CONNECTED, 120, Debug,
        "This GUID is already streaming to this server",
        "remote server rejected this stream, the host we are trying to stream is already streamed to it";
    NOT_PERMITTED: DENIED, 60, Error,
        "You are not permitted to access this. Check the logs for more info.",
        "remote server denied access, probably we don't have the right API key?";
    BUSY: BUSY_TRY_LATER, 120, Notice,
        "The server is too busy now to accept this request. Try later.",
        "remote server is currently busy, we should try later";
    INTERNAL: INTERNAL_ERROR, 300, Critical,
        "The server encountered an internal error. Try later.",
        "remote server is encountered an internal error, we should try later";
    INITIALIZING: INITIALIZING, 30, Notice,
        "The server is initializing. Try later.",
        "remote server is initializing, we should try later";
}

/// Why the child could not use the parent's reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplyError {
    pub reason: HandshakeReason,
    pub retry_after_s: u32,
    pub message: &'static str,
    pub(crate) priority: LogPriority,
}

/// Reads the whole of the parent's first reply, as received by one read of at most 4095 bytes
/// (`stream_connect_validate_first_response`).
///
/// An accepting reply gives the version or capability bits, to be passed to [`Capabilities::negotiate`].
pub fn parse_reply(reply: &[u8]) -> Result<i32, ReplyError> {
    let unknown = ReplyError {
        reason: HandshakeReason::HANDSHAKE_FAILED,
        retry_after_s: 60,
        message: "remote node response is not understood, is it Netdata?",
        priority: LogPriority::Error,
    };

    let version = if let Some(rest) = reply.strip_prefix(PROMPT_VN.as_bytes())
        && !rest.is_empty()
        && rest.len() < 30
    {
        nd_text::number::str2i(rest)
    } else if reply == PROMPT_V2.as_bytes() {
        2
    } else if reply == PROMPT_V1.as_bytes() {
        1
    } else {
        return Err(
            match Refusal::ALL.iter().find(|r| r.reply.as_bytes() == reply) {
                Some(r) => ReplyError {
                    reason: r.reason,
                    retry_after_s: r.retry_after_s,
                    message: r.message,
                    priority: r.priority,
                },
                None => unknown,
            },
        );
    };

    if version >= 1 {
        Ok(version)
    } else {
        // C takes a number below 1 as the reason itself, with no delay and no message
        Err(ReplyError {
            reason: HandshakeReason(version),
            retry_after_s: 0,
            message: "",
            priority: LogPriority::Info,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values: stream-handshake.c and the stream_responses table of stream-connector.c.
    #[test]
    fn the_replies_of_a_parent_are_read_as_in_c() {
        assert_eq!(
            parse_reply(b"Hit me baby, push them over with the version=537"),
            Ok(537)
        );
        assert_eq!(parse_reply(b"Hit me baby, push them over..."), Ok(1));
        assert_eq!(
            parse_reply(b"Hit me baby, push them over and bring the host labels..."),
            Ok(2)
        );
        for refusal in Refusal::ALL {
            let error = parse_reply(refusal.reply.as_bytes()).unwrap_err();
            assert_eq!(
                (error.reason, error.retry_after_s),
                (refusal.reason, refusal.retry_after_s)
            );
        }
        // the number must be there, and shorter than 30 bytes
        for bad in [
            "Hit me baby, push them over with the version=",
            "Hit me baby, push them over...\n",
            "",
        ] {
            assert_eq!(
                parse_reply(bad.as_bytes()).unwrap_err().reason,
                HandshakeReason::HANDSHAKE_FAILED
            );
        }
        let long = format!("{PROMPT_VN}{}", "1".repeat(30));
        assert_eq!(
            parse_reply(long.as_bytes()).unwrap_err().reason,
            HandshakeReason::HANDSHAKE_FAILED
        );
        assert_eq!(
            parse_reply(format!("{PROMPT_VN}-3").as_bytes())
                .unwrap_err()
                .reason,
            HandshakeReason(-3)
        );
    }

    #[test]
    fn an_accepting_reply_carries_the_negotiated_capabilities() {
        let ours = Capabilities::ours(Capabilities::empty());
        for version in [0, 2, 3, 5, ours.bits() as i32] {
            let negotiated = Capabilities::negotiate(version, ours);
            let echoed = parse_reply(accept_reply(negotiated).as_bytes()).unwrap();
            assert_eq!(Capabilities::negotiate(echoed, ours), negotiated);
        }
    }

    #[test]
    fn every_reason_has_a_name_and_a_status() {
        assert_eq!(HandshakeReason::shown(None), "CONNECTED");
        assert_eq!(HandshakeReason::NEVER.http_status(), 204);
        assert_eq!(
            (
                HandshakeReason(-99).name(),
                HandshakeReason(-99).http_status()
            ),
            ("UNKNOWN", 404)
        );
    }
}
