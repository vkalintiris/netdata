//! The wire of the operations: their requests, parsed and validated from the
//! call's JSON, and their answers.
//!
//! A request is read field by field from the JSON object rather than
//! derived, so that every refusal can name the part of the request at
//! fault (`at`, a JSON pointer such as `/query/where/2`) and carry a code.

use std::ops::Range;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The request kinds, by the value of `op`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    Rows,
    Stats,
    Search,
    Fields,
    Suggest,
    Record,
}

impl Op {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Op::Rows => "rows",
            Op::Stats => "stats",
            Op::Search => "search",
            Op::Fields => "fields",
            Op::Suggest => "suggest",
            Op::Record => "record",
        }
    }

    fn parse(name: &str) -> Option<Op> {
        match name {
            "rows" => Some(Op::Rows),
            "stats" => Some(Op::Stats),
            "search" => Some(Op::Search),
            "fields" => Some(Op::Fields),
            "suggest" => Some(Op::Suggest),
            "record" => Some(Op::Record),
            _ => None,
        }
    }
}

// ── Limits of the requests ──────────────────────────────────────────

pub(crate) const ROWS_LIMIT_DEFAULT: usize = 200;
pub(crate) const ROWS_LIMIT_MAX: usize = 500;
pub(crate) const ROWS_MAX_BYTES_DEFAULT: usize = 2 * 1024 * 1024;
/// Half the plugin's 16 MiB answer limit, so a page's answer always fits.
pub(crate) const ROWS_MAX_BYTES_MAX: usize = 8 * 1024 * 1024;
pub(crate) const ROWS_MAX_BYTES_MIN: usize = 1024;
/// A chart of more buckets than this is not a chart.
pub(crate) const STATS_BUCKETS_MAX: u64 = 10_000;
pub(crate) const STATS_VALUES_KEYS_MAX: usize = 32;
/// The most values of `timeline.by` a `stats` answer lists; the others are
/// summed per bucket as `unlisted`.
pub(crate) const STATS_BY_VALUES_MAX: usize = 200;
/// The most buckets times [`STATS_BY_VALUES_MAX`] a timeline with `by` may
/// ask: 2,000 buckets. A page asks a few hundred.
pub(crate) const STATS_CELLS_MAX: u64 = 400_000;
/// The most values a `stats` answer lists per key of `values`.
pub(crate) const STATS_VALUES_MAX: usize = 1_000;
/// The most bytes one key's list of values takes in a `stats` answer, as
/// serialized; past it the list is cut as at [`STATS_VALUES_MAX`]. A
/// thousand values of up to 256 bytes can pass it only when their text is
/// escaped (control characters take six bytes each).
pub(crate) const STATS_VALUES_KEY_BYTES: usize = 128 * 1024;
pub(crate) const FIELDS_LIMIT_DEFAULT: usize = 1_000;
pub(crate) const FIELDS_LIMIT_MAX: usize = 50_000;
/// The most bytes the list of a `fields` answer takes, as serialized; past
/// it the list is cut as at `limit`. A page's 20,000 names of the usual
/// length take about 2.5 MiB.
pub(crate) const FIELDS_LIST_BYTES: usize = 8 * 1024 * 1024;
/// The longest name `fields` lists; a longer one is left out and the list
/// marked truncated, so that every name listed can be asked for. Real paths
/// take a few hundred bytes at most.
pub(crate) const FIELDS_NAME_MAX_BYTES: usize = 1024;
pub(crate) const SUGGEST_LIMIT_DEFAULT: usize = 50;
pub(crate) const SUGGEST_LIMIT_MAX: usize = 200;
/// The most bytes a `record` answer takes, as serialized: past it every
/// value is cut at the longest length that fits, and marked as `rows` marks
/// its cuts.
pub(crate) const RECORD_MAX_BYTES: usize = 8 * 1024 * 1024;
/// The most conditions a `where` holds. Each `regex` or `contains` one is a
/// compiled program of up to about 12 MiB that every worker reading a file
/// builds; a page asks a handful.
pub(crate) const CONDITIONS_MAX: usize = 64;
/// The version of [`Next`]; a continuation of another version is refused.
pub(crate) const NEXT_VERSION: u32 = 1;
/// The most files a continuation asks one call to take: what the server
/// writes into `next.files` at most, and what a `next` it is sent back is
/// clamped to.
pub(crate) const MAX_FILES_PER_CALL: usize = 65_536;

// The largest answer of each operation under these limits, against the
// link's 16 MiB (`otel_bridge::IPC_MAX_MESSAGE_SIZE`); `status` adds a few
// KiB besides (its issues name one file each, with a count):
//
// - rows: at most `max_bytes`, 8 MiB, counted as serialized; the first row
//   alone is cut further until it fits.
// - stats: 14.7 MiB with every count at its largest (20 digits) and every
//   text escaped at six bytes a byte (the test
//   `the_largest_stats_answer_fits_the_link`): with `by`, 2,000 buckets of
//   201 series (10.4 MiB), the series' names cut at 256 bytes (0.3 MiB);
//   `values` 32 keys of 128 KiB (4 MiB); and the keys and `by` as the
//   request gives them, each twice (in its section and in an `uncounted`
//   issue; keys of 250 bytes in the test). Without `by`, 10,000 buckets
//   take 1.4 MiB.
// - search: the members of a `rows` answer and of a `stats` answer, which
//   at their largest (8 MiB and 14.7 MiB) would pass the link together, so
//   the two are bounded together when the request is parsed
//   (`search_rows_bytes`): the lines get what the link leaves once the
//   most this request's statistics can take (`sections_bytes_max`, from
//   its own buckets, `by` and keys) and `SEARCH_REST_BYTES` are set aside,
//   and never more than `max_bytes`. The largest statistics the limits
//   allow, with keys of 250 bytes, can take 15,790,544 bytes by that
//   measure, which leaves the lines 921,136 (the test
//   `the_largest_search_answer_fits_the_link`: an answer of 16,312,073
//   bytes); a request whose statistics leave less than
//   `ROWS_MAX_BYTES_MIN` (keys of tens of KiB) is refused. A page's
//   request (a few hundred buckets, a few keys) keeps its `max_bytes`.
// - fields: the list at most `FIELDS_LIST_BYTES`, 8 MiB, counted as
//   serialized; no name over `FIELDS_NAME_MAX_BYTES`, so one entry takes at
//   most about 6.2 KiB escaped (the test
//   `the_largest_fields_answer_fits_the_link`: 8,404,123 bytes with 50,000
//   names of 1 KiB of control characters, the list 8,387,061).
// - suggest: 200 values cut at 256 bytes: under 0.4 MiB.
// - record: at most `RECORD_MAX_BYTES`, 8 MiB, counted as serialized (the
//   test `a_record_too_large_to_answer_whole_is_cut_or_said`: a body of
//   20 MiB answered in exactly 8 MiB); past it a `too_large` issue of under
//   300 bytes.

