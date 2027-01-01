// SPDX-License-Identifier: GPL-3.0-or-later
//! Answers a request with the rows of a [`LogSource`].

use crate::answer::{Answer, AnswerDetails, Found, Items, Message, NoteStatus, TableRow};
use crate::presentation::{Fields, Presentation};
use crate::scan::{Scan, Stop};
use crate::source::{Field, FieldRole, LogSource, ReadWindow, Source, SourceOption};
use crate::sources::SourceChoices;
use crate::{Direction, LogsFunction, Request, info_answer};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::time::{Duration, Instant};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Rows of the same time get times of their own, a microsecond apart, counted from the first of
/// them. So a page starts to read this long before its anchor.
const SAME_TIME_SLACK_USEC: u64 = 1_000_000;

/// The most rows of a page, whatever `last` asks for. Each is held with its fields and handle until
/// the answer is written.
pub const MAX_PAGE_ROWS: usize = 10_000;

// Every row is held against each facet, value and search pattern, so a request has limits.
const MAX_FACETS: usize = 200;
const MAX_SELECTED_VALUES: usize = 10_000;
const MAX_SEARCH_BYTES: usize = 1024;

/// How the caller follows a query, and how it ends one.
pub struct Control<'a> {
    /// Asked for at every check, because it may move while the query runs.
    pub deadline: &'a dyn Fn() -> Instant,
    pub is_cancelled: &'a dyn Fn() -> bool,
    /// Gets how much is done, and of how much: the number of the current source, from one, and of all
    /// sources. When sources have [`LogSource::progress_parts`], it gets the finished and all parts.
    pub on_progress: &'a mut dyn FnMut(usize, usize),
    progress: Progress,
    reported: Instant,
}

#[derive(Clone, Copy, Default)]
struct Progress {
    /// From zero.
    source: usize,
    sources: usize,
    /// The parts of each source.
    parts: usize,
    /// The finished parts of the current source.
    done: usize,
}

impl Progress {
    fn numbers(&self) -> (usize, usize) {
        if self.parts <= 1 {
            (self.source + 1, self.sources)
        } else {
            (
                self.source * self.parts + self.done,
                self.sources * self.parts,
            )
        }
    }
}

