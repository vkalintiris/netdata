// SPDX-License-Identifier: GPL-3.0-or-later
//! One context of a host: its instances, the summary that readers see, and when that summary is stored and sent to Cloud.

use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering::AcqRel},
};

use arc_swap::{ArcSwap, Guard};
use nd_base::{ChartType, Seconds};
use nd_model::Text;
use parking_lot::Mutex;

use crate::instance::Gone;
use crate::{
    ContextRecord, Host, Instance, InstanceInfo, LiveChart, Span,
    instance::Added,
    list::{List, Named, Snapshot},
    merge_texts,
};

/// Smaller ones come from collectors that do not know better.
const MIN_PRIORITY: u32 = 10;

/// Cloud learns of a context that starts to be collected, or whose charts moved to another one, almost at once.
const SOON: Seconds = 5;
/// Other changes wait until nothing changed for this long: many of them come together, and some undo others.
const LATER: Seconds = 65;

/// A context at one moment. Its texts follow from its collected instances. While there are none, they stay as they were.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextSummary {
    pub title: Text,
    pub units: Text,
    pub family: Text,
    pub chart_type: ChartType,
    pub priority: u32,
    /// None when none of its charts has data.
    pub span: Option<Span>,
    /// Every instance asks not to be shown.
    pub hidden: bool,
    /// Those that have data.
    pub counts: Counts,
    /// Of the instance with the longest interval.
    pub update_every: u32,
}

/// How many have data, and how many of those are collected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub instances: u32,
    pub collected_instances: u32,
    pub metrics: u32,
    pub collected_metrics: u32,
}

/// Instances of the same kind on one host.
pub struct Context<L: LiveChart> {
    pub id: Text,
    host: Weak<Host<L>>,
    pub(crate) instances: List<Instance<L>>,
    summary: ArcSwap<ContextSummary>,
    /// Held while a chart joins or moves away, and while a summary is published. Never held while instances are added up, or
    /// while an engine or a database works. No thread holds that of two contexts.
    pub(crate) state: Mutex<State>,
    /// One pass at a time, so that an older look at the engines never overwrites a newer one.
    pub(crate) pass: Mutex<()>,
    /// It is in the list of contexts to look at.
    marked: AtomicBool,
}

#[derive(Default)]
pub(crate) struct State {
    /// It left the host: whoever got it before must look it up again.
    pub removed: bool,
    /// The summary has only the texts of whichever chart came first.
    texts_unknown: bool,
    /// Its charts went to another context.
    pub moved_away: bool,
    published: Option<ContextRecord>,
    due: Option<Due>,
}

struct Due {
    changed: Seconds,
    delay: Seconds,
}

/// What a pass looks at.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// The metrics that asked for it.
    Marked,
    /// The retention of every metric.
    All,
    /// The metrics as they are: they were just loaded.
    Loaded,
}

/// A context that is about to be stored and sent.
pub(crate) struct Publication {
    pub record: ContextRecord,
    pub hidden: bool,
    /// Nothing is left of it, and it must leave the host.
    pub removed: bool,
}

/// Merges the texts of instances in their order.
#[derive(Clone)]
struct Texts {
    title: Text,
    family: Text,
    units: Text,
    chart_type: ChartType,
}

impl Texts {
    fn add(all: &mut Option<Self>, info: &InstanceInfo) {
        match all {
            None => {
                *all = Some(Self {
                    title: info.title.clone(),
                    family: info.family.clone(),
                    units: info.units.clone(),
                    chart_type: info.chart_type,
                });
            }
            Some(all) => {
                if all.title != info.title {
                    all.title = merge_texts(&all.title, &info.title);
                }
                if all.family != info.family {
                    all.family = merge_texts(&all.family, &info.family);
                }
                // There is nothing sensible between two units: the last one wins.
                if all.units != info.units {
                    all.units = info.units.clone();
                }
                all.chart_type = info.chart_type;
            }
        }
    }
}

fn lower(all: &mut Option<u32>, priority: u32) {
    if priority >= MIN_PRIORITY {
        *all = Some(all.map_or(priority, |p| p.min(priority)));
    }
}

impl<L: LiveChart> Named for Context<L> {
    fn id(&self) -> &Text {
        &self.id
    }
}

