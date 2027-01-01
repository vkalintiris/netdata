// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `windows-events`.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use logs_query::{Control, LogsFunction, Words, help_text, parse_words, run};
use nd_plugin::{Answer, Call, Function, Functions};
use serde_json::Value;

use crate::{
    accounts::Accounts,
    channels::{Channels, GROUPS},
    columns::{Column, FACETS, FIELDS, Look},
    event_log::EventLog,
    publishers::Publishers,
    query::Query,
};

const NAME: &str = "windows-events";
const HELP: &str =
    "Provides full access to Windows Event logs with search, filtering, and analysis capabilities.";
const TIMEOUT_SECONDS: u32 = 600;
/// Calls at the same time; more wait for their turn.
const WORKERS: usize = 5;
/// How long a call waits for the channels, when none are known yet.
const PATIENCE: Duration = Duration::from_secs(60);
/// At most so much of the time of a call is kept for the messages of the page, and for writing the answer.
const TO_WRITE: Duration = Duration::from_secs(3);

pub struct WindowsEvents<L> {
    event_log: Arc<L>,
    channels: Channels<L>,
    accounts: Accounts,
    publishers: Publishers,
    logs: LogsFunction,
}

impl<L: EventLog> WindowsEvents<L> {
    pub fn new(event_log: L) -> Self {
        let event_log = Arc::new(event_log);
        Self {
            channels: Channels::new(event_log.clone()),
            accounts: Accounts::new(event_log.clone()),
            publishers: Publishers::default(),
            event_log,
            logs: logs_function(),
        }
    }

    pub fn functions(self: Arc<Self>) -> Functions {
        let answer = move |call: &Call| self.answer(call);
        let function = Function::new(NAME, HELP, answer);
        Functions {
            all: vec![function.tags("logs").timeout(TIMEOUT_SECONDS)],
            workers: WORKERS,
        }
    }

    /// The newest events of all channels, for somebody who looks why there are none.
    pub fn sample(&self) -> String {
        let arguments = [
            "after:-8640000",
            "before:0",
            "last:200",
            "__logs_sources:All",
        ];
        let mut answer = self.answer(&Call::of(NAME, &arguments, None));
        answer.body.push(b'\n');
        String::from_utf8_lossy(&answer.body).into_owned()
    }

    pub fn answer(&self, call: &Call) -> Answer {
        let request = match &call.payload {
            Some(payload) => match serde_json::from_slice(payload) {
                Ok(request) => request,
                Err(error) => {
                    return Answer::error(400, &format!("cannot parse the payload: {error}"));
                }
            },
            None => match parse_words(&call.arguments) {
                Words::Request(request) => request,
                Words::Help => {
                    return Answer {
                        format: "text/plain",
                        ..Answer::json(help_text("windows-events.plugin", NAME, HELP, None), 3600)
                    };
                }
            },
        };
        self.query(call, &request)
    }

    fn query(&self, call: &Call, request: &Value) -> Answer {
        let time_left = || call.deadline().saturating_duration_since(Instant::now());
        let Some(channels) = self.channels.get(PATIENCE.min(time_left() / 2)) else {
            return Answer::error(503, "The channels of events are not known yet, try again.");
        };
        let to_write = TO_WRITE.min(time_left() / 10);
        let deadline = || {
            let deadline = call.deadline();
            deadline.checked_sub(to_write).unwrap_or(deadline)
        };
        let is_cancelled = || call.is_over();
        let mut on_progress = |done, all| call.progress(done, all);
        let mut control = Control::new(&deadline, &is_cancelled, &mut on_progress);
        let query = Query::new(&*self.event_log, &self.publishers, &self.accounts, channels)
            .for_request(request);
        let answer = run(&self.logs, &Look, &query, request, &mut control);
        match serde_json::to_vec(&answer) {
            Ok(body) => Answer {
                status: answer.status().try_into().unwrap_or(500),
                expires: answer.expires().unwrap_or(0),
                ..Answer::json(body, 0)
            },
            Err(error) => {
                tracing::error!("cannot write the answer of a query: {error}");
                Answer::error(500, "The query failed.")
            }
        }
    }
}

fn logs_function() -> LogsFunction {
    let names = |columns: &[Column]| columns.iter().map(|one| one.name().to_owned()).collect();
    LogsFunction {
        help: HELP.to_owned(),
        source_selector_name: "Event Channels".to_owned(),
        source_selector_help: "Select the logs source to query".to_owned(),
        source_noun: ("channel", "channels"),
        source_groups: GROUPS,
        default_facets: names(FACETS),
        default_columns: FIELDS
            .iter()
            .take(Column::Texts as usize)
            .map(|field| field.name.to_owned())
            .collect(),
        default_histogram: Some(Column::Level.name().to_owned()),
        has_slice: false,
        filter_value: |_, value| value.as_bytes().to_vec(),
        // one that does not exist is a column without values
        check_field: |_| Ok(()),
        unreadable: "The event log cannot be read.",
    }
}

#[cfg(test)]
mod tests;