impl<'a> Control<'a> {
    pub fn new(
        deadline: &'a dyn Fn() -> Instant,
        is_cancelled: &'a dyn Fn() -> bool,
        on_progress: &'a mut dyn FnMut(usize, usize),
    ) -> Self {
        Self {
            deadline,
            is_cancelled,
            on_progress,
            progress: Progress::default(),
            reported: Instant::now(),
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        (self.is_cancelled)()
    }

    /// True when something that takes this long would end too late.
    pub(crate) fn time_is_up(&self, needed: Duration) -> bool {
        Instant::now() + needed >= (self.deadline)()
    }

    pub(crate) fn report_progress(&mut self) {
        if self.reported.elapsed() >= PROGRESS_INTERVAL {
            self.send_progress();
        }
    }

    fn start_source(&mut self, source: usize, sources: usize, parts: usize) {
        self.progress = Progress {
            source,
            sources,
            parts,
            done: 0,
        };
        self.send_progress();
    }

    /// Progress never goes back.
    pub(crate) fn set_progress(&mut self, done: usize) {
        let progress = &mut self.progress;
        progress.done = progress.done.max(done.min(progress.parts));
    }

    fn send_progress(&mut self) {
        self.reported = Instant::now();
        let (done, all) = self.progress.numbers();
        (self.on_progress)(done, all);
    }
}

/// Answers a request, which is the JSON of its payload. It gets at most [`MAX_PAGE_ROWS`] rows, and
/// an error when it has more facets, selected values or search text than any client sends.
pub fn run<S: LogSource>(
    function: &LogsFunction,
    presentation: &dyn Presentation,
    log: &S,
    request: &Value,
    control: &mut Control<'_>,
) -> Answer {
    let parsed = Request::parse(request, function).and_then(|request| {
        check_size(&request)?;
        Ok(request)
    });
    let mut request = match parsed {
        Ok(request) => request,
        Err(message) => return Answer::error(400, &message),
    };
    request.limit = request.limit.min(MAX_PAGE_ROWS);
    if request.info {
        let options = match log.source_options() {
            Some(options) => options.iter().map(option_json).collect(),
            None => source_options(function, &log.sources()),
        };
        return info_answer(function, request.echo, log.sources_version(), options);
    }

    let sources = selected_sources(log, &request);
    // A source that does not know its last row may have a new one.
    let has_news = |source: &Source| {
        source
            .facts
            .last_usec
            .is_none_or(|last| last > request.if_modified_since_usec)
    };
    if request.if_modified_since_usec != 0 && !sources.iter().any(has_news) {
        return Answer::no_new_data();
    }

    let mut scan = Scan::new(&request, log.fields());
    let outcome = read_sources(log, &sources, &request, &mut scan, control);
    if outcome.is_cancelled {
        return Answer::cancelled();
    }
    if outcome.sources_read == 0 && !outcome.errors.is_empty() {
        return Answer::error(500, function.unreadable);
    }
    if request.if_modified_since_usec != 0
        && !outcome.is_partial()
        && outcome.sources_read != 0
        && scan.matched == 0
    {
        return Answer::no_useful_data();
    }
    answer(function, presentation, log, &request, scan, outcome)
}

fn option_json(option: &SourceOption) -> Value {
    json!({
        "id": option.id,
        "name": option.name,
        "info": option.info,
        "pill": option.pill,
        "default_selected": option.default_selected,
    })
}

/// Says which part of a request is too big to answer.
fn check_size(request: &Request) -> Result<(), String> {
    let selected: usize = request.filters.iter().map(|f| f.values.len()).sum();
    let search: usize = request.search.iter().map(|term| term.text.len()).sum();
    // The filtered fields are among the facets.
    if request.facets.len() > MAX_FACETS {
        Err(format!("more than {MAX_FACETS} facets and filtered fields"))
    } else if selected + request.sources.names.len() > MAX_SELECTED_VALUES {
        Err(format!("more than {MAX_SELECTED_VALUES} selected values"))
    } else if search > MAX_SEARCH_BYTES {
        Err(format!("a query of more than {MAX_SEARCH_BYTES} bytes"))
    } else {
        Ok(())
    }
}

/// The options of the selector of sources, each with whether it is selected at first. Groups and
/// collections are not.
fn source_options(function: &LogsFunction, sources: &[Source]) -> Vec<Value> {
    let mut choices = SourceChoices::new(function.source_groups);
    let mut selected = HashSet::new();
    for source in sources {
        choices.add(source.groups, source.names(), &source.facts);
        if source.default_selected {
            selected.insert(source.name.as_str());
        }
    }
    let mut options = choices.options(function.source_noun);
    for option in &mut options {
        let is_selected = option["id"]
            .as_str()
            .is_some_and(|id| selected.contains(id));
        option["default_selected"] = Value::Bool(is_selected);
    }
    options
}

/// The sources to read, in the order in which they are most likely to fill the page.
fn selected_sources(log: &impl LogSource, request: &Request) -> Vec<Source> {
    let mut sources: Vec<Source> = log
        .sources()
        .into_iter()
        .filter(|source| {
            let slack = source.disorder_usec;
            let first = source.facts.first_usec.unwrap_or(0);
            let last = source.facts.last_usec.unwrap_or(u64::MAX);
            log.is_selected(source, &request.sources)
                && request.window_overlaps(first.saturating_sub(slack), last.saturating_add(slack))
        })
        .collect();
    let last = |source: &Source| source.facts.last_usec.unwrap_or(u64::MAX);
    let first = |source: &Source| source.facts.first_usec.unwrap_or(0);
    match request.direction {
        Direction::Backward => sources.sort_by_key(|source| std::cmp::Reverse(last(source))),
        Direction::Forward => sources.sort_by_key(first),
    }
    sources
}

#[derive(Default)]
struct Outcome {
    sources_read: usize,
    reports: Vec<Value>,
    errors: Vec<String>,
    is_timed_out: bool,
    is_cancelled: bool,
}

impl Outcome {
    fn is_partial(&self) -> bool {
        self.is_timed_out || !self.errors.is_empty()
    }
}

fn read_sources<S: LogSource>(
    log: &S,
    sources: &[Source],
    request: &Request,
    scan: &mut Scan<S::Handle>,
    control: &mut Control<'_>,
) -> Outcome {
    let mut outcome = Outcome::default();
    let mut slowest = Duration::ZERO;
    for (index, source) in sources.iter().enumerate() {
        if control.is_cancelled() {
            outcome.is_cancelled = true;
            break;
        }
        // Leave time to make the answer: do not start a source that may not finish.
        if control.time_is_up(slowest * 3) {
            outcome.is_timed_out = true;
            break;
        }
        control.start_source(index, sources.len(), log.progress_parts());
        let started = Instant::now();
        let (examined, matched) = (scan.examined, scan.matched);
        let mut rows = scan.rows(source.disorder_usec, control);
        let result = log.read(source, &read_window(request, source), &mut rows);
        let stop = rows.stop;
        let examined = scan.examined - examined;
        let is_readable = result.is_ok() || examined != 0;
        if let Err(error) = result {
            outcome.errors.push(format!("{}: {error}", source.name));
        }
        if is_readable {
            outcome.sources_read += 1;
            let duration = started.elapsed();
            slowest = slowest.max(duration);
            outcome
                .reports
                .push(report(source, duration, examined, scan.matched - matched));
        }
        match stop {
            Some(Stop::Cancelled) => {
                outcome.is_cancelled = true;
                break;
            }
            Some(Stop::TimedOut) => {
                outcome.is_timed_out = true;
                break;
            }
            None => {}
        }
        let next_sources = sources.get(index + 1..).unwrap_or_default();
        if request.data_only
            && !request.delta
            && !request.tail
            && next_sources
                .iter()
                .all(|source| scan.is_page_complete_before(source))
        {
            break;
        }
    }
    outcome
}

/// The window of the request, or less when only the rows of the page count.
fn read_window(request: &Request, source: &Source) -> ReadWindow {
    let (after, before) = request
        .page()
        .scan_window(request.after_realtime_usec, request.before_realtime_usec);
    let page_slack = source.disorder_usec.max(SAME_TIME_SLACK_USEC);
    let after = after.unwrap_or(0).saturating_sub(page_slack);
    let before = before.unwrap_or(u64::MAX).saturating_add(page_slack);
    ReadWindow {
        after_usec: after.max(request.after_realtime_usec.unwrap_or(0)),
        before_usec: before.min(request.before_realtime_usec.unwrap_or(u64::MAX)),
        direction: request.direction,
        has_search: !request.search.is_empty(),
    }
}

fn report(source: &Source, duration: Duration, examined: u64, matched: u64) -> Value {
    json!({
        "_name": source.name,
        "_source_type": source.groups,
        "_msg_first_ut": source.facts.first_usec.unwrap_or(0),
        "_msg_last_ut": source.facts.last_usec.unwrap_or(0),
        "duration_ut": duration.as_micros() as u64,
        "rows_read": examined,
        "rows_useful": matched,
        "rows_per_second": examined as f64 / duration.as_secs_f64().max(1e-6),
    })
}

struct Row {
    page_time: u64,
    fields: Fields,
}

impl TableRow for Row {
    fn time_usec(&self) -> u64 {
        self.page_time
    }

