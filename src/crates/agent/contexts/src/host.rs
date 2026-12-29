// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    ops::Deref,
    sync::{
        Arc, Weak,
        atomic::{
            AtomicBool, AtomicI64, AtomicU64, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
};

use arc_swap::{ArcSwap, Guard};
use nd_base::Seconds;
use nd_model::Text;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::{
    Backend, CardinalityLimit, ChartDescription, Context, Counts, Instance, LiveChart,
    LiveDimension, Metric, Settings, Span, Unreadable, Window,
    context::{Look, State},
    list::{List, Named},
    publish::Subscription,
};

/// Who a host says it is, for queries that name it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    pub hostname: Text,
    /// Its id in Cloud.
    pub node_id: Option<Uuid>,
}

/// What all hosts of a catalogue share.
pub(crate) struct Shared {
    pub backend: Box<dyn Backend>,
    pub settings: Settings,
    /// The time of the last tick.
    pub now: AtomicI64,
    /// An engine dropped its oldest samples at least once since the start.
    pub rotated: AtomicBool,
}

/// The contexts of one host.
///
/// What a host has is always known; the instances and metrics behind it are in memory only while the host is collected or
/// read. [`Host::open`] loads them when they are not.
pub struct Host<L: LiveChart> {
    pub guid: Uuid,
    guid_text: Text,
    /// Its charts and dimensions are in the database, and its samples outlive the daemon.
    pub(crate) is_stored: bool,
    identity: ArcSwap<Identity>,
    pub(crate) shared: Arc<Shared>,
    this: Weak<Self>,
    pub(crate) contexts: List<Context<L>>,
    /// Contexts for the next tick to look at.
    pub(crate) marked: Mutex<Vec<Arc<Context<L>>>>,
    /// Contexts that may differ from what the database and Cloud have.
    pub(crate) unpublished: Mutex<FxHashMap<Text, Arc<Context<L>>>>,
    gate: Mutex<Gate>,
    /// Held while a chart finds its place or leaves it.
    placing: Mutex<()>,
    /// How many instances have a chart.
    charts: AtomicUsize,
    /// It was loaded at least once, so its contexts are right.
    surveyed: AtomicBool,
    pub(crate) survey_claimed: AtomicBool,
    pub(crate) recheck: Mutex<Option<Recheck>>,
    pub(crate) subscription: Mutex<Subscription>,
    span: Mutex<Option<Span>>,
    structure: AtomicU64,
    published: AtomicU64,
}

/// Who may load and unload the instances.
#[derive(Default)]
struct Gate {
    loaded: bool,
    users: usize,
    last_used: Seconds,
    /// Loaded only to look at it once.
    in_passing: bool,
}

/// The metrics whose retention must be read again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Recheck {
    /// Of contexts that have data in this window.
    Window(Window),
    All,
}

