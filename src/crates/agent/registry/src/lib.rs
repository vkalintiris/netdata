// SPDX-License-Identifier: GPL-3.0-or-later
//! The registry: which browsers know which agents, for the menu of the dashboard.
//!
//! A browser is a *person*, an agent is a *machine*. The registry remembers the URLs under which each person
//! has seen each machine. It does not know the web server: a [`Request`] is plain values and the answer is a
//! [`Response`]. The data lives in memory, every change is appended to `registry-log.db`, and once enough
//! entries have accumulated all of it is rewritten to `registry.db`. Both files are those of the C agent.
//!
//! The calls block on file I/O, so they belong on a thread that may block.

#![forbid(unsafe_code)]

mod api;
mod files;
mod store;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub use nd_text::uuid::Uuid;

/// The cookie that holds the person GUID. The web server hands its value in [`Request::cookie`].
pub(crate) const COOKIE_NAME: &str = "netdata_registry_id";

/// The `[registry]` section.
#[derive(Clone, Debug)]
pub struct Config {
    /// `enabled`. The caller also turns it off when the web server is off.
    pub enabled: bool,
    /// `registry db file`.
    pub db_file: PathBuf,
    /// `registry log file`.
    pub log_file: PathBuf,
    /// `registry save db every new entries`: the database is rewritten when the log holds more than this.
    pub save_every_entries: u64,
    /// `registry expire idle persons`, in seconds. It only sets how long the cookie lives.
    pub persons_expiration_s: i64,
    /// `registry domain`: when not empty, cookies are also set for this domain.
    pub domain: String,
    /// `registry to announce`.
    pub announce: String,
    /// `verify browser cookies support`.
    pub verify_cookies: bool,
    /// `enable cookies SameSite and Secure`.
    pub secure_cookies: bool,
    /// `max URL length` in bytes, at least 10.
    pub max_url_length: usize,
    /// `max URL name length` in bytes, at least 10.
    pub max_name_length: usize,
}

impl Config {
    /// The defaults of the C agent, with the files in `dir` (`[directories] registry`). Disabled.
    pub fn new(dir: &Path) -> Self {
        Self {
            enabled: false,
            db_file: dir.join("registry.db"),
            log_file: dir.join("registry-log.db"),
            save_every_entries: 1_000_000,
            persons_expiration_s: 365 * 86_400,
            domain: String::new(),
            announce: "https://registry.my-netdata.io".to_string(),
            verify_cookies: true,
            secure_cookies: true,
            max_url_length: 1024,
            max_name_length: 50,
        }
    }
}

/// What the web server knows about one `/api/v1/registry` request.
#[derive(Clone, Copy, Debug, Default)]
pub struct Request<'a> {
    /// The query string after URL decoding, with or without its `?`.
    pub query: &'a str,
    /// The value of the first `COOKIE_NAME` cookie, empty without one.
    pub cookie: &'a str,
    /// The token of a request that bearer authentication accepted. Used as the person GUID when there is no
    /// cookie, and trusted as is: fill it only from a token that was verified and has not expired, never
    /// from the raw `X-Netdata-Auth` value of the request.
    pub bearer: Option<Uuid>,
    /// The browser sent `DNT: 1` and `respect do not track policy` is on.
    pub do_not_track: bool,
    /// The access lists allow this client the dashboard.
    pub can_access_dashboard: bool,
    /// The access lists allow this client the registry.
    pub can_access_registry: bool,
    /// Seconds since the epoch.
    pub now: i64,
}

/// An agent, as answers name it.
#[derive(Clone, Debug, Default)]
pub struct Node {
    pub machine_guid: String,
    pub node_id: Option<Uuid>,
    /// Its registry hostname.
    pub hostname: String,
}

/// What only `action=hello` needs.
#[derive(Clone, Debug, Default)]
pub struct Hello {
    /// The machine GUID and node id of this agent, whichever node the request is for.
    pub agent_machine_guid: String,
    pub agent_node_id: Option<Uuid>,
    /// The claim id of the node the request is for.
    pub claim_id: Option<String>,
    pub bearer_protection: bool,
    /// `online`, `indirect`, `available`, `banned` or `offline`.
    pub cloud_status: &'static str,
    pub cloud_base_url: String,
    /// Telemetry is enabled.
    pub anonymous_statistics: bool,
    /// Every host of the agent.
    pub nodes: Vec<Node>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ContentType {
    #[default]
    Text,
    Json,
}

/// The answer. It is never cacheable.
#[derive(Clone, Debug, Default)]
pub struct Response {
    pub status: u16,
    pub content_type: ContentType,
    /// `Set-Cookie` lines, each ending in CRLF.
    pub headers: String,
    pub body: Vec<u8>,
    pub has_cookies: bool,
    /// The request is one that tracks the browser: it decides the `Tk` header of the DNT policy.
    pub tracking_required: bool,
    /// A `hello`: the caller counts it as a use of the dashboard (`INFO_FIELDS_HIT_DASHBOARD`).
    pub dashboard_hit: bool,
}

/// The values of the `netdata.registry_*` charts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Statistics {
    /// `netdata.registry_sessions`: accesses ever recorded.
    pub sessions: u64,
    /// `netdata.registry_entries`.
    pub persons: u64,
    pub machines: u64,
    pub persons_urls: u64,
    pub machines_urls: u64,
    /// `netdata.registry_mem`, in bytes (the chart shows KiB).
    pub(crate) persons_bytes: u64,
    pub(crate) machines_bytes: u64,
    pub(crate) persons_urls_bytes: u64,
    pub(crate) machines_urls_bytes: u64,
}

/// The registry of one agent. It owns its two files: no other instance may use them at the same time.
pub struct Registry {
    config: Config,
    /// `None` when the registry is disabled.
    db: Option<Mutex<files::Db>>,
}

impl Registry {
    /// Loads the database and replays the log. A disabled registry touches no file.
    ///
    /// Files that cannot be read or written are logged and the registry works from memory, as the C agent
    /// does: starting never fails.
    pub fn open(mut config: Config) -> Self {
        config.max_url_length = config.max_url_length.max(10);
        config.max_name_length = config.max_name_length.max(10);
        let db = config.enabled.then(|| Mutex::new(files::Db::open(&config)));
        Self { config, db }
    }

    /// Serves a request. `host` is the node it is for; `hello` is called only for `action=hello`.
    pub fn handle(
        &self,
        request: &Request<'_>,
        host: &Node,
        hello: impl FnOnce() -> Hello,
    ) -> Response {
        api::handle(self, request, host, hello)
    }

    /// `None` when the registry is disabled.
    pub fn statistics(&self) -> Option<Statistics> {
        Some(self.lock()?.store.statistics())
    }

    fn lock(&self) -> Option<MutexGuard<'_, files::Db>> {
        // a panic while the lock was held is a bug elsewhere: the data is still usable
        let db = self.db.as_ref()?;
        Some(db.lock().unwrap_or_else(PoisonError::into_inner))
    }
}