/// How many of `items`, from the first, fit `budget` bytes as a serialized
/// list: its opening bracket, then each entry with the comma or the bracket
/// after it.
pub(crate) fn fitting<T: Serialize>(items: &[T], budget: usize) -> usize {
    let mut bytes = 1;
    for (i, item) in items.iter().enumerate() {
        bytes += serde_json::to_vec(item)
            .expect("serializing strings and numbers to work")
            .len()
            + 1;
        if bytes > budget {
            return i;
        }
    }
    items.len()
}

// ── Errors ──────────────────────────────────────────────────────────

/// A request that cannot be understood: answered with HTTP 400 and
/// `{"error": {"code", "message", "at"}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct WireError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
    /// The JSON pointer of the part of the request at fault
    /// (`/query/where/1/key`); absent when it is the body as a whole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) at: Option<String>,
}

impl WireError {
    fn new(code: &'static str, at: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            at: Some(at.into()),
        }
    }

    fn shape(at: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new("invalid_request", at, message)
    }

    /// The plugin error the bridge answers with HTTP 400 and this body.
    pub(crate) fn into_plugin_error(self) -> netdata_plugin_error::NetdataPluginError {
        #[derive(Serialize)]
        struct Body {
            error: WireError,
        }
        let body = serde_json::to_string(&Body { error: self })
            .expect("serializing a struct of strings to work");
        netdata_plugin_error::NetdataPluginError::BadRequestJson { body }
    }
}

fn filter_error_code(code: sfsq::logs::FilterErrorCode) -> &'static str {
    use sfsq::logs::FilterErrorCode as C;
    match code {
        C::InvalidWindow => "invalid_window",
        C::UnknownKey => "unknown_key",
        C::OperatorNotAllowed => "operator_not_allowed",
        C::RepeatedCondition => "repeated_condition",
        C::NoValues => "no_values",
        C::InvalidNumber => "invalid_number",
        C::InvalidRegex => "invalid_regex",
        C::InvalidId => "invalid_id",
        C::UnknownLevel => "unknown_level",
        C::EmptyTerm => "empty_term",
    }
}

// ── Requests ────────────────────────────────────────────────────────

/// One parsed request.
#[derive(Debug, Clone)]
pub(crate) enum OpRequest {
    Rows(RowsRequest),
    Stats(StatsRequest),
    Search(SearchRequest),
    Fields(FieldsRequest),
    Suggest(SuggestRequest),
    Record(RecordRequest),
}

/// The query `rows`, `stats` and `search` share (design 2.1), validated.
#[derive(Debug, Clone)]
pub(crate) struct Query {
    pub(crate) window: Range<u32>,
    pub(crate) tenant: Option<String>,
    pub(crate) filter: sfsq::logs::LogsFilter,
    pub(crate) plan: sfsq::logs::FilterPlan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Backward,
    Forward,
}

/// Where a `rows` page starts. An anchor is a place in the order of rows.
///
/// - `{"id"}`: the place of that identity (it compares by time, file and
///   rank even when its record is gone). A page does not include the anchor
///   row unless `inclusive`.
/// - `{"time": t}`: the place before the rows of instant `t`; with
///   `inclusive`, the place after them. A backward page takes the rows
///   before the place, a forward page those after it: backward `< t` and
///   forward `>= t`, or with `inclusive` backward `<= t` and forward `> t`.
///
/// So a backward and a forward page from the same anchor partition the rows
/// around it: for a time anchor with the same `inclusive`, for an id anchor
/// with `inclusive` on exactly one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Anchor {
    Id {
        id: sfsq::logs::RecordId,
        inclusive: bool,
    },
    /// An instant in nanoseconds.
    Time { ns: i64, inclusive: bool },
}

#[derive(Debug, Clone)]
pub(crate) struct RowsRequest {
    pub(crate) query: Query,
    pub(crate) limit: usize,
    pub(crate) direction: Direction,
    pub(crate) anchor: Option<Anchor>,
    pub(crate) max_bytes: usize,
    pub(crate) next: Option<Next>,
    /// What this request's continuation is tied to.
    pub(crate) fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Timeline {
    pub(crate) step: u32,
    pub(crate) origin: i64,
    pub(crate) by: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct StatsRequest {
    pub(crate) query: Query,
    pub(crate) timeline: Option<Timeline>,
    pub(crate) values: Vec<String>,
    pub(crate) next: Option<Next>,
    /// What this request's continuation is tied to.
    pub(crate) fingerprint: String,
}

/// The default list of `rows` (newest first from the end of the window, no
/// anchor) with the sections of `stats`, both answered from one reading of
/// the files.
#[derive(Debug, Clone)]
pub(crate) struct SearchRequest {
    /// The list, as the `rows` request it is: backward, without an anchor.
    /// Its `max_bytes` is no more than the link leaves beside the
    /// statistics (`search_rows_bytes`).
    /// Its `next` is the continuation of `search`; its fingerprint is the
    /// one `rows` ties a continuation of the same list to (`then.rows`).
    pub(crate) rows: RowsRequest,
    pub(crate) timeline: Option<Timeline>,
    pub(crate) values: Vec<String>,
    /// What this request's continuation is tied to: what a `stats` request
    /// of the same query and sections ties its own to (`then.stats`).
    pub(crate) fingerprint: String,
}

#[derive(Debug, Clone)]
pub(crate) struct FieldsRequest {
    pub(crate) window: Range<u32>,
    pub(crate) tenant: Option<String>,
    /// Conditions on the service name and namespace only.
    pub(crate) conditions: Vec<sfsq::logs::Condition>,
    /// Lower case, absent when the request has none or an empty one.
    pub(crate) term: Option<String>,
    pub(crate) limit: usize,
    pub(crate) next: Option<Next>,
}

#[derive(Debug, Clone)]
pub(crate) struct SuggestRequest {
    pub(crate) window: Range<u32>,
    pub(crate) tenant: Option<String>,
    /// A stored field or `level`.
    pub(crate) key: String,
    /// As given; empty lists every value.
    pub(crate) term: String,
    pub(crate) limit: usize,
    pub(crate) next: Option<Next>,
}

#[derive(Debug, Clone)]
pub(crate) struct RecordRequest {
    pub(crate) id: sfsq::logs::RecordId,
    pub(crate) tenant: Option<String>,
}

/// The continuation an answer gives when its window is not complete, which
/// the page echoes unchanged. Opaque to the page and self-contained: the
/// server keeps nothing, so it stays valid for as long as the same question
/// is asked. Versioned, and tied to its question by a fingerprint, so that a
/// continuation of another question is refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Next {
    pub(crate) v: u32,
    pub(crate) op: String,
    /// [`fingerprint`] of the question: the window, the tenant, the
    /// conditions and the text, and the operation's parameters that change
    /// the meaning of a part (`stats` and `search`: the grid and the value
    /// keys; `rows`: the direction).
    pub(crate) query: String,
    /// `rows`: the identity of the last row of the page before (its id
    /// text), or past it that of a row the page left out with a file whose
    /// rows could not be read. The call starts after it, exclusive, in the
    /// request's direction, whatever anchor the request still holds; with an
    /// anchor further along, that one. Absent when the page before ended on
    /// no row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) at: Option<String>,
    /// The start of the part still to answer, when it is not the query's
    /// own: a forward `rows` page continues upward from here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<u32>,
    /// The end of the part still to answer: the next call covers
    /// `[after, before)`.
    pub(crate) before: u32,
    /// How many files would have filled this call's budget, judged from
    /// its pace: what the next call takes.
    pub(crate) files: usize,
}

/// The fingerprint of `parts`: FNV-1a over their compact JSON, as 16 hex
/// digits. Stable across processes, so a continuation survives a restart.
pub(crate) fn fingerprint(parts: &Value) -> String {
    let bytes = serde_json::to_vec(parts).expect("serializing a JSON value to work");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// What a request's continuation must carry: its op, the fingerprint of its
/// query and its window.
struct Expected<'a> {
    op: Op,
    fingerprint: &'a str,
    window: &'a Range<u32>,
}

impl Next {
    /// The window of the call this continuation asks for.
    pub(crate) fn window(&self, query_window: &Range<u32>) -> Range<u32> {
        self.after.unwrap_or(query_window.start)..self.before
    }

