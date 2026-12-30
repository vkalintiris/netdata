//! The response of the Netdata function.
//!
//! A histogram has a count for each value and time slot. A tree of JSON values takes a hundred
//! bytes or more for each, so the counts stay in arrays and become JSON when the response is
//! written.

use super::now_unix_seconds;
use serde::Serialize;
use serde::ser::{SerializeMap, SerializeSeq, Serializer};
use serde_json::{Map, Value, json};

/// The response to a request. `serde_json` writes it.
#[derive(Debug)]
pub struct NetdataFunctionResponse {
    pub(super) members: Map<String, Value>,
    /// The histogram and the name of its member.
    pub(super) histogram: Option<(&'static str, HistogramChart)>,
}

impl NetdataFunctionResponse {
    /// The HTTP status code.
    pub fn status(&self) -> u64 {
        self.number("status").unwrap_or(500)
    }

    /// The Unix time at which the response expires.
    pub fn expires(&self) -> Option<u64> {
        self.number("expires")
    }

    fn number(&self, member: &str) -> Option<u64> {
        self.members.get(member).and_then(Value::as_u64)
    }
}

impl Serialize for NetdataFunctionResponse {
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

#[derive(Debug)]
pub(super) struct HistogramChart {
    field: String,
    /// The start of each time slot, in milliseconds.
    slots: Vec<u64>,
    /// In seconds, as `after` and `before`.
    update_every: u64,
    after: u64,
    before: u64,
    now: u64,
    dimensions: Vec<HistogramDimension>,
    total: u64,
    points: u64,
    min: u64,
    max: u64,
}

#[derive(Debug)]
pub(super) struct HistogramDimension {
    id: String,
    /// `None` when it is the same as the id.
    name: Option<String>,
    /// The count of each time slot. `None` for a value that no selected entry has.
    counts: Option<Vec<u64>>,
    min: u64,
    max: u64,
    sum: u64,
}

impl HistogramDimension {
    pub(super) fn new(id: String, name: String, counts: Option<Vec<u64>>) -> Self {
        let slots = counts.as_deref().unwrap_or_default();
        let min = slots.iter().copied().min().unwrap_or(0);
        let max = slots.iter().copied().max().unwrap_or(0);
        let sum = slots
            .iter()
            .fold(0, |sum: u64, count| sum.saturating_add(*count));
        Self {
            name: (name != id).then_some(name),
            id,
            counts,
            min,
            max,
            sum,
        }
    }

    fn name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

impl HistogramChart {
    pub(super) fn new(
        field: String,
        slots: Vec<u64>,
        update_every: u64,
        (after, before): (u64, u64),
        dimensions: Vec<HistogramDimension>,
    ) -> Self {
        let counted = || {
            dimensions
                .iter()
                .filter(|dimension| dimension.counts.is_some())
        };
        Self {
            field,
            update_every,
            after,
            before,
            now: now_unix_seconds(),
            total: counted().fold(0, |total, dimension| total.saturating_add(dimension.sum)),
            points: (counted().count() * slots.len()) as u64,
            min: counted().map(|dimension| dimension.min).min().unwrap_or(0),
            max: counted().map(|dimension| dimension.max).max().unwrap_or(0),
            slots,
            dimensions,
        }
    }

    fn average(&self, dimension: &HistogramDimension) -> f64 {
        ratio(dimension.sum as f64, self.slots.len() as u64)
    }

    fn contribution(&self, dimension: &HistogramDimension) -> f64 {
        ratio(dimension.sum as f64 * 100.0, self.total)
    }

    fn ids(&self) -> PerDimension<'_, &str> {
        self.per_dimension(|_, dimension| &dimension.id)
    }

    fn names(&self) -> PerDimension<'_, &str> {
        self.per_dimension(|_, dimension| dimension.name())
    }

    fn units(&self) -> PerDimension<'_, &str> {
        self.per_dimension(|_, _| "events")
    }

