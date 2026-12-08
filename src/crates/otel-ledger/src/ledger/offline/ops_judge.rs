//! The questions of the operations' reference corpus, walked call after
//! call with each answer's `next`, every answer recorded with the members
//! that depend on the clock or the machine masked.
//!
//! A question file is a request body, or `{"pages": N, "request": <body>}`:
//! at most N calls, each the same body plus the previous answer's `next`
//! (0: until the question is complete, or a `search` answer hands over with
//! `then`: the walk does not follow its two continuations). A body with `op`
//! goes to the operations; a body without it is the existing request,
//! answered once and recorded as it is. A refusal (HTTP 400) is recorded as
//! its body.
//!
//! Masked to 0 in every answer's `status`:
//!
//! - `took_ms`: the clock;
//! - `settled_before`: now minus the ingest's acceptance age;
//! - `next.files`: judged from the call's pace (the walk continues with the
//!   unmasked `next`), and the same member of the two continuations of a
//!   `search` answer's `then`;
//! - `remaining.bytes`: the files' sizes on disk, which differ between two
//!   layouts of the same data.
//!
//! Under [`super::LogsJudge::with_fixed_budgets`] nothing else depends on
//! the pace: a `rows` page stops only when it is full or its window is read,
//! and a `stats` or `suggest` question is one call.

use std::time::{Duration, Instant};

use otel_bridge::function::{FunctionCallContext, FunctionHandler, ProgressState};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::LogsJudge;

/// A walk longer than this is a bug of the walk.
const MAX_CALLS: usize = 100_000;

/// One question of the corpus.
#[derive(Debug, Clone)]
pub struct Question {
    /// The most calls to make; 0 means until the question is complete.
    pub pages: usize,
    pub request: Value,
}

impl Question {
    pub fn parse(bytes: &[u8]) -> anyhow::Result<Self> {
        let v: Value = serde_json::from_slice(bytes)?;
        if let Some(request) = v.get("request") {
            let pages = match v.get("pages") {
                Some(pages) => pages
                    .as_u64()
                    .ok_or_else(|| anyhow::anyhow!("`pages` is not a number"))?
                    as usize,
                None => 1,
            };
            for key in v.as_object().into_iter().flatten().map(|(k, _)| k) {
                anyhow::ensure!(
                    key == "request" || key == "pages",
                    "unknown member `{key}` of a question"
                );
            }
            return Ok(Self {
                pages,
                request: request.clone(),
            });
        }
        Ok(Self {
            pages: 1,
            request: v,
        })
    }

    /// A body of the operations, not the existing request.
    pub fn is_op(&self) -> bool {
        self.request.get("op").is_some()
    }
}

/// One call of a walk.
#[derive(Debug, Clone)]
pub struct Call {
    /// The answer as recorded: masked JSON, or the existing request's bytes.
    pub bytes: Vec<u8>,
    pub wall: Duration,
    /// The answer, unmasked (`Null` for the existing request).
    pub answer: Value,
    /// The files the call handed to its readers (the handler's progress);
    /// for the existing request, the sources its engine scanned.
    pub files: usize,
    /// The question ended with this call: complete, refused, or one call.
    pub last: bool,
}

/// Set the members that depend on the clock or the machine to 0.
pub fn mask(answer: &mut Value) {
    let Some(status) = answer.get_mut("status").and_then(Value::as_object_mut) else {
        return;
    };
    for key in ["took_ms", "settled_before"] {
        if let Some(v) = status.get_mut(key) {
            *v = json!(0);
        }
    }
    if let Some(v) = status.get_mut("next").and_then(|n| n.get_mut("files")) {
        *v = json!(0);
    }
    if let Some(v) = status.get_mut("remaining").and_then(|r| r.get_mut("bytes")) {
        *v = json!(0);
    }
    for op in ["rows", "stats"] {
        if let Some(v) = answer.get_mut("then").and_then(|t| t[op].get_mut("files")) {
            *v = json!(0);
        }
    }
}

fn ctx(progress: &ProgressState) -> FunctionCallContext {
    FunctionCallContext::new(
        "ops-judge".to_string(),
        progress.clone(),
        CancellationToken::new(),
    )
}

/// Walk `question`, handing each call to `each`; returns the calls made.
pub async fn walk(
    judge: &LogsJudge,
    question: &Question,
    mut each: impl FnMut(&Call),
) -> anyhow::Result<usize> {
    if !question.is_op() {
        let payload = serde_json::to_vec(&question.request)?;
        let start = Instant::now();
        let answer = judge.answer(&payload).await?;
        each(&Call {
            bytes: answer.bytes,
            wall: start.elapsed(),
            answer: Value::Null,
            files: answer.sources,
            last: true,
        });
        return Ok(1);
    }

    let cap = if question.pages == 0 {
        MAX_CALLS
    } else {
        question.pages
    };
    let mut next: Option<Value> = None;
    let mut calls = 0;
    loop {
        let mut body = question.request.clone();
        if let Some(next) = &next {
            body["next"] = next.clone();
        }
        let progress = ProgressState::new();
        let start = Instant::now();
        let result = judge.ops.on_call(ctx(&progress), body).await;
        let wall = start.elapsed();
        let (files, _) = progress.load();
        calls += 1;
        let answer = match result {
            Ok(response) => serde_json::to_value(response)?,
            Err(netdata_plugin_error::NetdataPluginError::BadRequestJson { body }) => {
                each(&Call {
                    bytes: body.into_bytes(),
                    wall,
                    answer: Value::Null,
                    files,
                    last: true,
                });
                return Ok(calls);
            }
            Err(e) => anyhow::bail!("call {calls}: {e}"),
        };
        let status = &answer["status"];
        anyhow::ensure!(
            status["busy"] != true,
            "call {calls} was answered busy; calls are made one at a time"
        );
        // `record` has no status: one call. A `search` answer with `then`
        // ends its series: `rows` and `stats` go on from there.
        let complete =
            !status.is_object() || status["complete"] == true || answer.get("then").is_some();
        let last = complete || calls >= cap;
        let following = status["next"].clone();
        let mut masked = answer.clone();
        mask(&mut masked);
        each(&Call {
            bytes: serde_json::to_vec(&masked)?,
            wall,
            answer,
            files,
            last,
        });
        if last {
            return Ok(calls);
        }
        anyhow::ensure!(
            following.is_object(),
            "call {calls}: an incomplete answer without `next`"
        );
        // The same place twice would ask the same part again (`files` aside,
        // which follows the pace).
        let place = |n: &Value| {
            let mut n = n.clone();
            n["files"] = json!(0);
            n
        };
        anyhow::ensure!(
            next.as_ref().map(place) != Some(place(&following)),
            "call {calls}: the walk did not move ({following})"
        );
        next = Some(following);
    }
}