impl<L: LiveChart> Context<L> {
    /// For a chart that comes, or a row of one.
    pub(crate) fn new(id: Text, info: &InstanceInfo, host: Weak<Host<L>>, stored: bool) -> Self {
        let summary = ContextSummary {
            title: info.title.clone(),
            units: info.units.clone(),
            family: info.family.clone(),
            chart_type: info.chart_type,
            priority: info.priority,
            span: None,
            hidden: false,
            counts: Counts::default(),
            update_every: 0,
        };
        let state = State {
            texts_unknown: stored,
            ..State::default()
        };
        Self::with(id, summary, host, state)
    }
    /// From its row. Its instances may be loaded much later, so the row must do until then.
    pub(crate) fn from_record(record: ContextRecord, host: Weak<Host<L>>) -> Self {
        let summary = ContextSummary {
            title: record.title.clone(),
            units: record.units.clone(),
            family: record.family.clone(),
            chart_type: record.chart_type,
            priority: record.priority,
            span: (!record.deleted && record.first != 0).then_some(Span {
                first: record.first,
                last: record.last.max(record.first),
                collected: false,
            }),
            hidden: false,
            counts: Counts::default(),
            update_every: 0,
        };
        let state = State {
            published: Some(record.clone()),
            ..State::default()
        };
        Self::with(record.id, summary, host, state)
    }
    fn with(id: Text, summary: ContextSummary, host: Weak<Host<L>>, state: State) -> Self {
        Self {
            id,
            host,
            instances: List::default(),
            summary: ArcSwap::from_pointee(summary),
            state: Mutex::new(state),
            pass: Mutex::default(),
            marked: AtomicBool::new(false),
        }
    }

    pub fn summary(&self) -> Guard<Arc<ContextSummary>> {
        self.summary.load()
    }
    /// None once the host was removed.
    pub fn host(&self) -> Option<Arc<Host<L>>> {
        self.host.upgrade()
    }
    /// The version that Cloud and the database have; None when they have none.
    pub fn published_version(&self) -> Option<u64> {
        self.state.lock().published.as_ref().map(|p| p.version)
    }

    pub(crate) fn instances_with_data(&self) -> impl Iterator<Item = Arc<Instance<L>>> + use<L> {
        self.instances
            .snapshot()
            .into_filtered(|instance| instance.span().is_some())
    }

    /// Has the next tick look at it.
    pub(crate) fn mark(self: &Arc<Self>) {
        if !self.marked.swap(true, AcqRel)
            && let Some(host) = self.host()
        {
            host.marked.lock().push(self.clone());
        }
    }

    /// Adds up what changed. Call it only while the instances of the host are loaded: without them, the context would seem to
    /// have lost everything.
    pub(crate) fn pass(self: &Arc<Self>, host: &Host<L>, look: Look) {
        let _one = self.pass.lock();
        // Before anything is read: who marks it from now on is served by the next pass.
        self.marked.swap(false, AcqRel);
        let mut look = look;
        let mut may_limit = true;
        loop {
            let mut touched = Vec::new();
            for instance in self.instances.snapshot().iter() {
                if instance.take_dirty() || look != Look::Marked {
                    for metric in instance.metrics.snapshot().iter() {
                        metric.check(host.backend(), &host.guid, look == Look::All);
                    }
                    touched.push(instance.clone());
                }
            }
            let mut gone = Vec::new();
            let excess = self.add_up(host, &touched, &mut gone, may_limit);
            if host.is_stored {
                gone.iter()
                    .for_each(|m| host.backend().delete_metric(&m.uuid));
            }
            if !gone.is_empty() && host.backend().keeps_identities() {
                // the next definition must find what the row has
                let mut identities = host.stored.known.lock();
                for m in &gone {
                    identities.keep_dimension(m.chart_uuid, &m.id, m.uuid);
                    // not while the instance has others: the chart could come back in another context
                    if m.chart_left {
                        identities.add_chart(&m.chart, m.chart_uuid);
                    }
                }
            }
            if excess.instances.is_empty() {
                return;
            }
            self.limit(host, &excess);
            may_limit = false;
            look = Look::Marked;
        }
    }