    /// The identity `at` names; validated when the request was parsed.
    pub(crate) fn at_id(&self) -> Option<sfsq::logs::RecordId> {
        sfsq::logs::RecordId::decode(self.at.as_deref()?)
    }

    fn validate(value: &Value, at: &str, expected: Expected<'_>) -> Result<Next, WireError> {
        let mut next: Next = serde_json::from_value(value.clone()).map_err(|e| {
            WireError::new(
                "invalid_next",
                at,
                format!("`next` is not a continuation: {e}"),
            )
        })?;
        let refuse = |message: &str| Err(WireError::new("invalid_next", at, message.to_string()));
        if next.v != NEXT_VERSION {
            return refuse("`next` is of another version; ask the question again");
        }
        if next.op != expected.op.name() || next.query != expected.fingerprint {
            return refuse("`next` belongs to another question");
        }
        if next.before <= expected.window.start || next.before > expected.window.end {
            return refuse("`next` continues outside the window of the query");
        }
        if let Some(after) = next.after
            && (after < expected.window.start || after >= next.before)
        {
            return refuse("`next` continues outside the window of the query");
        }
        if next.files == 0 {
            return refuse("`next` takes no files");
        }
        // The token is the client's: it bounds a call no more than the
        // server would.
        next.files = next.files.min(MAX_FILES_PER_CALL);
        if let Some(text) = &next.at {
            let at_pointer = format!("{at}/at");
            if expected.op != Op::Rows {
                return Err(WireError::new(
                    "invalid_next",
                    at_pointer,
                    "`at` continues a page of rows only",
                ));
            }
            let window_ns = i64::from(expected.window.start) * 1_000_000_000
                ..i64::from(expected.window.end) * 1_000_000_000;
            match sfsq::logs::RecordId::decode(text) {
                Some(id) if window_ns.contains(&id.timestamp_ns) => {}
                Some(_) => {
                    return Err(WireError::new(
                        "invalid_next",
                        at_pointer,
                        "`at` is outside the window of the query",
                    ));
                }
                None => {
                    return Err(WireError::new(
                        "invalid_next",
                        at_pointer,
                        "`at` is not the identity of a record",
                    ));
                }
            }
        }
        Ok(next)
    }
}

/// Parse and validate a request of the operations. `body` is the call's
/// JSON, an object with `op`.
pub(crate) fn parse_request(body: &Value) -> Result<OpRequest, WireError> {
    let Some(object) = body.as_object() else {
        return Err(WireError {
            code: "invalid_request",
            message: "the request is not a JSON object".to_string(),
            at: None,
        });
    };
    let mut fields = Fields::new(object, "");
    let op_name = fields.required_str("op")?;
    let Some(op) = Op::parse(op_name) else {
        return Err(WireError::new(
            "unknown_op",
            "/op",
            format!(
                "`{op_name}` is not an operation; the operations are rows, stats, search, fields, suggest and record"
            ),
        ));
    };
    let request = match op {
        Op::Rows => OpRequest::Rows(parse_rows(&mut fields)?),
        Op::Stats => OpRequest::Stats(parse_stats(&mut fields)?),
        Op::Search => OpRequest::Search(parse_search(&mut fields)?),
        Op::Fields => OpRequest::Fields(parse_fields(&mut fields)?),
        Op::Suggest => OpRequest::Suggest(parse_suggest(&mut fields)?),
        Op::Record => OpRequest::Record(parse_record(&mut fields)?),
    };
    fields.finish()?;
    Ok(request)
}

/// The members of one JSON object, read once each; what is left at the end
/// is unknown and refused.
struct Fields<'a> {
    object: &'a Map<String, Value>,
    prefix: String,
    read: Vec<&'static str>,
}

impl<'a> Fields<'a> {
    fn new(object: &'a Map<String, Value>, prefix: &str) -> Self {
        Self {
            object,
            prefix: prefix.to_string(),
            read: Vec::new(),
        }
    }

    /// The JSON pointer of member `key`.
    fn path(&self, key: &str) -> String {
        format!("{}/{key}", self.prefix)
    }

