// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    ops::Deref,
    sync::{
        Arc, Weak,
        atomic::{
            AtomicBool, AtomicI64, AtomicU64, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
            fence,
        },
    },
    time::{Duration, Instant},
};

use arc_swap::{ArcSwap, Guard};
use nd_base::Seconds;
use nd_model::Text;
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::identities::Identities;
use crate::{
    Backend, CardinalityLimit, ChartDescription, Context, Counts, Instance, LiveChart, Settings,
    Span, Unreadable, Window,
    context::Look,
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

/// Identities are kept so long. The clean-up of the database, which removes the rows of metrics without samples, looks
/// at the dimensions for the first time half an hour after the start.
const KEEP_IDENTITIES: Seconds = 3600;
/// Every metric that stops can end at the clock, so a large host must not be read again soon for it.
const LOOK_AGAIN_AFTER: Seconds = 3600;
/// How often a database that cannot be read is tried again for an identity.
const RETRY: Duration = Duration::from_secs(60);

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
    /// Held while a chart finds its place. Its removal does not wait for that.
    placing: Mutex<()>,
    /// How many instances have a chart.
    charts: AtomicUsize,
    /// It was loaded at least once, so its contexts are right.
    surveyed: AtomicBool,
    pub(crate) survey_claimed: AtomicBool,
    checks: Mutex<Checks>,
    /// The hidden charts that were dropped from memory. The database does not know which are.
    pub(crate) hidden: Mutex<FxHashSet<Uuid>>,
    /// Of what is stored and not listed. Dropped with the instances, and read again with them.
    pub(crate) identities: Mutex<Identities>,
    /// When the identities were read.
    pub(crate) identities_read: AtomicI64,
    /// Since when metrics are known that end at the clock, 0 without any.
    ends_at_clock: AtomicI64,
    /// The load could not read everything: the identities are all that is known of the rest.
    pub(crate) partly_loaded: AtomicBool,
    /// Set while not all could be read: when to try again.
    pub(crate) retry: Mutex<Option<Instant>>,
    pub(crate) subscription: Mutex<Subscription>,
    span: Mutex<Option<Span>>,
    structure: AtomicU64,
    published: AtomicU64,
}

/// Who may load and unload the instances.
#[derive(Default)]
struct Gate {
    /// The identities of a host that is not stored were read.
    remembered: bool,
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

/// Requests to read the retention again, and what was done of them. One thread at a time does them.
#[derive(Default)]
struct Checks {
    wanted: Option<Recheck>,
    running: bool,
    requests: u64,
    /// All requests up to this one are done.
    done: u64,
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

    /// The identity that a chart had before, so that its history goes on. The same id in another context is another
    /// chart, unless nothing of it has samples: then the stored one is taken.
    pub fn known_chart(&self, context: &str, id: &str) -> Option<Uuid> {
        let listed = || self.0.contexts.get(context)?.instances.get(id);
        listed()
            .map(|instance| instance.info().uuid)
            .or_else(|| self.0.stored_identity(|stored| stored.chart(id)))
    }
    /// The identity that a dimension had before, so that its history goes on.
    pub fn known_dimension(
        &self,
        context: &str,
        chart: &str,
        chart_uuid: Uuid,
        id: &str,
    ) -> Option<Uuid> {
        let listed = || {
            self.0
                .contexts
                .get(context)?
                .instances
                .get(chart)?
                .metrics
                .get(id)
        };
        listed().map(|metric| metric.uuid).or_else(|| {
            self.0
                .stored_identity(|stored| stored.dimension(chart_uuid, id))
        })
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
        if let Some(instance) = &known
            && let Some(context) = instance.context()
        {
            if context.id == description.context {
                instance.set_info(description.info);
                if description.obsolete {
                    instance.stop();
                }
                instance.mark();
                return;
            }
            {
                let mut state = context.state.lock();
                context.instances.remove(std::slice::from_ref(instance));
                state.moved_away = true;
            }
            // Still the old context, which it leaves.
            instance.mark();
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
                // The removal does not wait for us. It comes after the description is gone, and looks for the instance: with
                // both fences, either it finds the instance or we see here that nothing describes the chart any more.
                fence(SeqCst);
                if chart.describe().is_none() {
                    self.0.archive(chart);
                }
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
        let instance = if let Some(moving) = moving {
            if let Some(archived) = archived {
                if archived.leave() {
                    self.0.charts.fetch_sub(1, Release);
                }
                moving.absorb(&archived);
            }
            moving.set_context(context);
            context.instances.put(moving.clone());
            moving.clone()
        } else {
            // Counted first, because its removal can come at any time.
            self.0.charts.fetch_add(1, Relaxed);
            let taken = archived.and_then(|archived| {
                let had_chart = archived.set_chart(chart)?;
                Some((archived, had_chart))
            });
            if let Some((archived, had_chart)) = taken {
                if had_chart {
                    self.0.charts.fetch_sub(1, Release);
                }
                archived
            } else {
                let new = Instance::new(description.id.clone(), description.info.clone(), context);
                new.set_chart(chart);
                let new = Arc::new(new);
                context.instances.put(new.clone());
                new
            }
        };
        instance.set_info(description.info.clone());
        if description.obsolete {
            instance.stop();
        }
        instance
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
            checks: Mutex::default(),
            hidden: Mutex::default(),
            identities: Mutex::default(),
            identities_read: AtomicI64::new(0),
            ends_at_clock: AtomicI64::new(0),
            partly_loaded: AtomicBool::new(false),
            retry: Mutex::default(),
            subscription: Mutex::default(),
            span: Mutex::default(),
            structure: AtomicU64::new(0),
            published: AtomicU64::new(0),
        })
    }

