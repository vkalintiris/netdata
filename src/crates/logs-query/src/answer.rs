// SPDX-License-Identifier: GPL-3.0-or-later
//! The JSON of the answers.

mod columns;
mod facets;
mod message;

pub use columns::Columns;
pub use facets::{Facets, add_facet_count, has_values};
pub use message::{Message, NoteStatus};

use crate::chart::{HistogramChart, HistogramDimension};
use crate::page::Direction;
use crate::presentation::{Fields, Presentation, Scope, last_value, shown_text};
use crate::sources::SOURCES_PARAM;
use crate::text::now_unix_seconds;
use crate::{Histogram, LogsFunction, PageCounts, Request, UNSET_VALUE};
use columns::{display_order, push_unique, string_fields};
use facets::facets_json;
use serde::Serialize;
use serde::ser::{SerializeMap, Serializer};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The version of the protocol: the ids of fields and values are their names.
const PROTOCOL_VERSION: u64 = 3;

/// The parameters of every request, besides the fields to filter by.
const ACCEPTED_PARAMS: &[&str] = &[
    "info",
    SOURCES_PARAM,
    "after",
    "before",
    "anchor",
    "direction",
    "last",
    "query",
    "facets",
    "histogram",
    "if_modified_since",
    "data_only",
    "delta",
    "tail",
    "sampling",
];

/// The answer to a request. `serde_json` writes it.
#[derive(Debug)]
pub struct Answer {
    members: Map<String, Value>,
    /// The histogram and the name of its member.
    histogram: Option<(&'static str, HistogramChart)>,
}

impl Answer {
    pub fn error(status: u64, message: &str) -> Self {
        let mut members = Map::new();
        members.insert("status".to_string(), Value::from(status));
        members.insert("errorMessage".to_string(), Value::from(message));
        Self {
            members,
            histogram: None,
        }
    }

    pub fn cancelled() -> Self {
        Self::error(499, "Request cancelled.")
    }

    /// No source has anything newer than what the client has.
    pub fn no_new_data() -> Self {
        Self::error(304, "No new data since the previous call.")
    }

    /// There are new rows, but none that the client asked for.
    pub fn no_useful_data() -> Self {
        Self::error(304, "No additional useful data since the previous call.")
    }

    /// The HTTP status code.
    pub fn status(&self) -> u64 {
        self.number("status").unwrap_or(500)
    }

    /// The Unix time at which the answer expires.
    pub fn expires(&self) -> Option<u64> {
        self.number("expires")
    }

    fn number(&self, member: &str) -> Option<u64> {
        self.members.get(member).and_then(Value::as_u64)
    }
}

impl Serialize for Answer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let members = self.members.len() + usize::from(self.histogram.is_some());
        let mut map = serializer.serialize_map(Some(members))?;
        for (name, value) in &self.members {
            map.serialize_entry(name, value)?;
        }
        if let Some((name, histogram)) = &self.histogram {
            map.serialize_entry(name, histogram)?;
        }
        map.end()
    }
}

/// The members of an answer, in the order in which they are written.
struct Members(Map<String, Value>);

impl Members {
    fn add(&mut self, name: &str, value: impl Into<Value>) {
        self.0.insert(name.to_string(), value.into());
    }
}

/// The answer to a request for information: the parameters and sources that there are.
/// `echo` is [`Request::echo`], `sources` are the options of [`crate::SourceChoices`].
pub fn info_answer(
    function: &LogsFunction,
    echo: Value,
    sources_version: u64,
    sources: Vec<Value>,
) -> Answer {
    let mut members = Members(Map::new());
    members.add("_request", echo);
    members.add("versions", json!({ "sources": sources_version }));
    members.add("v", PROTOCOL_VERSION);
    members.add("accepted_params", accepted_params(function, &[]));
    members.add(
        "required_params",
        json!([{
            "id": SOURCES_PARAM,
            "name": function.source_selector_name,
            "help": function.source_selector_help,
            "type": "multiselect",
            "options": sources,
        }]),
    );
    members.add("show_ids", true);
    members.add("has_history", true);
    members.add("pagination", pagination());
    members.add("status", 200);
    members.add("type", "table");
    members.add("help", function.help.as_str());
    Answer {
        members: members.0,
        histogram: None,
    }
}

fn pagination() -> Value {
    json!({
        "enabled": true,
        "key": "anchor",
        "column": "timestamp",
        "units": "timestamp_usec",
    })
}

fn accepted_params(function: &LogsFunction, fields: &[String]) -> Value {
    ACCEPTED_PARAMS
        .iter()
        .copied()
        .chain(function.has_slice.then_some("slice"))
        .chain(fields.iter().map(String::as_str))
        .collect()
}

