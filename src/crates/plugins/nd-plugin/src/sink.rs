// SPDX-License-Identifier: GPL-3.0-or-later
//! [`Sink`] over the protocol of plugins.
//!
//! A chart is defined with its first samples, in one block with them. `BEGIN` and `SET` are kept ready with the ids in them,
//! so that an update only adds numbers.

use std::{
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Instant,
};

use nd_base::{Algorithm, ChartType};
use nd_collect_framework::{
    ChartSink, ChartSpec, DimensionSpec, Gone, Label, Reading, Sink, Stored,
};
use nd_plugin_proto::{
    command::{ChartOptions, ValueType},
    number::{Encoding, push_i64},
    write::{self, ChartDefinition, DimensionDefinition, Encodings, VariableKind},
};

use crate::{
    Output,
    output::{clean, clean_id},
};

/// The sources of labels, as the daemon knows them.
const AUTOMATIC: u32 = 1;
const KUBERNETES: u32 = 1 << 2;

/// The sink of a program: what the modules collect goes to the daemon, once for each tick of a thread.
pub struct PluginSink {
    output: Arc<Output>,
    update_every: u32,
}

impl PluginSink {
    /// For tests: everything goes to `to`, as to the reader of the daemon in `nd-plugin-test`.
    pub fn to(to: impl Write + Send + 'static) -> Arc<Self> {
        Self::new(Output::new(to, Arc::default()), 1)
    }

    /// `update_every` is for charts that do not say one.
    pub fn new(output: Arc<Output>, update_every: u32) -> Arc<Self> {
        Arc::new(Self {
            output,
            update_every,
        })
    }
}

fn variable(out: &mut Vec<u8>, kind: VariableKind, name: &str, value: f64) {
    let name: Vec<u8> = clean(name)
        .into_iter()
        .map(|byte| {
            if byte == b' ' || byte == b'=' {
                b'_'
            } else {
                byte
            }
        })
        .collect();
    write::variable(out, kind, &name, value);
}

impl Sink for PluginSink {
    fn chart(&self, spec: &ChartSpec<'_>) -> Box<dyn ChartSink> {
        Box::new(PluginChart {
            begin: {
                let mut begin = Vec::new();
                let id = format!("{}.{}", spec.type_id, spec.id);
                write::begin(&mut begin, &clean_id(&id), 0);
                begin
            },
            definition: Definition::of(spec, self.update_every),
            output: self.output.clone(),
            state: State::New,
            dimensions: Vec::new(),
            variables: Vec::new(),
            restart: false,
            sent: Vec::new(),
            updated_at: None,
        })
    }
    fn host_variable(&self, name: &str, value: f64) {
        self.output
            .add(|out| variable(out, VariableKind::Host, name, value));
    }
    fn end_of_tick(&self) {
        self.output.flush();
    }
}

/// The texts of a chart, cleaned.
struct Definition {
    id: Vec<u8>,
    name: Vec<u8>,
    title: Vec<u8>,
    units: Vec<u8>,
    family: Vec<u8>,
    context: Vec<u8>,
    plugin: Vec<u8>,
    module: Vec<u8>,
    kind: ChartType,
    priority: i32,
    update_every: u32,
    labels: Vec<Label>,
}

impl Definition {
    fn of(spec: &ChartSpec<'_>, update_every: u32) -> Self {
        Self {
            id: clean_id(&format!("{}.{}", spec.type_id, spec.id)),
            name: clean(spec.name),
            title: clean(spec.title),
            units: clean(spec.units),
            family: clean(spec.family),
            context: clean(spec.context),
            plugin: clean(spec.plugin),
            module: clean(spec.module),
            kind: spec.kind,
            priority: spec.priority,
            update_every: match spec.update_every {
                0 => update_every,
                given => given,
            },
            labels: spec.labels.to_vec(),
        }
    }

    fn write(&self, out: &mut Vec<u8>, obsolete: bool) {
        write::chart(
            out,
            Encodings::metrics(false),
            None,
            &ChartDefinition {
                id: &self.id,
                name: &self.name,
                title: &self.title,
                units: &self.units,
                family: &self.family,
                context: &self.context,
                chart_type: self.kind,
                priority: self.priority,
                update_every: i32::try_from(self.update_every).unwrap_or(i32::MAX),
                options: ChartOptions {
                    obsolete,
                    ..ChartOptions::default()
                },
                plugin: &self.plugin,
                module: &self.module,
            },
        );
        if obsolete {
            return;
        }
        for label in &self.labels {
            let source = if label.kubernetes {
                KUBERNETES
            } else {
                AUTOMATIC
            };
            write::chart_label(out, &clean(&label.name), &clean(&label.value), source);
        }
        // The daemon ends a plugin that commits no label. So the last label of a chart stays when it is gone.
        if !self.labels.is_empty() {
            write::chart_label_commit(out);
        }
    }
}

