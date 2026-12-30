// SPDX-License-Identifier: GPL-3.0-or-later
//! What the parent knows of a chart, and its definition.
//!
//! The rules that keep samples from getting lost or arriving twice:
//!
//! - [`Known`] has its own lock, and belongs to one session: another session knows nothing. So nothing has to be reset
//!   before a new connection may begin.
//! - Whether a sample is sent live is decided with the chart locked, and the sample is committed before the chart is
//!   unlocked. The replication that ends does its last query, its last commit and the change to [`Phase::Live`] in one go
//!   under the same lock. So each sample is either before the end, and replicated, or after it, and sent.
//! - A definition is committed and its phase changed under the lock of [`Known`]. The answer to it waits for this lock.
//!
//! Locks are taken in this order: collection of the chart, [`Known`], [`Sending`](super::sending::Sending),
//! [`Outbox`](super::outbox::Outbox).

use std::sync::{
    Arc,
    atomic::{AtomicU32, AtomicU64, Ordering},
};

use nd_base::Seconds;
use nd_model::{Chart, ChartFlags, Dimension, DimensionFlags, SlotId};
use nd_plugin_proto::{
    command::{ChartOptions, ValueType},
    write::{self, ChartDefinition, DimensionDefinition, Encodings, VariableKind},
};
use nd_storage::Retention;
use nd_stream_proto::Capabilities;
use nd_text::{PatternMatch, SimplePattern};
use parking_lot::{Mutex, MutexGuard};

use super::{
    host::{HostStream, Session, is_receiving_history, wall_seconds},
    outbox::Traffic,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// The configuration says that the parent must not get it.
    Ignored,
    /// The parent asks for its history. Until it has it, samples are only stored.
    Replicating,
    Live,
}

/// What one session knows.
#[derive(Debug)]
pub(crate) struct Known {
    session: u64,
    version: u32,
    pub phase: Phase,
    /// Until this second a parent that interpolates by itself measures the time between samples itself.
    pub resync_until: Seconds,
    /// The parent has the history up to here, or knows from the definition that it exists. Zero when there was none.
    pub told_last: Seconds,
    /// The parent was told of the chart and did not get the last part of the history yet.
    is_waiting: bool,
}

pub(crate) struct ChartStream {
    pub host: Arc<HostStream>,
    /// Its number in the protocol, so that parents do not look up names.
    pub slot: u32,
    dimension_slots: AtomicU32,
    known: Mutex<Known>,
}

impl Drop for ChartStream {
    fn drop(&mut self) {
        self.host.slots.release(self.slot);
    }
}

/// The same for a dimension.
pub(crate) struct DimensionStream {
    slot: u32,
    session: AtomicU64,
}

impl DimensionStream {
    /// Its number, when the session knows it. A sample of an unknown dimension would make the parent disconnect.
    #[inline]
    pub fn slot(dimension: &Dimension, session: u64) -> Option<u32> {
        dimension
            .slots
            .with(SlotId::StreamSender, |known: &Self| {
                (known.session.load(Ordering::Relaxed) == session).then_some(known.slot)
            })
            .flatten()
    }
}

impl ChartStream {
    pub fn of(chart: &Chart) -> Option<Arc<Self>> {
        chart.slots.get(SlotId::StreamSender)
    }
    pub fn of_or_new(chart: &Chart, host: &Arc<HostStream>) -> Arc<Self> {
        chart.slots.get_or_init(SlotId::StreamSender, || {
            Arc::new(Self {
                slot: host.slots.take(),
                host: host.clone(),
                dimension_slots: AtomicU32::new(0),
                known: Mutex::new(Known {
                    session: 0,
                    version: 0,
                    phase: Phase::Ignored,
                    resync_until: 0,
                    told_last: 0,
                    is_waiting: false,
                }),
            })
        })
    }

