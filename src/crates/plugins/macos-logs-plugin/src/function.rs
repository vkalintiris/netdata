// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `macos-logs`.

use std::time::{SystemTime, UNIX_EPOCH};

use logs_query::{Answer, Control, LogsFunction, Request, Words, help_text, parse_words, run};
use serde_json::Value;

use crate::{
    columns::{Column, FACETS, FIELDS, Look},
    ending::Calls,
    known::KnownValues,
    log_store::LogStore,
    query::{Query, SOURCE_GROUPS},
};

pub const NAME: &str = "macos-logs";
pub const HELP: &str = "View, search and analyze macOS unified logs.";
pub const TIMEOUT_SECONDS: u32 = 60;
/// Calls at the same time; more wait for their turn.
pub const WORKERS: usize = 2;

const HELP_OF_SLICE: &str = "      When it is turned on, the log store of the system applies the filters that it can.\n      \
     This is much faster, and the facets count only the rows that pass them.\n      \
     When it is off, all filtering is done by the plugin.\n";

pub struct MacosLogs<S> {
    pub(crate) store: S,
    pub(crate) calls: Calls,
    known: KnownValues,
    logs: LogsFunction,
}

/// What a call ends with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    /// As of HTTP.
    pub status: u16,
    /// A help text, and not JSON.
    pub is_text: bool,
    /// Seconds since 1970. Zero when it is good only once.
    pub expires: u64,
    pub body: Vec<u8>,
}

impl<S: LogStore> MacosLogs<S> {
    pub fn new(store: S) -> Self {
        Self {
            store,
            calls: Calls::default(),
            known: KnownValues::default(),
            logs: logs_function(),
        }
    }

    /// Answers a request that comes as JSON, or else as words.
    pub fn answer(
        &self,
        words: &[String],
        payload: Option<&[u8]>,
        control: &mut Control<'_>,
    ) -> Response {
        let _running = self.calls.enter();
        if self.store.is_worn_out() {
            let message = "The plugin of the macOS logs starts again. Try again in a few seconds.";
            return response(&Answer::error(503, message));
        }
        let request = match payload {
            Some(payload) => match serde_json::from_slice(payload) {
                Ok(request) => request,
                Err(error) => {
                    let message = format!("cannot parse the payload: {error}");
                    return response(&Answer::error(400, &message));
                }
            },
            None => match parse_words(words) {
                Words::Request(request) => request,
                Words::Help => {
                    let text = help_text("macos-logs.plugin", NAME, HELP, Some(HELP_OF_SLICE));
                    return Response {
                        status: 200,
                        is_text: true,
                        expires: now_usec() / 1_000_000 + 3600,
                        body: text.into_bytes(),
                    };
                }
            },
        };
        response(&self.query(&request, now_usec(), control))
    }

    fn query(&self, request: &Value, now_usec: u64, control: &mut Control<'_>) -> Answer {
        let query = Query {
            store: &self.store,
            known: &self.known,
            now_usec,
        };
        // `run` says what is wrong with a request
        let is_sliced = Request::parse(request, &self.logs).is_ok_and(|request| request.slice);
        run(&self.logs, &Look { is_sliced }, &query, request, control)
    }
}

fn now_usec() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_micros() as u64)
}

fn response(answer: &Answer) -> Response {
    let body = serde_json::to_vec(answer).unwrap_or_else(|error| {
        tracing::error!("cannot write the answer of a query: {error}");
        br#"{"status":500,"errorMessage":"The query failed."}"#.to_vec()
    });
    Response {
        status: answer.status().try_into().unwrap_or(500),
        is_text: false,
        expires: answer.expires().unwrap_or(0),
        body,
    }
}

fn logs_function() -> LogsFunction {
    let name = |column: &Column| column.name().to_owned();
    LogsFunction {
        help: HELP.to_owned(),
        source_selector_name: "macOS Log Sources".to_owned(),
        source_selector_help: "Select the logs source to query".to_owned(),
        source_noun: ("log", "logs"),
        source_groups: SOURCE_GROUPS,
        default_facets: FACETS.iter().map(name).collect(),
        default_columns: FIELDS
            .iter()
            .filter(|field| field.name != Column::LevelId.name())
            .map(|field| field.name.to_owned())
            .collect(),
        default_histogram: Some(name(&Column::Level)),
        has_slice: true,
        filter_value: |_, value| value.as_bytes().to_vec(),
        // one that does not exist is a column without values
        check_field: |_| Ok(()),
        unreadable: "failed to open macOS unified log store",
    }
}

#[cfg(test)]
mod tests;
