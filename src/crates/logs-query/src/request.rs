// SPDX-License-Identifier: GPL-3.0-or-later
//! What a client asks for, from the JSON of a request.

mod echo;
mod members;
mod window;

use crate::page::{Direction, Page};
use crate::search::{SearchTerm, parse_search};
use crate::sources::SOURCES_PARAM;
use crate::text::now_unix_seconds;
use crate::{LogsFunction, SourceSelection};
use echo::{EchoInput, echo_of};
pub(crate) use members::string_array;
use members::{get_bool, get_i64, get_str, get_u64, typed_request_members};
use serde_json::{Map, Value};
use std::collections::HashSet;
use window::{normalize_time_window, normalize_timestamp_to_usec};

const DEFAULT_ROWS: usize = 200;
const DEFAULT_SAMPLING: u64 = 1_000_000;

/// The rows that have one of the values in a field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub field: Vec<u8>,
    pub values: Vec<Vec<u8>>,
}

impl Filter {
    pub fn new(
        field: impl Into<Vec<u8>>,
        values: impl IntoIterator<Item = impl Into<Vec<u8>>>,
    ) -> Self {
        Self {
            field: field.into(),
            values: values.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub info: bool,
    /// The request as it was understood, for the answer.
    pub echo: Value,
    pub after_realtime_usec: Option<u64>,
    pub before_realtime_usec: Option<u64>,
    pub if_modified_since_usec: u64,
    pub anchor: Option<u64>,
    pub direction: Direction,
    /// The rows of a page.
    pub limit: usize,
    /// False asks for a query that reads all rows: nothing is sampled, and the facet of a filtered
    /// field also counts the values that the filter leaves out.
    pub slice: bool,
    /// Without what is about more rows than those on the page.
    pub data_only: bool,
    /// Facets, histogram and items all the same, but only for the rows that the client has not seen.
    pub delta: bool,
    /// The rows that are newer than the anchor.
    pub tail: bool,
    /// The rows to read before others are only counted; zero is all.
    pub sampling: u64,
    pub sources: SourceSelection,
    pub filters: Vec<Filter>,
    pub facets: Vec<Vec<u8>>,
    /// False when `facets` are the defaults of the function.
    pub facets_are_requested: bool,
    pub histogram: Option<String>,
    pub search: Vec<SearchTerm>,
}

impl Request {
    /// The error is a message for the client.
    pub fn parse(value: &Value, function: &LogsFunction) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or("the request payload is not a JSON object")?;
        let object = &typed_request_members(object)?;
        let now_seconds = now_unix_seconds() as i64;
        let info = get_bool(object, "info").unwrap_or(false);
        let after = get_i64(object, "after");
        let before = get_i64(object, "before");
        let (after_realtime_usec, before_realtime_usec) =
            normalize_time_window(now_seconds, after, before);
        let direction = request_direction(object);
        let if_modified_since_usec = get_u64(object, "if_modified_since").unwrap_or_default();
        let data_only = get_bool(object, "data_only").unwrap_or(false);
        let delta = request_delta(data_only, object);
        let tail = request_tail(data_only, if_modified_since_usec, object);
        let slice = function.has_slice && get_bool(object, "slice").unwrap_or(true);
        let sampling = get_u64(object, "sampling").unwrap_or(DEFAULT_SAMPLING);
        let (anchor, direction) = request_anchor_and_direction(
            object,
            tail,
            direction,
            after_realtime_usec,
            before_realtime_usec,
        );
        let requested_limit = request_limit(object);
        let limit = requested_limit.max(2);
        let requested_facets = string_array(object.get("facets"));
        let requested_histogram = request_histogram(object);
        let histogram = request_histogram_or_default(&requested_histogram, function);
        let requested_query = request_query(object);
        let search = requested_query
            .as_deref()
            .map(parse_search)
            .unwrap_or_default();
        let sources = SourceSelection::parse(object.get("selections"), function.source_groups);
        let filters = parse_filters(object.get("selections"), function);
        let facets = request_facets(&requested_facets, &filters, function);
        let field_names = facets
            .iter()
            .map(Vec::as_slice)
            .chain(histogram.iter().map(String::as_bytes));
        for name in field_names {
            (function.check_field)(name)?;
        }

        let echo_input = EchoInput {
            info,
            after_realtime_usec,
            before_realtime_usec,
            if_modified_since_usec,
            anchor,
            direction,
            limit: requested_limit,
            slice,
            data_only,
            delta,
            tail,
            sampling,
            source_type: sources.groups,
            requested_facets: requested_facets.as_deref(),
            selections: object.get("selections"),
            histogram: requested_histogram.as_deref(),
            query: requested_query.as_deref(),
        };
        let echo = echo_of(&echo_input);

        Ok(Self {
            info,
            echo,
            after_realtime_usec,
            before_realtime_usec,
            if_modified_since_usec,
            anchor,
            direction,
            limit,
            slice,
            data_only,
            delta,
            tail,
            sampling: if slice { sampling } else { 0 },
            sources,
            filters,
            facets,
            facets_are_requested: requested_facets.is_some(),
            histogram,
            search,
        })
    }

    /// A tail request returns what is newer than its anchor, although it reads backward.
    fn pages_backward(&self) -> bool {
        self.direction == Direction::Backward && !self.tail
    }

    pub fn page(&self) -> Page {
        // Rows beyond the anchor of a page are still part of the counters, unless only data was
        // asked.
        let page = Page {
            ignore_rows_outside: self.data_only,
            ..Page::default()
        };
        if self.pages_backward() {
            Page {
                older_than_usec: self.anchor,
                ..page
            }
        } else {
            Page {
                newer_than_usec: self.anchor,
                ..page
            }
        }
    }

    /// False when facets, histogram and items are not in the answer.
    pub fn wants_counts(&self) -> bool {
        !self.data_only || self.delta
    }

    /// True when the scan may end once the page is full. The answer of a tail request is about
    /// everything after its anchor, not only the page.
    pub fn may_stop_at_full_page(&self) -> bool {
        self.data_only && !(self.tail && self.anchor.is_some())
    }

    /// True when rows of these times may be in the window.
    pub fn window_overlaps(&self, first_usec: u64, last_usec: u64) -> bool {
        self.after_realtime_usec
            .is_none_or(|after| last_usec >= after)
            && self
                .before_realtime_usec
                .is_none_or(|before| first_usec <= before)
    }
}

fn parse_filters(value: Option<&Value>, function: &LogsFunction) -> Vec<Filter> {
    let Some(Value::Object(selections)) = value else {
        return Vec::new();
    };
    let mut filters = Vec::new();
    for (field, values) in selections {
        if matches!(field.as_str(), "query" | "source" | SOURCES_PARAM) {
            continue;
        }
        let Some(values) = string_array(Some(values)) else {
            continue;
        };
        filters.push(Filter::new(
            field.as_bytes().to_vec(),
            values
                .into_iter()
                .map(|value| (function.filter_value)(field, &value)),
        ));
    }
    filters
}

fn request_direction(object: &Map<String, Value>) -> Direction {
    match get_str(object, "direction").unwrap_or("backward") {
        "forward" | "forwards" | "next" => Direction::Forward,
        _ => Direction::Backward,
    }
}

fn request_delta(data_only: bool, object: &Map<String, Value>) -> bool {
    data_only && get_bool(object, "delta").unwrap_or(false)
}

fn request_tail(data_only: bool, if_modified_since_usec: u64, object: &Map<String, Value>) -> bool {
    data_only && if_modified_since_usec != 0 && get_bool(object, "tail").unwrap_or(false)
}

fn request_anchor_and_direction(
    object: &Map<String, Value>,
    tail: bool,
    direction: Direction,
    after_realtime_usec: Option<u64>,
    before_realtime_usec: Option<u64>,
) -> (Option<u64>, Direction) {
    let anchor = get_u64(object, "anchor")
        .filter(|anchor| *anchor != 0)
        .map(normalize_timestamp_to_usec);
    let outside_window = anchor.is_some_and(|anchor| {
        after_realtime_usec.is_some_and(|after| anchor < after)
            || before_realtime_usec.is_some_and(|before| anchor > before)
    });
    if tail && anchor.is_some() {
        (anchor, Direction::Backward)
    } else if outside_window {
        (None, Direction::Backward)
    } else {
        (anchor, direction)
    }
}

fn request_limit(object: &Map<String, Value>) -> usize {
    get_u64(object, "last")
        .filter(|value| *value != 0)
        .map(|value| value as usize)
        .unwrap_or(DEFAULT_ROWS)
}

/// The requested or default facets, and the fields that have a selection.
fn request_facets(
    requested_facets: &Option<Vec<String>>,
    filters: &[Filter],
    function: &LogsFunction,
) -> Vec<Vec<u8>> {
    let mut seen = HashSet::new();
    requested_facets
        .as_ref()
        .unwrap_or(&function.default_facets)
        .iter()
        .map(|facet| facet.as_bytes())
        .chain(filters.iter().map(|filter| filter.field.as_slice()))
        .filter(|facet| seen.insert(*facet))
        .map(<[u8]>::to_vec)
        .collect()
}

fn request_histogram(object: &Map<String, Value>) -> Option<String> {
    get_str(object, "histogram")
        .filter(|histogram| !histogram.is_empty())
        .map(ToOwned::to_owned)
}

fn request_histogram_or_default(
    requested_histogram: &Option<String>,
    function: &LogsFunction,
) -> Option<String> {
    requested_histogram
        .clone()
        .or_else(|| function.default_histogram.clone())
}

fn request_query(object: &Map<String, Value>) -> Option<String> {
    get_str(object, "query")
        .filter(|query| !query.is_empty())
        .map(ToOwned::to_owned)
}
