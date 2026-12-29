//! What the owner of the server supplies.

use std::time::Duration;

use crate::acl::{AuthMethod, Role, access};
use crate::conn::Connection;
use crate::request::{Bearer, Request};
use crate::response::Response;
use crate::websocket::{Protocol, Session};

/// The answer to a STREAM request.
pub enum StreamReply {
    /// The raw connection moves to a new owner, which writes its own greeting.
    Takeover(Box<dyn FnOnce(Connection) + Send>),
    /// The body is written as it is, with no HTTP header, and the connection closed.
    Refuse { code: u16, body: Vec<u8> },
}

/// One finished request, for the access log.
#[derive(Debug)]
pub struct Completed {
    pub code: u16,
    /// Bytes of the body before compression.
    pub size: usize,
    /// Bytes of the body after compression, without headers or chunk framing: the sent bytes
    /// of the C access log.
    pub sent: usize,
    /// Bytes of the request, headers included.
    pub received: usize,
    /// Bytes written, headers included.
    pub wire: usize,
    pub prepare: Duration,
    pub send: Duration,
}

/// Which threads serve a request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lane {
    /// Answers at once, with little work that does not depend on how much data there is, and waits for nobody.
    Light,
    /// Everything else. These requests take turns, see [`Limits`](crate::Limits).
    #[default]
    Heavy,
}

/// The callbacks of a server. Those that answer run on the threads of the server, where they may block.
pub trait Handler: Send + Sync + 'static {
    /// Where [`Handler::handle`] runs for this request. It is called on an async thread, so it must not block.
    fn lane(&self, _req: &Request) -> Lane {
        Lane::Heavy
    }

    /// Serves a request that passed the access lists. Set `resp.code`.
    fn handle(&self, req: &Request, resp: &mut Response);

    /// Serves a request relayed by Netdata Cloud.
    fn handle_cloud(&self, req: &Request, resp: &mut Response) {
        self.handle(req, resp);
    }

    /// Looks up the token of an `Authorization: Bearer` or `X-Netdata-Auth` header.
    fn bearer(&self, _token: &str) -> Bearer {
        Bearer::Unknown
    }

    /// Anonymous users get no access at all.
    fn bearer_protected(&self) -> bool {
        false
    }

    /// A child asks to stream. Called only when the access lists allow it.
    fn stream(&self, _req: &Request) -> StreamReply {
        StreamReply::Refuse {
            code: 503,
            body: b"This service is currently unavailable.".to_vec(),
        }
    }

    /// The session of a new WebSocket. Without one the connection is closed after the handshake.
    fn websocket(&self, _req: &Request, _protocol: Protocol) -> Option<Box<dyn Session>> {
        None
    }

    fn completed(&self, _req: &Request, _done: &Completed) {}

    /// A client was admitted. [`Handler::disconnected`] follows, also when somebody else takes the connection over.
    fn connected(&self) {}

    fn disconnected(&self) {}
}

impl<F> Handler for F
where
    F: Fn(&Request, &mut Response) + Send + Sync + 'static,
{
    fn handle(&self, req: &Request, resp: &mut Response) {
        self(req, resp)
    }
}

/// `web_client_ensure_proper_authorization()`.
pub(crate) fn ensure_authorization(req: &mut Request, handler: &dyn Handler) {
    if req.auth.method == AuthMethod::None {
        (req.auth.access, req.auth.role) = if handler.bearer_protected() {
            (access::NONE, Role::None)
        } else {
            (access::ANONYMOUS_DATA, Role::Any)
        };
    }
}