    fn per_dimension<'a, T>(
        &'a self,
        value: fn(&'a Self, &'a HistogramDimension) -> T,
    ) -> PerDimension<'a, T> {
        PerDimension {
            chart: self,
            first: None,
            value,
        }
    }

    fn stats(&self) -> StatsJson<'_> {
        StatsJson {
            min: self.per_dimension(|_, dimension| dimension.min),
            max: self.per_dimension(|_, dimension| dimension.max),
            avg: self.per_dimension(Self::average),
            arp: self.per_dimension(|_, _| 0),
            con: self.per_dimension(Self::contribution),
        }
    }

    fn summary(&self) -> SummaryJson<'_> {
        let mut node = json!({
            "mg": "default",
            "nm": "facets.histogram",
            "ni": 0,
            "st": { "ai": 0, "code": 200, "msg": "" },
        });
        let mut context = json!({ "id": "facets.histogram" });
        let mut instance = json!({ "id": "facets.histogram", "ni": 0 });
        let dimensions = self.dimensions.len();
        if dimensions > 0 {
            for summary in [&mut node, &mut context] {
                summary["is"] = json!({ "sl": 1, "qr": 1 });
            }
        }
        for summary in [&mut node, &mut context, &mut instance] {
            if dimensions > 0 {
                summary["ds"] = json!({ "sl": dimensions, "qr": dimensions });
            }
            if self.points > 0 {
                summary["sts"] = json!({
                    "min": self.min,
                    "max": self.max,
                    "avg": ratio(self.total as f64, self.points),
                    "con": 100.0,
                });
            }
        }
        SummaryJson {
            nodes: [node],
            contexts: [context],
            instances: [instance],
            dimensions: DimensionSummaries(self),
            labels: [],
            alerts: [],
        }
    }

    fn totals(&self) -> Value {
        let mut totals = json!({ "nodes": { "sl": 1, "qr": 1 } });
        let dimensions = self.dimensions.len();
        if dimensions > 0 {
            totals["contexts"] = json!({ "sl": 1, "qr": 1 });
            totals["instances"] = json!({ "sl": 1, "qr": 1 });
            totals["dimensions"] = json!({ "sl": dimensions, "qr": dimensions });
        }
        totals
    }
}

fn ratio(value: f64, count: u64) -> f64 {
    if count == 0 {
        0.0
    } else {
        value / count as f64
    }
}

impl Serialize for HistogramChart {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        HistogramJson {
            id: &self.field,
            name: &self.field,
            chart: ChartJson {
                summary: self.summary(),
                totals: self.totals(),
                result: ResultJson {
                    labels: PerDimension {
                        first: Some("time"),
                        ..self.names()
                    },
                    point: json!({ "value": 0, "arp": 1, "pa": 2 }),
                    data: SlotRows(self),
                },
                db: DbJson {
                    tiers: 1,
                    update_every: self.update_every,
                    units: "events",
                    dimensions: DbDimensionsJson {
                        ids: self.ids(),
                        names: self.names(),
                        units: self.units(),
                        sts: self.stats(),
                    },
                    per_tier: json!([{
                        "tier": 0,
                        "queries": 1,
                        "points": self.points,
                        "update_every": self.update_every,
                    }]),
                },
                view: ViewJson {
                    title: format!("Events Distribution by {}", self.field),
                    update_every: self.update_every,
                    after: self.after,
                    before: self.before,
                    units: "events",
                    chart_type: "stackedBar",
                    dimensions: ViewDimensionsJson {
                        grouped_by: ["dimension"],
                        ids: self.ids(),
                        names: self.names(),
                        colors: self.per_dimension(|_, _| ()),
                        units: self.units(),
                        sts: self.stats(),
                    },
                    min: self.min,
                    max: self.max,
                },
                agents: json!([{
                    "mg": "default",
                    "nm": "facets.histogram",
                    "now": self.now,
                    "ai": 0,
                }]),
            },
        }
        .serialize(serializer)
    }
}

#[derive(Serialize)]
struct HistogramJson<'a> {
    id: &'a str,
    name: &'a str,
    chart: ChartJson<'a>,
}

#[derive(Serialize)]
struct ChartJson<'a> {
    summary: SummaryJson<'a>,
    totals: Value,
    result: ResultJson<'a>,
    db: DbJson<'a>,
    view: ViewJson<'a>,
    agents: Value,
}

