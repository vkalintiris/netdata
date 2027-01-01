// SPDX-License-Identifier: GPL-3.0-or-later
//! One answer to a request for history.
//!
//! The last answer for a chart brings it up to the sample that is stored now, and live samples follow. Nothing may be
//! collected in between, so it is made with the chart locked. To keep that short, all but the last few points are read
//! before; the C daemon reads everything with the lock, while its collectors wait.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use nd_base::{Seconds, StoragePoint};
use nd_model::{Chart, ChartCollection, Lane, collect::was_set_back};
use nd_plugin_proto::parent::HistoryRequest;
use nd_plugin_proto::write::{ReplayEndLine, ReplayFormat, ReplayWriter, SetValue};
use nd_storage::{Cursor, Priority};
use nd_stream_proto::Capabilities;

use super::{
    chart::{ChartStream, DimensionStream},
    host::{HostStream, Session},
    outbox::Traffic,
    status::LiveCounters,
};

/// A request that ends this many points before now ends now.
const NEARLY_NOW: Seconds = 100;
/// So many points are read with the chart locked at most, unless it is collected faster than it is read.
const POINTS_LOCKED: Seconds = 10;
/// An answer may be this much longer than asked for, when that saves reading a page twice.
const POINTS_EXTRA: Seconds = 1024;
/// An answer takes at most this part of the buffer.
const PART_OF_BUFFER: usize = 4;
/// How many points a storage engine may return that are older than asked for.
const OLD_POINTS: u32 = 1000;

/// What an answer covers, as its `REND` says it: a chart without a stored sample has zeros for times.
#[derive(Clone, Copy)]
struct Range {
    after: Seconds,
    before: Seconds,
    start_streaming: bool,
}

/// The parent asks for a chart that is not there. Without an answer it would wait for one.
pub(crate) fn send_unknown(chart: &str, host: &HostStream, session: &Session) {
    let mut writer = writer_for(session);
    writer.unknown_chart(chart.as_bytes(), nd_base::now_s());
    // a short text, which needs no chunk of its own
    let _ = host
        .outbox
        .commit(session.id, Traffic::Replication, writer.text());
}

fn writer_for(session: &Session) -> ReplayWriter {
    ReplayWriter::new(ReplayFormat {
        slots: session.has(Capabilities::SLOTS),
        ieee754: session.has(Capabilities::IEEE754),
        anomaly_bit: session.has(Capabilities::INTERPOLATED),
    })
}

pub(crate) fn send(
    chart: &Arc<Chart>,
    host: &HostStream,
    session: &Session,
    asked: HistoryRequest,
) {
    let Some(stream) = ChartStream::of(chart) else {
        // The parent knows it from an earlier definition only, so it was replaced. Its successor is defined by itself.
        send_unknown(&chart.id, host, session);
        return;
    };
    let wall_clock = clock(chart);
    let mut range = match prepare(chart, asked, wall_clock) {
        HistoryRequest::Range {
            after,
            before,
            then_live,
        } => Range {
            after,
            before,
            start_streaming: then_live,
        },
        // The parent has all that there was when the chart was defined, or wants no history. In both cases the samples
        // since then, which were not sent because it had not answered yet, are missing.
        HistoryRequest::GoLive => {
            let told_last = stream.known(session.id).map_or(0, |known| known.told_last);
            let first = chart
                .retention(Some(0), wall_clock)
                .map_or(0, |has| has.first);
            Range {
                after: if first == 0 { 0 } else { told_last.max(first) },
                before: chart.last_updated().min(wall_clock),
                start_streaming: true,
            }
        }
    };
    let mut writer = writer_for(session);
    writer.begin_chart(stream.slot, chart.id.as_bytes());
    let limit = host.outbox.max() / PART_OF_BUFFER;
    let mut rows = Rows {
        slot: stream.slot,
        update_every: Seconds::from(chart.update_every()),
        wall_clock,
        limit,
        now: range.after + 1,
        last_end: None,
        counters: &host.shared.counters,
        queries: 0,
        points_read: 0,
        points_generated: 0,
    };
    let has_range = range.after != 0 && range.before != 0;

    if !range.start_streaming {
        let mut end = End::Complete;
        if has_range {
            let mut dimensions = dimensions(chart, session, range.after, range.before);
            range.before = extend(chart, &mut dimensions, range.before, wall_clock);
            end = rows.write(&mut writer, &mut dimensions, range.before);
        }
        range.before = end.before(range.before);
        finish_part(chart, &stream, session, writer, range);
        return;
    }

    let every = rows.update_every;
    // without the point that may be stored just now
    let first_part = chart.last_updated().min(wall_clock) - every;
    if has_range && first_part - range.after > POINTS_LOCKED * every {
        let mut dimensions = dimensions(chart, session, range.after, first_part);
        if let End::Full(before) = rows.write(&mut writer, &mut dimensions, first_part) {
            // the parent asks for the rest
            range.before = before;
            range.start_streaming = false;
            finish_part(chart, &stream, session, writer, range);
            return;
        }
    }

    let collection = chart.lock_collection();
    let mut has_gap = false;
    if has_range {
        rows.wall_clock = clock(chart);
        range.before = range.before.max(chart.last_updated().min(rows.wall_clock));
        let mut dimensions = dimensions(chart, session, rows.now - 1, range.before);
        match rows.write(&mut writer, &mut dimensions, range.before) {
            End::Full(before) => {
                range.before = before;
                range.start_streaming = false;
            }
            End::Gap(before) => {
                has_gap = true;
                range.before = before;
            }
            End::Complete => {
                has_gap = rows.last_end.unwrap_or(range.after) < range.before - every;
            }
        }
    }
    if range.start_streaming {
        state(&mut writer, &collection, session);
    }
    let mut known = stream.known(session.id);
    let is_sent = finish(chart, host, session, writer, range);
    if is_sent
        && range.start_streaming
        && let Some(known) = &mut known
    {
        stream.go_live(chart, known, has_gap);
    }
    drop(known);
    drop(collection);
}

