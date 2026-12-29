// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/rules` and `/api/v1/alerts`: the rules of `alerts.d` and their alerts, as Prometheus says them. C:
//! `alert-rules.c`.

use std::sync::Arc;

use nd_alerts::{Alerts, Daemon, Endpoint};
use nd_http::ContentType;

use crate::{ApiError, Call, Handler, Reply, Watch};

/// Who answers: [`Alerts`].
pub trait RuleAnswers: Send + Sync + 'static {
    /// The status and the JSON. `node`: only the alerts of the node with this GUID. `query`: as in the URL.
    fn respond(&self, endpoint: Endpoint, node: Option<&str>, query: &str) -> (u16, String);
}

impl<D> RuleAnswers for Alerts<D>
where
    D: Daemon + 'static,
    Alerts<D>: Send + Sync,
{
    fn respond(&self, endpoint: Endpoint, node: Option<&str>, query: &str) -> (u16, String) {
        Alerts::respond(self, endpoint, node, query)
    }
}

pub(super) struct Rules {
    pub command: Endpoint,
    pub rules: Arc<dyn RuleAnswers>,
}

impl Handler for Rules {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        let url = &call.request.url_as_received;
        // all nodes, unless the path names one
        let one_node = url.starts_with(b"/host/") || url.starts_with(b"/node/");
        let guid = one_node.then(|| call.caller.host.machine_guid.to_string());
        let query = url.splitn(2, |c| *c == b'?').nth(1).unwrap_or_default();
        let query = String::from_utf8_lossy(query);
        let (status, body) = self.rules.respond(self.command, guid.as_deref(), &query);
        // the node is in the path and the parameters are decoded by who reads them
        // the rules make the text before anybody can count it
        let watch = Watch::new(&call.caller);
        watch.besides(body.len());
        watch.finish(Reply::new(ContentType::Json, body).code(status))
    }
}