#[derive(Serialize)]
struct SummaryJson<'a> {
    nodes: [Value; 1],
    contexts: [Value; 1],
    instances: [Value; 1],
    dimensions: DimensionSummaries<'a>,
    labels: [Value; 0],
    alerts: [Value; 0],
}

#[derive(Serialize)]
struct ResultJson<'a> {
    labels: PerDimension<'a, &'a str>,
    point: Value,
    data: SlotRows<'a>,
}

#[derive(Serialize)]
struct DbJson<'a> {
    tiers: u64,
    update_every: u64,
    units: &'static str,
    dimensions: DbDimensionsJson<'a>,
    per_tier: Value,
}

#[derive(Serialize)]
struct DbDimensionsJson<'a> {
    ids: PerDimension<'a, &'a str>,
    names: PerDimension<'a, &'a str>,
    units: PerDimension<'a, &'a str>,
    sts: StatsJson<'a>,
}

#[derive(Serialize)]
struct ViewJson<'a> {
    title: String,
    update_every: u64,
    after: u64,
    before: u64,
    units: &'static str,
    chart_type: &'static str,
    dimensions: ViewDimensionsJson<'a>,
    min: u64,
    max: u64,
}

#[derive(Serialize)]
struct ViewDimensionsJson<'a> {
    grouped_by: [&'static str; 1],
    ids: PerDimension<'a, &'a str>,
    names: PerDimension<'a, &'a str>,
    colors: PerDimension<'a, ()>,
    units: PerDimension<'a, &'a str>,
    sts: StatsJson<'a>,
}

#[derive(Serialize)]
struct StatsJson<'a> {
    min: PerDimension<'a, u64>,
    max: PerDimension<'a, u64>,
    avg: PerDimension<'a, f64>,
    arp: PerDimension<'a, u64>,
    con: PerDimension<'a, f64>,
}

/// An array with an item for each dimension, after the first one, if any.
struct PerDimension<'a, T> {
    chart: &'a HistogramChart,
    first: Option<&'static str>,
    value: fn(&'a HistogramChart, &'a HistogramDimension) -> T,
}

impl<T: Serialize> Serialize for PerDimension<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let items = self.chart.dimensions.len() + usize::from(self.first.is_some());
        let mut array = serializer.serialize_seq(Some(items))?;
        if let Some(first) = self.first {
            array.serialize_element(first)?;
        }
        for dimension in &self.chart.dimensions {
            array.serialize_element(&(self.value)(self.chart, dimension))?;
        }
        array.end()
    }
}

struct DimensionSummaries<'a>(&'a HistogramChart);

impl Serialize for DimensionSummaries<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let chart = self.0;
        serializer.collect_seq(
            chart
                .dimensions
                .iter()
                .enumerate()
                .map(|(priority, dimension)| {
                    let queried = u64::from(dimension.counts.is_some());
                    json!({
                        "id": dimension.id,
                        "nm": dimension.name(),
                        "ds": { "sl": queried, "qr": queried },
                        "sts": {
                            "min": dimension.min,
                            "max": dimension.max,
                            "avg": chart.average(dimension),
                            "con": chart.contribution(dimension),
                        },
                        "pri": priority,
                    })
                }),
        )
    }
}

/// A row for each time slot: its start, then the points of the dimensions.
struct SlotRows<'a>(&'a HistogramChart);

impl Serialize for SlotRows<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq((0..self.0.slots.len()).map(|slot| SlotRow {
            chart: self.0,
            slot,
        }))
    }
}

struct SlotRow<'a> {
    chart: &'a HistogramChart,
    slot: usize,
}

impl Serialize for SlotRow<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut row = serializer.serialize_seq(Some(self.chart.dimensions.len() + 1))?;
        row.serialize_element(&self.chart.slots[self.slot])?;
        for dimension in &self.chart.dimensions {
            let count = dimension.counts.as_ref().map(|counts| counts[self.slot]);
            row.serialize_element(&(count, 0, 0))?;
        }
        row.end()
    }
}
