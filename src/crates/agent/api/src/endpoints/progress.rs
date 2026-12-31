// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v2/progress`: how far a request is that somebody waits for.

use std::sync::Arc;

use nd_text::{JsonOptions, JsonWriter};
use uuid::Uuid;

use crate::params::uuid;
use crate::transactions::Transactions;
use crate::{ApiError, Call, Caller, Operation, Reply};

pub struct ProgressEndpoint {
    pub transactions: Arc<Transactions>,
    /// Tells the functions that somebody waits, so that the one that runs reports and gets more time.
    pub ask_function: Box<dyn Fn(Uuid) + Send + Sync>,
}

fn refusal(code: u16, message: &str) -> Reply {
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    json.member_add_uint64("status", code.into());
    json.member_add_string("message", message);
    Reply::json(json.finalize()).code(code)
}

impl Operation for ProgressEndpoint {
    type Request = Option<Uuid>;

    fn parse(&self, call: &Call<'_>) -> Result<Option<Uuid>, ApiError> {
        Ok(call.params.get("transaction").and_then(uuid))
    }

    fn run(&self, _: &Caller<'_>, id: &Option<Uuid>) -> Result<Reply, ApiError> {
        let Some(id) = *id else {
            return Ok(refusal(400, "No transaction given"));
        };
        (self.ask_function)(id);
        let Some(t) = self.transactions.get(id) else {
            return Ok(refusal(404, "Transaction not found"));
        };
        let mut json = JsonWriter::new(JsonOptions::MINIFY);
        json.member_add_uint64("status", 200);
        json.member_add_uint64("started_ut", t.started);
        if let Some(finished) = t.finished {
            json.member_add_uint64("finished_ut", finished.at);
            json.member_add_double("progress", 100.0);
            json.member_add_uint64("age_ut", finished.at.saturating_sub(t.started));
        } else {
            let now = nd_base::now_us();
            json.member_add_uint64("now_ut", now);
            json.member_add_uint64("age_ut", now.saturating_sub(t.started));
            if t.all > 0 {
                json.member_add_double("progress", t.done as f64 * 100.0 / t.all as f64);
            } else {
                json.member_add_uint64("working", t.done);
            }
        }
        Ok(Reply::json(json.finalize()))
    }
}