    fn get(&mut self, key: &'static str) -> Option<&'a Value> {
        self.read.push(key);
        match self.object.get(key) {
            None | Some(Value::Null) => None,
            Some(value) => Some(value),
        }
    }

    fn required(&mut self, key: &'static str) -> Result<&'a Value, WireError> {
        let path = self.path(key);
        self.get(key)
            .ok_or_else(|| WireError::shape(path, format!("`{key}` is required")))
    }

    fn required_str(&mut self, key: &'static str) -> Result<&'a str, WireError> {
        let path = self.path(key);
        let value = self.required(key)?;
        value
            .as_str()
            .ok_or_else(|| WireError::shape(path, format!("`{key}` must be a string")))
    }

    fn optional_str(&mut self, key: &'static str) -> Result<Option<&'a str>, WireError> {
        let path = self.path(key);
        match self.get(key) {
            None => Ok(None),
            Some(value) => value
                .as_str()
                .map(Some)
                .ok_or_else(|| WireError::shape(path, format!("`{key}` must be a string"))),
        }
    }

    fn optional_bool(&mut self, key: &'static str) -> Result<Option<bool>, WireError> {
        let path = self.path(key);
        match self.get(key) {
            None => Ok(None),
            Some(value) => value
                .as_bool()
                .map(Some)
                .ok_or_else(|| WireError::shape(path, format!("`{key}` must be true or false"))),
        }
    }

    fn required_seconds(&mut self, key: &'static str) -> Result<u32, WireError> {
        let path = self.path(key);
        let value = self.required(key)?;
        value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| {
                WireError::new(
                    "invalid_window",
                    path,
                    format!("`{key}` must be whole seconds since the epoch"),
                )
            })
    }

    fn optional_count(
        &mut self,
        key: &'static str,
        default: usize,
        range: std::ops::RangeInclusive<usize>,
    ) -> Result<usize, WireError> {
        let path = self.path(key);
        let Some(value) = self.get(key) else {
            return Ok(default);
        };
        let n = value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| range.contains(n));
        n.ok_or_else(|| {
            WireError::new(
                "out_of_range",
                path,
                format!(
                    "`{key}` must be a whole number from {} to {}",
                    range.start(),
                    range.end()
                ),
            )
        })
    }

    fn optional_object(&mut self, key: &'static str) -> Result<Option<Fields<'a>>, WireError> {
        let path = self.path(key);
        match self.get(key) {
            None => Ok(None),
            Some(Value::Object(object)) => Ok(Some(Fields::new(object, &path))),
            Some(_) => Err(WireError::shape(path, format!("`{key}` must be an object"))),
        }
    }

    fn optional_array(&mut self, key: &'static str) -> Result<Option<&'a Vec<Value>>, WireError> {
        let path = self.path(key);
        match self.get(key) {
            None => Ok(None),
            Some(Value::Array(items)) => Ok(Some(items)),
            Some(_) => Err(WireError::shape(path, format!("`{key}` must be an array"))),
        }
    }

    fn finish(self) -> Result<(), WireError> {
        for key in self.object.keys() {
            if !self.read.contains(&key.as_str()) {
                return Err(WireError::shape(
                    self.path(key),
                    format!("`{key}` is not a member of this request"),
                ));
            }
        }
        Ok(())
    }
}

/// The window `[after, before)` of whole seconds, refused when empty.
fn window(fields: &mut Fields<'_>) -> Result<Range<u32>, WireError> {
    let after = fields.required_seconds("after")?;
    let before = fields.required_seconds("before")?;
    if after >= before {
        return Err(WireError::new(
            "invalid_window",
            fields.path("after"),
            format!("the window [{after}, {before}) is empty"),
        ));
    }
    Ok(after..before)
}

/// One condition of a `where`, at `at`.
fn condition(value: &Value, at: &str) -> Result<sfsq::logs::Condition, WireError> {
    let Some(object) = value.as_object() else {
        return Err(WireError::shape(at, "a condition must be an object"));
    };
    let mut fields = Fields::new(object, at);
    let key = fields.required_str("key")?.to_string();
    let op = fields.required_str("op")?;
    let operator = match op {
        "in" | "not_in" => {
            let values_at = fields.path("values");
            let Some(items) = fields.optional_array("values")? else {
                return Err(WireError::shape(
                    values_at,
                    format!("`{op}` takes `values`, a list"),
                ));
            };
            let mut values = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                match item {
                    Value::Null => values.push(None),
                    Value::String(text) => values.push(Some(text.clone())),
                    _ => {
                        return Err(WireError::shape(
                            format!("{values_at}/{i}"),
                            "a value must be a string or null",
                        ));
                    }
                }
            }
            if op == "in" {
                sfsq::logs::Operator::In(values)
            } else {
                sfsq::logs::Operator::NotIn(values)
            }
        }
        "contains" | "regex" | "gt" | "gte" | "lt" | "lte" => {
            let value = fields.required_str("value")?.to_string();
            match op {
                "contains" => sfsq::logs::Operator::Contains(value),
                "regex" => sfsq::logs::Operator::Regex(value),
                "gt" => sfsq::logs::Operator::Gt(value),
                "gte" => sfsq::logs::Operator::Gte(value),
                "lt" => sfsq::logs::Operator::Lt(value),
                _ => sfsq::logs::Operator::Lte(value),
            }
        }
        other => {
            return Err(WireError::new(
                "unknown_operator",
                fields.path("op"),
                format!(
                    "`{other}` is not an operator; the operators are in, not_in, contains, regex, gt, gte, lt and lte"
                ),
            ));
        }
    };
    fields.finish()?;
    Ok(sfsq::logs::Condition { key, operator })
}

fn conditions(
    fields: &mut Fields<'_>,
    key: &'static str,
) -> Result<Vec<sfsq::logs::Condition>, WireError> {
    let at = fields.path(key);
    let mut out = Vec::new();
    if let Some(items) = fields.optional_array(key)? {
        if items.len() > CONDITIONS_MAX {
            return Err(WireError::new(
                "out_of_range",
                at,
                format!("`{key}` takes at most {CONDITIONS_MAX} conditions"),
            ));
        }
        for (i, item) in items.iter().enumerate() {
            out.push(condition(item, &format!("{at}/{i}"))?);
        }
    }
    Ok(out)
}

fn text(fields: &mut Fields<'_>) -> Result<Option<sfsq::logs::Text>, WireError> {
    let Some(mut text) = fields.optional_object("text")? else {
        return Ok(None);
    };
    let value = text.required_str("value")?.to_string();
    let matching = match text.optional_str("match")? {
        None | Some("contains") => sfsq::logs::TextMatch::Contains,
        Some("equals") => sfsq::logs::TextMatch::Equals,
        Some(other) => {
            return Err(WireError::shape(
                text.path("match"),
                format!("`{other}` is not a match; it is contains or equals"),
            ));
        }
    };
    let scope = match text.optional_str("scope")? {
        None | Some("body") => sfsq::logs::TextScope::Body,
        Some("all") => sfsq::logs::TextScope::All,
        Some(other) => {
            return Err(WireError::shape(
                text.path("scope"),
                format!("`{other}` is not a scope; it is body or all"),
            ));
        }
    };
    text.finish()?;
    Ok(Some(sfsq::logs::Text {
        value,
        matching,
        scope,
    }))
}

/// The pointer a filter error points at, under `prefix` (`/query` or
/// empty).
fn filter_error(e: sfsq::logs::FilterError, prefix: &str) -> WireError {
    let at = match e.at {
        sfsq::logs::At::Window => format!("{prefix}/after"),
        sfsq::logs::At::Condition(i) => format!("{prefix}/where/{i}"),
        sfsq::logs::At::Text => format!("{prefix}/text"),
    };
    WireError::new(filter_error_code(e.code), at, e.message)
}

fn query(fields: &mut Fields<'_>) -> Result<Query, WireError> {
    let at = fields.path("query");
    let Some(mut q) = fields.optional_object("query")? else {
        return Err(WireError::shape(at, "`query` is required"));
    };
    let window = window(&mut q)?;
    let tenant = q.optional_str("tenant")?.map(str::to_string);
    let conditions = conditions(&mut q, "where")?;
    let text = text(&mut q)?;
    q.finish()?;
    let filter = sfsq::logs::LogsFilter {
        after: i64::from(window.start),
        before: i64::from(window.end),
        conditions,
        text,
    };
    let plan = filter.plan().map_err(|e| filter_error(e, "/query"))?;
    Ok(Query {
        window,
        tenant,
        filter,
        plan,
    })
}

/// The tenant a request reads, by the query-side rule of the existing
/// request: omitted, empty or invalid is the default tenant.
pub(crate) fn tenant_id(tenant: Option<&str>) -> file_registry::TenantId {
    file_registry::TenantId::resolve_query(tenant)
}

fn condition_parts(conditions: &[sfsq::logs::Condition]) -> Value {
    let mut parts = Vec::with_capacity(conditions.len());
    for c in conditions {
        let operator = match &c.operator {
            sfsq::logs::Operator::In(values) => serde_json::json!(["in", values]),
            sfsq::logs::Operator::NotIn(values) => serde_json::json!(["not_in", values]),
            sfsq::logs::Operator::Contains(v) => serde_json::json!(["contains", v]),
            sfsq::logs::Operator::Regex(v) => serde_json::json!(["regex", v]),
            sfsq::logs::Operator::Gt(v) => serde_json::json!(["gt", v]),
            sfsq::logs::Operator::Gte(v) => serde_json::json!(["gte", v]),
            sfsq::logs::Operator::Lt(v) => serde_json::json!(["lt", v]),
            sfsq::logs::Operator::Lte(v) => serde_json::json!(["lte", v]),
        };
        parts.push(serde_json::json!([c.key, operator]));
    }
    Value::Array(parts)
}

impl Query {
    /// What a continuation of this query is tied to: the window, the
    /// tenant as read, the conditions and the text.
    pub(crate) fn fingerprint(&self) -> String {
        let text = self.filter.text.as_ref().map(|t| {
            let matching = match t.matching {
                sfsq::logs::TextMatch::Contains => "contains",
                sfsq::logs::TextMatch::Equals => "equals",
            };
            let scope = match t.scope {
                sfsq::logs::TextScope::Body => "body",
                sfsq::logs::TextScope::All => "all",
            };
            serde_json::json!([t.value, matching, scope])
        });
        fingerprint(&serde_json::json!([
            self.window.start,
            self.window.end,
            tenant_id(self.tenant.as_deref()).as_str(),
            condition_parts(&self.filter.conditions),
            text,
        ]))
    }
}

impl SuggestRequest {
    /// What a continuation of this request is tied to: everything that
    /// changes what a part lists.
    pub(crate) fn fingerprint(&self) -> String {
        fingerprint(&serde_json::json!([
            self.window.start,
            self.window.end,
            tenant_id(self.tenant.as_deref()).as_str(),
            self.key,
            self.term,
            self.limit,
        ]))
    }
}

impl FieldsRequest {
    pub(crate) fn fingerprint(&self) -> String {
        fingerprint(&serde_json::json!([
            self.window.start,
            self.window.end,
            tenant_id(self.tenant.as_deref()).as_str(),
            condition_parts(&self.conditions),
        ]))
    }
}

fn next(
    fields: &mut Fields<'_>,
    op: Op,
    fingerprint: &str,
    window: &Range<u32>,
) -> Result<Option<Next>, WireError> {
    let at = fields.path("next");
    match fields.get("next") {
        None => Ok(None),
        Some(value) => Next::validate(
            value,
            &at,
            Expected {
                op,
                fingerprint,
                window,
            },
        )
        .map(Some),
    }
}

fn parse_rows(fields: &mut Fields<'_>) -> Result<RowsRequest, WireError> {
    let query = query(fields)?;
    let limit = fields.optional_count("limit", ROWS_LIMIT_DEFAULT, 1..=ROWS_LIMIT_MAX)?;
    let direction = match fields.optional_str("direction")? {
        None | Some("backward") => Direction::Backward,
        Some("forward") => Direction::Forward,
        Some(other) => {
            return Err(WireError::shape(
                fields.path("direction"),
                format!("`{other}` is not a direction; it is backward or forward"),
            ));
        }
    };
    let anchor = match fields.optional_object("anchor")? {
        None => None,
        Some(mut anchor) => {
            let id = anchor.optional_str("id")?;
            let time = anchor.optional_str("time")?;
            let inclusive = anchor.optional_bool("inclusive")?.unwrap_or(false);
            let parsed = match (id, time) {
                (Some(id), None) => {
                    let id = sfsq::logs::RecordId::decode(id).ok_or_else(|| {
                        WireError::new(
                            "invalid_anchor",
                            anchor.path("id"),
                            "`id` is not the identity of a record",
                        )
                    })?;
                    Anchor::Id { id, inclusive }
                }
                (None, Some(time)) => {
                    let ns = parse_ns(time).ok_or_else(|| {
                        WireError::new(
                            "invalid_anchor",
                            anchor.path("time"),
                            "`time` must be nanoseconds since the epoch, as a string of digits",
                        )
                    })?;
                    Anchor::Time { ns, inclusive }
                }
                _ => {
                    return Err(WireError::new(
                        "invalid_anchor",
                        fields.path("anchor"),
                        "`anchor` takes one of `id` and `time`",
                    ));
                }
            };
            anchor.finish()?;
            let ns = match &parsed {
                Anchor::Id { id, .. } => id.timestamp_ns,
                Anchor::Time { ns, .. } => *ns,
            };
            let window_ns = query.plan.window_ns();
            if !window_ns.contains(&ns) {
                return Err(WireError::new(
                    "invalid_anchor",
                    fields.path("anchor"),
                    "the anchor is outside the window of the query",
                ));
            }
            Some(parsed)
        }
    };
    let max_bytes = fields.optional_count(
        "max_bytes",
        ROWS_MAX_BYTES_DEFAULT,
        ROWS_MAX_BYTES_MIN..=ROWS_MAX_BYTES_MAX,
    )?;
    let fingerprint = rows_fingerprint(&query, direction);
    let next = next(fields, Op::Rows, &fingerprint, &query.window)?;
    Ok(RowsRequest {
        query,
        limit,
        direction,
        anchor,
        max_bytes,
        next,
        fingerprint,
    })
}

/// What a continuation of a list of `query` in `direction` is tied to.
fn rows_fingerprint(query: &Query, direction: Direction) -> String {
    let direction_word = match direction {
        Direction::Backward => "backward",
        Direction::Forward => "forward",
    };
    fingerprint(&serde_json::json!([query.fingerprint(), direction_word]))
}

/// Nanoseconds written as decimal digits, with an optional minus sign.
fn parse_ns(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// A key a statistic is counted by: a stored field or `level`, not an id
/// column (ids have no values to count).
fn statistic_key(key: &str, at: String) -> Result<String, WireError> {
    match sfsq::logs::key_kind(key) {
        Some(sfsq::logs::KeyKind::Field | sfsq::logs::KeyKind::Level) => Ok(key.to_string()),
        Some(sfsq::logs::KeyKind::TraceId | sfsq::logs::KeyKind::SpanId) => Err(WireError::new(
            "key_not_allowed",
            at,
            format!("`{key}` holds ids; its values are not counted"),
        )),
        None => Err(WireError::new(
            "unknown_key",
            at,
            format!("`{key}` is not a key"),
        )),
    }
}

/// The sections of statistics a request of `op` asks over `query`
/// (`timeline`, `values`; at least one), and what a continuation of them is
/// tied to.
fn sections(
    fields: &mut Fields<'_>,
    query: &Query,
    op: Op,
) -> Result<(Option<Timeline>, Vec<String>, String), WireError> {
    let timeline = match fields.optional_object("timeline")? {
        None => None,
        Some(mut t) => {
            let step_at = t.path("step");
            let step = t
                .required("step")?
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0)
                .ok_or_else(|| {
                    WireError::new(
                        "out_of_range",
                        step_at.clone(),
                        "`step` must be whole seconds, at least one",
                    )
                })?;
            let origin_at = t.path("origin");
            let origin = match t.get("origin") {
                None => 0,
                Some(value) => value.as_i64().ok_or_else(|| {
                    WireError::new(
                        "out_of_range",
                        origin_at,
                        "`origin` must be whole seconds since the epoch",
                    )
                })?,
            };
            let by_at = t.path("by");
            let by = match t.optional_str("by")? {
                None => None,
                Some(key) => Some(statistic_key(key, by_at)?),
            };
            t.finish()?;
            let width = u64::from(query.window.end - query.window.start);
            let buckets = width.div_ceil(u64::from(step));
            if buckets > STATS_BUCKETS_MAX {
                return Err(WireError::new(
                    "out_of_range",
                    step_at,
                    format!(
                        "the window would have more than {STATS_BUCKETS_MAX} buckets of this step"
                    ),
                ));
            }
            // Each bucket of a timeline by a key can list every series.
            let by_buckets_max = STATS_CELLS_MAX / STATS_BY_VALUES_MAX as u64;
            if by.is_some() && buckets > by_buckets_max {
                return Err(WireError::new(
                    "out_of_range",
                    step_at,
                    format!(
                        "with `by`, the window would have more than {by_buckets_max} buckets of this step"
                    ),
                ));
            }
            Some(Timeline { step, origin, by })
        }
    };
    let values_at = fields.path("values");
    let mut values = Vec::new();
    if let Some(items) = fields.optional_array("values")? {
        if items.len() > STATS_VALUES_KEYS_MAX {
            return Err(WireError::new(
                "out_of_range",
                values_at,
                format!("`values` takes at most {STATS_VALUES_KEYS_MAX} keys"),
            ));
        }
        for (i, item) in items.iter().enumerate() {
            let at = format!("{values_at}/{i}");
            let Some(object) = item.as_object() else {
                return Err(WireError::shape(
                    at,
                    "an entry of `values` must be an object",
                ));
            };
            let mut entry = Fields::new(object, &at);
            let key = entry.required_str("key")?;
            let key = statistic_key(key, entry.path("key"))?;
            entry.finish()?;
            if values.contains(&key) {
                return Err(WireError::new(
                    "repeated_key",
                    at,
                    format!("`{key}` is asked twice"),
                ));
            }
            values.push(key);
        }
    }
    if timeline.is_none() && values.is_empty() {
        return Err(WireError::shape(
            fields.path("timeline"),
            format!("`{}` asks for a `timeline`, `values`, or both", op.name()),
        ));
    }
    // The parts of one question add only under one grid and one set of
    // keys, so they are part of what a continuation is tied to.
    let grid = timeline
        .as_ref()
        .map(|t| serde_json::json!([t.step, t.origin, t.by]));
    let fingerprint = fingerprint(&serde_json::json!([query.fingerprint(), grid, values]));
    Ok((timeline, values, fingerprint))
}

fn parse_stats(fields: &mut Fields<'_>) -> Result<StatsRequest, WireError> {
    let query = query(fields)?;
    let (timeline, values, fingerprint) = sections(fields, &query, Op::Stats)?;
    let next = next(fields, Op::Stats, &fingerprint, &query.window)?;
    Ok(StatsRequest {
        query,
        timeline,
        values,
        next,
        fingerprint,
    })
}

/// What a `search` answer may take besides its lines and its statistics:
/// the rest of `status` (its issues name one file each), the two
/// continuations of `then` and the names of the members.
const SEARCH_REST_BYTES: usize = 64 * 1024;

/// The most bytes the statistics of this request can take in an answer, as
/// serialized: its sections with every list full, every count at its
/// largest and every text escaped at six bytes a byte, and their
/// `uncounted` issues.
fn sections_bytes_max(
    window: &Range<u32>,
    timeline: Option<&Timeline>,
    values: &[String],
) -> usize {
    fn len<T: Serialize>(value: &T) -> usize {
        serde_json::to_vec(value)
            .expect("serializing strings and numbers to work")
            .len()
    }
    let uncounted = |section: &'static str, key: &str| {
        let issue = Issue::Uncounted {
            section,
            key: key.to_string(),
            records: u64::MAX,
            files: u64::MAX,
        };
        len(&issue) + 1
    };

    let mut bytes = 0;
    if let Some(timeline) = timeline {
        let series = match timeline.by {
            Some(_) => STATS_BY_VALUES_MAX + 1,
            None => 0,
        };
        let head = TimelineWire {
            step: timeline.step,
            origin: timeline.origin,
            by: timeline.by.clone(),
            series: timeline.by.as_ref().map(|_| Vec::new()),
            cut: (0..series).collect(),
            buckets: Vec::new(),
        };
        let bucket = BucketWire {
            start: u32::MAX,
            end: u32::MAX,
            count: u64::MAX,
            by: timeline
                .by
                .as_ref()
                .map(|_| vec![(STATS_BY_VALUES_MAX, u64::MAX); series]),
            uncounted: Some(u64::MAX),
            unlisted: Some(u64::MAX),
        };
        // The slots of the grid that touch the window: one more than its
        // width holds when it does not start on the grid.
        let width = u64::from(window.end - window.start);
        let buckets = width.div_ceil(u64::from(timeline.step)) as usize + 1;
        // A series' text is cut by the engine; with its quotes and comma.
        let text = sfsq::logs::DISPLAY_MAX_BYTES * 6 + 3;
        bytes += len(&head) + series * text + buckets * (len(&bucket) + 1);
        if let Some(key) = &timeline.by {
            bytes += uncounted("timeline", key);
        }
    }
    for key in values {
        let head = ValuesWire::Countable {
            key: key.clone(),
            countable: true,
            matches: u64::MAX,
            null: u64::MAX,
            values: Vec::new(),
            cut: (0..STATS_VALUES_MAX).collect(),
            truncated: false,
        };
        bytes += len(&head) + 1 + STATS_VALUES_KEY_BYTES + uncounted("values", key);
    }
    bytes
}

/// The byte budget of the lines of a `search` answer: `max_bytes`, or what
/// the link leaves beside the most the statistics can take when that is
/// less, so that the answer fits the link whatever the files hold. The
/// statistics are counted after the lines are cut, so their real size
/// cannot bound the lines; their largest can.
fn search_rows_bytes(
    query: &Query,
    timeline: Option<&Timeline>,
    values: &[String],
    max_bytes: usize,
) -> Result<usize, WireError> {
    let mut beside = sections_bytes_max(&query.window, timeline, values) + SEARCH_REST_BYTES;
    // `status.searched` can name every condition's key.
    for condition in &query.filter.conditions {
        beside += condition.key.len() * 6 + 3;
    }
    let link = otel_bridge::IPC_MAX_MESSAGE_SIZE;
    let left = link.saturating_sub(beside);
    if left < ROWS_MAX_BYTES_MIN {
        return Err(WireError {
            code: "out_of_range",
            message: format!(
                "the statistics of this request can take {beside} of the {link} bytes an answer \
                 may take, which leaves no room for lines; ask fewer buckets (a larger \
                 `timeline.step`), no `timeline.by`, fewer `values`, or shorter keys"
            ),
            at: None,
        });
    }
    Ok(max_bytes.min(left))
}

/// `direction` and `anchor` are not read, so they are refused as any member
/// a request does not have: `search` answers the default list only.
fn parse_search(fields: &mut Fields<'_>) -> Result<SearchRequest, WireError> {
    let query = query(fields)?;
    let limit = fields.optional_count("limit", ROWS_LIMIT_DEFAULT, 1..=ROWS_LIMIT_MAX)?;
    let max_bytes = fields.optional_count(
        "max_bytes",
        ROWS_MAX_BYTES_DEFAULT,
        ROWS_MAX_BYTES_MIN..=ROWS_MAX_BYTES_MAX,
    )?;
    let (timeline, values, fingerprint) = sections(fields, &query, Op::Search)?;
    let max_bytes = search_rows_bytes(&query, timeline.as_ref(), &values, max_bytes)?;
    let next = next(fields, Op::Search, &fingerprint, &query.window)?;
    let direction = Direction::Backward;
    Ok(SearchRequest {
        rows: RowsRequest {
            fingerprint: rows_fingerprint(&query, direction),
            query,
            limit,
            direction,
            anchor: None,
            max_bytes,
            next,
        },
        timeline,
        values,
        fingerprint,
    })
}

/// The keys whose conditions choose files: a file holds one stream.
pub(crate) const SERVICE_NAME: &str = "resource.attributes.service.name";
pub(crate) const SERVICE_NAMESPACE: &str = "resource.attributes.service.namespace";

fn parse_fields(fields: &mut Fields<'_>) -> Result<FieldsRequest, WireError> {
    let window = window(fields)?;
    let tenant = fields.optional_str("tenant")?.map(str::to_string);
    let where_at = fields.path("where");
    let conditions = conditions(fields, "where")?;
    for (i, c) in conditions.iter().enumerate() {
        let membership = matches!(
            c.operator,
            sfsq::logs::Operator::In(_) | sfsq::logs::Operator::NotIn(_)
        );
        if (c.key != SERVICE_NAME && c.key != SERVICE_NAMESPACE) || !membership {
            return Err(WireError::new(
                "condition_not_allowed",
                format!("{where_at}/{i}"),
                "`fields` takes only `in` and `not_in` on the service name and namespace",
            ));
        }
    }
    // The values of the conditions are checked as a query checks them.
    let filter = sfsq::logs::LogsFilter {
        after: i64::from(window.start),
        before: i64::from(window.end),
        conditions,
        text: None,
    };
    filter.plan().map_err(|e| filter_error(e, ""))?;
    let term = fields
        .optional_str("term")?
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase);
    let limit = fields.optional_count("limit", FIELDS_LIMIT_DEFAULT, 1..=FIELDS_LIMIT_MAX)?;
    let mut request = FieldsRequest {
        window,
        tenant,
        conditions: filter.conditions,
        term,
        limit,
        next: None,
    };
    request.next = next(fields, Op::Fields, &request.fingerprint(), &request.window)?;
    Ok(request)
}

fn parse_suggest(fields: &mut Fields<'_>) -> Result<SuggestRequest, WireError> {
    let window = window(fields)?;
    let tenant = fields.optional_str("tenant")?.map(str::to_string);
    let key_at = fields.path("key");
    let key = fields.required_str("key")?;
    let key = statistic_key(key, key_at.clone()).map_err(|e| match e.code {
        "key_not_allowed" => WireError::new(
            "key_not_allowed",
            key_at,
            format!("`{key}` has no completion"),
        ),
        _ => e,
    })?;
    let term_at = fields.path("term");
    let term = fields.optional_str("term")?.unwrap_or_default().to_string();
    if !term.is_empty() && sfst::ContainsMatcher::new(&term).is_none() {
        return Err(WireError::new(
            "out_of_range",
            term_at,
            "`term` is too long to search",
        ));
    }
    let limit = fields.optional_count("limit", SUGGEST_LIMIT_DEFAULT, 1..=SUGGEST_LIMIT_MAX)?;
    let mut request = SuggestRequest {
        window,
        tenant,
        key,
        term,
        limit,
        next: None,
    };
    request.next = next(fields, Op::Suggest, &request.fingerprint(), &request.window)?;
    Ok(request)
}

fn parse_record(fields: &mut Fields<'_>) -> Result<RecordRequest, WireError> {
    let id_at = fields.path("id");
    let id = fields.required_str("id")?;
    let id = sfsq::logs::RecordId::decode(id).ok_or_else(|| {
        WireError::new("invalid_id", id_at, "`id` is not the identity of a record")
    })?;
    let tenant = fields.optional_str("tenant")?.map(str::to_string);
    Ok(RecordRequest { id, tenant })
}

// ── Answers ─────────────────────────────────────────────────────────

/// What every answer of the operations carries (design 2.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Status {
    pub(crate) complete: bool,
    pub(crate) covered: Covered,
    /// Present exactly when `complete` is false; a `search` answer that
    /// carries `then` has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) next: Option<Next>,
    pub(crate) remaining: RemainingWire,
    /// Seconds since the epoch: no record before this instant can still
    /// arrive.
    pub(crate) settled_before: u32,
    /// The conditions (by key, and `text`) that were searched by reading
    /// rows in sealed files.
    pub(crate) searched: Vec<String>,
    pub(crate) issues: Vec<Issue>,
    /// The wall time this call took on the server, in milliseconds.
    pub(crate) took_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Covered {
    pub(crate) after: u32,
    pub(crate) before: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct RemainingWire {
    pub(crate) files: u64,
    pub(crate) bytes: u64,
}

/// One thing that makes an answer less than the whole truth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Issue {
    /// Files that could not be read. In `rows` also the files whose rows
    /// could not be read once chosen for the page: their rows are left out,
    /// and every page that would have held some of them names them.
    SourceFailed { files: u64, detail: String },
    /// Records that matched but could not be attributed to a value of
    /// `key`, in the `section` of a `stats` answer (`timeline` or
    /// `values`): the same key can be in both, counted under different
    /// conditions.
    Uncounted {
        section: &'static str,
        key: String,
        records: u64,
        files: u64,
    },
    /// Files that exist only in remote storage and were not fetched.
    RemoteUnavailable { files: u64, detail: String },
    /// A walk that ended at its budget.
    Budget { detail: String },
    /// The file of a `rows` anchor is gone (retention); the page continued
    /// from the anchor's identity.
    AnchorGone { detail: String },
    /// A `record` whose answer would pass [`RECORD_MAX_BYTES`] even with
    /// every value cut to nothing: its keys alone are too many.
    TooLarge {
        /// The whole answer's size, as serialized.
        bytes: u64,
        detail: String,
    },
}

/// The answer to a call over the limit of calls in flight: no data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BusyAnswer {
    pub(crate) status: BusyStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BusyStatus {
    pub(crate) busy: bool,
    pub(crate) retry_after_ms: u64,
}

/// One field name of `fields`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct FieldInfo {
    pub(crate) key: String,
    /// The kinds of its values, in the words of `otel-traces`.
    pub(crate) kinds: Vec<&'static str>,
    /// `low`, `mid` or `high`: the highest class any covered file gives it.
    pub(crate) class: &'static str,
    /// In how many services' files it appears.
    pub(crate) services: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct FieldsAnswer {
    pub(crate) fields: Vec<FieldInfo>,
    /// The services of the covered files.
    pub(crate) services: usize,
    /// How many names matched `term` before `limit` or
    /// [`FIELDS_LIST_BYTES`] cut the list, those too long to list
    /// ([`FIELDS_NAME_MAX_BYTES`]) included.
    pub(crate) matched: usize,
    /// Fewer names listed than matched.
    pub(crate) truncated: bool,
    pub(crate) status: Status,
}

/// A value on the wire: stored text, `None` for "no value".
pub(crate) type WireValue = Option<String>;

/// One record of `rows` and `record` (design 2.3). Defined here for the
/// steps that fill it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RowWire {
    pub(crate) id: String,
    /// Nanoseconds, as a string.
    pub(crate) t: String,
    /// `record` or `observed`: what `t` is (`ingested` cannot be told
    /// from the stored data and is never given).
    pub(crate) t_source: &'static str,
    /// Indices into the answer's `resources` and `scopes`.
    pub(crate) resource: usize,
    pub(crate) scope: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) severity_text: Option<String>,
    /// As stored: text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) severity_number: Option<String>,
    /// `trace` to `fatal`, `unknown`, or `null`.
    pub(crate) level: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) trace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) span_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) flags: Option<u32>,
    /// Nanoseconds, as a string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) observed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) event_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) body: Option<String>,
    /// The record's own fields as pairs, several for a field of several
    /// values.
    pub(crate) fields: Vec<(String, String)>,
    /// Values cut at 16 KiB: the key and the full length in bytes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) cut: Vec<(String, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ScopeWire {
    pub(crate) name: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) attributes: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RowsAnswer {
    pub(crate) rows: Vec<RowWire>,
    /// Each a resource's attributes as pairs.
    pub(crate) resources: Vec<Vec<(String, String)>>,
    pub(crate) scopes: Vec<ScopeWire>,
    pub(crate) status: Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BucketWire {
    /// Seconds: a slot of the grid clipped to the call's covered part, so
    /// a slot that spans two calls comes in two pieces to add.
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) count: u64,
    /// With `timeline.by`: the series with a match in the bucket, each by
    /// its index in the timeline's `series`, with its count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) by: Option<Vec<(usize, u64)>>,
    /// Present on every bucket when some file of the call could not count
    /// `by`: its records in the bucket.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) uncounted: Option<u64>,
    /// Present on every bucket when `by` had more values in the call than
    /// are listed: the summed counts of the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) unlisted: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct TimelineWire {
    pub(crate) step: u32,
    pub(crate) origin: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) by: Option<String>,
    /// With `by`: the values the buckets count, most matches in the call
    /// first, then by value; then `null`, for the records without the
    /// field, when a bucket holds some. Each text once: a value longer than
    /// 256 bytes is cut there, and values sharing a cut text are one series.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) series: Option<Vec<WireValue>>,
    /// The indices in `series` of texts cut at 256 bytes: the start of at
    /// least one longer value, which an `in` cannot name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) cut: Vec<usize>,
    /// Buckets with a zero count are left out.
    pub(crate) buckets: Vec<BucketWire>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(crate) enum ValuesWire {
    Countable {
        key: String,
        /// Always true.
        countable: bool,
        /// The records that match the query without the conditions on the
        /// key, those of files that could not count it included.
        matches: u64,
        /// Those of them without the key.
        null: u64,
        /// Most first, then by value; each text once, as `series` is.
        values: Vec<(String, u64)>,
        /// The indices in `values` of texts cut at 256 bytes.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        cut: Vec<usize>,
        /// More values than listed: past [`STATS_VALUES_MAX`] or
        /// [`STATS_VALUES_KEY_BYTES`].
        truncated: bool,
    },
    NotCountable {
        key: String,
        /// Always false.
        countable: bool,
        distinct_at_least: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct StatsAnswer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) timeline: Option<TimelineWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) values: Option<Vec<ValuesWire>>,
    pub(crate) status: Status,
}