    /// What the session knows, when it knows something.
    pub fn known(&self, session: u64) -> Option<MutexGuard<'_, Known>> {
        Some(self.known.lock()).filter(|known| known.session == session)
    }

    pub fn resync_until(&self, session: u64) -> Seconds {
        self.known(session).map_or(0, |known| known.resync_until)
    }

    /// The phase of the chart, after its definition is sent if the session does not have the current one.
    pub fn define(&self, chart: &Chart, session: &Session) -> Phase {
        let mut known = self.known.lock();
        // read before the content: a change after it is seen the next time
        let version = chart.version();
        if known.session == session.id && known.version == version {
            return known.phase;
        }
        let flags = chart.flags();
        if flags.contains(ChartFlags::REMOVED) || is_receiving_history(flags) {
            return Phase::Ignored;
        }
        if !self.is_wanted(chart, flags) {
            self.enter(chart, &mut known, Phase::Ignored);
            (known.session, known.version) = (session.id, version);
            return Phase::Ignored;
        }

        let mut text = Vec::with_capacity(1024);
        let dimensions = chart.dimensions();
        let retention = self.render(chart, flags, &dimensions, session, &mut text);
        // before anybody can use them, and without effect if the session ended
        for dimension in &dimensions {
            let known = self.dimension(dimension);
            known.session.store(session.id, Ordering::Relaxed);
        }
        let sent = self
            .host
            .outbox
            .commit(session.id, Traffic::Metadata, &text);
        if sent.is_err() {
            return Phase::Ignored;
        }
        let is_asked = session.capabilities.contains(Capabilities::REPLICATION);
        // The parent asks for the history of an obsolete chart too, but there is nothing to hold back for it. The chart may
        // be collected again before the parent asks.
        let replicates = is_asked && !flags.contains(ChartFlags::OBSOLETE);
        let phase = if replicates {
            Phase::Replicating
        } else {
            Phase::Live
        };
        // A parent that waits for history skips further definitions, so what it asks for refers to the first.
        let is_waiting = known.session == session.id && known.is_waiting;
        let told_last = if is_waiting {
            known.told_last
        } else {
            retention.map_or(0, |has| has.last)
        };
        if known.session != session.id {
            self.host
                .replication
                .defined
                .fetch_add(1, Ordering::Relaxed);
        }
        self.enter(chart, &mut known, phase);
        let iterations = Seconds::from(
            self.host
                .shared
                .settings
                .stream
                .initial_clock_resync_iterations,
        );
        *known = Known {
            session: session.id,
            version,
            phase,
            resync_until: chart.last_updated() + iterations * Seconds::from(chart.update_every()),
            told_last,
            is_waiting: is_waiting || is_asked,
        };
        phase
    }

    /// Every change of the phase goes through here: others see it in the flags of the chart and in the counter of the host.
    fn enter(&self, chart: &Chart, known: &mut Known, phase: Phase) {
        let (from, to) = (
            known.phase == Phase::Replicating,
            phase == Phase::Replicating,
        );
        known.phase = phase;
        let counter = &self.host.replication.now;
        if to {
            if !from {
                counter.fetch_add(1, Ordering::AcqRel);
            }
            chart.update_flags(
                ChartFlags::SENDER_REPLICATION_IN_PROGRESS,
                ChartFlags::SENDER_REPLICATION_FINISHED,
            );
        } else {
            if from {
                counter.fetch_sub(1, Ordering::AcqRel);
            }
            chart.update_flags(
                ChartFlags::SENDER_REPLICATION_FINISHED,
                ChartFlags::SENDER_REPLICATION_IN_PROGRESS,
            );
        }
    }
    /// The parent has the history. Call it with the collection of the chart locked.
    pub fn go_live(&self, chart: &Chart, known: &mut Known, has_gap: bool) {
        known.is_waiting = false;
        if known.phase != Phase::Replicating {
            return;
        }
        self.enter(chart, known, Phase::Live);
        if !has_gap {
            known.resync_until = 0;
        }
    }
    /// The session ended, or the chart did.
    pub fn forget(&self, chart: &Chart) {
        let mut known = self.known.lock();
        known.session = 0;
        self.enter(chart, &mut known, Phase::Ignored);
    }

    fn is_wanted(&self, chart: &Chart, flags: ChartFlags) -> bool {
        if flags.contains(ChartFlags::ANOMALY_DETECTION) {
            return self.host.shared.settings.anomaly_charts;
        }
        let info = chart.info();
        let run = self.host.charts_matching();
        is_selected(
            run.as_ref().and_then(|run| run.pattern.as_ref()),
            [&*info.context, &*info.name, &*chart.id],
        )
    }

    fn dimension(&self, dimension: &Dimension) -> Arc<DimensionStream> {
        dimension.slots.get_or_init(SlotId::StreamSender, || {
            Arc::new(DimensionStream {
                slot: self.dimension_slots.fetch_add(1, Ordering::Relaxed) + 1,
                session: AtomicU64::new(0),
            })
        })
    }

    fn render(
        &self,
        chart: &Chart,
        flags: ChartFlags,
        dimensions: &[Arc<Dimension>],
        session: &Session,
        out: &mut Vec<u8>,
    ) -> Option<Retention> {
        let encodings = Encodings::metrics(session.has(Capabilities::IEEE754));
        let with_slots = session.has(Capabilities::SLOTS);
        let info = chart.info();
        let name = if *info.name == *chart.id {
            ""
        } else {
            info.name.split_once('.').map_or("", |(_, name)| name)
        };
        write::chart(
            out,
            encodings,
            with_slots.then_some(self.slot),
            &ChartDefinition {
                id: chart.id.as_bytes(),
                name: name.as_bytes(),
                title: info.title.as_bytes(),
                units: info.units.as_bytes(),
                family: info.family.as_bytes(),
                context: info.context.as_bytes(),
                chart_type: info.chart_type,
                priority: info.priority,
                update_every: i32::try_from(chart.update_every()).unwrap_or(i32::MAX),
                options: ChartOptions {
                    obsolete: flags.contains(ChartFlags::OBSOLETE),
                    store_first: flags.contains(ChartFlags::STORE_FIRST),
                    hidden: flags.contains(ChartFlags::HIDDEN),
                },
                plugin: info.plugin.as_bytes(),
                module: info.module.as_bytes(),
            },
        );
        if session.has(Capabilities::CLABELS) {
            let labels = chart.labels();
            for label in labels.iter() {
                let source = label_source(label.source);
                write::chart_label(out, label.name.as_bytes(), label.value.as_bytes(), source);
            }
            if !labels.is_empty() {
                write::chart_label_commit(out);
            }
        }
        for dimension in dimensions {
            let info = dimension.info();
            write::dimension(
                out,
                encodings,
                with_slots.then_some(self.dimension(dimension).slot),
                &DimensionDefinition {
                    id: dimension.id.as_bytes(),
                    name: info.name.as_bytes(),
                    algorithm: info.algorithm,
                    multiplier: info.multiplier,
                    divisor: info.divisor,
                    obsolete: dimension.flags().contains(DimensionFlags::OBSOLETE),
                    hidden: info.hidden,
                    no_reset_detection: info.ignore_resets,
                    value_type: if info.float {
                        ValueType::Float
                    } else {
                        ValueType::Int
                    },
                },
            );
        }
        variables(chart, out);
        let now = wall_seconds();
        let retention = chart.retention(Some(0), now);
        if session.has(Capabilities::REPLICATION) {
            let (first, last) = retention.map_or((0, 0), |has| (has.first, has.last));
            write::chart_definition_end(out, first, last, now);
        }
        retention
    }
}