    fn add_up(
        self: &Arc<Self>,
        host: &Host<L>,
        touched: &[Arc<Instance<L>>],
        gone: &mut Vec<Gone>,
        may_limit: bool,
    ) -> Excess<L> {
        // Before the instances are read: a chart that leaves from now on marks the context again.
        let (texts_unknown, moved_away) = {
            let mut state = self.state.lock();
            (state.texts_unknown, std::mem::take(&mut state.moved_away))
        };
        let mut dropped = Vec::new();
        for instance in touched {
            match instance.add_up(self, host.now(), gone) {
                Added::Stays { ends_at_clock } => {
                    if ends_at_clock {
                        host.look_later();
                    }
                }
                Added::Dropped => dropped.push(instance.clone()),
                // We took the mark that was meant for its new context.
                Added::Elsewhere => instance.mark(),
            }
        }
        if !dropped.is_empty() {
            self.instances.remove(&dropped);
        }

        let mut counts = Counts::default();
        let (mut span, mut update_every) = (None, 0);
        let (mut collected, mut archived) = (None, None);
        let (mut priority_collected, mut priority_archived) = (None, None);
        let mut only_in_higher_tiers = 0u32;
        let instances = self.instances.snapshot();
        let before = self.summary.load_full();
        let mut hidden = before.hidden || !instances.is_empty();
        for instance in instances.iter() {
            let info = instance.info();
            hidden &= info.hidden;
            let Some(its) = instance.span() else { continue };
            span = Span::join(span, Some(its));
            update_every = update_every.max(info.update_every);
            let (metrics, collected_metrics) = instance.counts();
            counts.instances += 1;
            counts.metrics += metrics;
            counts.collected_metrics += collected_metrics;
            only_in_higher_tiers += u32::from(instance.is_only_in_higher_tiers());
            if its.collected {
                counts.collected_instances += 1;
                Texts::add(&mut collected, &info);
                lower(&mut priority_collected, info.priority);
            } else {
                if texts_unknown {
                    Texts::add(&mut archived, &info);
                }
                lower(&mut priority_archived, info.priority);
            }
        }
        let excess = match may_limit {
            true => Excess::of(host, &instances, counts.instances, only_in_higher_tiers),
            false => Excess::default(),
        };
        drop(instances);

        let mut state = self.state.lock();
        let texts = collected.or(archived);
        if texts.is_some() {
            state.texts_unknown = false;
        }
        let texts = texts.unwrap_or_else(|| Texts {
            title: before.title.clone(),
            family: before.family.clone(),
            units: before.units.clone(),
            chart_type: before.chart_type,
        });
        let summary = ContextSummary {
            title: texts.title,
            units: texts.units,
            family: texts.family,
            chart_type: texts.chart_type,
            priority: priority_collected
                .or(priority_archived)
                .unwrap_or(before.priority),
            span,
            hidden,
            counts,
            update_every,
        };

        let is_collected = |s: &ContextSummary| s.span.is_some_and(|s| s.collected);
        let moved_away = moved_away || state.moved_away;
        let soon = is_collected(&summary) && !is_collected(&before) || moved_away;
        // Only what is published counts: where charts come and go all the time, the counts never rest.
        let changed = self.record(&summary, 0) != self.record(&before, 0);
        if changed || state.due.is_none() {
            self.schedule(&mut state, &summary, host, soon);
        }
        if summary != *before {
            self.summary.store(Arc::new(summary));
        }

        let nobody_knows_it = state.published.as_ref().is_none_or(|p| p.deleted);
        // Charts may have joined since they were added up.
        if nobody_knows_it && self.instances.is_empty() {
            state.removed = true;
            drop(state);
            host.drop_context(self);
        }
        excess
    }

    fn record(&self, summary: &ContextSummary, version: u64) -> ContextRecord {
        let (first, last) = summary
            .span
            .map_or((0, 0), |s| (s.first, if s.collected { 0 } else { s.last }));
        ContextRecord {
            id: self.id.clone(),
            version,
            title: summary.title.clone(),
            units: summary.units.clone(),
            family: summary.family.clone(),
            chart_type: summary.chart_type,
            priority: summary.priority,
            first,
            last,
            deleted: summary.span.is_none(),
        }
    }
    fn is_published(&self, state: &State, summary: &ContextSummary, host: &Host<L>) -> bool {
        match &state.published {
            None => summary.span.is_none(),
            // When it is gone, nothing else of it matters.
            Some(known) if known.deleted => summary.span.is_none(),
            Some(known) => {
                let mut record = self.record(summary, known.version);
                // In memory it moves with every sample. Cloud learns of it with the next change of something else, or it
                // would get every context again and again.
                if !host.is_stored && record.first > known.first {
                    record.first = known.first;
                }
                *known == record
            }
        }
    }
    fn schedule(
        self: &Arc<Self>,
        state: &mut State,
        summary: &ContextSummary,
        host: &Host<L>,
        soon: bool,
    ) {
        if self.is_published(state, summary, host) {
            state.due = None;
            return;
        }
        let delay = if soon { SOON } else { LATER };
        state.due = Some(Due {
            changed: host.now(),
            delay: state.due.as_ref().map_or(delay, |due| due.delay.min(delay)),
        });
        host.unpublished
            .lock()
            .insert(self.id.clone(), self.clone());
    }

