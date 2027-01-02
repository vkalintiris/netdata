// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-promql/src/http/tests.rs at 5e09cda807.
//! The HTTP API over the in-memory agent: what it writes and what it accepts.

use super::{form::Form, *};
use crate::tests::SETTINGS;
use crate::tests::memory::{Memory, Sample, Value, counter};
use netdata_promql_engine::{
    histogram::{FloatHistogram, Span},
    storage::TimeBounds,
};

mod answers;
mod discovery;
mod memory;
mod requests;
mod text;

struct Stored {
    provider: Memory,
    descriptions: Vec<[&'static str; 4]>,
    /// Cancelled when the statistics ask for the usage.
    stop: Option<Control>,
}

struct Shared<'a>(&'a Memory);

impl Provider for Shared<'_> {
    type Query<'a>
        = <Memory as Provider>::Query<'a>
    where
        Self: 'a;

    fn open<'a>(
        &'a self,
        bounds: TimeBounds,
        control: &'a Control,
    ) -> Result<Self::Query<'a>, StorageError> {
        self.0.open(bounds, control)
    }
}

impl Store for Stored {
    type Provider<'a> = Shared<'a>;

    fn provider(&self, _: Reading) -> Shared<'_> {
        Shared(&self.provider)
    }

    fn describe(
        &self,
        metric: &[u8],
        _: &Control,
        visit: &mut dyn FnMut(Description<'_>),
    ) -> Result<(), StorageError> {
        for [name, kind, help, unit] in &self.descriptions {
            if metric.is_empty() || metric == name.as_bytes() {
                visit(Description {
                    name: name.as_bytes(),
                    kind: kind.as_bytes(),
                    help: help.as_bytes(),
                    unit: unit.as_bytes(),
                });
            }
        }
        Ok(())
    }

    fn usage(&self) -> Usage {
        if let Some(control) = &self.stop {
            control.cancellation.cancel();
        }
        Usage::default()
    }
}

/// `counter_total`, 10 samples from 1 to 10 at the seconds of the same number.
fn stored(series: usize) -> Stored {
    Stored {
        provider: Memory::new(10, series),
        descriptions: Vec::new(),
        stop: None,
    }
}

fn request(url: &str) -> Request<'_> {
    let path = url.split('?').next().unwrap();
    Request {
        endpoint: match path.strip_prefix("/api/v1/").unwrap() {
            "query" => Endpoint::Query,
            "query_range" => Endpoint::QueryRange,
            "labels" => Endpoint::Labels,
            "series" => Endpoint::Series,
            "metadata" => Endpoint::Metadata,
            _ => Endpoint::LabelValues,
        },
        method: Method::Get,
        url: url.as_bytes(),
        content_type: b"",
        body: b"",
        settings: SETTINGS,
        tiers: 3,
    }
}

fn answer_with(store: &Stored, request: &Request<'_>, control: &Control) -> (u32, String) {
    let answer = respond(request, store, control);
    store.provider.assert_closed();
    (answer.code, String::from_utf8(answer.text).unwrap())
}

fn get(store: &Stored, url: &str) -> (u32, String) {
    answer_with(store, &request(url), &Control::default())
}

fn error(kind: &str, message: &str) -> String {
    format!(r#"{{"status":"error","errorType":"{kind}","error":"{message}"}}"#)
}