/// What the daemon knows of a chart.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    New,
    /// The definition changed.
    Changed,
    Known,
}

struct PluginDimension {
    id: Vec<u8>,
    name: Vec<u8>,
    /// `SET "id" = `
    set: Vec<u8>,
    algorithm: Algorithm,
    multiplier: i32,
    divisor: i32,
    hidden: bool,
    /// The daemon has to be told of it, or of a change.
    is_news: bool,
    /// The daemon was told of it.
    is_known: bool,
    /// Added to each sample, so that a counter goes on after its source was replaced.
    offset: i64,
    /// As sent.
    last: Option<i64>,
    /// Calculated only while somebody else has it too.
    stored: Arc<LastStored>,
}

impl PluginDimension {
    fn new(spec: &DimensionSpec<'_>) -> Self {
        let id = clean_id(spec.id);
        let mut set = b"SET \"".to_vec();
        set.extend_from_slice(&id);
        set.extend_from_slice(b"\" = ");
        Self {
            id,
            name: clean(spec.name),
            set,
            algorithm: spec.algorithm,
            multiplier: spec.multiplier,
            divisor: spec.divisor,
            hidden: spec.hidden,
            is_news: true,
            is_known: false,
            offset: 0,
            last: None,
            stored: Arc::new(LastStored(AtomicU64::new(f64::NAN.to_bits()))),
        }
    }

    fn is_read(&self) -> bool {
        Arc::strong_count(&self.stored) > 1
    }

    fn is_counter(&self) -> bool {
        matches!(
            self.algorithm,
            Algorithm::Incremental | Algorithm::PercentOfIncrementalRow
        )
    }

    fn write(&self, out: &mut Vec<u8>, obsolete: bool) {
        write::dimension(
            out,
            Encodings::metrics(false),
            None,
            &DimensionDefinition {
                id: &self.id,
                name: &self.name,
                algorithm: self.algorithm,
                multiplier: self.multiplier,
                divisor: self.divisor,
                obsolete,
                hidden: self.hidden,
                no_reset_detection: false,
                value_type: ValueType::Int,
            },
        );
    }

    /// What is sent for a sample. After a replaced source it is the last value again, which is no increase.
    fn shifted(&mut self, value: i64, restart: bool) -> i64 {
        if restart
            && self.is_counter()
            && let Some(last) = self.last
        {
            self.offset = last.wrapping_sub(value);
        }
        value.wrapping_add(self.offset)
    }

    /// The increase since the last sample. A counter that went back started again.
    fn increase(&self, value: i64) -> Option<f64> {
        let last = self.last?;
        Some(value.checked_sub(last).filter(|by| *by >= 0).unwrap_or(0) as f64)
    }
}

/// Bits of an `f64`.
struct LastStored(AtomicU64);

impl Stored for LastStored {
    fn stored(&self) -> f64 {
        f64::from_bits(self.0.load(Relaxed))
    }
}

struct PluginChart {
    output: Arc<Output>,
    definition: Definition,
    begin: Vec<u8>,
    state: State,
    dimensions: Vec<PluginDimension>,
    variables: Vec<(String, f64)>,
    restart: bool,
    /// The samples of one update. Kept for its memory.
    sent: Vec<Option<i64>>,
    /// Of the last update, when somebody reads the values.
    updated_at: Option<Instant>,
}

impl PluginChart {
    /// What the daemon would store, for those who read it here. It is the same calculation, without its corrections for
    /// ticks that are not exact.
    fn keep(&self, values: &[Option<i64>], seconds: Option<f64>) {
        if !self.dimensions.iter().any(PluginDimension::is_read) {
            return;
        }
        let pairs = || self.dimensions.iter().zip(values);
        let of_kind = |kind| pairs().filter(move |(one, _)| one.algorithm == kind);
        let percent = |part: f64, total: f64| {
            if total == 0.0 {
                0.0
            } else {
                100.0 * part / total
            }
        };
        let collected: f64 = of_kind(Algorithm::PercentOfAbsoluteRow)
            .filter_map(|(_, value)| value.map(|value| value as f64))
            .sum();
        let increase: f64 = of_kind(Algorithm::PercentOfIncrementalRow)
            .filter_map(|(one, value)| one.increase((*value)?))
            .sum();
        for (one, value) in pairs().filter(|(one, _)| one.is_read()) {
            let factor = f64::from(one.multiplier) / f64::from(one.divisor);
            let now = value.and_then(|value| match one.algorithm {
                Algorithm::Absolute => Some(value as f64 * factor),
                Algorithm::PercentOfAbsoluteRow => Some(percent(value as f64, collected)),
                Algorithm::PercentOfIncrementalRow => Some(percent(one.increase(value)?, increase)),
                Algorithm::Incremental => {
                    let seconds = seconds.filter(|seconds| *seconds > 0.0)?;
                    Some(one.increase(value)? * factor / seconds)
                }
            });
            one.stored
                .0
                .store(now.unwrap_or(f64::NAN).to_bits(), Relaxed);
        }
    }
}

