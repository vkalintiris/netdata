//! `LogsOpsHandler`: the operations of the `otel-logs` Function, reached
//! when the request carries `op` (see `super::route`).
//!
//! Every request is parsed and validated whole before anything runs, so a
//! refusal (HTTP 400 with `{"error": {"code", "message", "at"}}`) never
//! follows work. Then a call is admitted (`super::admission`) and runs.
//! `fields` is complete; `rows`, `stats`, `suggest` and `record` answer
//! "not implemented" after their validation, until their steps fill them.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use netdata_plugin_protocol::FunctionDeclaration;
use otel_bridge::function::{FunctionCallContext, FunctionHandler};
use otel_logs_identity::ServiceStream;

use super::admission::{Admission, RETRY_AFTER_MS};
use super::fileset::{FileSets, Opened, RemotePolicy, StreamFilter, UnreadReason, WindowFiles};
use super::wire::{
    BusyAnswer, BusyStatus, Covered, FieldInfo, FieldsAnswer, FieldsRequest, Issue, NEXT_VERSION,
    Next, Op, OpRequest, OpResponse, RemainingWire, Status, class_word, kind_word, parse_request,
    tenant_id,
};

/// The wall time a bounded call aims at (design 2.2): what a continuation's
/// file count is judged against.
pub(crate) const CALL_BUDGET: Duration = Duration::from_millis(1_500);

/// The files the first `fields` call of a question takes. Reading a file's
/// metadata costs little; the pace of the first call sets the rest.
const FIELDS_FIRST_FILES: usize = 1_024;

/// The most files a continuation asks one call to take.
pub(crate) const MAX_FILES_PER_CALL: usize = 65_536;

pub(crate) struct LogsOpsHandler {
    file_sets: FileSets,
    admission: Admission,
    /// The ingest's acceptance age: records may still arrive for times up
    /// to this long ago.
    ingest_max_age: Duration,
}