/// The variables of a chart, all of them, and they count as sent.
pub(crate) fn variables(chart: &Chart, out: &mut Vec<u8>) {
    chart.clear_flags(ChartFlags::UPSTREAM_SEND_VARIABLES);
    for (name, value) in chart.variables.all() {
        write::variable(out, VariableKind::Chart, name.as_bytes(), value);
    }
}

/// The marks of this daemon mean nothing to others.
pub(crate) fn label_source(source: nd_model::LabelSource) -> u32 {
    source.difference(nd_model::LabelSource::DONT_DELETE).bits()
}

/// `send charts matching`: at least one of the texts matches, and none is excluded. None is everything.
fn is_selected(pattern: Option<&SimplePattern>, texts: [&str; 3]) -> bool {
    let Some(pattern) = pattern else {
        return true;
    };
    let mut selected = false;
    for text in texts {
        match pattern.check(text) {
            PatternMatch::Negative => return false,
            PatternMatch::Positive => selected = true,
            PatternMatch::NotMatched => {}
        }
    }
    selected
}

/// The numbers of the charts of a host. The least are used first, because parents keep them in a table.
#[derive(Debug, Default)]
pub(crate) struct ChartSlots(Mutex<(u32, Vec<u32>)>);

impl ChartSlots {
    fn take(&self) -> u32 {
        let (last, free) = &mut *self.0.lock();
        free.pop().unwrap_or_else(|| {
            *last = last.saturating_add(1);
            *last
        })
    }
    fn release(&self, slot: u32) {
        self.0.lock().1.push(slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection() {
        let selected = |pattern: &str, texts| {
            let route = crate::send::Route {
                send_charts_matching: Some(pattern.into()),
                ..Default::default()
            };
            let pattern = route.pattern();
            is_selected(pattern.as_ref(), texts)
        };
        let texts = ["disk.io", "disk.sda", "disk.8_0"];
        assert!(selected("*", texts));
        assert!(selected("disk.*", texts));
        assert!(selected("disk.8_0", texts));
        assert!(!selected("net.*", texts));
        assert!(!selected("!disk.sda *", texts));
        assert!(selected("disk.io !disk.x*", texts));
    }

    #[test]
    fn slots_are_used_again() {
        let slots = ChartSlots::default();
        assert_eq!([slots.take(), slots.take(), slots.take()], [1, 2, 3]);
        slots.release(2);
        assert_eq!([slots.take(), slots.take()], [2, 4]);
    }
}