/// The answer of `search`: the members of a `rows` answer and of a `stats`
/// answer, both for the one part `status.covered`: every matching line of
/// it is in `rows`, and `timeline` and `values` count exactly its records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SearchAnswer {
    pub(crate) rows: Vec<RowWire>,
    pub(crate) resources: Vec<Vec<(String, String)>>,
    pub(crate) scopes: Vec<ScopeWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) timeline: Option<TimelineWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) values: Option<Vec<ValuesWire>>,
    pub(crate) status: Status,
    /// Present when the list is full or its byte budget cut it: `search`
    /// does not go on, and `status.next` is absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) then: Option<Then>,
}

/// How a question goes on once `search` has filled its list: the list with
/// `rows` and the counts with `stats`, each from its own place. Each is the
/// `next` of a request of that operation with the same `query` (and, for
/// `stats`, the same `timeline` and `values`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Then {
    /// After the last line of the list.
    pub(crate) rows: Next,
    /// Below the part counted.
    pub(crate) stats: Next,
}

/// The values of `suggest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SuggestAnswer {
    /// Values of newer files first, then by bytes; each once.
    pub(crate) values: Vec<String>,
    /// The indices in `values` of texts cut at 256 bytes: the start of at
    /// least one longer value, which an `in` cannot name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) cut: Vec<usize>,
    /// More values matched than `limit`: `values` holds the first `limit`
    /// over the whole window, and continuing would not change them.
    pub(crate) truncated: bool,
    pub(crate) status: Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(crate) enum RecordAnswer {
    Found {
        record: Box<RowWire>,
        resource: Vec<(String, String)>,
        scope: ScopeWire,
    },
    Gone {
        /// Always true.
        gone: bool,
    },
    /// The record exists but is not answered: its file could not be read
    /// (`source_failed`, `remote_unavailable`), or its answer would pass
    /// [`RECORD_MAX_BYTES`] even with every value cut (`too_large`).
    NotAnswered { issues: Vec<Issue> },
}

