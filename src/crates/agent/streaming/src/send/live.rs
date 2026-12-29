// SPDX-License-Identifier: GPL-3.0-or-later
//! Samples on their way from the collector to the buffer.

use nd_base::{Microseconds, Seconds, SnFlags};
use nd_model::{Chart, ChartCollection, ChartFlags, DimensionCollection, Lane, UpdateStream};
use nd_plugin_proto::write::{self, Encodings, SetValue, Value};
use nd_stream_proto::Capabilities;

use std::sync::Arc;

use super::{
    chart::{self, ChartStream, DimensionStream, Phase},
    host::Session,
    outbox::Traffic,
};

const SECOND: Microseconds = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    /// Nothing is sent: the parent does not want the chart, or gets this sample with its history.
    Nothing,
    /// `BEGIN`: the values as collected. The parent interpolates.
    Collected { resync_until: Seconds },
    /// `BEGIN2`: the points as stored.
    Points,
}

/// One update of one chart. All decisions are made with the chart locked, see [`chart`].
pub(crate) struct Live {
    stream: Arc<ChartStream>,
    session: Session,
    wall_clock: Microseconds,
    format: Option<Format>,
    text: Vec<u8>,
    /// The end of the point that is open in the text.
    point: Option<Microseconds>,
    /// How many dimensions tell their value for each point. Zero when nobody knows: then `collected` comes last.
    dimensions: usize,
    told: usize,
}

impl Live {
    pub fn new(stream: Arc<ChartStream>, session: Session, wall_clock: Microseconds) -> Self {
        Self {
            stream,
            session,
            wall_clock,
            format: None,
            text: Vec::new(),
            point: None,
            dimensions: 0,
            told: 0,
        }
    }

    fn format(&mut self, chart: &Chart) -> Format {
        if let Some(format) = self.format {
            return format;
        }
        let format = match self.stream.define(chart, &self.session) {
            Phase::Ignored | Phase::Replicating => Format::Nothing,
            Phase::Live if self.session.has(Capabilities::INTERPOLATED) => Format::Points,
            Phase::Live => Format::Collected {
                resync_until: self.stream.resync_until(self.session.id),
            },
        };
        if format != Format::Nothing {
            self.text.reserve(1024);
        }
        self.format = Some(format);
        format
    }

    fn commit(&mut self) {
        // a session that ended leaves it to the replication of the next one
        let _ = self
            .stream
            .host
            .outbox
            .commit(self.session.id, Traffic::Data, &self.text);
        self.text.clear();
    }

    fn render_collected(
        &mut self,
        chart: &Chart,
        state: &ChartCollection,
        reset: bool,
        resync_until: Seconds,
    ) {
        let last = (state.last_collected / SECOND).cast_signed();
        let elapsed = if reset || last <= resync_until {
            0
        } else {
            state.since_last_update
        };
        let floats = self.session.has(Capabilities::FLOAT_BASELINE);
        write::begin(&mut self.text, chart.id.as_bytes(), elapsed);
        for dimension in state.dimensions() {
            let is_known = DimensionStream::slot(&dimension.dimension, self.session.id).is_some();
            if !dimension.updated || !is_known {
                continue;
            }
            let value = match dimension.lane {
                Lane::Integer { collected, .. } => SetValue::Int(collected),
                Lane::Float { collected, .. } if floats => SetValue::Float(collected),
                Lane::Float { collected, .. } => SetValue::Int(collected as i64),
            };
            write::set(&mut self.text, dimension.dimension.id.as_bytes(), value);
        }
        self.variables(chart);
        write::end(&mut self.text);
    }

    fn variables(&mut self, chart: &Chart) {
        if chart.flags().contains(ChartFlags::UPSTREAM_SEND_VARIABLES) {
            chart::variables(chart, &mut self.text);
        }
    }

    fn begin_point(&mut self, chart: &Chart, end_time: Microseconds) {
        let encodings = Encodings::metrics(self.session.has(Capabilities::IEEE754));
        let slot = self
            .session
            .has(Capabilities::SLOTS)
            .then_some(self.stream.slot);
        let (end, wall) = (end_time / SECOND, self.wall_clock / SECOND);
        write::begin2(
            &mut self.text,
            encodings,
            slot,
            chart.id.as_bytes(),
            Value::Unsigned(u64::from(chart.update_every())),
            Value::Unsigned(end),
            if wall == end {
                Value::Same
            } else {
                Value::Unsigned(wall)
            },
        );
        self.point = Some(end_time);
    }
    fn end_point(&mut self, chart: &Chart) {
        if self.point.take().is_some() {
            self.variables(chart);
            write::end2(&mut self.text);
        }
    }

    fn render_stored(
        &mut self,
        slot: u32,
        state: &DimensionCollection,
        value: f64,
        flags: SnFlags,
    ) {
        let encodings = Encodings::metrics(self.session.has(Capabilities::IEEE754));
        let (collected, as_double) = match state.lane {
            Lane::Integer { last, .. } => (Value::Signed(last), last as f64),
            Lane::Float { last, .. } if self.session.has(Capabilities::FLOAT_BASELINE) => {
                (Value::Double(last), last)
            }
            Lane::Float { last, .. } => (Value::Signed(last as i64), last.trunc()),
        };
        #[expect(clippy::float_cmp, reason = "`#` stands for exactly the same number")]
        let stored = if as_double == value {
            Value::Same
        } else {
            Value::Double(value)
        };
        write::set2(
            &mut self.text,
            encodings,
            self.session.has(Capabilities::SLOTS).then_some(slot),
            state.dimension.id.as_bytes(),
            collected,
            stored,
            flags,
        );
    }
}

impl UpdateStream for Live {
    fn collected(&mut self, chart: &Chart, state: &ChartCollection, reset: bool) {
        match self.format(chart) {
            Format::Nothing => {}
            Format::Collected { resync_until } => {
                self.render_collected(chart, state, reset, resync_until);
                self.commit();
            }
            Format::Points if self.point.is_some() || !self.text.is_empty() => {
                self.end_point(chart);
                self.commit();
            }
            // the points of these values follow
            Format::Points => self.dimensions = state.dimensions().len(),
        }
    }

    fn stored(
        &mut self,
        chart: &Chart,
        state: &DimensionCollection,
        end_time: Microseconds,
        value: f64,
        flags: SnFlags,
    ) {
        if self.format(chart) != Format::Points {
            return;
        }
        let slot = DimensionStream::slot(&state.dimension, self.session.id);
        if let Some(slot) = slot.filter(|_| !value.is_nan()) {
            if self.point != Some(end_time) {
                self.end_point(chart);
                self.begin_point(chart, end_time);
            }
            self.render_stored(slot, state, value, flags);
        }
        self.told += 1;
        if self.told == self.dimensions {
            self.told = 0;
            self.end_point(chart);
            self.commit();
        }
    }

    fn finish(mut self: Box<Self>, chart: &Chart) {
        // only an update that was given up leaves something
        if !self.text.is_empty() {
            self.end_point(chart);
            self.commit();
        }
    }
}