/// A row of the page.
pub trait TableRow {
    fn time_usec(&self) -> u64;

    /// The fields to show. They are asked for more than once, one row at a time.
    fn fields(&self) -> Fields;
}

/// What a query found.
pub struct Found<'a, R> {
    pub request: &'a Request,
    pub function: &'a LogsFunction,
    /// The page, in the direction of the request.
    pub rows: &'a [R],
    pub facets: &'a Facets,
    /// The fields that the sources have, whether or not a row on the page has them.
    pub fields: &'a BTreeSet<String>,
}

/// The part of an answer that comes from how the query went.
pub struct AnswerDetails {
    pub sources_version: u64,
    /// The name of the member that tells about each source, and its value.
    pub source_reports: (&'static str, Vec<Value>),
    pub stats: Value,
    /// True when rows of the window may be missing.
    pub is_partial: bool,
    pub message: Message,
    /// The time of the newest row, on the page or not.
    pub last_modified_usec: u64,
    pub sampling: Option<Value>,
    pub items: Items,
    pub histogram: Option<Histogram>,
}

/// Numbers of rows.
#[derive(Debug, Clone, Copy, Default)]
pub struct Items {
    /// The rows that were read.
    pub examined: u64,
    pub page: PageCounts,
    /// The rows that were counted without their fields.
    pub unsampled: u64,
    /// The rows that are likely to exist, but were not read.
    pub estimated: u64,
}

impl Items {
    fn json(&self, returned: usize, limit: usize) -> Value {
        let not_read = self.unsampled.saturating_add(self.estimated);
        json!({
            "evaluated": self.examined.saturating_add(not_read),
            "matched": self.page.matched.saturating_add(not_read),
            "unsampled": self.unsampled,
            "estimated": self.estimated,
            "returned": returned,
            "max_to_return": limit,
            "before": self.page.before,
            "after": self.page.after,
        })
    }
}

impl<R: TableRow> Found<'_, R> {
    pub fn answer(
        &self,
        columns: Columns,
        details: AnswerDetails,
        presentation: &dyn Presentation,
    ) -> Answer {
        let request = self.request;
        let reported = self.reported_facets();
        let data = self.data(&columns, presentation);
        let histogram = details
            .histogram
            .map(|histogram| self.chart(histogram, presentation));
        let items = details.items.json(data.len(), request.limit);

        let mut members = Members(Map::new());
        members.add("_request", request.echo.clone());
        members.add("versions", json!({ "sources": details.sources_version }));
        let (reports_name, reports) = details.source_reports;
        members.add(reports_name, reports);
        members.add("status", 200);
        members.add("partial", details.is_partial);
        members.add("type", "table");
        members.add("show_ids", true);
        members.add("has_history", true);
        members.add("pagination", pagination());
        members.add("_stats", details.stats);
        let valid_for = if request.data_only { 3600 } else { 0 };
        members.add("expires", now_unix_seconds() + valid_for);
        if !request.data_only {
            members.add("message", details.message.json());
            members.add("update_every", 1);
            members.add("help", self.function.help.as_str());
            let fields = string_fields(&reported);
            members.add("accepted_params", accepted_params(self.function, &fields));
            members.add("default_sort_column", "timestamp");
            members.add("default_charts", Value::Array(Vec::new()));
            members.add("available_histograms", self.available_histograms(&reported));
        } else if request.histogram.is_some() {
            members.add("available_histograms", self.available_histograms(&reported));
        }
        if !request.data_only || request.tail {
            members.add("last_modified", details.last_modified_usec);
        }
        if let Some(sampling) = details.sampling {
            members.add("_sampling", sampling);
        }
        members.add("columns", columns.into_json());
        members.add("data", data);
        let mut answer = Answer {
            members: Map::new(),
            histogram: None,
        };
        if request.wants_counts() {
            let (facets_name, histogram_name, items_name) = if request.data_only {
                ("facets_delta", "histogram_delta", "items_delta")
            } else {
                ("facets", "histogram", "items")
            };
            members.add(
                facets_name,
                facets_json(&reported, self.facets, presentation),
            );
            members.add(items_name, items);
            match histogram {
                Some(histogram) => answer.histogram = Some((histogram_name, histogram)),
                None => members.add(histogram_name, Value::Null),
            }
        }
        answer.members = members.0;
        answer
    }