/// An answer of the operations.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum OpResponse {
    Busy(BusyAnswer),
    Fields(FieldsAnswer),
    Rows(RowsAnswer),
    Stats(StatsAnswer),
    Search(Box<SearchAnswer>),
    Suggest(SuggestAnswer),
    Record(RecordAnswer),
}

/// The wire word of a value kind: the words of `otel-traces`, so a page
/// reads one vocabulary.
pub(crate) fn kind_word(k: sfst::ValueKind) -> &'static str {
    match k {
        sfst::ValueKind::Null => "null",
        sfst::ValueKind::Bool => "bool",
        sfst::ValueKind::Int => "int",
        sfst::ValueKind::Double => "double",
        sfst::ValueKind::Str => "str",
        sfst::ValueKind::Bytes => "bytes",
        sfst::ValueKind::EmptyKvlist => "empty_kvlist",
        sfst::ValueKind::EmptyArray => "empty_array",
        // Interior kinds never label a value (`ValueKinds` holds leaves).
        sfst::ValueKind::Kvlist => "kvlist",
        sfst::ValueKind::Array => "array",
    }
}

pub(crate) fn class_word(tier: sfst::FieldTier) -> &'static str {
    match tier {
        sfst::FieldTier::Low => "low",
        sfst::FieldTier::Mid => "mid",
        sfst::FieldTier::High => "high",
    }
}