impl LogsOpsHandler {
    pub(crate) fn new(file_sets: FileSets, ingest_max_age: Duration) -> Self {
        Self {
            file_sets,
            admission: Admission::new(),
            ingest_max_age,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_admission(mut self, admission: Admission) -> Self {
        self.admission = admission;
        self
    }

    /// The instant before which no record can still arrive.
    fn settled_before(&self) -> u32 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let settled = now.saturating_sub(self.ingest_max_age.as_secs());
        u32::try_from(settled).unwrap_or(u32::MAX)
    }

    async fn fields(
        &self,
        ctx: &FunctionCallContext,
        request: FieldsRequest,
    ) -> netdata_plugin_error::Result<OpResponse> {
        let started = Instant::now();
        let Some(_permit) = self.admission.admit(Op::Fields).await else {
            return Ok(busy());
        };

        let tenant = tenant_id(request.tenant.as_deref());
        let (window, files) = match &request.next {
            Some(next) => (next.window(&request.window), next.files),
            None => (request.window.clone(), FIELDS_FIRST_FILES),
        };
        let streams = StreamFilter::from_conditions(&request.conditions);
        let set = self
            .file_sets
            .describe(&tenant, window.clone(), &streams)
            .await
            .map_err(handler_error)?;
        let selection = sfsq::logs::select_newest(&set.files, window, files);
        // Nothing in remote storage is fetched for `fields`.
        let opened = self
            .file_sets
            .open(
                &set,
                &selection.taken,
                RemotePolicy::Skip,
                &ctx.cancellation,
            )
            .await
            .map_err(handler_error)?;

        ctx.progress.set_total(opened.files.len());
        let done = ctx.progress.done_counter();
        let Opened {
            files: readable,
            unread,
            pins: _pins,
        } = opened;
        let file_streams: Vec<ServiceStream> = readable
            .iter()
            .map(|(i, _)| set.streams[*i].clone())
            .collect();
        let read = tokio::task::spawn_blocking(move || {
            let mut tally = Tally::default();
            for ((i, source), stream) in readable.iter().zip(file_streams) {
                match sfsq::logs::read_fields(source) {
                    Ok(fields) => tally.add(stream, &fields),
                    Err(e) => tally.failed.push((*i, e.to_string())),
                }
                done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            tally
        })
        .await
        .map_err(|e| handler_error(format!("the fields task failed: {e}")))?;

        let mut issues = file_issues(&set, &selection, &request.window, &unread, &read.failed);
        let complete = selection.complete(&request.window);
        if !complete {
            issues.push(Issue::Budget {
                detail: "the walk stopped at its budget; `next` continues it".to_string(),
            });
        }
        let next_files = sfsq::logs::files_for_budget(
            selection.taken.len(),
            started.elapsed(),
            CALL_BUDGET,
            MAX_FILES_PER_CALL,
        );
        let status = CallStatus {
            op: Op::Fields,
            fingerprint: request.fingerprint(),
            window: &request.window,
            selection: &selection,
            next_files,
            settled_before: self.settled_before(),
            searched: Vec::new(),
            issues,
            took: started.elapsed(),
        }
        .build();

        let (fields, matched, truncated) = read.fields(request.term.as_deref(), request.limit);
        Ok(OpResponse::Fields(FieldsAnswer {
            fields,
            services: read.services.len(),
            matched,
            truncated,
            status,
        }))
    }
}

/// The answer to a call that was not admitted.
fn busy() -> OpResponse {
    OpResponse::Busy(BusyAnswer {
        status: BusyStatus {
            busy: true,
            retry_after_ms: RETRY_AFTER_MS,
        },
    })
}

fn handler_error(e: impl std::fmt::Display) -> netdata_plugin_error::NetdataPluginError {
    netdata_plugin_error::NetdataPluginError::FunctionHandler {
        message: format!("otel-logs: {e}"),
    }
}

fn not_implemented(op: Op) -> netdata_plugin_error::NetdataPluginError {
    handler_error(format!(
        "the `{}` operation is not implemented yet; the request is valid",
        op.name()
    ))
}

/// What the `status` of a bounded call is built from; the later operations
/// build theirs with it too.
pub(crate) struct CallStatus<'a> {
    pub(crate) op: Op,
    /// The fingerprint the request's continuation is checked against.
    pub(crate) fingerprint: String,
    /// The question's whole window, not the call's part.
    pub(crate) window: &'a Range<u32>,
    pub(crate) selection: &'a sfsq::logs::Selection,
    /// How many files the next call takes
    /// ([`sfsq::logs::files_for_budget`]).
    pub(crate) next_files: usize,
    pub(crate) settled_before: u32,
    pub(crate) searched: Vec<String>,
    pub(crate) issues: Vec<Issue>,
    pub(crate) took: Duration,
}

impl CallStatus<'_> {
    pub(crate) fn build(self) -> Status {
        let complete = self.selection.complete(self.window);
        let next = (!complete).then(|| Next {
            v: NEXT_VERSION,
            op: self.op.name().to_string(),
            query: self.fingerprint,
            before: self.selection.covered.start,
            files: self.next_files,
        });
        Status {
            complete,
            covered: Covered {
                after: self.selection.covered.start,
                before: self.selection.covered.end,
            },
            next,
            remaining: RemainingWire {
                files: self.selection.remaining.files,
                bytes: self.selection.remaining.bytes,
            },
            settled_before: self.settled_before,
            searched: self.searched,
            issues: self.issues,
            took_ms: u64::try_from(self.took.as_millis()).unwrap_or(u64::MAX),
        }
    }
}

/// The issues about the files of one call: each file reported only by its
/// home call (`Selection::home`), so that a question reports it once; the
/// unreadable catalogs by the call that starts the question (its part ends
/// at the window's end).
pub(crate) fn file_issues(
    set: &WindowFiles,
    selection: &sfsq::logs::Selection,
    window: &Range<u32>,
    unread: &[super::fileset::Unread],
    failed: &[(usize, String)],
) -> Vec<Issue> {
    let homes: HashSet<usize> = selection
        .taken
        .iter()
        .zip(selection.home(&set.files, window))
        .filter_map(|(&i, home)| home.then_some(i))
        .collect();

    let mut source_failed: Vec<&str> = Vec::new();
    let mut remote_unavailable: Vec<&str> = Vec::new();
    for u in unread {
        if !homes.contains(&u.file) {
            continue;
        }
        match &u.reason {
            UnreadReason::Failed(reason) => source_failed.push(reason),
            UnreadReason::RemoteUnavailable(reason) => remote_unavailable.push(reason),
        }
    }
    for (i, reason) in failed {
        if homes.contains(i) {
            source_failed.push(reason);
        }
    }

    let mut issues = Vec::new();
    if let Some(first) = source_failed.first() {
        issues.push(Issue::SourceFailed {
            files: source_failed.len() as u64,
            detail: summary(first, source_failed.len()),
        });
    }
    let starts_question = selection.covered.end == window.end;
    let catalogs = if starts_question {
        set.unreadable_catalogs
    } else {
        0
    };
    if catalogs > 0 {
        issues.push(Issue::RemoteUnavailable {
            files: 0,
            detail: format!(
                "{catalogs} catalog(s) of remote files could not be read; the files they list are unknown"
            ),
        });
    }
    if let Some(first) = remote_unavailable.first() {
        issues.push(Issue::RemoteUnavailable {
            files: remote_unavailable.len() as u64,
            detail: summary(first, remote_unavailable.len()),
        });
    }
    issues
}