    /// The facets a request names are all reported. Without any, a default facet is reported when
    /// the table always has it, or when the sources have the field.
    fn reported_facets(&self) -> Vec<Vec<u8>> {
        let is_known = |field: &[u8]| {
            let Ok(name) = std::str::from_utf8(field) else {
                return false;
            };
            self.function.default_columns.iter().any(|key| key == name)
                || self.fields.contains(name)
                || self.facets.get(field).is_some_and(has_values)
        };
        let mut fields: Vec<Vec<u8>> = Vec::new();
        for field in &self.request.facets {
            if !fields.contains(field) && (self.request.facets_are_requested || is_known(field)) {
                fields.push(field.clone());
            }
        }
        fields
    }

    fn data(&self, columns: &Columns, presentation: &dyn Presentation) -> Vec<Value> {
        let row_values = |row: &R| {
            let fields = row.fields();
            columns
                .names()
                .iter()
                .map(|column| match column.as_str() {
                    columns::TIMESTAMP => Value::from(row.time_usec()),
                    columns::ROW_OPTIONS => presentation.row_options(&fields),
                    field => last_value(&fields, field).map_or(Value::Null, |value| {
                        presentation.value(Scope::Data, field, value)
                    }),
                })
                .collect()
        };
        // The newest row is always the first.
        match self.request.direction {
            Direction::Forward => self.rows.iter().rev().map(row_values).collect(),
            Direction::Backward => self.rows.iter().map(row_values).collect(),
        }
    }

    fn chart(&self, histogram: Histogram, presentation: &dyn Presentation) -> HistogramChart {
        let field = String::from_utf8_lossy(&histogram.field).into_owned();
        let slot_seconds = histogram.slot_seconds();
        let window = (histogram.after_seconds(), histogram.before_seconds());
        let slots = histogram
            .buckets
            .iter()
            .map(|bucket| bucket.start_realtime_usec / 1000)
            .collect();
        let known_values = self.facets.get(histogram.field.as_slice());
        let mut values: BTreeMap<Vec<u8>, Option<Vec<u64>>> = histogram
            .values
            .into_iter()
            .map(|(value, counts)| (value, Some(counts)))
            .collect();
        for value in known_values.into_iter().flat_map(BTreeMap::keys) {
            if !value.is_empty() && value != UNSET_VALUE && !values.contains_key(value) {
                values.insert(value.clone(), None);
            }
        }
        let dimensions = values
            .into_iter()
            .map(|(value, counts)| {
                let name = shown_text(presentation.value(Scope::Histogram, &field, &value));
                HistogramDimension::new(text_of(value), name, counts)
            })
            .collect();
        HistogramChart::new(field, slots, slot_seconds, window, dimensions)
    }

    fn available_histograms(&self, reported: &[Vec<u8>]) -> Value {
        let mut fields = string_fields(reported);
        if self.request.data_only
            && let Some(histogram) = &self.request.histogram
        {
            push_unique(&mut fields, histogram);
        }
        let orders = display_order(&fields);
        fields
            .into_iter()
            .map(|field| {
                let order = orders.get(&field).copied().unwrap_or(0);
                json!({
                    "id": field,
                    "name": field,
                    "order": order,
                })
            })
            .collect()
    }
}