impl ChartSink for PluginChart {
    fn describe(&mut self, spec: &ChartSpec<'_>) {
        self.definition = Definition::of(spec, self.definition.update_every);
        if self.state == State::Known {
            self.state = State::Changed;
        }
    }

    fn add_dimension(&mut self, spec: &DimensionSpec<'_>) {
        self.dimensions.push(PluginDimension::new(spec));
    }

    fn describe_dimension(&mut self, position: usize, spec: &DimensionSpec<'_>) {
        if let Some(known) = self.dimensions.get_mut(position) {
            known.name = clean(spec.name);
            known.algorithm = spec.algorithm;
            known.multiplier = spec.multiplier;
            known.divisor = spec.divisor;
            known.hidden = spec.hidden;
            known.is_news = true;
        }
    }

    /// The daemon hears of it now and not with the next samples: when all that stay have gaps, there may be none for long.
    fn retain_dimensions(&mut self, keep: &[bool]) {
        let mut keep = keep.iter();
        let mut gone = self
            .dimensions
            .extract_if(.., |_| keep.next() == Some(&false))
            .filter(|one| one.is_known)
            .peekable();
        if gone.peek().is_none() {
            return;
        }
        self.output.add(|out| {
            // the lines of dimensions are about the chart above them
            self.definition.write(out, false);
            self.state = State::Known;
            for one in gone {
                one.write(out, true);
            }
        });
    }

    fn set_variable(&mut self, name: &str, value: f64) {
        match self.variables.iter_mut().find(|(known, _)| known == name) {
            Some((_, known)) => *known = value,
            None => self.variables.push((name.into(), value)),
        }
    }

    fn update(&mut self, values: &[Option<i64>]) -> Result<(), Gone> {
        let restart = std::mem::take(&mut self.restart);
        let mut sent = std::mem::take(&mut self.sent);
        sent.clear();
        let samples = self.dimensions.iter_mut().zip(values);
        sent.extend(samples.map(|(one, value)| value.map(|value| one.shifted(value, restart))));
        // Only who reads needs the time, and on some machines each look at the clock is a system call.
        let now = self.dimensions.iter().any(PluginDimension::is_read);
        let now = now.then(Instant::now);
        let since = std::mem::replace(&mut self.updated_at, now);
        let seconds = since.zip(now).map(|(at, now)| (now - at).as_secs_f64());
        self.keep(&sent, seconds);

        self.output.add(|out| {
            let has_news = self.dimensions.iter().any(|one| one.is_news);
            if self.state != State::Known || has_news {
                // the lines of dimensions are about the chart above them
                self.definition.write(out, false);
                self.state = State::Known;
            }
            for one in self.dimensions.iter_mut().filter(|one| one.is_news) {
                one.write(out, false);
                one.is_news = false;
                one.is_known = true;
            }
            out.extend_from_slice(&self.begin);
            for (name, value) in self.variables.drain(..) {
                variable(out, VariableKind::Chart, &name, value);
            }
            for (one, value) in self.dimensions.iter_mut().zip(&sent) {
                if let Some(value) = value {
                    out.extend_from_slice(&one.set);
                    push_i64(out, Encoding::Decimal, *value);
                    out.push(b'\n');
                    one.last = Some(*value);
                }
            }
            write::end(out);
        });
        self.sent = sent;
        Ok(())
    }

    fn restart_rates(&mut self) {
        self.restart = true;
    }

    fn reading(&self, position: usize) -> Reading {
        let found = self.dimensions.get(position);
        found.map_or(Reading::NONE, |one| Reading::new(one.stored.clone()))
    }

    fn obsolete(self: Box<Self>) {
        if self.state != State::New {
            self.output.add(|out| self.definition.write(out, true));
        }
    }
}

#[cfg(test)]
mod tests;
