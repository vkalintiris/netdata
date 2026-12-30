// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon around the catalogue: charts, a database and an engine in memory, and somebody who listens for Cloud.
#![allow(
    dead_code,
    reason = "each user of this module needs another part of it"
)]

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering::Relaxed},
    },
};

use nd_base::{Algorithm, ChartType, Seconds};
use nd_contexts::*;
use nd_model::{LabelSource, Labels, Text};
use nd_storage::Retention;
use uuid::Uuid;

pub struct TestChart {
    description: Mutex<Option<ChartDescription>>,
    labels: Mutex<Arc<Labels>>,
    slot: Mutex<Option<Arc<Instance<TestChart>>>>,
    /// Zero when it does not know.
    updated: AtomicI64,
}

impl LiveChart for TestChart {
    fn describe(&self) -> Option<ChartDescription> {
        self.description.lock().unwrap().clone()
    }
    fn labels(&self) -> Arc<Labels> {
        self.labels.lock().unwrap().clone()
    }
    fn instance(&self) -> Option<Arc<Instance<Self>>> {
        self.slot.lock().unwrap().clone()
    }
    fn set_instance(&self, instance: Arc<Instance<Self>>) {
        *self.slot.lock().unwrap() = Some(instance);
    }
    fn last_update(&self) -> Option<Seconds> {
        Some(self.updated.load(Relaxed)).filter(|time| *time != 0)
    }
}

impl TestChart {
    pub fn new(id: &str, context: &str, uuid: Uuid) -> Arc<Self> {
        let info = InstanceInfo {
            uuid,
            name: id.into(),
            title: "Title".into(),
            units: "x".into(),
            family: "f".into(),
            chart_type: ChartType::Line,
            priority: 100,
            update_every: 1,
            hidden: false,
        };
        let description = ChartDescription {
            id: id.into(),
            context: context.into(),
            info,
            obsolete: false,
        };
        Arc::new(Self {
            description: Mutex::new(Some(description)),
            labels: Mutex::default(),
            slot: Mutex::default(),
            updated: AtomicI64::new(0),
        })
    }
    pub fn edit(&self, edit: impl FnOnce(&mut ChartDescription)) {
        if let Some(description) = &mut *self.description.lock().unwrap() {
            edit(description);
        }
    }
    pub fn label(&self, name: &str, value: &str) {
        Arc::make_mut(&mut self.labels.lock().unwrap()).set(name, value, LabelSource::AUTO);
    }
}

pub struct TestDimension {
    pub uuid: Uuid,
    description: Mutex<Option<DimensionDescription>>,
    slot: Mutex<Option<Arc<Metric<TestChart>>>>,
}

impl LiveDimension<TestChart> for TestDimension {
    fn describe(&self) -> Option<DimensionDescription> {
        self.description.lock().unwrap().clone()
    }
    fn metric(&self) -> Option<Arc<Metric<TestChart>>> {
        self.slot.lock().unwrap().clone()
    }
    fn set_metric(&self, metric: Arc<Metric<TestChart>>) {
        *self.slot.lock().unwrap() = Some(metric);
    }
}

impl TestDimension {
    pub fn new(id: &str, uuid: Uuid, hidden: bool) -> Self {
        Self {
            uuid,
            description: Mutex::new(Some(DimensionDescription {
                uuid,
                id: id.into(),
                name: id.into(),
                algorithm: Algorithm::Absolute,
                hidden,
                obsolete: false,
            })),
            slot: Mutex::default(),
        }
    }
}

pub struct StoredChart {
    pub description: ChartDescription,
    pub labels: Labels,
    pub dimensions: Vec<DimensionDescription>,
}

#[derive(Debug, PartialEq, Clone)]
pub enum Event {
    Updates(Vec<ContextRecord>, u64),
    Snapshot(Vec<ContextRecord>, u64),
}

