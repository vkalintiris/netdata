// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    ops::Deref,
    sync::{
        Arc, Weak,
        atomic::{
            AtomicU8, AtomicU32,
            Ordering::{AcqRel, Relaxed},
        },
    },
};

use arc_swap::{ArcSwap, ArcSwapOption, Guard};
use nd_base::ChartType;
use nd_model::{Labels, Text};
use nd_storage::Retention;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{
    Backend, Context, LiveChart, Metric, Span, Unreadable,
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

/// A chart that has data, collected or not.
pub struct Instance<L: LiveChart> {
    /// `type.id`, unique in the host while it is collected. Other contexts may have what an older chart with this id left.
    pub id: Text,
    info: ArcSwap<InstanceInfo>,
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
    context: Weak<Context<L>>,
    chart: Option<Weak<L>>,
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
        with_data(self.metrics.snapshot(), Metric::span)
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

    // All below run under the lock of the context.

    pub(crate) fn has_chart(&self) -> bool {
        self.place.lock().chart.is_some()
    }
    pub(crate) fn is_of(&self, chart: &Arc<L>) -> bool {
        let place = self.place.lock();
        place
            .chart
            .as_ref()
            .is_some_and(|c| std::ptr::eq(c.as_ptr(), Arc::as_ptr(chart)))
    }
    pub(crate) fn set_context(&self, context: &Arc<Context<L>>) {
        self.place.lock().context = Arc::downgrade(context);
    }
    /// True when no chart had it.
    pub(crate) fn set_chart(&self, chart: &Arc<L>) -> bool {
        let before = self.place.lock().chart.replace(Arc::downgrade(chart));
        self.labels.store(None);
        if before.is_some() {
            // Its metrics belong to the dimensions of another chart. Those of this one take them over one by one.
            self.metrics.snapshot().iter().for_each(|m| m.archive());
        }
        before.is_none()
    }
    /// The chart is gone.
    pub(crate) fn archive(&self, labels: Arc<Labels>) {
        self.labels.store(Some(labels));
        self.place.lock().chart = None;
        self.metrics.snapshot().iter().for_each(|m| m.archive());
    }
    /// For an instance that another one replaces. True when a chart had it.
    pub(crate) fn leave_chart(&self) -> bool {
        self.place.lock().chart.take().is_some()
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
    pub(crate) fn add_up(&self, gone: &mut Vec<Uuid>) {
        gone.extend(
            self.metrics
                .remove_if(|m| m.is_gone())
                .iter()
                .map(|m| m.uuid),
        );
        let mut all: Option<Span> = None;
        let mut only_in_higher_tiers = true;
        let (mut with_data, mut collected) = (0, 0);
        for metric in self.metrics.snapshot().iter() {
            let span = metric.span();
            with_data += u32::from(span.is_some());
            collected += u32::from(span.is_some_and(|s| s.collected));
            all = Span::join(all, span);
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
        self.state.fetch_and(state | DIRTY, AcqRel);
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

pub(crate) fn with_data<T: Named, S: Deref<Target = [Arc<T>]>>(
    snapshot: S,
    span: impl Fn(&T) -> Option<Span>,
) -> impl Iterator<Item = Arc<T>> {
    let mut at = 0;
    std::iter::from_fn(move || {
        loop {
            let item = snapshot.get(at)?;
            at += 1;
            if span(item).is_some() {
                return Some(item.clone());
            }
        }
    })
}