    fn fields(&self) -> Fields {
        self.fields.clone()
    }
}

fn answer<S: LogSource>(
    function: &LogsFunction,
    presentation: &dyn Presentation,
    log: &S,
    request: &Request,
    mut scan: Scan<S::Handle>,
    outcome: Outcome,
) -> Answer {
    let (examined, matched, newest) = (scan.examined, scan.matched, scan.newest_usec);
    let items = Items {
        examined,
        page: scan.page_counts(),
        ..Items::default()
    };
    let is_partial = outcome.is_partial();
    let message = message(function, &outcome, &scan.others());
    scan.share_values(log);
    let (facets, histogram, kept) = scan.into_found();
    let schema = log.fields();
    let rows: Vec<Row> = kept
        .into_iter()
        .map(|row| {
            let (page_time, mut fields, handle) = row.into_parts(schema);
            log.complete(handle, &mut fields);
            Row { page_time, fields }
        })
        .collect();
    let is_column = |field: &&Field| field.role != FieldRole::SearchOnly;
    let fields: BTreeSet<String> = schema
        .iter()
        .filter(is_column)
        .map(|field| field.name.to_string())
        .collect();
    let found = Found {
        request,
        function,
        rows: &rows,
        facets: &facets,
        fields: &fields,
    };
    let details = AnswerDetails {
        sources_version: log.sources_version(),
        source_reports: ("_sources", outcome.reports),
        stats: json!({
            "sources_read": outcome.sources_read,
            "source_errors": outcome.errors,
            "rows_examined": examined,
            "rows_matched": matched,
        }),
        is_partial,
        message,
        last_modified_usec: newest,
        sampling: None,
        items,
        histogram,
    };
    found.answer(found.columns(presentation), details, presentation)
}

fn message(function: &LogsFunction, outcome: &Outcome, others: &[(String, u64)]) -> Message {
    let mut message = Message::default();
    if outcome.is_timed_out {
        message.timed_out();
    }
    if !outcome.errors.is_empty() {
        let (_, sources) = function.source_noun;
        message.note(
            NoteStatus::Warning,
            &format!("Some {sources} could not be read, incomplete data. "),
            &format!("UNREADABLE SOURCES: Some {sources} could not be read to their end, so their data may be missing. "),
        );
    }
    if !others.is_empty() {
        let fields: Vec<String> = others
            .iter()
            .map(|(field, rows)| format!("{field} ({rows} events)"))
            .collect();
        message.note(
            NoteStatus::Notice,
            "Some fields have too many values to list them all. ",
            &format!(
                "TOO MANY VALUES: The filters do not list all the values of these fields: {}. The histogram counts the events with the other values as [other]. All events are searched, and a filter on any value works. ",
                fields.join(", ")
            ),
        );
    }
    message
}