/// Copies only when the bytes are not UTF-8.
fn text_of(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HistogramBucket;
    use crate::testing::{Levels, function};
    use std::collections::HashMap;

    struct NoRow;

    impl TableRow for NoRow {
        fn time_usec(&self) -> u64 {
            0
        }

        fn fields(&self) -> Fields {
            Fields::new()
        }
    }

    fn chart(histogram: Histogram, known_values: BTreeMap<Vec<u8>, u64>) -> HistogramChart {
        let function = function();
        let request = Request::parse(&json!({}), &function).unwrap();
        let rows: [NoRow; 0] = [];
        let found = Found {
            request: &request,
            function: &function,
            rows: &rows,
            facets: &Facets::from([(histogram.field.clone(), known_values)]),
            fields: &BTreeSet::new(),
        };
        found.chart(histogram, &Levels)
    }

    #[test]
    fn histogram_chart_metadata_includes_empty_dimension_arrays() {
        let empty = chart(
            Histogram {
                field: b"TRAP_SEVERITY".to_vec(),
                buckets: vec![HistogramBucket {
                    start_realtime_usec: 1_700_000_000_000_000,
                    end_realtime_usec: 1_700_000_005_000_000,
                }],
                values: HashMap::new(),
            },
            BTreeMap::new(),
        );

        let empty = serde_json::to_value(&empty).unwrap();
        assert_eq!(empty["chart"]["view"]["dimensions"]["names"], json!([]));
        assert_eq!(empty["chart"]["view"]["dimensions"]["ids"], json!([]));
        assert_eq!(empty["chart"]["db"]["dimensions"]["names"], json!([]));

        let mut values = HashMap::new();
        values.insert(b"warning".to_vec(), vec![7]);
        let with_value = chart(
            Histogram {
                field: b"TRAP_SEVERITY".to_vec(),
                buckets: vec![HistogramBucket {
                    start_realtime_usec: 1_700_000_000_000_000,
                    end_realtime_usec: 1_700_000_005_000_000,
                }],
                values,
            },
            BTreeMap::new(),
        );

        let with_value = serde_json::to_value(&with_value).unwrap();
        assert_eq!(
            with_value["chart"]["view"]["dimensions"]["names"],
            json!(["warning"])
        );
        assert_eq!(
            with_value["chart"]["view"]["dimensions"]["sts"]["min"],
            json!([7])
        );
    }

    #[test]
    fn histogram_chart_has_the_format_of_the_dashboard() {
        let bucket = |start_realtime_usec| HistogramBucket {
            start_realtime_usec,
            end_realtime_usec: start_realtime_usec + 5_000_000,
        };
        let histogram = Histogram {
            field: b"PRIORITY".to_vec(),
            buckets: vec![bucket(1_700_000_000_000_000), bucket(1_700_000_005_000_000)],
            values: HashMap::from([
                (b"6".to_vec(), vec![1, 2]),
                (UNSET_VALUE.to_vec(), vec![0, 1]),
            ]),
        };
        // No selected entry has the last one.
        let known_values = [b"6".as_slice(), b"3", b"", UNSET_VALUE].map(|value| (value.into(), 0));
        let chart = chart(histogram, BTreeMap::from(known_values));
        let mut chart = serde_json::to_value(&chart).unwrap();
        chart["chart"]["agents"][0]["now"].take();

        let ids = json!(["-", "3", "6"]);
        let names = json!(["-", "error", "info"]);
        let units = json!(["events", "events", "events"]);
        let stats = json!({
            "min": [0, 0, 1], "max": [1, 0, 2], "avg": [0.5, 0.0, 1.5],
            "arp": [0, 0, 0], "con": [25.0, 0.0, 75.0],
        });
        let all = json!({ "min": 0, "max": 2, "avg": 1.0, "con": 100.0 });
        let one = json!({ "sl": 1, "qr": 1 });
        let three = json!({ "sl": 3, "qr": 3 });
        let dimension = |priority: usize, queried: u64| {
            json!({
                "id": ids[priority], "nm": names[priority], "pri": priority,
                "ds": { "sl": queried, "qr": queried },
                "sts": {
                    "min": stats["min"][priority], "max": stats["max"][priority],
                    "avg": stats["avg"][priority], "con": stats["con"][priority],
                },
            })
        };
        let expected = json!({
            "id": "PRIORITY",
            "name": "PRIORITY",
            "chart": {
                "summary": {
                    "nodes": [{
                        "mg": "default", "nm": "facets.histogram", "ni": 0,
                        "st": { "ai": 0, "code": 200, "msg": "" },
                        "is": one, "ds": three, "sts": all,
                    }],
                    "contexts": [{ "id": "facets.histogram", "is": one, "ds": three, "sts": all }],
                    "instances": [{ "id": "facets.histogram", "ni": 0, "ds": three, "sts": all }],
                    "dimensions": [dimension(0, 1), dimension(1, 0), dimension(2, 1)],
                    "labels": [],
                    "alerts": [],
                },
                "totals": { "nodes": one, "contexts": one, "instances": one, "dimensions": three },
                "result": {
                    "labels": ["time", "-", "error", "info"],
                    "point": { "value": 0, "arp": 1, "pa": 2 },
                    "data": [
                        [1_700_000_000_000u64, [0, 0, 0], [null, 0, 0], [1, 0, 0]],
                        [1_700_000_005_000u64, [1, 0, 0], [null, 0, 0], [2, 0, 0]],
                    ],
                },
                "db": {
                    "tiers": 1, "update_every": 5, "units": "events",
                    "dimensions": { "ids": ids, "names": names, "units": units, "sts": stats },
                    "per_tier": [{ "tier": 0, "queries": 1, "points": 4, "update_every": 5 }],
                },
                "view": {
                    "title": "Events Distribution by PRIORITY",
                    "update_every": 5, "after": 1_700_000_000, "before": 1_700_000_010,
                    "units": "events", "chart_type": "stackedBar",
                    "dimensions": {
                        "grouped_by": ["dimension"], "ids": ids, "names": names,
                        "colors": [null, null, null], "units": units, "sts": stats,
                    },
                    "min": 0, "max": 2,
                },
                "agents": [{ "mg": "default", "nm": "facets.histogram", "now": null, "ai": 0 }],
            },
        });
        assert_eq!(chart, expected);
    }
}
