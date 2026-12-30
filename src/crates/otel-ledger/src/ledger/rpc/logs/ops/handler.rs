//! `LogsOpsHandler`: the operations of the `otel-logs` Function, reached
//! when the request carries `op` (see `super::route`).
//!
//! Every request is parsed and validated whole before anything runs, so a
//! refusal (HTTP 400 with `{"error": {"code", "message", "at"}}`) never
//! follows work. Then a call is admitted (`super::admission`) and runs.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use netdata_plugin_protocol::FunctionDeclaration;
use otel_bridge::function::{FunctionCallContext, FunctionHandler};
use otel_logs_identity::ServiceStream;

use super::admission::{Admission, Place, RETRY_AFTER_MS};
use super::fileset::{
    FileSets, Opened, RemotePolicy, StreamFilter, Unread, UnreadReason, WindowFiles,
};
use super::pieces::{FILES_AT_ONCE, RemotePieces};
use super::wire::{
    BusyAnswer, BusyStatus, Covered, FIELDS_LIST_BYTES, FIELDS_NAME_MAX_BYTES, FieldInfo,
    FieldsAnswer, FieldsRequest, Issue, MAX_FILES_PER_CALL, NEXT_VERSION, Next, Op, OpRequest,
    OpResponse, RECORD_MAX_BYTES, RecordAnswer, RecordRequest, RemainingWire, RowsAnswer,
    RowsRequest, STATS_BY_VALUES_MAX, STATS_VALUES_MAX, SearchAnswer, SearchRequest, StatsAnswer,
    StatsRequest, Status, SuggestAnswer, SuggestRequest, Then, class_word, fitting, kind_word,
    parse_request,
};

/// The wall time a bounded call aims at (design 2.2): what a continuation's
/// file count is judged against.
pub(crate) const CALL_BUDGET: Duration = Duration::from_millis(1_500);

/// The files the first `fields` call of a question takes. Reading a file's
/// metadata costs little; the pace of the first call sets the rest.
const FIELDS_FIRST_FILES: usize = 1_024;

/// The rounds of the pool a `rows` wave after the first may hold; one over
/// files read by pieces grows on, to [`FILES_AT_ONCE`], since it waits for the
/// store and not for the pool.
const WAVE_ROUNDS: usize = 8;

/// The wall time of a `suggest` call (design 2.6): completion answers while
/// the user types.
const SUGGEST_DEADLINE: Duration = Duration::from_millis(250);

const NS_PER_S: i64 = 1_000_000_000;

pub(crate) struct LogsOpsHandler {
    file_sets: Arc<FileSets>,
    admission: Admission,
    /// The wall time a bounded call aims at: [`CALL_BUDGET`].
    budget: Duration,
    /// The files the first `stats` call of a question takes
    /// ([`sfsq::logs::first_call_files`]).
    stats_first_files: usize,
    /// The wall time of a `suggest` call: [`SUGGEST_DEADLINE`].
    suggest_deadline: Duration,
    /// Tests: a `suggest` deadline that passes inside a file once this many
    /// values were scanned in it.
    suggest_after_values: Option<usize>,
    /// The ingest's acceptance age: records may still arrive for times up
    /// to this long ago.
    ingest_max_age: Duration,
}

impl LogsOpsHandler {
    pub(crate) fn new(file_sets: FileSets, ingest_max_age: Duration) -> Self {
        Self {
            file_sets: Arc::new(file_sets),
            admission: Admission::new(),
            budget: CALL_BUDGET,
            stats_first_files: sfsq::logs::first_call_files(),
            suggest_deadline: SUGGEST_DEADLINE,
            suggest_after_values: None,
            ingest_max_age,
        }
    }