/// The first reason of several, and how many more there are.
fn summary(first: &str, count: usize) -> String {
    match count {
        0 | 1 => first.to_string(),
        n => format!("{first} (and {} more)", n - 1),
    }
}

/// What the files of a `fields` call hold, by name.
#[derive(Default)]
struct Tally {
    by_name: HashMap<String, NameTally>,
    /// The services of the files read, numbered.
    services: HashMap<ServiceStream, usize>,
    /// Files whose metadata could not be read, by index of description.
    failed: Vec<(usize, String)>,
}

struct NameTally {
    tier: sfst::FieldTier,
    kinds: sfst::ValueKinds,
    services: HashSet<usize>,
}

impl Tally {
    fn add(&mut self, stream: ServiceStream, fields: &[sfsq::logs::FileField]) {
        let next = self.services.len();
        let service = *self.services.entry(stream).or_insert(next);
        for field in fields {
            let tally = self
                .by_name
                .entry(field.name.clone())
                .or_insert_with(|| NameTally {
                    tier: field.tier,
                    kinds: sfst::ValueKinds::default(),
                    services: HashSet::new(),
                });
            tally.tier = tally.tier.max(field.tier);
            tally.kinds = tally.kinds.union(field.kinds);
            tally.services.insert(service);
        }
    }

    /// The names matching `term` (a lower-case substring of the path, which
    /// ends with the short name), most services first, cut at `limit`; with
    /// how many matched and whether the list was cut.
    fn fields(&self, term: Option<&str>, limit: usize) -> (Vec<FieldInfo>, usize, bool) {
        let mut out = Vec::new();
        for (key, tally) in &self.by_name {
            if let Some(term) = term
                && !key.to_lowercase().contains(term)
            {
                continue;
            }
            let mut kinds = Vec::new();
            for kind in tally.kinds.iter() {
                kinds.push(kind_word(kind));
            }
            out.push(FieldInfo {
                key: key.clone(),
                kinds,
                class: class_word(tally.tier),
                services: tally.services.len(),
            });
        }
        out.sort_by(|a, b| b.services.cmp(&a.services).then_with(|| a.key.cmp(&b.key)));
        let matched = out.len();
        out.truncate(limit);
        (out, matched, matched > limit)
    }
}

#[async_trait]
impl FunctionHandler for LogsOpsHandler {
    type Request = serde_json::Value;
    type Response = OpResponse;

    async fn on_call(
        &self,
        ctx: FunctionCallContext,
        request: Self::Request,
    ) -> netdata_plugin_error::Result<Self::Response> {
        let request = parse_request(&request).map_err(|e| e.into_plugin_error())?;
        match request {
            OpRequest::Fields(request) => self.fields(&ctx, request).await,
            OpRequest::Rows(_) => Err(not_implemented(Op::Rows)),
            OpRequest::Stats(_) => Err(not_implemented(Op::Stats)),
            OpRequest::Suggest(_) => Err(not_implemented(Op::Suggest)),
            OpRequest::Record(_) => Err(not_implemented(Op::Record)),
        }
    }

    /// Never advertised: the operations are reached through the
    /// `otel-logs` declaration of the existing request (`super::route`).
    fn declaration(&self) -> FunctionDeclaration {
        FunctionDeclaration::new("otel-logs", "Query OpenTelemetry logs")
    }
}
