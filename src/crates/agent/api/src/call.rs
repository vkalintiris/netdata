// SPDX-License-Identifier: GPL-3.0-or-later
//! How a request reaches the code that serves it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use nd_base::Seconds;
use nd_http::route::ApiVersion;
use nd_http::{Acl, Auth, Request, Room, Transport};
use uuid::Uuid;

use crate::error::ApiError;
use crate::host::Host;
use crate::params::Params;
use crate::queries::{QueryCounter, QuerySource};
use crate::reply::Reply;

/// Until when a request may run, and whether somebody still waits for it.
#[derive(Clone, Copy, Default)]
pub struct Control<'a> {
    pub deadline: Option<Instant>,
    /// Says that the client went away, or that Cloud cancelled the request.
    pub gone: Option<&'a (dyn Fn() -> bool + Sync)>,
}

impl Control<'_> {
    /// Ends the request after `ms` milliseconds from now, or earlier if it already had to. 0 is no limit.
    pub fn with_timeout_ms(self, ms: u64) -> Self {
        self.with_timeout_from(Instant::now(), ms)
    }

    fn with_timeout_from(mut self, start: Instant, ms: u64) -> Self {
        if ms != 0
            && let Some(deadline) = start.checked_add(Duration::from_millis(ms))
        {
            self.deadline = Some(self.deadline.map_or(deadline, |d| d.min(deadline)));
        }
        self
    }

    pub fn cancelled(&self) -> bool {
        self.gone.is_some_and(|gone| gone())
    }

    /// To be called now and then by work that takes long. It costs a system call.
    pub fn check(&self) -> Result<(), ApiError> {
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            Err(ApiError::Timeout)
        } else if self.cancelled() {
            Err(ApiError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Who asks, about which node. It is the same for the web server, Cloud and MCP.
#[derive(Clone)]
pub struct Caller<'a> {
    pub version: ApiVersion,
    pub host: Arc<Host>,
    pub auth: &'a Auth,
    pub acl: Acl,
    pub transport: Transport,
    /// The address of the connection, as the web server names it.
    pub client_ip: &'a str,
    /// The address a proxy reports, or empty.
    pub forwarded_for: &'a str,
    pub transaction: Uuid,
    /// The wall clock when the request came.
    pub now: Seconds,
    pub control: Control<'a>,
    /// The memory for the answer, which [`Watch`](crate::Watch) asks for.
    pub room: Room,
    /// Whoever called takes a [`Reply::later`].
    pub can_wait: bool,
    pub counter: Option<&'a dyn QueryCounter>,
}

impl<'a> Caller<'a> {
    pub fn new(
        version: ApiVersion,
        host: Arc<Host>,
        req: &'a Request,
        control: Control<'a>,
        now: Seconds,
    ) -> Self {
        Self {
            version,
            host,
            auth: &req.auth,
            acl: req.acl,
            transport: req.client.transport,
            client_ip: &req.client.ip,
            forwarded_for: &req.forwarded_for,
            transaction: req.transaction,
            now,
            control,
            room: req.room(),
            can_wait: false,
            counter: None,
        }
    }

    /// Counts what a query cost.
    pub fn queried(&self, source: QuerySource, metrics: u64, points_read: u64, points_made: u64) {
        if let Some(counter) = self.counter {
            counter.queried(source, metrics, points_read, points_made);
        }
    }
}

/// An HTTP request for one endpoint.
pub struct Call<'a> {
    pub caller: Caller<'a>,
    pub params: Params,
    /// What follows the name of the endpoint, for the few that have sub-paths; else empty.
    pub subpath: &'a str,
    pub request: &'a Request,
}

impl<'a> Call<'a> {
    /// The caller, with the `timeout` of the request in milliseconds. As in C it counts from the arrival of the request,
    /// so the time in the queue of the web server is a part of it. 0 is no limit.
    pub fn with_timeout_ms(&self, ms: u64) -> Caller<'a> {
        let start = self.request.received().unwrap_or_else(Instant::now);
        let mut caller = self.caller.clone();
        caller.control = caller.control.with_timeout_from(start, ms);
        caller
    }
}

/// Serves an endpoint. Runs on a thread that may block.
pub trait Handler: Send + Sync + 'static {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError>;
}

/// An endpoint in two halves: from the HTTP request to a typed one, and from that to the answer. MCP, and any code
/// that has no query string, calls [`Operation::run`] with a request it made, after [`crate::authorize`].
pub trait Operation: Send + Sync + 'static {
    type Request;

    fn parse(&self, call: &Call<'_>) -> Result<Self::Request, ApiError>;
    fn run(&self, caller: &Caller<'_>, request: &Self::Request) -> Result<Reply, ApiError>;

    /// The `timeout` of the request in milliseconds, for [`Call::with_timeout_ms`]. 0 is no limit.
    fn timeout_ms(&self, _request: &Self::Request) -> u64 {
        0
    }
}

impl<O: Operation> Handler for O {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        let request = self.parse(call)?;
        self.run(&call.with_timeout_ms(self.timeout_ms(&request)), &request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_only_shortens() {
        let near = Instant::now() + Duration::from_millis(1);
        let control = Control {
            deadline: Some(near),
            gone: None,
        };
        assert_eq!(control.with_timeout_ms(60_000).deadline, Some(near));
        assert_eq!(control.with_timeout_ms(0).deadline, Some(near));
        assert!(control.with_timeout_ms(u64::MAX).deadline.is_some());
        let past = Control {
            deadline: Some(Instant::now()),
            gone: None,
        };
        assert_eq!(past.check(), Err(ApiError::Timeout));
        let gone = || true;
        let control = Control {
            deadline: None,
            gone: Some(&gone),
        };
        assert_eq!(control.check(), Err(ApiError::Cancelled));
    }
}