    /// Reads again first when something could not be read, but not for each chart while the database stays broken.
    fn stored_identity(&self, look: impl Fn(&Identities) -> Option<Uuid>) -> Option<Uuid> {
        if let Some(found) = look(&self.identities.lock()) {
            return Some(found);
        }
        let mut retry = self.retry.lock();
        let now = Instant::now();
        if retry.is_some_and(|at| now >= at) {
            *retry = self.remember_identities().err().map(|_| now + RETRY);
        }
        drop(retry);
        look(&self.identities.lock())
    }

    /// Frees the identities once the clean-up of the database has had its time: what has no samples has no row then,
    /// unless rows are kept.
    pub(crate) fn forget_identities(&self, now: Seconds) {
        if now.saturating_sub(self.identities_read.load(Relaxed)) >= KEEP_IDENTITIES
            && !self.backend().keeps_identities()
            && self.retry.lock().is_none()
            && !self.partly_loaded.load(Relaxed)
        {
            *self.identities.lock() = Identities::default();
        }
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
        self.contexts
            .snapshot()
            .into_filtered(|context| context.summary().span.is_some())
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
    /// the instance over. It does not wait for work on other charts.
    pub fn chart_removed(&self, chart: &Arc<L>) {
        // The counterpart of the one after a chart got its instance.
        fence(SeqCst);
        self.archive(chart);
    }
    fn archive(&self, chart: &Arc<L>) {
        if let Some(instance) = chart.instance()
            && instance.archive(chart)
        {
            instance.mark();
            // Last: from here on the host may be unloaded, unless a context of it is marked.
            self.charts.fetch_sub(1, Release);
        }
    }

    /// Its child disconnected, after its last sample was stored: nothing of it is collected until new samples come.
    pub fn disconnected(&self) {
        for context in self.contexts.snapshot().iter() {
            for instance in context.instances.snapshot().iter() {
                if instance.has_chart() {
                    instance.stop();
                    // also of metrics that never were collected, and got their samples by replication
                    instance.retention_changed();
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
    /// [`Self::open`] for a caller that looks once, like a report over all hosts: instances that had to be loaded for it
    /// do not stay in memory, [`Catalogue::tick`](crate::Catalogue::tick) frees them.
    pub fn open_in_passing(&self) -> OpenHost<L> {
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
        // A host in memory has no instances to load, and may have rows of a time when it had.
        if !self.is_stored && !gate.remembered {
            if host.remember_identities().is_err() {
                *self.retry.lock() = Some(Instant::now());
                tracing::error!(
                    "Not all charts of node '{}' could be read from the metadata database. History of some may not be \
                     found.",
                    self.identity().hostname
                );
            }
            gate.remembered = true;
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
            || self.charts.load(Acquire) > 0
            || !self.marked.lock().is_empty()
        {
            return;
        }
        gate.loaded = false;
        *self.identities.lock() = Identities::default();
        let mut hidden = self.hidden.lock();
        for context in self.contexts.snapshot().iter() {
            for instance in context.instances.snapshot().iter() {
                let info = instance.info();
                if info.hidden {
                    hidden.insert(info.uuid);
                } else {
                    hidden.remove(&info.uuid);
                }
            }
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

    /// Has [`Catalogue::work`](crate::Catalogue::work) read the retention of its metrics again. The answer is for
    /// [`is_checked`](Self::is_checked).
    pub(crate) fn request_check(&self, what: Recheck) -> u64 {
        let mut checks = self.checks.lock();
        checks.wanted = Some(checks.wanted.map_or(what, |before| before.and(what)));
        checks.requests += 1;
        checks.requests
    }
    /// The clock will come to samples that no engine shows yet.
    pub(crate) fn look_later(&self) {
        let _ = self
            .ends_at_clock
            .compare_exchange(0, self.now().max(1), Relaxed, Relaxed);
    }
    /// Has the metrics read again when some ended at the clock a while ago.
    pub(crate) fn look_again(&self, now: Seconds) {
        let since = self.ends_at_clock.load(Relaxed);
        if since != 0 && !(since..since + LOOK_AGAIN_AFTER).contains(&now) {
            self.ends_at_clock.store(0, Relaxed);
            self.request_check(Recheck::All);
        }
    }
    pub(crate) fn is_checked(&self, request: u64) -> bool {
        self.checks.lock().done >= request
    }
    /// False when nothing was requested, or another thread is at it.
    pub(crate) fn check_requested(&self) -> bool {
        let (what, requests) = {
            let mut checks = self.checks.lock();
            if checks.running {
                return false;
            }
            let Some(what) = checks.wanted.take() else {
                return false;
            };
            checks.running = true;
            (what, checks.requests)
        };
        self.recheck(what);
        let mut checks = self.checks.lock();
        checks.running = false;
        checks.done = requests;
        true
    }

    fn recheck(&self, what: Recheck) {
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
        if !self.contexts.remove(std::slice::from_ref(context)) {
            return;
        }
        self.structure.fetch_add(1, Relaxed);
        if self.is_stored {
            self.backend().delete_context(&self.guid, &context.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::OnceLock, sync::mpsc, time::Duration};

    use nd_base::{Algorithm, ChartType};
    use nd_model::Labels;
    use nd_storage::Retention;

    use super::*;
    use crate::{
        Catalogue, ChartRow, ContextRecord, DimensionDescription, DimensionRow, InstanceInfo,
        LiveDimension, Metric, Stored,
    };

    #[derive(Default)]
    struct Chart {
        removed: AtomicBool,
        instance: OnceLock<Arc<Instance<Self>>>,
    }
    impl LiveChart for Chart {
        fn describe(&self) -> Option<ChartDescription> {
            (!self.removed.load(Relaxed)).then(|| ChartDescription {
                id: "a.a".into(),
                context: "cx".into(),
                info: InstanceInfo {
                    uuid: Uuid::nil(),
                    name: "a.a".into(),
                    title: "t".into(),
                    units: "u".into(),
                    family: "f".into(),
                    chart_type: ChartType::Line,
                    priority: 100,
                    update_every: 1,
                    hidden: false,
                },
                obsolete: false,
            })
        }
        fn labels(&self) -> Arc<Labels> {
            Arc::default()
        }
        fn instance(&self) -> Option<Arc<Instance<Self>>> {
            self.instance.get().cloned()
        }
        fn set_instance(&self, instance: Arc<Instance<Self>>) {
            let _ = self.instance.set(instance);
        }
    }

    #[derive(Default)]
    struct Dimension(OnceLock<Arc<Metric<Chart>>>);
    impl LiveDimension<Chart> for Dimension {
        fn describe(&self) -> Option<DimensionDescription> {
            Some(DimensionDescription {
                uuid: Uuid::nil(),
                id: "one".into(),
                name: "one".into(),
                algorithm: Algorithm::Absolute,
                hidden: false,
                obsolete: false,
            })
        }
        fn metric(&self) -> Option<Arc<Metric<Chart>>> {
            self.0.get().cloned()
        }
        fn set_metric(&self, metric: Arc<Metric<Chart>>) {
            let _ = self.0.set(metric);
        }
    }

    struct Nothing;
    impl Backend for Nothing {
        fn read_contexts(
            &self,
            _: &Uuid,
            _: &mut dyn FnMut(ContextRecord),
        ) -> Result<(), Unreadable> {
            Ok(())
        }
        fn read_charts(&self, _: &Uuid, _: &mut dyn FnMut(ChartRow<'_>)) -> Result<(), Unreadable> {
            Ok(())
        }
        fn read_dimensions(
            &self,
            _: &Uuid,
            _: &mut dyn FnMut(DimensionRow<'_>),
        ) -> Result<(), Unreadable> {
            Ok(())
        }
        fn read_labels(&self, _: &Uuid) -> Result<Labels, Unreadable> {
            Ok(Labels::default())
        }
        fn stored(&self, _: &Uuid, _: &Uuid) -> Option<Stored> {
            let retention = Retention { first: 1, last: 2 };
            Some(Stored {
                retention,
                in_tier0: true,
            })
        }
        fn forget_samples(&self, _: &Uuid, _: &Uuid) {}
        fn store_context(&self, _: &Uuid, _: &ContextRecord) {}
        fn delete_context(&self, _: &Uuid, _: &str) {}
        fn delete_metric(&self, _: &Uuid) {}
        fn send_updates(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
        fn send_snapshot(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
        fn host_surveyed(&self, _: &Uuid) {}
        fn host_retention_changed(&self, _: &Uuid, _: Option<Span>) {}
    }

    /// Hooks that run under the collection lock of a chart must not wait for work on other charts.
    #[test]
    fn hooks_need_no_lock_of_a_context() {
        let all = Catalogue::new(Settings::default(), Box::new(Nothing), 1000);
        let host = all.add_host(Uuid::nil(), Identity::default(), false);
        let (chart, dimension) = (Arc::new(Chart::default()), Dimension::default());
        host.open().chart_changed(&chart);
        let instance = chart.instance().unwrap();
        instance.dimension_changed(&chart, &dimension);
        let metric = dimension.metric().unwrap();
        all.tick(1001, crate::Cloud::Unclaimed);

        let context = host.contexts.get("cx").unwrap();
        // All that others hold while they do anything with the context, or with other charts.
        let locks = (
            host.gate.lock(),
            context.pass.lock(),
            host.placing.lock(),
            context.state.lock(),
        );
        std::thread::scope(|scope| {
            let (done, wait) = mpsc::channel();
            let (host, chart, instance) = (&host, &chart, &instance);
            scope.spawn(move || {
                metric.sampled();
                instance.dimension_changed(chart, &Dimension::default());
                chart.removed.store(true, Relaxed);
                host.chart_removed(chart);
                instance.dimension_removed(&dimension);
                done.send(()).unwrap();
            });
            // It ends at once, or never. The locks go first, so that a failure does not hang.
            let result = wait.recv_timeout(Duration::from_secs(20));
            drop(locks);
            assert!(result.is_ok(), "a hook waits for a lock");
        });
        assert!(instance.chart().is_none());
        assert_eq!(host.charts.load(Relaxed), 0);
    }

    /// Between its last look at the description and the moment the chart has its instance, the chart can be removed.
    #[test]
    fn a_chart_removed_while_it_joins_is_not_left_behind() {
        #[derive(Default)]
        struct Late {
            chart: Chart,
            host: OnceLock<Arc<Host<Late>>>,
            this: OnceLock<Weak<Late>>,
            instance: OnceLock<Arc<Instance<Late>>>,
        }
        impl LiveChart for Late {
            fn describe(&self) -> Option<ChartDescription> {
                self.chart.describe()
            }
            fn labels(&self) -> Arc<Labels> {
                Arc::default()
            }
            fn instance(&self) -> Option<Arc<Instance<Self>>> {
                self.instance.get().cloned()
            }
            fn set_instance(&self, instance: Arc<Instance<Self>>) {
                // The removal comes now, and finds no instance.
                self.chart.removed.store(true, Relaxed);
                let this = self.this.get().unwrap().upgrade().unwrap();
                self.host.get().unwrap().chart_removed(&this);
                let _ = self.instance.set(instance);
            }
        }
        let all = Catalogue::new(Settings::default(), Box::new(Nothing), 1000);
        let host = all.add_host(Uuid::nil(), Identity::default(), false);
        let chart = Arc::new(Late::default());
        let _ = chart.host.set(host.clone());
        let _ = chart.this.set(Arc::downgrade(&chart));
        host.open().chart_changed(&chart);
        assert!(chart.instance().unwrap().chart().is_none());
        assert_eq!(host.charts.load(Relaxed), 0);
        all.tick(1001, crate::Cloud::Unclaimed);
        assert!(host.contexts.is_empty());
    }
}