/// It outlives the catalogue, as the disk does.
#[derive(Default)]
pub struct World {
    pub contexts: Mutex<HashMap<(Uuid, String), ContextRecord>>,
    pub charts: Mutex<HashMap<Uuid, Vec<StoredChart>>>,
    pub samples: Mutex<HashMap<Uuid, Stored>>,
    pub events: Mutex<Vec<Event>>,
    pub deleted_metrics: Mutex<Vec<Uuid>>,
    pub first_times: Mutex<Vec<Option<Seconds>>>,
    pub broken: AtomicBool,
    pub keeps: AtomicBool,
    /// How often the charts were asked for.
    pub asked: AtomicUsize,
    pub loads: AtomicUsize,
    pub surveys: AtomicUsize,
    /// How often an engine was asked for a metric.
    pub reads: AtomicUsize,
}

impl World {
    pub fn sample(&self, metric: Uuid, time: Seconds) {
        let retention = Retention {
            first: time,
            last: time,
        };
        let mut samples = self.samples.lock().unwrap();
        let stored = samples.entry(metric).or_insert(Stored {
            retention,
            in_tier0: true,
        });
        stored.retention.last = stored.retention.last.max(time);
    }
    pub fn set(&self, metric: Uuid, stored: Option<Stored>) {
        let mut samples = self.samples.lock().unwrap();
        match stored {
            Some(stored) => samples.insert(metric, stored),
            None => samples.remove(&metric),
        };
    }
    pub fn take_events(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

pub struct Shared(pub Arc<World>);

impl Shared {
    fn ok(&self) -> Result<(), Unreadable> {
        if self.0.broken.load(Relaxed) {
            Err(Unreadable)
        } else {
            Ok(())
        }
    }
}

impl Backend for Shared {
    fn read_contexts(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(ContextRecord),
    ) -> Result<(), Unreadable> {
        let contexts = self.0.contexts.lock().unwrap();
        let mut rows: Vec<_> = contexts.iter().filter(|((h, _), _)| h == host).collect();
        rows.sort_by_key(|((_, id), _)| id.clone());
        rows.into_iter().for_each(|(_, record)| row(record.clone()));
        self.ok()
    }
    fn read_charts(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(ChartRow<'_>),
    ) -> Result<(), Unreadable> {
        self.0.asked.fetch_add(1, Relaxed);
        self.ok()?;
        self.0.loads.fetch_add(1, Relaxed);
        for chart in self
            .0
            .charts
            .lock()
            .unwrap()
            .get(host)
            .into_iter()
            .flatten()
        {
            let (d, info) = (&chart.description, &chart.description.info);
            row(ChartRow {
                uuid: info.uuid,
                id: &d.id,
                name: Some(&info.name),
                context: &d.context,
                title: &info.title,
                units: &info.units,
                family: &info.family,
                chart_type: info.chart_type,
                priority: info.priority.into(),
                update_every: info.update_every.into(),
            });
        }
        Ok(())
    }
    fn read_dimensions(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(DimensionRow<'_>),
    ) -> Result<(), Unreadable> {
        self.ok()?;
        let mut rowid = 0;
        for chart in self
            .0
            .charts
            .lock()
            .unwrap()
            .get(host)
            .into_iter()
            .flatten()
        {
            for dimension in &chart.dimensions {
                rowid += 1;
                row(DimensionRow {
                    uuid: dimension.uuid,
                    chart: &chart.description.id,
                    chart_uuid: chart.description.info.uuid,
                    context: &chart.description.context,
                    id: &dimension.id,
                    name: &dimension.name,
                    algorithm: dimension.algorithm,
                    hidden: dimension.hidden,
                    rowid,
                });
            }
        }
        Ok(())
    }
    fn read_labels(&self, uuid: &Uuid) -> Result<Labels, Unreadable> {
        self.ok()?;
        let charts = self.0.charts.lock().unwrap();
        let chart = charts
            .values()
            .flatten()
            .find(|c| c.description.info.uuid == *uuid);
        Ok(chart.map(|c| c.labels.clone()).unwrap_or_default())
    }
    fn stored(&self, _: &Uuid, metric: &Uuid) -> Option<Stored> {
        self.0.reads.fetch_add(1, Relaxed);
        self.0.samples.lock().unwrap().get(metric).copied()
    }
    fn forget_samples(&self, _: &Uuid, metric: &Uuid) {
        self.0.samples.lock().unwrap().remove(metric);
    }
    fn store_context(&self, host: &Uuid, context: &ContextRecord) {
        let key = (*host, context.id.to_string());
        self.0.contexts.lock().unwrap().insert(key, context.clone());
    }
    fn delete_context(&self, host: &Uuid, context: &str) {
        let key = (*host, context.to_owned());
        self.0.contexts.lock().unwrap().remove(&key);
    }
    fn keeps_identities(&self) -> bool {
        self.0.keeps.load(Relaxed)
    }
    fn delete_metric(&self, metric: &Uuid) {
        self.0.deleted_metrics.lock().unwrap().push(*metric);
    }
    fn send_updates(&self, _: &Uuid, updates: Vec<ContextRecord>, version_hash: u64) {
        let event = Event::Updates(updates, version_hash);
        self.0.events.lock().unwrap().push(event);
    }
    fn send_snapshot(&self, _: &Uuid, contexts: Vec<ContextRecord>, version_hash: u64) {
        let event = Event::Snapshot(contexts, version_hash);
        self.0.events.lock().unwrap().push(event);
    }
    fn host_surveyed(&self, _: &Uuid) {
        self.0.surveys.fetch_add(1, Relaxed);
    }
    fn host_retention_changed(&self, _: &Uuid, span: Option<Span>) {
        self.0
            .first_times
            .lock()
            .unwrap()
            .push(span.map(|s| s.first));
    }
}

/// A collector of one chart.
pub struct Collector {
    pub chart: Arc<TestChart>,
    pub dimensions: Vec<TestDimension>,
}

impl Collector {
    /// Defines a chart as the model does: with the identities that the catalogue remembers.
    pub fn start(
        host: &Host<TestChart>,
        id: &str,
        context: &str,
        dimensions: &[&str],
        edit: impl FnOnce(&mut ChartDescription),
    ) -> Self {
        let open = host.open();
        let uuid = open.known_chart(context, id).unwrap_or_else(Uuid::new_v4);
        let chart = TestChart::new(id, context, uuid);
        chart.edit(edit);
        open.chart_changed(&chart);
        let mut this = Self {
            chart,
            dimensions: Vec::new(),
        };
        for dimension in dimensions {
            let known = open.known_dimension(context, id, uuid, dimension);
            this.add(dimension, known.unwrap_or_else(Uuid::new_v4), false);
        }
        this
    }
    pub fn uuids(&self) -> (Uuid, Uuid) {
        (self.instance().info().uuid, self.dimensions[0].uuid)
    }
    pub fn instance(&self) -> Arc<Instance<TestChart>> {
        self.chart.instance().unwrap()
    }
    pub fn add(&mut self, id: &str, uuid: Uuid, hidden: bool) {
        let dimension = TestDimension::new(id, uuid, hidden);
        self.instance().dimension_changed(&self.chart, &dimension);
        self.dimensions.push(dimension);
    }
    pub fn collect(&self, world: &World, time: Seconds) {
        for dimension in &self.dimensions {
            // None when another chart took over at once.
            if let Some(metric) = dimension.metric() {
                metric.sampled();
            }
            world.sample(dimension.uuid, time);
        }
        self.chart.updated.fetch_max(time, Relaxed);
    }
    pub fn save(&self, world: &World, host: Uuid) {
        let mut charts = world.charts.lock().unwrap();
        charts.entry(host).or_default().push(StoredChart {
            description: self.chart.describe().unwrap(),
            labels: (*self.chart.labels()).clone(),
            dimensions: self
                .dimensions
                .iter()
                .map(|d| d.describe().unwrap())
                .collect(),
        });
    }
    /// In the order of the model.
    pub fn remove(&self, host: &Host<TestChart>) {
        *self.chart.description.lock().unwrap() = None;
        host.chart_removed(&self.chart);
        for dimension in &self.dimensions {
            *dimension.description.lock().unwrap() = None;
            self.instance().dimension_removed(dimension);
        }
    }
}

pub fn catalogue(world: &Arc<World>, settings: Settings, now: Seconds) -> Catalogue<TestChart> {
    Catalogue::new(settings, Box::new(Shared(world.clone())), now)
}

pub fn identity(hostname: &str) -> Identity {
    Identity {
        hostname: Text::new(hostname),
        node_id: None,
    }
}
