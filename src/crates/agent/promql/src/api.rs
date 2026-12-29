// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-promql/src/entry.rs and `src/web/api/promql/{api,operations}.c` at 5e09cda807.
//! One request of the daemon, from plain values to a status and a body.
//!
//! The web server routes `/api/v1/<command>` here (see [`ROUTES`]), with the access list `metrics` and the permission
//! for anonymous data. It also limits the size of a request, and compresses the answer when the client accepts that.
use crate::{
    agent::{Store, store::Scope},
    catalogue::Catalogue,
    http,
    settings::Settings,
    storage::PageStore,
};
use netdata_promql_engine::storage::{Cancellation, Control};
use std::{
    collections::HashMap,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// What a request asks for. The names are those of the paths after `/api/v1/`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Endpoint {
    /// `query`: the value of an expression at one time.
    Query,
    /// `query_range`: the values of an expression at each step of a time range.
    QueryRange,
    /// `labels`: the names of the labels.
    Labels,
    /// `label/<name>/values`: the values of one label.
    LabelValues,
    /// `series`: the labels of each series.
    Series,
    /// `metadata`: the type, the help text and the unit of the metrics.
    Metadata,
}

/// The commands of `/api/v1/` that come here. Only `label` takes a subpath.
pub const ROUTES: [(&str, Endpoint); 6] = [
    ("query", Endpoint::Query),
    ("query_range", Endpoint::QueryRange),
    ("labels", Endpoint::Labels),
    ("label", Endpoint::LabelValues),
    ("series", Endpoint::Series),
    ("metadata", Endpoint::Metadata),
];

/// The HTTP method of a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    /// The parameters are in the query string.
    Get,
    /// The body may have parameters too. Not every endpoint accepts it.
    Post,
    /// Any other method, which gets an error.
    Other,
}

/// One HTTP request, not decoded.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// What the path asks for. The router has already matched the path.
    pub endpoint: Endpoint,
    pub method: Method,
    /// The path and the query string, as the client sent them.
    pub url: &'a [u8],
    /// The `Content-Type` header, empty when there is none. Only a form has parameters in its body.
    pub content_type: &'a [u8],
    /// The body, empty when there is none.
    pub body: &'a [u8],
    /// The machine GUID of the only host to read, for a request below `/host/<x>` or `/node/<x>`.
    pub host: Option<&'a [u8]>,
    /// The number of configured storage tiers. The parameter `tier` must be less.
    pub tiers: u32,
    /// The time that the client still allows. Netdata Cloud sends one.
    pub timeout: Option<Duration>,
}

/// The answer. It is always JSON, and not cacheable.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

const CONTENT_TYPE: &str = "application/json";

/// The PromQL API over the data of the daemon.
pub struct Api<C, P> {
    catalogue: C,
    pages: P,
    settings: Settings,
    operations: Operations,
}

impl<C: Catalogue, P: PageStore> Api<C, P> {
    pub fn new(catalogue: C, pages: P, settings: Settings) -> Self {
        Self {
            catalogue,
            pages,
            settings,
            operations: Operations::default(),
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings
    }

    /// The running requests: to cancel them, and to shut down.
    pub fn operations(&self) -> &Operations {
        &self.operations
    }

    /// Answers one request on the caller's thread, which blocks: in an async server call it on a blocking thread.
    ///
    /// `gone` says whether the client has closed the connection; [`Operations::tick`] asks it.
    pub fn handle(&self, request: &Request<'_>, gone: Option<Gone>) -> Response {
        match self.operations.begin(gone) {
            Some(operation) => self.respond(&operation, request),
            None => stopping(),
        }
    }

    /// The same for a caller that needs the [`Operation`] before the request runs, to cancel it by its id.
    pub fn respond(&self, operation: &Operation<'_>, request: &Request<'_>) -> Response {
        let control = Control {
            cancellation: operation.cancellation.clone(),
            deadline: request
                .timeout
                .and_then(|left| Instant::now().checked_add(left)),
        };
        let scope = match request.host {
            None => Scope::Where(&|_| true),
            Some(guid) => Scope::One(guid),
        };
        let store = Store::new(
            &self.catalogue,
            &self.pages,
            scope,
            self.settings.pin_window_pages,
        );
        let http_request = http::Request {
            endpoint: request.endpoint,
            method: request.method,
            url: request.url,
            content_type: request.content_type,
            body: request.body,
            settings: self.settings,
            tiers: request.tiers,
        };
        let answer = http::respond(&http_request, &store, &control);
        Response {
            status: u16::try_from(answer.code).unwrap_or(500),
            content_type: CONTENT_TYPE,
            body: answer.text,
        }
    }
}

/// For a request that comes while the daemon ends.
fn stopping() -> Response {
    Response {
        status: 499,
        content_type: CONTENT_TYPE,
        body: br#"{"status":"error","errorType":"canceled","error":"query cancelled"}"#.to_vec(),
    }
}

/// Says whether the client of a request has gone.
pub type Gone = Box<dyn Fn() -> bool + Send>;

struct Running {
    cancellation: Cancellation,
    gone: Option<Gone>,
}

#[derive(Default)]
struct State {
    last_id: u64,
    stopping: bool,
    running: HashMap<u64, Running>,
}

/// The requests that run now.
#[derive(Default)]
pub struct Operations {
    state: Mutex<State>,
    ended: Condvar,
}

impl Operations {
    fn state(&self) -> MutexGuard<'_, State> {
        // Each change of the state is complete in itself.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a request. `None` during shutdown.
    pub fn begin(&self, gone: Option<Gone>) -> Option<Operation<'_>> {
        let cancellation = Cancellation::default();
        let mut state = self.state();
        if state.stopping {
            return None;
        }
        state.last_id += 1;
        let id = state.last_id;
        let running = Running {
            cancellation: cancellation.clone(),
            gone,
        };
        state.running.insert(id, running);
        Some(Operation {
            operations: self,
            id,
            cancellation,
        })
    }

    /// Ends one request early, such as for a cancel of Netdata Cloud.
    pub fn cancel(&self, id: u64) {
        if let Some(running) = self.state().running.get(&id) {
            running.cancellation.cancel();
        }
    }

    /// Ends the requests whose client has gone. The daemon calls it once a second.
    pub fn tick(&self) {
        for running in self.state().running.values() {
            if running.gone.as_ref().is_some_and(|gone| gone()) {
                running.cancellation.cancel();
            }
        }
    }

    /// Refuses new requests, ends the running ones, and waits until they are gone. False when some are left after
    /// `wait`. The storage engine must not close before.
    pub fn shutdown(&self, wait: Duration) -> bool {
        let mut state = self.state();
        state.stopping = true;
        for running in state.running.values() {
            running.cancellation.cancel();
        }
        let (state, _) = self
            .ended
            .wait_timeout_while(state, wait, |state| !state.running.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        state.running.is_empty()
    }
}

/// One registered request. It ends when this is dropped.
pub struct Operation<'a> {
    operations: &'a Operations,
    id: u64,
    cancellation: Cancellation,
}

impl Operation<'_> {
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        self.operations.state().running.remove(&self.id);
        self.operations.ended.notify_all();
    }
}