/// Now, for the answers about this chart. The clock of a child whose samples we pass on may be a little ahead of ours: what
/// it sent last would be in no answer, and not be sent live either.
fn clock(chart: &Chart) -> Seconds {
    let (now, last) = (nd_base::now_s(), chart.last_updated());
    if was_set_back(last, now, now) {
        now
    } else {
        now.max(last)
    }
}

/// Turns what the parent asked for into what we have.
fn prepare(chart: &Chart, asked: HistoryRequest, now: Seconds) -> HistoryRequest {
    let HistoryRequest::Range {
        after,
        before,
        then_live,
    } = asked
    else {
        return HistoryRequest::GoLive;
    };
    let (mut after, mut before) = (after.min(before), after.max(before));
    if after > now {
        return HistoryRequest::GoLive;
    }
    let Some(has) = chart.retention(Some(0), now) else {
        return HistoryRequest::GoLive;
    };
    let every = Seconds::from(chart.update_every());
    let mut then_live = then_live;
    if before >= now - every * NEARLY_NOW {
        before = now;
        then_live = true;
    }
    after = after.max(has.first);
    before = before.min(has.last);
    if after > before {
        std::mem::swap(&mut after, &mut before);
    }
    if then_live || before >= has.last {
        before = has.last;
        then_live = true;
    }
    HistoryRequest::Range {
        after,
        before,
        then_live,
    }
}

struct Column {
    id: nd_model::Text,
    slot: u32,
    cursor: Box<dyn Cursor>,
    point: StoragePoint,
    is_done: bool,
}

/// The dimensions that the parent knows.
fn dimensions(chart: &Chart, session: &Session, after: Seconds, before: Seconds) -> Vec<Column> {
    chart
        .dimensions()
        .iter()
        .filter_map(|dimension| {
            let slot = DimensionStream::slot(dimension, session.id)?;
            Some(Column {
                id: dimension.id.clone(),
                slot,
                cursor: dimension
                    .metrics
                    .first()?
                    .query(after, before, Priority::Low),
                point: StoragePoint::UNSET,
                is_done: false,
            })
        })
        .collect()
}

/// To the end of the page that is read anyway.
fn extend(chart: &Chart, dimensions: &mut [Column], before: Seconds, now: Seconds) -> Seconds {
    let every = Seconds::from(chart.update_every()).max(1);
    dimensions
        .iter_mut()
        .map(|dimension| dimension.cursor.extend_to_optimal_before())
        .min()
        .filter(|better| {
            *better > before
                && (*better - before) / every < POINTS_EXTRA
                && *better < chart.last_updated()
                && *better < now
        })
        .unwrap_or(before)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Complete,
    /// The answer got too long after this time.
    Full(Seconds),
    /// There is nothing at all until this time, which is after the range.
    Gap(Seconds),
}

impl End {
    fn before(self, asked: Seconds) -> Seconds {
        match self {
            Self::Complete => asked,
            Self::Full(before) | Self::Gap(before) => before,
        }
    }
}

/// The points of all dimensions, one row for each time.
struct Rows<'a> {
    slot: u32,
    update_every: Seconds,
    wall_clock: Seconds,
    limit: usize,
    now: Seconds,
    last_end: Option<Seconds>,
    counters: &'a LiveCounters,
    /// An answer read in two parts is one query of each dimension.
    queries: u64,
    points_read: u64,
    points_generated: u64,
}

/// Counted when the answer is made, however it ends.
impl Drop for Rows<'_> {
    fn drop(&mut self) {
        let add = |counter: &AtomicU64, n| counter.fetch_add(n, Ordering::Relaxed);
        add(&self.counters.replication_queries, self.queries);
        add(&self.counters.replication_points_read, self.points_read);
        add(
            &self.counters.replication_points_generated,
            self.points_generated,
        );
    }
}