impl Recheck {
    pub fn new(window: Option<Window>) -> Self {
        window.map_or(Self::All, Self::Window)
    }
    pub fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Window(a), Self::Window(b)) => Self::Window(Window {
                after: a.after.min(b.after),
                before: a.before.max(b.before),
            }),
            _ => Self::All,
        }
    }
    fn concerns(self, span: Option<Span>, now: Seconds) -> bool {
        match (self, span) {
            (_, None) => false,
            (Self::All, _) => true,
            (Self::Window(window), Some(span)) => span.overlaps(window, now, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostCounts {
    pub contexts: u32,
    pub collected_contexts: u32,
    /// Added up over the contexts.
    pub within: Counts,
}

/// Numbers that change when the contexts of a host change, for clients that keep a copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Versions {
    /// Contexts came or went.
    pub structure: u64,
    /// The published state of a context changed.
    pub published: u64,
}

/// What one host has, and a promise that its instances stay in memory for as long as this lives.
pub struct OpenHost<L: LiveChart>(Arc<Host<L>>);

impl<L: LiveChart> Deref for OpenHost<L> {
    type Target = Arc<Host<L>>;
    fn deref(&self) -> &Arc<Host<L>> {
        &self.0
    }
}
impl<L: LiveChart> Drop for OpenHost<L> {
    fn drop(&mut self) {
        self.0.gate.lock().users -= 1;
    }
}

impl<L: LiveChart> OpenHost<L> {
    /// The instances of a context that have data, in the order they came.
    pub fn instances(
        &self,
        context: &Context<L>,
    ) -> impl Iterator<Item = Arc<Instance<L>>> + use<L> {
        context.instances_with_data()
    }
    pub fn instance(&self, context: &str, id: &str) -> Option<Arc<Instance<L>>> {
        let instance = self.0.contexts.get(context)?.instances.get(id)?;
        instance.span().is_some().then_some(instance)
    }

    /// The identity that a chart had before, so that its history goes on. The same id in another context is another chart.
    pub fn known_chart(&self, context: &str, id: &str) -> Option<Uuid> {
        let instance = self.0.contexts.get(context)?.instances.get(id)?;
        Some(instance.info().uuid)
    }
    /// The identity that a dimension had before, so that its history goes on.
    pub fn known_dimension(&self, context: &str, chart: &str, id: &str) -> Option<Uuid> {
        let instance = self.0.contexts.get(context)?.instances.get(chart)?;
        Some(instance.metrics.get(id)?.uuid)
    }

    /// A chart came, was described differently, became obsolete or was revived. It keeps one instance while it lives, also
    /// when it changes its context.
    pub fn chart_changed(&self, chart: &Arc<L>) {
        // A chart that changes its context is in none for a moment, and nobody may meet it then.
        let _alone = self.0.placing.lock();
        let Some(description) = chart.describe() else {
            return;
        };
        let known = chart.instance().filter(|instance| instance.is_of(chart));
        if let Some(instance) = &known {
            let stays = instance.locked(|place| {
                let Some((context, state)) = place else {
                    return false;
                };
                if context.id == description.context {
                    instance.set_info(description.info.clone());
                    if description.obsolete {
                        instance.stop();
                    }
                    return true;
                }
                context.instances.remove_if(|i| Arc::ptr_eq(i, instance));
                state.moved_away = true;
                false
            });
            // Still the old context, when it leaves it.
            instance.mark();
            if stays {
                return;
            }
        }

        loop {
            let (context, is_new) = self.0.contexts.get_or_insert(&description.context, || {
                let (id, host) = (description.context.clone(), self.0.this.clone());
                Arc::new(Context::new(id, &description.info, host, false))
            });
            if is_new {
                self.0.context_added();
            }
            let state = context.state.lock();
            if state.removed {
                // It is on its way out: help, and make a new one.
                drop(state);
                self.0.drop_context(&context);
                continue;
            }
            let instance = self.join(&context, chart, known.as_ref(), &description);
            drop(state);
            instance.mark();
            if known.is_none() {
                chart.set_instance(instance);
            }
            return;
        }
    }

    /// Under the lock of the context.
    fn join(
        &self,
        context: &Arc<Context<L>>,
        chart: &Arc<L>,
        moving: Option<&Arc<Instance<L>>>,
        description: &ChartDescription,
    ) -> Arc<Instance<L>> {
        let archived = context.instances.get(&description.id);
        let instance = match (moving, archived) {
            (Some(moving), archived) => {
                if let Some(archived) = archived {
                    moving.absorb(&archived);
                    if archived.leave_chart() {
                        self.0.charts.fetch_sub(1, Relaxed);
                    }
                }
                moving.set_context(context);
                context.instances.put(moving.clone());
                moving.clone()
            }
            (None, Some(archived)) => archived,
            (None, None) => {
                let new = Instance::new(description.id.clone(), description.info.clone(), context);
                let new = Arc::new(new);
                context.instances.put(new.clone());
                new
            }
        };
        instance.set_info(description.info.clone());
        if moving.is_none() && instance.set_chart(chart) {
            self.0.charts.fetch_add(1, Relaxed);
        }
        if description.obsolete {
            instance.stop();
        }
        instance
    }
}

impl<L: LiveChart> Instance<L> {
    /// Runs `work` under the lock of the context it is in, or without when it is in none any more.
    fn locked<R>(&self, work: impl FnOnce(Option<(&Arc<Context<L>>, &mut State)>) -> R) -> R {
        loop {
            let Some(context) = self.context() else {
                return work(None);
            };
            let mut state = context.state.lock();
            // It may have moved while we waited.
            if self
                .context()
                .is_some_and(|now| Arc::ptr_eq(&now, &context))
            {
                return work(Some((&context, &mut state)));
            }
        }
    }

    /// A dimension of `chart` came, was described differently, became obsolete or was revived. Nothing happens when another
    /// chart took the instance over.
    pub fn dimension_changed(self: &Arc<Self>, chart: &Arc<L>, dimension: &impl LiveDimension<L>) {
        self.locked(|_| {
            if !self.is_of(chart) {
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
        });
        self.mark();
    }

    /// Its dimension is gone. Nothing happens when another dimension took the metric over.
    pub fn dimension_removed(&self, dimension: &impl LiveDimension<L>) {
        self.locked(|_| {
            if let Some(metric) = dimension.metric()
                && let Some(current) = self.metrics.get(&metric.id)
                && Arc::ptr_eq(&current, &metric)
            {
                metric.archive();
            }
        });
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

impl<L: LiveChart> Named for Host<L> {
    fn id(&self) -> &Text {
        &self.guid_text
    }
}

impl<L: LiveChart> Host<L> {
    pub(crate) fn new(
        guid: Uuid,
        identity: Identity,
        is_stored: bool,
        shared: Arc<Shared>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            guid,
            guid_text: Text::new(&guid.to_string()),
            is_stored,
            identity: ArcSwap::from_pointee(identity),
            shared,
            this: this.clone(),
            contexts: List::default(),
            marked: Mutex::default(),
            unpublished: Mutex::default(),
            gate: Mutex::new(Gate {
                loaded: !is_stored,
                ..Gate::default()
            }),
            placing: Mutex::default(),
            charts: AtomicUsize::new(0),
            surveyed: AtomicBool::new(!is_stored),
            survey_claimed: AtomicBool::new(!is_stored),
            recheck: Mutex::default(),
            subscription: Mutex::default(),
            span: Mutex::default(),
            structure: AtomicU64::new(0),
            published: AtomicU64::new(0),
        })
    }

    pub(crate) fn backend(&self) -> &dyn Backend {
        &*self.shared.backend
    }
    pub(crate) fn now(&self) -> Seconds {
        self.shared.now.load(Relaxed)
    }
    pub(crate) fn cardinality_limit(&self) -> Option<CardinalityLimit> {
        let limit = self.shared.settings.cardinality_limit?;
        self.shared.rotated.load(Relaxed).then_some(limit)
    }

    pub fn identity(&self) -> Guard<Arc<Identity>> {
        self.identity.load()
    }
    pub fn set_identity(&self, identity: Identity) {
        self.identity.store(Arc::new(identity));
    }

    /// Whether all it has was found. Until then its contexts are those of the last run, or missing.
    pub fn is_surveyed(&self) -> bool {
        self.surveyed.load(Acquire)
    }
    /// All that has data, hidden contexts included, in the order they came.
    pub fn contexts(&self) -> impl Iterator<Item = Arc<Context<L>>> + use<L> {
        crate::instance::with_data(self.contexts.snapshot(), |c: &Context<L>| c.summary().span)
    }
    pub fn context(&self, id: &str) -> Option<Arc<Context<L>>> {
        self.contexts.get(id).filter(|c| c.summary().span.is_some())
    }
    /// The charts of a context that are collected or were a moment ago, in the order they joined it. It never loads
    /// anything: a host without charts has none.
    pub fn charts_of(&self, context: &str) -> Vec<Arc<L>> {
        let Some(context) = self.contexts.get(context) else {
            return Vec::new();
        };
        let instances = context.instances.snapshot();
        instances.iter().filter_map(|i| i.chart()).collect()
    }
    /// Over all contexts.
    pub fn span(&self) -> Option<Span> {
        *self.span.lock()
    }
    /// Everything that has data.
    pub fn counts(&self) -> HostCounts {
        let mut all = HostCounts::default();
        for context in self.contexts() {
            let summary = context.summary();
            all.contexts += 1;
            all.collected_contexts += u32::from(summary.span.is_some_and(|s| s.collected));
            all.within.instances += summary.counts.instances;
            all.within.collected_instances += summary.counts.collected_instances;
            all.within.metrics += summary.counts.metrics;
            all.within.collected_metrics += summary.counts.collected_metrics;
        }
        all
    }
    pub fn versions(&self) -> Versions {
        Versions {
            structure: self.structure.load(Relaxed),
            published: self.published.load(Relaxed),
        }
    }

    /// A chart is gone, and its dimensions too. Its description must be None already. Nothing happens when another chart took
    /// the instance over.
    pub fn chart_removed(&self, chart: &Arc<L>) {
        let _alone = self.placing.lock();
        let Some(instance) = chart.instance() else {
            return;
        };
        let was_its_chart = instance.locked(|_| {
            let is_its_chart = instance.is_of(chart);
            if is_its_chart {
                instance.archive(chart.labels());
            }
            is_its_chart
        });
        if was_its_chart {
            instance.mark();
            // Last: from here on the host may be unloaded, unless a context of it is marked.
            self.charts.fetch_sub(1, Relaxed);
        }
    }

    /// Its child disconnected, after its last sample was stored: nothing of it is collected until new samples come.
    pub fn disconnected(&self) {
        for context in self.contexts.snapshot().iter() {
            for instance in context.instances.snapshot().iter() {
                if instance.has_chart() {
                    instance.stop();
                    instance.mark();
                }
            }
        }
    }

    /// Loads the instances when they are not in memory, which reads the database in this thread. Others who need them wait;
    /// nobody else does. When the database cannot be read it goes on with what could be read, and tries again when the host
    /// is opened after it was unloaded.
    pub fn open(&self) -> OpenHost<L> {
        self.open_as(false)
    }
    /// For work that looks at it once: it does not stay in memory because of that.
    pub(crate) fn open_in_passing(&self) -> OpenHost<L> {
        self.open_as(true)
    }
    fn open_as(&self, in_passing: bool) -> OpenHost<L> {
        let host = self.arc();
        let mut is_first = false;
        let mut gate = self.gate.lock();
        if !gate.loaded {
            if let Err(Unreadable) = host.load() {
                tracing::error!(
                    node = &*self.identity().hostname,
                    "Not all charts of node '{}' could be read from the metadata database. Some of its data cannot be \
                     queried for now.",
                    self.identity().hostname
                );
            }
            gate.loaded = true;
            gate.in_passing = in_passing;
            is_first = !self.surveyed.swap(true, Release);
            self.refresh_span();
        }
        gate.in_passing &= in_passing;
        if !in_passing {
            gate.last_used = self.now();
        }
        gate.users += 1;
        drop(gate);
        if is_first {
            self.backend().host_surveyed(&self.guid);
        }
        OpenHost(host)
    }
    /// None also while somebody loads it.
    fn open_if_loaded(&self) -> Option<OpenHost<L>> {
        let mut gate = self.gate.try_lock()?;
        if !gate.loaded {
            return None;
        }
        gate.users += 1;
        drop(gate);
        Some(OpenHost(self.arc()))
    }
    fn arc(&self) -> Arc<Self> {
        self.this
            .upgrade()
            .expect("a host is only ever in an Arc, and somebody holds it to call this")
    }

    /// Frees the instances when nobody needs them. The database has them all.
    pub(crate) fn unload_if_idle(&self) {
        let Some(mut gate) = self.gate.try_lock() else {
            return;
        };
        let idle = self.now().saturating_sub(gate.last_used);
        let is_idle = gate.in_passing || idle >= self.shared.settings.unload_after;
        if !gate.loaded
            || !self.is_stored
            || gate.users > 0
            || !is_idle
            || self.charts.load(Relaxed) > 0
            || !self.marked.lock().is_empty()
        {
            return;
        }
        gate.loaded = false;
        for context in self.contexts.snapshot().iter() {
            context.instances.replace_all(Vec::new());
        }
    }

    /// Adds up what changed since the last time.
    pub(crate) fn settle(&self) {
        let Some(open) = self.open_if_loaded() else {
            return;
        };
        let marked = std::mem::take(&mut *self.marked.lock());
        if marked.is_empty() {
            return;
        }
        for context in &marked {
            context.pass(&open, Look::Marked);
        }
        self.refresh_span();
    }

    /// Reads the retention of its metrics again, after samples were dropped.
    pub(crate) fn recheck(&self, what: Recheck) {
        let now = self.now();
        let concerned: Vec<_> = self
            .contexts
            .snapshot()
            .iter()
            .filter(|c| what.concerns(c.summary().span, now))
            .cloned()
            .collect();
        if concerned.is_empty() {
            return;
        }
        let was_loaded = self.gate.lock().loaded;
        // Loading reads all of it anyway.
        let open = self.open_in_passing();
        if was_loaded {
            concerned.iter().for_each(|c| c.pass(&open, Look::All));
        }
        self.refresh_span();
        drop(open);
        self.unload_if_idle();
    }

    fn refresh_span(&self) {
        let span = self
            .contexts
            .snapshot()
            .iter()
            .fold(None, |all, c| Span::join(all, c.summary().span));
        let before = std::mem::replace(&mut *self.span.lock(), span);
        if before.map(|s| s.first) != span.map(|s| s.first) {
            self.backend().host_retention_changed(&self.guid, span);
        }
    }

    pub(crate) fn context_added(&self) {
        self.structure.fetch_add(1, Relaxed);
    }
    pub(crate) fn context_published(&self) {
        self.published.fetch_add(1, Relaxed);
    }
    /// It is marked as removed already.
    pub(crate) fn drop_context(&self, context: &Arc<Context<L>>) {
        let gone = self.contexts.remove_if(|c| Arc::ptr_eq(c, context));
        if gone.is_empty() {
            return;
        }
        self.structure.fetch_add(1, Relaxed);
        if self.is_stored {
            self.backend().delete_context(&self.guid, &context.id);
        }
    }
}