    // Tests set the budgets below, so that a question's parts do not depend
    // on the machine's pace.
    #[cfg(test)]
    pub(crate) fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_stats_first_files(mut self, files: usize) -> Self {
        self.stats_first_files = files;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_first_piece(mut self, bytes: usize) -> Self {
        let sets = Arc::into_inner(self.file_sets).expect("no call runs yet");
        self.file_sets = Arc::new(sets.with_first_piece(bytes));
        self
    }

    #[cfg(test)]
    pub(crate) fn with_suggest_deadline(mut self, deadline: Duration) -> Self {
        self.suggest_deadline = deadline;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_suggest_after_values(mut self, values: usize) -> Self {
        self.suggest_after_values = Some(values);
        self
    }

    #[cfg(test)]
    pub(crate) fn file_sets(&self) -> &FileSets {
        &self.file_sets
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
        let Some(place) = self.admission.admit(Op::Fields).await else {
            return Ok(busy());
        };

        let tenant = file_registry::TenantId::resolve_query(request.tenant.as_deref());
        let (window, files) = match &request.next {
            Some(next) => (next.window(&request.window), next.files),
            None => (request.window.clone(), FIELDS_FIRST_FILES),
        };
        let streams = StreamFilter::from_conditions(&request.conditions);
        let set = self
            .file_sets
            .describe(&tenant, window.clone(), &streams, &ctx.cancellation)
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

        let read_files = opened.files.len();
        ctx.progress.set_total(read_files);
        let done = ctx.progress.done_counter();
        let Opened {
            files: readable,
            unread,
            pins: _pins,
            ..
        } = opened;
        // The services of the files read, numbered.
        let mut services: HashMap<&ServiceStream, usize> = HashMap::new();
        let mut sources = Vec::with_capacity(readable.len());
        for (i, source) in readable {
            let next = services.len();
            let service = *services.entry(&set.streams[i]).or_insert(next);
            sources.push((i, service, source));
        }
        let cancel = ctx.cancellation.clone();
        let held = Arc::clone(&place);
        let mut read = tokio::task::spawn_blocking(move || {
            let _held = held;
            sfsq::logs::tally_fields(sources, &cancel)
        })
        .await
        .map_err(|e| handler_error(format!("the fields task failed: {e}")))?
        .map_err(handler_error)?;
        done.fetch_add(read_files, std::sync::atomic::Ordering::Relaxed);

        let (failed, moved) = self
            .file_sets
            .settle_failures(&set, std::mem::take(&mut read.failed), &ctx.cancellation)
            .await
            .map_err(handler_error)?;
        let mut unread = unread;
        unread.extend(moved);
        let mut issues = file_issues(&set, &selection, &request.window, &unread, &failed);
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

        let (fields, matched, truncated) =
            listed_fields(&read.fields, request.term.as_deref(), request.limit);
        Ok(OpResponse::Fields(FieldsAnswer {
            fields,
            matched,
            truncated,
            status,
        }))
    }
}

impl LogsOpsHandler {
    /// A page of records (design 2.3): the walk of the call's files in the
    /// page's direction, a wave at a time, until the page is full, the window
    /// is read, or the budget is used.
    async fn rows(
        &self,
        ctx: &FunctionCallContext,
        request: RowsRequest,
    ) -> netdata_plugin_error::Result<OpResponse> {
        let started = Instant::now();
        let Some(place) = self.admission.admit(Op::Rows).await else {
            return Ok(busy());
        };
        let streams = StreamFilter::from_conditions(&request.query.filter.conditions);
        let read = self
            .rows_page(ctx, &request, &streams, None, place, started)
            .await?;
        Ok(OpResponse::Rows(RowsAnswer {
            rows: read.built.rows,
            resources: read.built.resources,
            scopes: read.built.scopes,
            status: read.status,
        }))
    }

    /// The page of `request` over the files `streams` leaves, and its
    /// `status` as `rows` states it. With `counts`, the walk is the one of
    /// the default list that also counts the part its page covers
    /// (`search`): `request` is then backward and has no anchor.
    async fn rows_page(
        &self,
        ctx: &FunctionCallContext,
        request: &RowsRequest,
        streams: &StreamFilter,
        counts: Option<sfsq::logs::RowsCounts>,
        place: Place,
        started: Instant,
    ) -> netdata_plugin_error::Result<PageRead> {
        let tenant = file_registry::TenantId::resolve_query(request.query.tenant.as_deref());
        let window = match &request.next {
            Some(next) => next.window(&request.query.window),
            None => request.query.window.clone(),
        };
        let set = Arc::new(
            self.file_sets
                .describe(&tenant, window.clone(), streams, &ctx.cancellation)
                .await
                .map_err(handler_error)?,
        );

        let (direction, anchor) = (request.direction, request.anchor);
        let mut walk = match counts {
            Some(counts) => sfsq::logs::RowsWalk::counting(
                &set.files,
                request.query.plan.clone(),
                window.clone(),
                request.limit,
                counts,
            ),
            None => sfsq::logs::RowsWalk::new(
                &set.files,
                sfsq::logs::RowsQuery {
                    plan: request.query.plan.clone(),
                    window: window.clone(),
                    direction,
                    anchor,
                    after: request.next.as_ref().and_then(Next::at_id),
                    limit: request.limit,
                },
            ),
        };
        let remote = remote_policy(&request.query.plan);
        let pieces = RemotePieces::new(&self.file_sets, &set, &ctx.cancellation);
        walk = walk.with_pieces(Arc::clone(&pieces) as _);
        ctx.progress.set_total(walk.len());
        let done = ctx.progress.done_counter();

        // Every call moves the question on, or a crowded second would be asked
        // again forever: until the files of the walk's leading second are
        // read the budget does not end the call. After that no wave starts once
        // the budget is used, and inside a wave no file starts after it.
        let deadline = started + self.budget;
        let wave_size = sfsq::logs::worker_threads();
        let mut unread_all = Vec::new();
        let mut wave_max = wave_size;
        let largest_wave = match remote == RemotePolicy::Pieces && set.any_remote() {
            true => FILES_AT_ONCE.max(wave_size * WAVE_ROUNDS),
            false => wave_size * WAVE_ROUNDS,
        };
        // The parts of the last wave still to read: the download cache may
        // not hold its remote files together.
        let mut parts: VecDeque<Vec<usize>> = VecDeque::new();
        loop {
            let bounded = walk.leading_read();
            if bounded && Instant::now() >= deadline {
                break;
            }
            // The first wave is one round of the pool, so a page that a few
            // files fill opens no more. Later waves may hold several rounds:
            // their files are read in walk order, each tested against the
            // page's boundary first, and a wave costs a join of the pool.
            if parts.is_empty() {
                let wave = walk.next_wave(wave_max);
                wave_max = (wave_max * WAVE_ROUNDS).min(largest_wave);
                for part in self.file_sets.batches(&set, &wave, remote) {
                    parts.push_back(part.to_vec());
                }
            }
            let part = parts.pop_front().unwrap_or_default();
            if part.is_empty() {
                break;
            }
            // The parts before it may have filled the page: a file beyond it
            // is not downloaded.
            let needed = walk.still_needed(&part);
            if needed.is_empty() {
                done.fetch_add(part.len(), std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            let mut opened = self
                .file_sets
                .open(&set, &needed, pieces.policy(remote), &ctx.cancellation)
                .await
                .map_err(handler_error)?;
            pieces.serve(&mut opened);
            // A file gone since it was described holds no rows: done.
            let mut unread_files = opened.gone;
            for u in &opened.unread {
                unread_files.push(u.file);
            }
            unread_all.extend(opened.unread);
            let files = opened.files;

            let cancel = ctx.cancellation.clone();
            let wave_deadline = bounded.then_some(deadline);
            let held = Arc::clone(&place);
            let read = tokio::task::spawn_blocking(move || {
                let _held = held;
                let read = walk.read_wave(files, &unread_files, wave_deadline, &cancel);
                (walk, read)
            })
            .await
            .map_err(|e| handler_error(format!("the rows task failed: {e}")))?;
            walk = read.0;
            read.1.map_err(handler_error)?;
            pieces.release();
            done.fetch_add(part.len(), std::sync::atomic::Ordering::Relaxed);
        }

        unread_all.extend(pieces.take_unread().map_err(handler_error)?);

        let max_bytes = request.max_bytes;
        let files = Arc::clone(&set);
        let held = Arc::clone(&place);
        let cancel = ctx.cancellation.clone();
        let (mut page, mut built, mut counted) = tokio::task::spawn_blocking(move || {
            let _held = held;
            let mut page = walk.finish(&files.files)?;
            let built = super::rows::build(&page.rows, max_bytes);
            page.keep(built.rows.len(), &files.files);
            // The part the page covers is final only here; a walk that does
            // not count has nothing to count.
            let counted = page.count(&cancel)?;
            Ok::<_, sfsq::logs::RowsError>((page, built, counted))
        })
        .await
        .map_err(|e| handler_error(format!("the rows task failed: {e}")))?
        .map_err(handler_error)?;

        let (failed, moved) = self
            .file_sets
            .settle_failures(&set, std::mem::take(&mut page.failed), &ctx.cancellation)
            .await
            .map_err(handler_error)?;
        page.failed = failed;
        unread_all.extend(moved);
        // The files that gave a row, or matches to count, and could not be
        // fetched for it: their reasons are the store's.
        let mut unfetched = Vec::new();
        for u in pieces.take_unread().map_err(handler_error)? {
            let named = page.rows_failed.len() + counted.as_ref().map_or(0, |c| c.failed.len());
            page.rows_failed.retain(|(i, _)| *i != u.file);
            if let Some(counted) = &mut counted {
                counted.failed.retain(|(i, _)| *i != u.file);
            }
            let left = page.rows_failed.len() + counted.as_ref().map_or(0, |c| c.failed.len());
            // One whose rows the byte budget cut from the page is not named.
            if left < named {
                unfetched.push(u);
            }
        }
        let (rows_failed, mut rows_moved) = self
            .file_sets
            .settle_failures(
                &set,
                std::mem::take(&mut page.rows_failed),
                &ctx.cancellation,
            )
            .await
            .map_err(handler_error)?;
        page.rows_failed = rows_failed;
        rows_moved.extend(unfetched);
        // A file whose rows left the page is named by the page itself, not
        // only by the call that holds its first record.
        let mut lost_rows = HashSet::new();
        for (i, _) in &page.rows_failed {
            lost_rows.insert(*i);
        }
        for u in &rows_moved {
            lost_rows.insert(u.file);
        }
        unread_all.extend(rows_moved);
        // A file the walk read but could not read again to count is missing
        // from this part's counts: it is named by this call, as a file whose
        // rows left the page is, and once when it is both.
        if let Some(counted) = &mut counted {
            let (failed, moved) = self
                .file_sets
                .settle_failures(&set, std::mem::take(&mut counted.failed), &ctx.cancellation)
                .await
                .map_err(handler_error)?;
            for (i, reason) in failed {
                if lost_rows.insert(i) {
                    page.rows_failed.push((i, reason));
                }
            }
            for u in moved {
                if lost_rows.insert(u.file) {
                    unread_all.push(u);
                }
            }
        }
        let mut status = self.rows_status(request, &set, &page, &unread_all, &lost_rows, started);
        status.issues.extend(built.too_large.take());
        Ok(PageRead {
            page,
            built,
            counted,
            status,
        })
    }

    /// The `status` of a `rows` call.
    fn rows_status(
        &self,
        request: &RowsRequest,
        set: &WindowFiles,
        page: &sfsq::logs::RowsPage,
        unread: &[super::fileset::Unread],
        lost_rows: &HashSet<usize>,
        started: Instant,
    ) -> Status {
        let question = &request.query.window;
        let forward = request.direction == sfsq::logs::Direction::Forward;

        // The seconds the page answers for: those covered, and the one in which
        // it ends on a row.
        let mut part = page.covered.clone();
        if let Some(id) = page.ends_at
            && let Ok(second) = u32::try_from(id.timestamp_ns.div_euclid(NS_PER_S))
        {
            part.start = part.start.min(second);
            part.end = part.end.max(second + 1);
        }
        // The home of a file is the call whose covered part holds its record
        // nearest the start of the question in the page's direction: the
        // anchor when there is one.
        let asked = match request.anchor {
            Some(anchor) => anchor.narrow(request.direction, question),
            None => question.clone(),
        };
        let mut named = HashSet::new();
        let mut homes = HashSet::new();
        let mut consider = |i: usize| {
            let file = &set.files[i];
            if file_registry::range_overlaps(&part, file.min_s, file.max_s) {
                named.insert(i);
            }
            let first = if forward {
                file.min_s.max(asked.start)
            } else {
                file.max_s.min(asked.end.saturating_sub(1))
            };
            if page.covered.contains(&first) {
                homes.insert(i);
            }
        };
        for u in unread {
            consider(u.file);
        }
        for (i, _) in page.failed.iter().chain(&page.rows_failed) {
            consider(*i);
        }
        named.extend(lost_rows.iter().copied());
        let mut failed = page.failed.clone();
        failed.extend(page.rows_failed.iter().cloned());
        let mut issues = issues_of_files(set, &named, &homes, unread, &failed);
        if page.budget_stopped {
            issues.push(Issue::Budget {
                detail: "the walk stopped at its budget; `next` continues it".to_string(),
            });
        }
        // Its file may be among the remote files that are not known.
        if page.anchor_gone && !set.unlisted.any() {
            issues.push(Issue::AnchorGone {
                detail: "the anchor's record no longer exists (its file is gone); the page \
                         continues from its place in the order"
                    .to_string(),
            });
        }

        let searched = searched_names(&request.query.plan, &page.searched);

        let next = (!page.complete).then(|| {
            let (after, before) = if forward {
                (Some(page.covered.end), question.end)
            } else {
                (None, page.covered.start)
            };
            Next {
                v: NEXT_VERSION,
                op: Op::Rows.name().to_string(),
                query: request.fingerprint.clone(),
                // A page that ends on a row continues after it (or after
                // the rows it left out with an unreadable file): the
                // continuation alone is the way to go on.
                at: page.ends_at.map(|id| id.encode()),
                after,
                before,
                files: sfsq::logs::files_for_budget(
                    page.opened,
                    started.elapsed(),
                    self.budget,
                    MAX_FILES_PER_CALL,
                ),
            }
        });
        Status {
            complete: page.complete,
            covered: Covered {
                after: page.covered.start,
                before: page.covered.end,
            },
            next,
            remaining: RemainingWire {
                files: page.remaining_files,
            },
            settled_before: self.settled_before(),
            searched,
            issues,
            took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        }
    }
}

impl LogsOpsHandler {
    /// The statistics of a part of the window (design 2.4): the newest files
    /// of the call's window, each read once, counted over the part they
    /// make exact.
    async fn stats(
        &self,
        ctx: &FunctionCallContext,
        request: StatsRequest,
    ) -> netdata_plugin_error::Result<OpResponse> {
        let started = Instant::now();
        let Some(place) = self.admission.admit(Op::Stats).await else {
            return Ok(busy());
        };

        let tenant = file_registry::TenantId::resolve_query(request.query.tenant.as_deref());
        let (window, files) = match &request.next {
            Some(next) => (next.window(&request.query.window), next.files),
            None => (request.query.window.clone(), self.stats_first_files),
        };
        let streams = counted_streams(&request.query.filter.conditions, &request.values);
        let set = self
            .file_sets
            .describe(&tenant, window.clone(), &streams, &ctx.cancellation)
            .await
            .map_err(handler_error)?;
        let set = Arc::new(set);
        let mut selection = sfsq::logs::select_newest(&set.files, window.clone(), files);
        let remote = remote_policy(&request.query.plan);
        if remote == RemotePolicy::Fetch {
            // A call downloads one batch and leaves the rest to `next`. The
            // files that share the edge's second come with it, whatever their
            // size: they are the batches after the first.
            let first = self.file_sets.batches(&set, &selection.taken, remote)[0].len();
            if first < selection.taken.len() {
                selection = sfsq::logs::select_newest(&set.files, window, first);
            }
        }

        let query = sfsq::logs::StatsQuery {
            plan: request.query.plan.clone(),
            part: selection.covered.clone(),
            timeline: request.timeline.clone(),
            values: request.values.clone(),
            by_limit: STATS_BY_VALUES_MAX,
            values_limit: STATS_VALUES_MAX,
        };
        let pieces = RemotePieces::new(&self.file_sets, &set, &ctx.cancellation);
        let mut run = sfsq::logs::StatsRun::new(query).with_pieces(Arc::clone(&pieces) as _);
        let mut unread = Vec::new();
        let done = ctx.progress.done_counter();
        for batch in self.file_sets.batches(&set, &selection.taken, remote) {
            let mut opened = self
                .file_sets
                .open(&set, batch, pieces.policy(remote), &ctx.cancellation)
                .await
                .map_err(handler_error)?;
            ctx.progress.set_total(selection.taken.len());
            pieces.serve(&mut opened);
            unread.extend(opened.unread);
            run = count(run, opened.files, ctx, &place).await?;
            pieces.release();
            done.fetch_add(batch.len(), std::sync::atomic::Ordering::Relaxed);
        }
        unread.extend(pieces.take_unread().map_err(handler_error)?);
        let mut stats = run.finish();

        let (failed, moved) = self
            .file_sets
            .settle_failures(&set, std::mem::take(&mut stats.failed), &ctx.cancellation)
            .await
            .map_err(handler_error)?;
        unread.extend(moved);
        let mut issues = file_issues(&set, &selection, &request.query.window, &unread, &failed);
        let searched = searched_names(&request.query.plan, &stats.searched);
        let built = super::stats::build(request.timeline.as_ref(), &request.values, stats);
        issues.extend(built.issues);
        let status = CallStatus {
            op: Op::Stats,
            fingerprint: request.fingerprint.clone(),
            window: &request.query.window,
            selection: &selection,
            next_files: sfsq::logs::files_for_budget(
                selection.taken.len(),
                started.elapsed(),
                self.budget,
                MAX_FILES_PER_CALL,
            ),
            settled_before: self.settled_before(),
            searched,
            issues,
            took: started.elapsed(),
        }
        .build();
        Ok(OpResponse::Stats(StatsAnswer {
            timeline: built.timeline,
            values: built.values,
            status,
        }))
    }

    /// The default list and the statistics of the part it covers, from one
    /// reading of the files: the walk of `rows`, which keeps what it
    /// evaluated and counts it once the page is cut.
    ///
    /// The call goes on with its own `next` while it stops at its budget.
    /// Once the list is full, or the byte budget cut it, the answer carries
    /// `then` instead: the list goes on with `rows` after its last line, the
    /// counts with `stats` below the part counted.
    async fn search(
        &self,
        ctx: &FunctionCallContext,
        request: SearchRequest,
    ) -> netdata_plugin_error::Result<OpResponse> {
        let started = Instant::now();
        let Some(place) = self.admission.admit(Op::Search).await else {
            return Ok(busy());
        };
        // The files are those `stats` would count, so that the counts are
        // its counts; the files this adds hold no line of the list.
        let streams = counted_streams(&request.rows.query.filter.conditions, &request.values);
        let counts = sfsq::logs::RowsCounts {
            timeline: request.timeline.clone(),
            values: request.values.clone(),
            by_limit: STATS_BY_VALUES_MAX,
            values_limit: STATS_VALUES_MAX,
        };
        let PageRead {
            page,
            built: rows,
            counted,
            mut status,
        } = self
            .rows_page(ctx, &request.rows, &streams, Some(counts), place, started)
            .await?;
        let counted = counted.ok_or_else(|| handler_error("the walk of search did not count"))?;

        // `status` is that of the `rows` call this walk is: its `next`
        // continues the list after its last line.
        let mut then = None;
        if let Some(rows_next) = status.next.take() {
            let before = rows_next.before;
            let files = rows_next.files;
            let continuation = |op: Op| Next {
                v: NEXT_VERSION,
                op: op.name().to_string(),
                query: request.fingerprint.clone(),
                at: None,
                after: None,
                before,
                files,
            };
            if page.budget_stopped {
                // The lines returned end at a whole second, where the part
                // counted ends too: one place continues both.
                status.next = Some(continuation(Op::Search));
            } else {
                then = Some(Then {
                    rows: rows_next,
                    stats: continuation(Op::Stats),
                });
            }
        }

        let built = super::stats::build(request.timeline.as_ref(), &request.values, counted);
        status.issues.extend(built.issues);
        Ok(OpResponse::Search(Box::new(SearchAnswer {
            rows: rows.rows,
            resources: rows.resources,
            scopes: rows.scopes,
            timeline: built.timeline,
            values: built.values,
            status,
            then,
        })))
    }
}

/// Count `files` too, on the blocking pool; `place` is held until the reading
/// ends, also when the call is dropped.
async fn count(
    mut run: sfsq::logs::StatsRun,
    files: Vec<(usize, sfsq::logs::FileSource)>,
    ctx: &FunctionCallContext,
    place: &super::admission::Place,
) -> netdata_plugin_error::Result<sfsq::logs::StatsRun> {
    if files.is_empty() {
        return Ok(run);
    }
    let cancel = ctx.cancellation.clone();
    let held = Arc::clone(place);
    tokio::task::spawn_blocking(move || {
        let _held = held;
        run.read(files, &cancel)?;
        Ok::<_, sfsq::logs::StatsError>(run)
    })
    .await
    .map_err(|e| handler_error(format!("the stats task failed: {e}")))?
    .map_err(handler_error)
}

/// How a call that evaluates `plan` reads remote files: free text needs about
/// half of the bytes of a file, so then whole.
fn remote_policy(plan: &sfsq::logs::FilterPlan) -> RemotePolicy {
    match plan.has_text() {
        true => RemotePolicy::Fetch,
        false => RemotePolicy::Pieces,
    }
}

/// The condition on streams that chooses the files of a call that counts the
/// values of the keys `values`. The values of a key are counted without its
/// conditions, so a service condition on such a key cannot leave files out.
fn counted_streams(conditions: &[sfsq::logs::Condition], values: &[String]) -> StreamFilter {
    let mut choosing = Vec::with_capacity(conditions.len());
    for condition in conditions {
        if !values.contains(&condition.key) {
            choosing.push(condition.clone());
        }
    }
    StreamFilter::from_conditions(&choosing)
}

impl LogsOpsHandler {
    /// The values of one key that contain a term, for completion (design
    /// 2.6): files newest first, a batch at a time, until the list is full,
    /// the window is read, or the deadline passes.
    async fn suggest(
        &self,
        ctx: &FunctionCallContext,
        request: SuggestRequest,
    ) -> netdata_plugin_error::Result<OpResponse> {
        let started = Instant::now();
        let Some(place) = self.admission.admit(Op::Suggest).await else {
            return Ok(busy());
        };

        let window = match &request.next {
            Some(next) => next.window(&request.window),
            None => request.window.clone(),
        };
        let status = |selection: &sfsq::logs::Selection, issues: Vec<Issue>| {
            CallStatus {
                op: Op::Suggest,
                fingerprint: request.fingerprint(),
                window: &request.window,
                selection,
                next_files: sfsq::logs::files_for_budget(
                    selection.taken.len(),
                    started.elapsed(),
                    self.suggest_deadline,
                    MAX_FILES_PER_CALL,
                ),
                settled_before: self.settled_before(),
                searched: Vec::new(),
                issues,
                took: started.elapsed(),
            }
            .build()
        };

        // `level` is derived: its values are a fixed list, no file is read.
        if sfsq::logs::key_kind(&request.key) == Some(sfsq::logs::KeyKind::Level) {
            let mut values = Vec::new();
            for name in sfsq::logs::suggest_levels(&request.term) {
                values.push(name.to_string());
            }
            let selection = sfsq::logs::Selection {
                taken: Vec::new(),
                covered: window,
                remaining_files: 0,
            };
            return Ok(OpResponse::Suggest(SuggestAnswer {
                values,
                cut: Vec::new(),
                truncated: false,
                status: status(&selection, Vec::new()),
            }));
        }

        let tenant = file_registry::TenantId::resolve_query(request.tenant.as_deref());
        let set = Arc::new(
            self.file_sets
                .describe(
                    &tenant,
                    window.clone(),
                    &StreamFilter::default(),
                    &ctx.cancellation,
                )
                .await
                .map_err(handler_error)?,
        );
        let mut walk = sfsq::logs::SuggestWalk::new(
            &set.files,
            window,
            &request.key,
            &request.term,
            request.limit,
        )
        .map_err(handler_error)?;
        if let Some(values) = self.suggest_after_values {
            walk = walk.deadline_after_values(values);
        }
        ctx.progress.set_total(walk.len());
        let done = ctx.progress.done_counter();

        // From here: the first call over a window can wait for its catalogs,
        // and would then read no file.
        let deadline = Instant::now() + self.suggest_deadline;
        let mut unread_all = Vec::new();
        loop {
            // Two files per worker at a time: the batch is read on the pool,
            // and none is opened once the deadline has passed.
            let batch = walk.next_batch(2 * sfsq::logs::worker_threads(), deadline);
            if batch.is_empty() {
                break;
            }
            // Nothing in remote storage is fetched within the deadline.
            let Opened {
                files,
                unread,
                gone,
                pins: _pins,
                ..
            } = self
                .file_sets
                .open(&set, &batch, RemotePolicy::Skip, &ctx.cancellation)
                .await
                .map_err(handler_error)?;
            // A file gone since it was described holds no values: skipped.
            let mut unread_files = gone;
            for u in &unread {
                unread_files.push(u.file);
            }
            unread_all.extend(unread);

            let cancel = ctx.cancellation.clone();
            let held = Arc::clone(&place);
            let read = tokio::task::spawn_blocking(move || {
                let _held = held;
                let read = walk.read_batch(files, &unread_files, deadline, &cancel);
                (walk, read)
            })
            .await
            .map_err(|e| handler_error(format!("the suggest task failed: {e}")))?;
            walk = read.0;
            read.1.map_err(handler_error)?;
            done.fetch_add(batch.len(), std::sync::atomic::Ordering::Relaxed);
        }

        let mut found = walk.finish(&set.files);
        let (failed, moved) = self
            .file_sets
            .settle_failures(&set, std::mem::take(&mut found.failed), &ctx.cancellation)
            .await
            .map_err(handler_error)?;
        unread_all.extend(moved);
        let mut issues = file_issues(
            &set,
            &found.selection,
            &request.window,
            &unread_all,
            &failed,
        );
        if found.deadline_stopped {
            issues.push(Issue::Budget {
                detail: "the walk stopped at its deadline; `next` continues it".to_string(),
            });
        }
        let mut values = Vec::with_capacity(found.values.len());
        let mut cut = Vec::new();
        for (i, value) in found.values.into_iter().enumerate() {
            if value.cut {
                cut.push(i);
            }
            values.push(value.text);
        }
        Ok(OpResponse::Suggest(SuggestAnswer {
            values,
            cut,
            truncated: found.truncated,
            status: status(&found.selection, issues),
        }))
    }

    /// One record by its identity, every value whole (design 2.7): its file
    /// found by the identity's file at whatever stage it is in now, fetched
    /// from remote storage when only there.
    async fn record(
        &self,
        ctx: &FunctionCallContext,
        request: RecordRequest,
    ) -> netdata_plugin_error::Result<OpResponse> {
        let Some(place) = self.admission.admit(Op::Record).await else {
            return Ok(busy());
        };
        let gone = || Ok(OpResponse::Record(RecordAnswer::Gone { gone: true }));

        // A file holding the record holds a record in its second, so the
        // registries are asked for that second alone.
        let id = request.id;
        let Ok(second) = u32::try_from(id.timestamp_ns.div_euclid(NS_PER_S)) else {
            return gone();
        };
        let Some(end) = second.checked_add(1) else {
            return gone();
        };
        let tenant = file_registry::TenantId::resolve_query(request.tenant.as_deref());
        let set = self
            .file_sets
            .describe(
                &tenant,
                second..end,
                &StreamFilter::default(),
                &ctx.cancellation,
            )
            .await
            .map_err(handler_error)?;
        let Some(index) = set.files.iter().position(|f| f.id == id.file) else {
            return match unlisted(&set) {
                Some(issue) => Ok(OpResponse::Record(RecordAnswer::NotAnswered {
                    issues: vec![issue],
                })),
                None => gone(),
            };
        };

        let set = Arc::new(set);
        let mut opened = self
            .file_sets
            .open(&set, &[index], RemotePolicy::Pieces, &ctx.cancellation)
            .await
            .map_err(handler_error)?;
        if !opened.gone.is_empty() {
            return gone();
        }
        let not_read = |u: Unread| {
            let issue = match u.reason {
                UnreadReason::Failed(detail) => Issue::SourceFailed {
                    files: 1,
                    again: 0,
                    detail,
                },
                UnreadReason::RemoteUnavailable(detail) => Issue::RemoteUnavailable {
                    files: 1,
                    again: 0,
                    detail,
                },
            };
            Ok(OpResponse::Record(RecordAnswer::NotAnswered {
                issues: vec![issue],
            }))
        };
        let pieces = RemotePieces::new(&self.file_sets, &set, &ctx.cancellation);
        pieces.serve(&mut opened);
        if let Some(u) = opened.unread.pop() {
            return not_read(u);
        }
        let Some(file) = opened.files.pop() else {
            return Err(handler_error("the call was cancelled"));
        };

        let held = Arc::clone(&place);
        let fetcher = Arc::clone(&pieces) as _;
        let read = tokio::task::spawn_blocking(move || {
            let _held = held;
            let row = sfsq::logs::read_record(file, &id, Some(fetcher))?;
            Ok::<_, sfsq::logs::RecordError>(
                row.map(|row| super::rows::record_answer(&row, RECORD_MAX_BYTES)),
            )
        })
        .await
        .map_err(|e| handler_error(format!("the record task failed: {e}")))?;
        if let Some(u) = pieces.take_unread().map_err(handler_error)?.pop() {
            return not_read(u);
        }
        let answer = match read {
            Ok(Some(answer)) => answer,
            Ok(None) => RecordAnswer::Gone { gone: true },
            Err(e) => {
                // The file may have been removed or evicted after `open`.
                let (failed, moved) = self
                    .file_sets
                    .settle_failures(&set, vec![(index, e.to_string())], &ctx.cancellation)
                    .await
                    .map_err(handler_error)?;
                let mut issues = Vec::new();
                for (_, detail) in failed {
                    issues.push(Issue::SourceFailed {
                        files: 1,
                        again: 0,
                        detail,
                    });
                }
                for u in moved {
                    if let UnreadReason::RemoteUnavailable(detail) = u.reason {
                        issues.push(Issue::RemoteUnavailable {
                            files: 1,
                            again: 0,
                            detail,
                        });
                    }
                }
                match issues.is_empty() {
                    true => RecordAnswer::Gone { gone: true },
                    false => RecordAnswer::NotAnswered { issues },
                }
            }
        };
        Ok(OpResponse::Record(answer))
    }
}

/// What [`LogsOpsHandler::rows_page`] read.
struct PageRead {
    /// The page as the walk ended it, after the byte budget.
    page: sfsq::logs::RowsPage,
    built: super::rows::Built,
    /// The counts of the part the page covers, for a walk that counts.
    counted: Option<sfsq::logs::Stats>,
    status: Status,
}

/// The names `status.searched` gives the conditions and the text a call
/// read rows for: the condition's key, or `text`; each once.
fn searched_names(plan: &sfsq::logs::FilterPlan, ats: &[sfsq::logs::At]) -> Vec<String> {
    let keys: Vec<&str> = plan.keys().collect();
    let mut searched: Vec<String> = Vec::new();
    for at in ats {
        let name = match at {
            sfsq::logs::At::Condition(i) => keys[*i].to_string(),
            sfsq::logs::At::Text => "text".to_string(),
            sfsq::logs::At::Window => continue,
        };
        if !searched.contains(&name) {
            searched.push(name);
        }
    }
    searched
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
            at: None,
            after: None,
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
                files: self.selection.remaining_files,
            },
            settled_before: self.settled_before,
            searched: self.searched,
            issues: self.issues,
            took_ms: u64::try_from(self.took.as_millis()).unwrap_or(u64::MAX),
        }
    }
}

/// The issues about the files of one call: every file it took and could not
/// read, since the call before or after it may have read the same file.
pub(crate) fn file_issues(
    set: &WindowFiles,
    selection: &sfsq::logs::Selection,
    window: &Range<u32>,
    unread: &[super::fileset::Unread],
    failed: &[(usize, String)],
) -> Vec<Issue> {
    let named = selection.taken.iter().copied().collect();
    let homes: HashSet<usize> = selection
        .taken
        .iter()
        .zip(selection.home(&set.files, window))
        .filter_map(|(&i, home)| home.then_some(i))
        .collect();
    issues_of_files(set, &named, &homes, unread, failed)
}

/// The issues about the files of `named` that a call could not read, and how
/// many of them have their home (`homes`) in another call, which may name them
/// too; and the unreadable catalogs, which every call reads for itself.
fn issues_of_files(
    set: &WindowFiles,
    named: &HashSet<usize>,
    homes: &HashSet<usize>,
    unread: &[super::fileset::Unread],
    failed: &[(usize, String)],
) -> Vec<Issue> {
    let mut source_failed: Vec<&str> = Vec::new();
    let mut remote_unavailable: Vec<&str> = Vec::new();
    let (mut failed_again, mut unavailable_again) = (0, 0);
    for u in unread {
        if !named.contains(&u.file) {
            continue;
        }
        let again = u64::from(!homes.contains(&u.file));
        match &u.reason {
            UnreadReason::Failed(reason) => {
                source_failed.push(reason);
                failed_again += again;
            }
            UnreadReason::RemoteUnavailable(reason) => {
                remote_unavailable.push(reason);
                unavailable_again += again;
            }
        }
    }
    for (i, reason) in failed {
        if named.contains(i) {
            source_failed.push(reason);
            failed_again += u64::from(!homes.contains(i));
        }
    }

    let mut issues = Vec::new();
    if let Some(first) = source_failed.first() {
        issues.push(Issue::SourceFailed {
            files: source_failed.len() as u64,
            again: failed_again,
            detail: summary(first, source_failed.len()),
        });
    }
    issues.extend(unlisted(set));
    if let Some(first) = remote_unavailable.first() {
        issues.push(Issue::RemoteUnavailable {
            files: remote_unavailable.len() as u64,
            again: unavailable_again,
            detail: summary(first, remote_unavailable.len()),
        });
    }
    issues
}

/// The issue about the remote files that are not known, if there can be any:
/// how many is unknown too.
fn unlisted(set: &WindowFiles) -> Option<Issue> {
    set.unlisted.any().then(|| Issue::RemoteUnavailable {
        files: 0,
        again: 0,
        detail: set.unlisted.detail(),
    })
}

/// The first reason of several, and how many more there are.
fn summary(first: &str, count: usize) -> String {
    match count {
        0 | 1 => first.to_string(),
        n => format!("{first} (and {} more)", n - 1),
    }
}

/// The names of `fields` matching `term` (a lower-case substring of the
/// path, which ends with the short name), most services first, cut at
/// `limit` or where the list would pass [`FIELDS_LIST_BYTES`]; with how many
/// matched and whether the list was cut. A name longer than
/// [`FIELDS_NAME_MAX_BYTES`] matches but is never listed.
pub(super) fn listed_fields(
    fields: &[sfsq::logs::TalliedField],
    term: Option<&str>,
    limit: usize,
) -> (Vec<FieldInfo>, usize, bool) {
    let mut out = Vec::new();
    let mut too_long = 0;
    for field in fields {
        if let Some(term) = term
            && !field.name.to_lowercase().contains(term)
        {
            continue;
        }
        if field.name.len() > FIELDS_NAME_MAX_BYTES {
            too_long += 1;
            continue;
        }
        let mut kinds = Vec::new();
        for kind in field.kinds.iter() {
            kinds.push(kind_word(kind));
        }
        out.push(FieldInfo {
            key: field.name.clone(),
            kinds,
            class: class_word(field.tier),
            services: field.services,
        });
    }
    out.sort_by(|a, b| b.services.cmp(&a.services).then_with(|| a.key.cmp(&b.key)));
    let matched = out.len() + too_long;
    out.truncate(limit);
    out.truncate(fitting(&out, FIELDS_LIST_BYTES));
    let truncated = out.len() < matched;
    (out, matched, truncated)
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
        // Off the runtime's threads: checking a request's patterns compiles
        // them.
        let request = tokio::task::spawn_blocking(move || parse_request(&request))
            .await
            .map_err(|e| handler_error(format!("the parse task failed: {e}")))?
            .map_err(|e| e.into_plugin_error())?;
        match request {
            OpRequest::Fields(request) => self.fields(&ctx, request).await,
            OpRequest::Rows(request) => self.rows(&ctx, request).await,
            OpRequest::Stats(request) => self.stats(&ctx, request).await,
            OpRequest::Search(request) => self.search(&ctx, request).await,
            OpRequest::Suggest(request) => self.suggest(&ctx, request).await,
            OpRequest::Record(request) => self.record(&ctx, request).await,
        }
    }

    /// Never advertised: the operations are reached through the
    /// `otel-logs` declaration of the existing request (`super::route`).
    fn declaration(&self) -> FunctionDeclaration {
        FunctionDeclaration::new("otel-logs", "Query OpenTelemetry logs")
    }
}
