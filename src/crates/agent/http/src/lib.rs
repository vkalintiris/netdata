//! The HTTP and WebSocket server of the Netdata agent.
//!
//! [`Server`] opens the sockets of `bind to`, applies the access lists, detects TLS on the same
//! port, parses requests with the limits and verdicts of the C agent and writes its response
//! headers. What a request does is up to the [`Handler`]; [`route::dispatch`] offers the path
//! scheme of the agent on top of an [`route::Api`]. A STREAM request and a WebSocket upgrade take
//! the connection over.
//! A `udp:` entry of `bind to` is opened, but nothing serves it.
//!
//! On Windows there are no `unix:` entries, a port belongs to one socket alone, and the dashboard serves no file that a
//! link or the rules for names would take from elsewhere.
//!
//! # What requests may use
//!
//! [`Limits`] has the figures. They hold for every request, also those of handlers that know nothing of them:
//!
//! - The server has its own threads. [`Handler::lane`] keeps requests with little work apart from the others, which
//!   take turns by client.
//! - All requests and answers together have a limited memory. A handler that makes a large answer asks its [`Room`]
//!   while it grows, and gives up when there is none. What is made without asking counts, but is never refused.
//! - A client has to take its answer: it is dropped after a time in which it took nothing.
//! - A handler that waits for somebody else returns a [`Later`], which holds no thread. Once it was polled its answer is
//!   not refused, so what changes something belongs inside it.
//! - A handler that takes long asks [`Request::cancelled`], also when the server stops.

// Windows has a call that no safe crate wraps, in `windows.rs` alone
#![cfg_attr(not(windows), forbid(unsafe_code))]
#![deny(unsafe_code)]

mod acl;
mod conn;
mod files;
mod handler;
mod listen;
mod memory;
mod pattern;
mod protocol;
mod request;
mod response;
pub mod route;
mod server;
mod sys;
mod tls;
mod url_log;
mod websocket;
#[cfg(any(windows, test))]
mod win_rules;
mod workers;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

pub use acl::{AccessLists, Acl, Auth, AuthMethod, Role, access};
pub use conn::Connection;
pub use files::StaticFiles;
pub use handler::{Completed, Handler, Lane, StreamReply};
pub use listen::{BIND_PATIENCE, BindKind, Binding, Listener};
pub use memory::Room;
pub use pattern::AccessPattern;
pub use protocol::{ContentType, html_escape, url_decode};
pub use request::{
    Bearer, Client, MAX_REQUEST_SIZE, Method, ParseRules, Request, RequestReader, Transport,
    Validation,
};
pub use response::{Gzip, GzipStrategy, HeaderSettings, Later, Response};
pub use server::{
    CloudReply, CloudScope, Config, Limits, Load, LoadFigures, Server, ServerError,
    default_max_sockets, execute_cloud,
};
pub use system::bind_address;
pub use tls::TlsConfig;
pub use websocket::{Message, Protocol, Sender, Session};
