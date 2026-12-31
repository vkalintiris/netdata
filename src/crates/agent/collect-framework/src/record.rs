// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicU64, Ordering::Relaxed},
};

use indexmap::IndexMap;
use nd_base::{Algorithm, ChartType};
use nd_text::sanitize;

use crate::{ChartSink, ChartSpec, DimensionSpec, Gone, Label, Reading, Sink, Stored};

/// The longest id of a chart.
const ID_MAX: usize = 1199;
const LABEL_NAME_MAX: usize = 200;
const LABEL_VALUE_MAX: usize = 800;

/// What was collected for one chart.
#[derive(Clone, Debug, PartialEq)]
pub struct Recorded {
    pub name: String,
    pub context: String,
    pub family: String,
    pub title: String,
    pub units: String,
    pub plugin: String,
    pub module: String,
    pub priority: i32,
    pub kind: ChartType,
    pub update_every: u32,
    pub labels: Vec<Label>,
    /// By position. Those that were removed are not here.
    pub dimensions: Vec<RecordedDimension>,
    pub variables: IndexMap<String, f64>,
    pub updates: usize,
    pub restarts: usize,
    pub obsolete: bool,
    removed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordedDimension {
    pub id: String,
    pub name: String,
    pub algorithm: Algorithm,
    pub multiplier: i32,
    pub divisor: i32,
    pub hidden: bool,
    /// The last sample, as it was collected.
    pub value: Option<i64>,
    stored: Arc<Last>,
}

/// The last sample times the factors; rates are not calculated.
#[derive(Debug)]
struct Last(AtomicU64);

impl PartialEq for Last {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Stored for Last {
    fn stored(&self) -> f64 {
        f64::from_bits(self.0.load(Relaxed))
    }
}

impl Recorded {
    pub fn dimension(&self, id: &str) -> Option<&RecordedDimension> {
        self.dimensions.iter().find(|dimension| dimension.id == id)
    }
    /// The last sample of a dimension.
    pub fn value(&self, id: &str) -> Option<i64> {
        self.dimension(id)?.value
    }
    pub fn label(&self, name: &str) -> Option<&str> {
        let label = self.labels.iter().find(|label| label.name == name)?;
        Some(&label.value)
    }
}

impl RecordedDimension {
    fn new(spec: &DimensionSpec<'_>) -> Self {
        Self {
            id: spec.id.into(),
            name: or(spec.name, spec.id),
            algorithm: spec.algorithm,
            multiplier: spec.multiplier,
            divisor: spec.divisor,
            hidden: spec.hidden,
            value: None,
            stored: Arc::new(Last(AtomicU64::new(f64::NAN.to_bits()))),
        }
    }
}

type Charts = Arc<Mutex<IndexMap<String, Arc<Mutex<Recorded>>>>>;

/// A sink for tests, which keeps what it gets.
#[derive(Default)]
pub struct Recorder {
    charts: Charts,
    host_variables: Mutex<IndexMap<String, f64>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// As the daemon keeps texts.
fn clean(text: &str) -> String {
    let clean = sanitize::text_sanitize(text, text.len() * 2 + 1, &sanitize::RRD_STRING, true, "");
    String::from_utf8_lossy(&clean.text).into_owned()
}

fn or(text: &str, default: &str) -> String {
    clean(if text.is_empty() { default } else { text })
}

fn clean_label(label: &Label) -> Label {
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    Label {
        name: text(sanitize::label_name(&label.name, LABEL_NAME_MAX)),
        value: text(sanitize::label_value(&label.value, LABEL_VALUE_MAX)),
        kubernetes: label.kubernetes,
    }
}

fn full_name(type_id: &str, name: &str) -> String {
    let name = sanitize::chart_name(format!("{type_id}.{name}"), ID_MAX);
    String::from_utf8_lossy(&name).into_owned()
}

impl Recorder {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }
    /// All charts by id, also those that are obsolete.
    pub fn charts(&self) -> IndexMap<String, Recorded> {
        let charts = lock(&self.charts);
        charts
            .iter()
            .map(|(id, chart)| (id.clone(), lock(chart).clone()))
            .collect()
    }
    pub fn chart(&self, id: &str) -> Option<Recorded> {
        Some(lock(lock(&self.charts).get(id)?).clone())
    }
    /// The ids of the charts that are not obsolete, sorted.
    pub fn live(&self) -> Vec<String> {
        let charts = lock(&self.charts);
        let live = charts.iter().filter(|(_, chart)| !lock(chart).obsolete);
        let mut ids: Vec<_> = live.map(|(id, _)| id.clone()).collect();
        ids.sort();
        ids
    }
    pub fn host_variable(&self, name: &str) -> Option<f64> {
        lock(&self.host_variables).get(name).copied()
    }
    /// Removes a chart as the daemon may do; its collector is told at the next update.
    pub fn remove(&self, id: &str) {
        if let Some(chart) = lock(&self.charts).shift_remove(id) {
            lock(&chart).removed = true;
        }
    }
}

fn described(spec: &ChartSpec<'_>) -> Recorded {
    let id = format!("{}.{}", spec.type_id, spec.id);
    Recorded {
        name: if spec.name.is_empty() {
            id.clone()
        } else {
            full_name(spec.type_id, spec.name)
        },
        context: or(spec.context, &id),
        family: or(spec.family, spec.type_id),
        title: clean(spec.title),
        units: clean(spec.units),
        plugin: clean(spec.plugin),
        module: clean(spec.module),
        priority: spec.priority,
        kind: spec.kind,
        update_every: spec.update_every,
        labels: spec.labels.iter().map(clean_label).collect(),
        dimensions: Vec::new(),
        variables: IndexMap::new(),
        updates: 0,
        restarts: 0,
        obsolete: false,
        removed: false,
    }
}

impl Sink for Recorder {
    fn chart(&self, spec: &ChartSpec<'_>) -> Box<dyn ChartSink> {
        let chart = Arc::new(Mutex::new(described(spec)));
        lock(&self.charts).insert(format!("{}.{}", spec.type_id, spec.id), chart.clone());
        Box::new(RecordedSink(chart))
    }
    fn host_variable(&self, name: &str, value: f64) {
        lock(&self.host_variables).insert(name.into(), value);
    }
}

struct RecordedSink(Arc<Mutex<Recorded>>);

impl ChartSink for RecordedSink {
    fn describe(&mut self, spec: &ChartSpec<'_>) {
        let mut chart = lock(&self.0);
        let new = described(spec);
        *chart = Recorded {
            update_every: chart.update_every.max(new.update_every),
            dimensions: std::mem::take(&mut chart.dimensions),
            variables: std::mem::take(&mut chart.variables),
            updates: chart.updates,
            restarts: chart.restarts,
            ..new
        };
    }
    fn add_dimension(&mut self, spec: &DimensionSpec<'_>) {
        let mut chart = lock(&self.0);
        chart.dimensions.push(RecordedDimension::new(spec));
    }
    fn describe_dimension(&mut self, position: usize, spec: &DimensionSpec<'_>) {
        if let Some(dimension) = lock(&self.0).dimensions.get_mut(position) {
            *dimension = RecordedDimension {
                value: dimension.value,
                stored: dimension.stored.clone(),
                ..RecordedDimension::new(spec)
            };
        }
    }
    fn retain_dimensions(&mut self, keep: &[bool]) {
        let mut chart = lock(&self.0);
        assert_eq!(keep.len(), chart.dimensions.len(), "one for each");
        let mut keep = keep.iter();
        chart.dimensions.retain(|_| keep.next() == Some(&true));
    }
    fn set_variable(&mut self, name: &str, value: f64) {
        lock(&self.0).variables.insert(name.into(), value);
    }
    fn update(&mut self, values: &[Option<i64>]) -> Result<(), Gone> {
        let mut chart = lock(&self.0);
        if chart.removed {
            return Err(Gone);
        }
        assert_eq!(values.len(), chart.dimensions.len(), "one value for each");
        for (dimension, value) in chart.dimensions.iter_mut().zip(values) {
            dimension.value = *value;
            let factor = f64::from(dimension.multiplier) / f64::from(dimension.divisor);
            let stored = value.map_or(f64::NAN, |value| value as f64 * factor);
            dimension.stored.0.store(stored.to_bits(), Relaxed);
        }
        chart.updates += 1;
        Ok(())
    }
    fn restart_rates(&mut self) {
        lock(&self.0).restarts += 1;
    }
    fn reading(&self, position: usize) -> Reading {
        let chart = lock(&self.0);
        let found = chart.dimensions.get(position);
        found.map_or(Reading::NONE, |of| Reading::new(of.stored.clone()))
    }
    fn obsolete(self: Box<Self>) {
        lock(&self.0).obsolete = true;
    }
}
