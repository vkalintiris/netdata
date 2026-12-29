//! The HTTP and WebSocket server of the Netdata agent.
//!
//! [`Server`] opens the sockets of `bind to`, applies the access lists, detects TLS on the same
//! port, parses requests with the limits and verdicts of the C agent and writes its response
//! headers. What a request does is up to the [`Handler`]; [`route::dispatch`] offers the path
//! scheme of the agent on top of an [`route::Api`]. A STREAM request and a WebSocket upgrade take
//! the connection over.

mod acl;
mod conn;
mod files;
mod handler;
mod listen;
mod pattern;
mod protocol;
mod request;
mod response;
pub mod route;
mod server;
mod sys;
mod tls;
mod websocket;

pub use acl::{AccessLists, Acl, Auth, AuthMethod, DEFAULT_NETDATA_CONF_FROM, Role, access};
pub use conn::Connection;
pub use files::StaticFiles;
pub use handler::{Completed, Handler, StreamReply};
pub use listen::{BindKind, Binding, DEFAULT_PORT, Listener};
pub use pattern::AccessPattern;
pub use protocol::{
    ContentType, html_escape, rfc7231_date, status_text, url_decode, url_encode, uuid_parse_flexi,
};
pub use request::{
    Bearer, Client, MAX_REQUEST_SIZE, Method, ParseRules, Request, RequestReader, Transport,
    Upgrade, Validation,
};
pub use response::{Gzip, GzipStrategy, HeaderSettings, Response};
pub use server::{CloudReply, CloudScope, Config, Server, ServerError, execute_cloud};
pub use tls::TlsConfig;
pub use websocket::{
    Clients, MAX_DECOMPRESSED_SIZE, Message, Protocol, Sender, Session, close_code,
};