impl Rows<'_> {
    fn write(&mut self, out: &mut ReplayWriter, dimensions: &mut [Column], before: Seconds) -> End {
        self.queries = self.queries.max(dimensions.len() as u64);
        while self.now <= before {
            let Some((start, end)) = self.next_row(dimensions) else {
                break;
            };
            if end < self.now {
                break;
            }
            if start > self.now {
                self.now = start;
                if start > before && self.last_end.is_none() {
                    return End::Gap(start - 1);
                }
                continue;
            }
            if let Some(last_end) = self.last_end
                && out.text().len() > self.limit
            {
                return End::Full(last_end);
            }
            let start = if start == end {
                end - self.update_every
            } else {
                start
            };
            self.last_end = Some(end);
            out.begin_point(self.slot, start, end, self.wall_clock);
            for dimension in dimensions.iter() {
                let point = &dimension.point;
                let is_there = point.start_time <= end && point.end_time >= end;
                if is_there && point.count > 0 && !point.sum.is_nan() {
                    let id = dimension.id.as_bytes();
                    out.set(dimension.slot, id, point.sum, point.flags);
                    self.points_generated += 1;
                }
            }
            self.now = end + 1;
        }
        End::Complete
    }

    /// The times of the first point that ends now or later. Dimensions that started to be collected at different times, or
    /// changed their interval, may disagree: then the row ends where the first of them does.
    fn next_row(&mut self, dimensions: &mut [Column]) -> Option<(Seconds, Seconds)> {
        let mut row: Option<Row> = None;
        for dimension in dimensions {
            let mut left = OLD_POINTS;
            while !dimension.is_done && dimension.point.end_time < self.now {
                match dimension.cursor.next() {
                    Some(point) if left > 0 => {
                        left -= 1;
                        self.points_read += 1;
                        dimension.point = point;
                    }
                    Some(_) | None => dimension.is_done = true,
                }
            }
            let (start, end) = (dimension.point.start_time, dimension.point.end_time);
            if end < self.now || end < start {
                continue;
            }
            let every = if end == start {
                self.update_every
            } else {
                end - start
            };
            row = Some(match row {
                None => Row {
                    start: (start, start),
                    end,
                    every: (every, every),
                },
                Some(row) => Row {
                    start: (row.start.0.min(start), row.start.1.max(start)),
                    end: row.end.min(end),
                    every: (row.every.0.min(every), row.every.1.max(every)),
                },
            });
        }
        let row = row?;
        let is_aligned = row.start.0 == row.start.1 && row.every.0 == row.every.1;
        let start = match self.last_end {
            _ if is_aligned => row.start.0,
            Some(last) if (row.start.0..=row.start.1).contains(&last) => last,
            _ => row.end - row.every.0,
        };
        Some((start, row.end))
    }
}

/// The least and the most of all dimensions.
#[derive(Clone, Copy)]
struct Row {
    start: (Seconds, Seconds),
    end: Seconds,
    every: (Seconds, Seconds),
}

/// Where collection stands, so that the parent can go on with interpolating and with incremental dimensions.
fn state(out: &mut ReplayWriter, collection: &ChartCollection, session: &Session) {
    for dimension in collection.dimensions() {
        let Some(slot) = DimensionStream::slot(&dimension.dimension, session.id) else {
            continue;
        };
        let last = match dimension.lane {
            Lane::Integer { last, .. } => SetValue::Int(last),
            Lane::Float { last, .. } if session.has(Capabilities::FLOAT_BASELINE) => {
                SetValue::Float(last)
            }
            Lane::Float { last, .. } => SetValue::Int(last as i64),
        };
        out.dimension_state(
            slot,
            dimension.dimension.id.as_bytes(),
            dimension.last_collected_time,
            last,
            dimension.last_calculated,
            dimension.last_stored,
        );
    }
    out.chart_state(collection.last_collected, collection.last_updated);
}

fn finish(
    chart: &Chart,
    host: &HostStream,
    session: &Session,
    mut out: ReplayWriter,
    range: Range,
) -> bool {
    let now = clock(chart);
    let retention = chart.retention(Some(0), now);
    out.end(&ReplayEndLine {
        update_every: Seconds::from(chart.update_every()),
        first_entry: retention.map_or(0, |has| has.first),
        last_entry: retention.map_or(0, |has| has.last),
        start_streaming: range.start_streaming,
        after: range.after,
        before: range.before,
        now,
    });
    let text = out.into_text();
    host.outbox
        .commit_long(session.id, Traffic::Replication, text)
        .is_ok()
}

/// Remembers how far a part of the history went.
fn finish_part(
    chart: &Chart,
    stream: &ChartStream,
    session: &Session,
    out: ReplayWriter,
    range: Range,
) {
    if let Some(mut known) = stream.known(session.id) {
        known.told_last = known.told_last.max(range.before);
    }
    finish(chart, &stream.host, session, out, range);
}
