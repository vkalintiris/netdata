// SPDX-License-Identifier: GPL-3.0-or-later
//! `query`, `query_range`, `labels`, `label/<name>/values`, `series` and `metadata` of v1: the Prometheus HTTP API,
//! served by `nd-promql`. The rules that check access are those of the table. C: `web/api/promql/api.c`.

use std::sync::Arc;
use std::time::Instant;

use nd_http::{ContentType, Method};
use nd_promql::catalogue::Catalogue;
use nd_promql::storage::PageStore;
use nd_promql::{Api, Endpoint as Command};

use crate::limits::watched;
use crate::{ApiError, Call, Endpoint, Handler, Reply, Router};

/// Serves one of the commands of [`nd_promql::ROUTES`]. [`Router::promql`] registers one for each.
pub struct Promql<C, P> {
    command: Command,
    api: Arc<Api<C, P>>,
    /// The number of storage tiers that are configured.
    tiers: u32,
}

impl<C: Catalogue, P: PageStore> Promql<C, P> {
    pub fn new(command: Command, api: Arc<Api<C, P>>, tiers: u32) -> Self {
        Self {
            command,
            api,
            tiers,
        }
    }

    /// Answers one request, on this thread.
    pub fn answer(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        let (request, caller) = (call.request, &call.caller);
        let url = &request.url_as_received;
        // `/host/<x>/...` and `/node/<x>/...` read one node, everything else reads all of them
        let one_node = url.starts_with(b"/host/") || url.starts_with(b"/node/");
        let guid = one_node.then(|| caller.host.machine_guid.to_string());
        let query = nd_promql::Request {
            endpoint: self.command,
            method: match request.method {
                Method::Get => nd_promql::Method::Get,
                Method::Post => nd_promql::Method::Post,
                _ => nd_promql::Method::Other,
            },
            url,
            content_type: &request.content_type,
            body: &request.body,
            host: guid.as_deref().map(str::as_bytes),
            tiers: self.tiers,
            timeout: caller
                .control
                .deadline
                .map(|deadline| deadline.saturating_duration_since(Instant::now())),
        };
        let operations = self.api.operations();
        // `None` while the daemon stops
        let Some(operation) = operations.begin(None) else {
            return Err(ApiError::unavailable());
        };
        let id = operation.id();
        let cancel = || {
            if caller.control.cancelled() {
                operations.cancel(id);
            }
        };
        let answer = watched(&caller.control, Some(&cancel), |_| {
            self.api.respond(&operation, &query)
        });
        // the only type that `nd-promql` answers with
        Ok(Reply::new(ContentType::Json, answer.body).code(answer.status))
    }
}

/// The path in the table that leads to a command.
fn endpoint(command: Command) -> Endpoint {
    match command {
        Command::Query => Endpoint::PromqlQuery,
        Command::QueryRange => Endpoint::PromqlQueryRange,
        Command::Labels => Endpoint::PromqlLabels,
        Command::LabelValues => Endpoint::PromqlLabelValues,
        Command::Series => Endpoint::PromqlSeries,
        Command::Metadata => Endpoint::PromqlMetadata,
    }
}

impl Router {
    /// Serves every command of `nd-promql`. The daemon keeps `api`, to shut it down.
    pub fn promql<C, P>(mut self, api: &Arc<Api<C, P>>, tiers: u32) -> Self
    where
        C: Catalogue + Send + Sync + 'static,
        P: PageStore + Send + Sync + 'static,
    {
        for (_, command) in nd_promql::ROUTES {
            self = self.on(endpoint(command), Promql::new(command, api.clone(), tiers));
        }
        self
    }
}

impl<C, P> Handler for Promql<C, P>
where
    C: Catalogue + Send + Sync + 'static,
    P: PageStore + Send + Sync + 'static,
{
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        self.answer(call)
    }
}
