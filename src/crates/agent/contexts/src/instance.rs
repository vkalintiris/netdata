// SPDX-License-Identifier: GPL-3.0-or-later
//! An instance, which is a chart in the catalogue: its description and labels, its metrics, and the time for which there are
//! samples. It outlives the chart while the engines have data.

use std::sync::{
    Arc, Weak,
    atomic::{
        AtomicU8, AtomicU32,
        Ordering::{AcqRel, Relaxed},
    },
};

use arc_swap::{ArcSwap, ArcSwapOption, Guard};
use nd_base::{ChartType, Seconds};
use nd_model::{Labels, Text};
use nd_storage::Retention;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{
    Backend, Context, LiveChart, LiveDimension, Metric, Span, Unreadable,
    list::{List, Named},
    span::AtomicRetention,
};

/// What a chart is, as opposed to what it measures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceInfo {
    pub uuid: Uuid,
    pub name: Text,
    pub title: Text,
    pub units: Text,
    pub family: Text,
    pub chart_type: ChartType,
    pub priority: u32,
    pub update_every: u32,
    /// Collectors ask not to show it. Cloud never learns of a context that has only such instances.
    pub hidden: bool,
}

const COLLECTED: u8 = 1;
/// Something of its metrics changed.
const DIRTY: u8 = 1 << 1;
const ONLY_IN_HIGHER_TIERS: u8 = 1 << 2;
/// A metric waits for its first sample. While none does, a point of a chart costs one look at its instance. While one does,
/// each point asks all its metrics: for as long as a dimension lives that nobody sends any more.
const EXPECTS_SAMPLE: u8 = 1 << 3;

/// A chart that has data, collected or not.
pub struct Instance<L: LiveChart> {
    /// `type.id`, unique in the host while it is collected. Other contexts may have what an older chart with this id left.
    pub id: Text,
    info: ArcSwap<InstanceInfo>,
    /// Also held while its metrics come, change, go and are added up: work on one chart, however many a context has. Hooks
    /// that must not wait need no other lock but those of lists.
    place: Mutex<Place<L>>,
    /// The labels of an archived instance, once somebody asked for them or its chart left them.
    labels: ArcSwapOption<Labels>,
    pub(crate) metrics: List<Metric<L>>,
    retention: AtomicRetention,
    /// Metrics that have data, and those of them that are collected.
    with_data: AtomicU32,
    collected: AtomicU32,
    state: AtomicU8,
}

struct Place<L: LiveChart> {
    /// Dangling once it was dropped: then no chart may take it any more.
    context: Weak<Context<L>>,
    chart: Option<Weak<L>>,
}

impl<L: LiveChart> Place<L> {
    fn is_of(&self, chart: &Arc<L>) -> bool {
        let known = self.chart.as_ref();
        known.is_some_and(|known| std::ptr::eq(known.as_ptr(), Arc::as_ptr(chart)))
    }
}

/// A metric of which nothing is left.
pub(crate) struct Gone {
    pub uuid: Uuid,
    pub id: Text,
    /// `type.id`.
    pub chart: Text,
    pub chart_uuid: Uuid,
    /// Its instance has no metric any more.
    pub chart_left: bool,
}

/// What became of an instance that was added up.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Added {
    Stays {
        /// It has metrics that are not collected and end at the clock: they may have samples ahead of it, which an engine
        /// does not show.
        ends_at_clock: bool,
    },
    /// It has no metrics and no chart, and no chart will take it: the context must let go of it.
    Dropped,
    /// It moved to another context, or was dropped before.
    Elsewhere,
}

impl<L: LiveChart> Named for Instance<L> {
    fn id(&self) -> &Text {
        &self.id
    }
}

impl<L: LiveChart> Instance<L> {
    pub(crate) fn new(id: Text, info: InstanceInfo, context: &Arc<Context<L>>) -> Self {
        Self {
            id,
            info: ArcSwap::from_pointee(info),
            place: Mutex::new(Place {
                context: Arc::downgrade(context),
                chart: None,
            }),
            labels: ArcSwapOption::empty(),
            metrics: List::default(),
            retention: AtomicRetention::default(),
            with_data: AtomicU32::new(0),
            collected: AtomicU32::new(0),
            state: AtomicU8::new(0),
        }
    }

    pub fn info(&self) -> Guard<Arc<InstanceInfo>> {
        self.info.load()
    }
    /// None when it has no data.
    pub fn span(&self) -> Option<Span> {
        self.retention.load().map(|Retention { first, last }| Span {
            first,
            last,
            collected: self.has(COLLECTED),
        })
    }
    /// None once the instance was dropped from the catalogue.
    pub fn context(&self) -> Option<Arc<Context<L>>> {
        self.place.lock().context.upgrade()
    }
    /// The chart that collects it, also when it is silent for the moment.
    pub fn chart(&self) -> Option<Arc<L>> {
        self.place.lock().chart.as_ref()?.upgrade()
    }

