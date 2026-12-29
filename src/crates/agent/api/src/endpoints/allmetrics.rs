// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/allmetrics`: the latest values for shell scripts, as JSON and for Prometheus, served by `nd-exporting`.
//! C: `web_client_api_request_v1_allmetrics()`.

use std::sync::Arc;

use nd_exporting::{AllMetrics, ContentType as Format, Host, PullRequest, Source};
use nd_http::ContentType;
use uuid::Uuid;

use crate::transactions::now;
use crate::{ApiError, Call, Caller, Operation, Reply};

pub struct AllMetricsEndpoint<S> {
    /// It remembers when each server last asked, so there is one for the daemon.
    pub metrics: AllMetrics,
    pub source: Arc<S>,
}

impl<S: Source> Operation for AllMetricsEndpoint<S> {
    /// The parameters, in order: `nd-exporting` reads them.
    type Request = Vec<(String, String)>;

    fn parse(&self, call: &Call<'_>) -> Result<Self::Request, ApiError> {
        let pairs = call.params.iter();
        Ok(pairs
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect())
    }

    fn run(&self, caller: &Caller<'_>, params: &Self::Request) -> Result<Reply, ApiError> {
        let guid = caller.host.machine_guid;
        let host = self
            .source
            .hosts()
            .into_iter()
            .find(|host| Uuid::try_parse(host.info().machine_guid) == Ok(guid));
        let Some(host) = host else {
            return Err(ApiError::not_found("Host not found"));
        };
        let params: Vec<(&str, &str)> = params
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let answer = self.metrics.answer(
            &*self.source,
            &host,
            PullRequest {
                params: &params,
                client_ip: caller.client_ip,
                now_us: now(),
            },
        );
        let content_type = match answer.content_type {
            Format::Text => ContentType::TextPlain,
            Format::Json => ContentType::Json,
            Format::Prometheus => ContentType::Prometheus,
        };
        Ok(Reply::new(content_type, answer.body).code(answer.status))
    }
}