    /// None when there is nothing to publish any more, or not yet; `waits` tells which.
    pub(crate) fn publish_when_due(&self, now: Seconds, waits: &mut bool) -> Option<Publication> {
        let mut state = self.state.lock();
        let due = state.due.as_ref()?;
        // The clock may have been set back.
        if (due.changed..due.changed + due.delay).contains(&now) {
            *waits = true;
            return None;
        }
        self.publish(&mut state, now)
    }
    /// None when it has no data, and nobody ever learned of it.
    pub(crate) fn publish_now(&self, now: Seconds) -> Option<Publication> {
        self.publish(&mut self.state.lock(), now)
    }
    fn publish(&self, state: &mut State, now: Seconds) -> Option<Publication> {
        state.due = None;
        let known = state.published.as_ref();
        let summary = self.summary.load();
        if summary.span.is_none() && known.is_none_or(|known| known.deleted) {
            return None;
        }
        let version = known.map_or(0, |known| known.version);
        let version = version.max(now.cast_unsigned()) + 1;
        let record = self.record(&summary, version);
        state.published = Some(record.clone());
        // Removed only now, because until now Cloud had to be told.
        state.removed = record.deleted && self.instances.is_empty();
        Some(Publication {
            record,
            hidden: summary.hidden,
            removed: state.removed,
        })
    }
    /// What it adds to the hash that Cloud compares: it must be computed from what Cloud was told, not from what changed
    /// since.
    pub(crate) fn hash(&self) -> u64 {
        let state = self.state.lock();
        match &state.published {
            Some(known) if !known.deleted && !self.summary.load().hidden => known
                .version
                .wrapping_add(known.last.cast_unsigned())
                .wrapping_sub(known.first.cast_unsigned()),
            _ => 0,
        }
    }

    fn limit(&self, host: &Host<L>, excess: &Excess<L>) {
        let (mut metrics, mut instances, mut lost) = (0, 0, None);
        for instance in &excess.instances {
            let (count, span) = instance.forget_samples(host.backend(), &host.guid);
            metrics += count;
            instances += u32::from(count > 0);
            lost = Span::join(lost, span);
            instance.mark_only();
        }
        let Some(lost) = lost else { return };
        tracing::info!(
            priority = "notice",
            msg_id = nd_log::msgid::EXTREME_CARDINALITY,
            module = "extreme cardinality protection",
            node = &*host.identity().hostname,
            context = &*self.id,
            "EXTREME CARDINALITY PROTECTION: host '{}', context '{}', total active instances {}, not in tier0 {}, \
             ephemerality {}%: forcefully cleared the retention of {metrics} metrics and {instances} instances, having \
             non-tier0 retention from {} to {}.",
            host.identity().hostname,
            self.id,
            excess.active,
            excess.only_in_higher_tiers,
            excess.percent,
            utc(lost.first),
            utc(lost.last),
        );
    }
}

fn utc(time: Seconds) -> String {
    nd_text::datetime::rfc3339(time.max(0).cast_unsigned() * 1_000_000, 0, true)
}

/// Archived instances that a context has beyond the configured limit.
struct Excess<L: LiveChart> {
    instances: Vec<Arc<Instance<L>>>,
    active: u32,
    only_in_higher_tiers: u32,
    percent: u32,
}

impl<L: LiveChart> Default for Excess<L> {
    fn default() -> Self {
        Self {
            instances: Vec::new(),
            active: 0,
            only_in_higher_tiers: 0,
            percent: 0,
        }
    }
}

impl<L: LiveChart> Excess<L> {
    /// Those that came first go first.
    fn of(
        host: &Host<L>,
        instances: &Snapshot<Instance<L>>,
        active: u32,
        only_in_higher_tiers: u32,
    ) -> Self {
        let Some(limit) = host.cardinality_limit() else {
            return Self::default();
        };
        if active == 0 || only_in_higher_tiers < limit.keep_instances {
            return Self::default();
        }
        let percent = (u64::from(only_in_higher_tiers) * 100 / u64::from(active)) as u32;
        if percent < limit.min_ephemerality {
            return Self::default();
        }
        let share = (u64::from(limit.min_ephemerality) * u64::from(active) / 100) as u32;
        let excess = only_in_higher_tiers.saturating_sub(share.max(limit.keep_instances));
        Self {
            instances: instances
                .iter()
                .filter(|i| i.is_only_in_higher_tiers() && !i.has_chart())
                .take(excess as usize)
                .cloned()
                .collect(),
            active,
            only_in_higher_tiers,
            percent,
        }
    }
}