    /// Those that have data, in the order they came.
    pub fn metrics(&self) -> impl Iterator<Item = Arc<Metric<L>>> + use<L> {
        self.metrics
            .snapshot()
            .into_filtered(|metric| metric.span().is_some())
    }
    pub fn metric(&self, id: &str) -> Option<Arc<Metric<L>>> {
        self.metrics.get(id).filter(|m| m.span().is_some())
    }

    /// Those of its chart, and of an archived instance the ones that were stored: they are read from the database when they
    /// are first needed.
    pub fn labels(&self) -> Result<Arc<Labels>, Unreadable> {
        if let Some(chart) = self.chart() {
            return Ok(chart.labels());
        }
        if let Some(known) = self.labels.load_full() {
            return Ok(known);
        }
        let host = self.context().and_then(|context| context.host());
        let uuid = self.info.load().uuid;
        let read = Arc::new(host.ok_or(Unreadable)?.backend().read_labels(&uuid)?);
        let place = self.place.lock();
        if place.chart.is_none() && self.info.load().uuid == uuid {
            self.labels.store(Some(read.clone()));
        }
        Ok(read)
    }

    fn has(&self, flag: u8) -> bool {
        self.state.load(Relaxed) & flag != 0
    }
    pub(crate) fn is_only_in_higher_tiers(&self) -> bool {
        self.has(ONLY_IN_HIGHER_TIERS)
    }
    /// Has the context look at its metrics soon.
    pub(crate) fn mark(&self) {
        self.mark_only();
        if let Some(context) = self.context() {
            context.mark();
        }
    }
    /// For the pass that is looking at the context.
    pub(crate) fn mark_only(&self) {
        self.state.fetch_or(DIRTY, AcqRel);
    }
    pub(crate) fn take_dirty(&self) -> bool {
        self.has(DIRTY) && self.state.fetch_and(!DIRTY, AcqRel) & DIRTY != 0
    }

    /// Call it after a live metric has lost its mark of being collected, or came without it.
    pub(crate) fn expect_sample(&self) {
        self.state.fetch_or(EXPECTS_SAMPLE, AcqRel);
    }
    /// For each point of its chart that is stored. `tell` calls [`Metric::sampled`] for those that are in the point.
    pub(crate) fn sampled(&self, tell: impl FnOnce()) {
        if !self.has(EXPECTS_SAMPLE) {
            return;
        }
        // Cleared first: a metric that loses its mark from now on sets it again. Cleared last, that would be lost, and the
        // metric would not count as collected until another one waits.
        self.state.fetch_and(!EXPECTS_SAMPLE, AcqRel);
        tell();
        // some may not be in this point
        if self.metrics.snapshot().iter().any(|m| m.expects_sample()) {
            self.expect_sample();
        }
    }

    pub(crate) fn has_chart(&self) -> bool {
        self.place.lock().chart.is_some()
    }
    pub(crate) fn is_of(&self, chart: &Arc<L>) -> bool {
        self.place.lock().is_of(chart)
    }
    pub(crate) fn set_context(&self, context: &Arc<Context<L>>) {
        self.place.lock().context = Arc::downgrade(context);
    }
    /// Whether another chart had it. None when it was dropped: then the chart needs a new one.
    pub(crate) fn set_chart(&self, chart: &Arc<L>) -> Option<bool> {
        let mut place = self.place.lock();
        if place.context.strong_count() == 0 {
            return None;
        }
        let before = place.chart.replace(Arc::downgrade(chart));
        self.labels.store(None);
        if before.is_some() {
            // Its metrics belong to the dimensions of another chart. Those of this one take them over one by one.
            self.metrics.snapshot().iter().for_each(|m| m.archive());
        }
        Some(before.is_some())
    }
    /// The chart is gone. False when it had left the instance before.
    pub(crate) fn archive(&self, chart: &Arc<L>) -> bool {
        let mut place = self.place.lock();
        if !place.is_of(chart) {
            return false;
        }
        self.labels.store(Some(chart.labels()));
        place.chart = None;
        self.metrics.snapshot().iter().for_each(|m| m.archive());
        true
    }
    /// For an instance that another one replaces. True when a chart had it.
    pub(crate) fn leave(&self) -> bool {
        let mut place = self.place.lock();
        place.context = Weak::new();
        place.chart.take().is_some()
    }
    pub(crate) fn stop(&self) {
        self.metrics.snapshot().iter().for_each(|m| m.stop());
    }
    pub(crate) fn set_info(&self, info: InstanceInfo) {
        if **self.info.load() != info {
            self.info.store(Arc::new(info));
        }
    }
    /// Takes over the metrics of an archived instance with the same id, but for those that it has itself.
    pub(crate) fn absorb(self: &Arc<Self>, other: &Self) {
        for metric in other.metrics.snapshot().iter() {
            self.metrics.get_or_insert(&metric.id, || {
                Arc::new(metric.moved_to(Arc::downgrade(self)))
            });
        }
    }

