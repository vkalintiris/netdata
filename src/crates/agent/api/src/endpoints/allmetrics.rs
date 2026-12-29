// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/allmetrics`: the latest values for shell scripts, as JSON and for Prometheus, served by `nd-exporting`.
//! C: `web_client_api_request_v1_allmetrics()`.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use nd_exporting::{AllMetrics, ContentType as Format, Host, PullRequest, Source};
use nd_http::ContentType;
use uuid::Uuid;

use super::allmetrics_source::{Read, Reading};
use crate::limits::watched;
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
        let request = PullRequest {
            params: &params,
            client_ip: caller.client_ip,
            now_us: now(),
        };
        let reading = Arc::new(Reading::default());
        let source = Read {
            of: self.source.clone(),
            reading: reading.clone(),
        };
        let host = Read {
            of: host,
            reading: reading.clone(),
        };
        let (room, control) = (&caller.room, &caller.control);
        let look = || {
            if !room.grow(reading.bytes()) || control.check().is_err() {
                reading.stop.store(true, Relaxed);
            }
        };
        let answer = watched(control, Some(&look), |_| {
            self.metrics.answer(&source, &host, request)
        });
        if reading.stop.load(Relaxed) {
            control.check()?;
            return Err(ApiError::busy());
        }
        let content_type = match answer.content_type {
            Format::Text => ContentType::TextPlain,
            Format::Json => ContentType::Json,
            Format::Prometheus => ContentType::Prometheus,
        };
        Ok(Reply::new(content_type, answer.body).code(answer.status))
    }
}