    /// Drops the metrics of which nothing is left, and adds up the others.
    pub(crate) fn add_up(
        &self,
        context: &Arc<Context<L>>,
        now: Seconds,
        gone: &mut Vec<Gone>,
    ) -> Added {
        let mut place = self.place.lock();
        if !std::ptr::eq(place.context.as_ptr(), Arc::as_ptr(context)) {
            return Added::Elsewhere;
        }
        let removed = self.metrics.remove_if(|m| m.is_gone());
        if !removed.is_empty() {
            let chart_uuid = self.info.load().uuid;
            let chart_left = self.metrics.is_empty();
            gone.extend(removed.iter().map(|m| Gone {
                uuid: m.uuid,
                id: m.id.clone(),
                chart: self.id.clone(),
                chart_uuid,
                chart_left,
            }));
        }
        let mut all: Option<Span> = None;
        let mut only_in_higher_tiers = true;
        let step = Seconds::from(self.info.load().update_every.max(1));
        let mut ends_at_clock = false;
        let (mut with_data, mut collected) = (0, 0);
        for metric in self.metrics.snapshot().iter() {
            let span = metric.span();
            with_data += u32::from(span.is_some());
            collected += u32::from(span.is_some_and(|s| s.collected));
            all = Span::join(all, span);
            // the engines show samples up to the next second
            ends_at_clock |= span.is_some_and(|s| !s.collected && s.last + step > now + 1);
            only_in_higher_tiers &= span.is_none() || metric.is_only_in_higher_tiers();
        }
        self.retention.store(all.map(|s| Retention {
            first: s.first,
            last: s.last,
        }));
        self.with_data.store(with_data, Relaxed);
        self.collected.store(collected, Relaxed);
        let mut state = 0;
        if all.is_some_and(|s| s.collected) {
            state |= COLLECTED;
        }
        if all.is_some() && only_in_higher_tiers {
            state |= ONLY_IN_HIGHER_TIERS;
        }
        self.state.fetch_or(state, AcqRel);
        self.state.fetch_and(state | DIRTY | EXPECTS_SAMPLE, AcqRel);
        if place.chart.is_none() && self.metrics.is_empty() {
            place.context = Weak::new();
            return Added::Dropped;
        }
        Added::Stays { ends_at_clock }
    }
    /// How many metrics have data, and how many of them are collected.
    pub(crate) fn counts(&self) -> (u32, u32) {
        (self.with_data.load(Relaxed), self.collected.load(Relaxed))
    }
    /// Drops the samples of the metrics that no longer have the highest resolution, for good.
    pub(crate) fn forget_samples(&self, backend: &dyn Backend, host: &Uuid) -> (u32, Option<Span>) {
        let (mut count, mut lost) = (0, None);
        for metric in self.metrics.snapshot().iter() {
            if metric.is_only_in_higher_tiers() && !metric.is_live() {
                count += 1;
                lost = Span::join(lost, metric.span());
                backend.forget_samples(host, &metric.uuid);
                metric.check(backend, host, true);
            }
        }
        (count, lost)
    }
}

impl<L: LiveChart> Instance<L> {
    /// A dimension of `chart` came, was described differently, became obsolete or was revived. Nothing happens when another
    /// chart took the instance over.
    pub fn dimension_changed(self: &Arc<Self>, chart: &Arc<L>, dimension: &impl LiveDimension<L>) {
        self.change_dimension(chart, dimension);
        self.mark();
    }
    fn change_dimension(self: &Arc<Self>, chart: &Arc<L>, dimension: &impl LiveDimension<L>) {
        let place = self.place.lock();
        if !place.is_of(chart) {
            return;
        }
        let Some(description) = dimension.describe() else {
            return;
        };
        let (known, before) = (dimension.metric(), self.metrics.get(&description.id));
        let is_same = matches!((&known, &before), (Some(a), Some(b)) if Arc::ptr_eq(a, b));
        if let (true, Some(metric)) = (is_same, &before)
            && metric.is_described_by(&description)
        {
            if description.obsolete {
                metric.stop();
            }
            return;
        }
        let instance = Arc::downgrade(self);
        let metric = Metric::live(description, instance, before.as_deref(), is_same);
        let metric = Arc::new(metric);
        self.metrics.put(metric.clone());
        dimension.set_metric(metric);
        self.expect_sample();
    }

    /// Its dimension is gone. Nothing happens when another dimension took the metric over. It does not wait for work on
    /// other charts.
    pub fn dimension_removed(&self, dimension: &impl LiveDimension<L>) {
        {
            let _place = self.place.lock();
            if let Some(metric) = dimension.metric()
                && let Some(current) = self.metrics.get(&metric.id)
                && Arc::ptr_eq(&current, &metric)
            {
                metric.archive();
            }
        }
        self.mark();
    }

    /// Samples of the past were added, by replication.
    pub fn retention_changed(&self) {
        self.metrics
            .snapshot()
            .iter()
            .for_each(|m| m.request_check());
        self.mark();
    }
}
