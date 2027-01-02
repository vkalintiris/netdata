// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-agent/src/storage/tests.rs at 5e09cda807. Its tests of the calls into C are left out.
//! The way along a series, on the fake storage engine.

use super::{
    raw::{Readers, Run},
    series::*,
    *,
};
use crate::{
    fake::{Fake, FakeAgent, FakeMetric, StoredPage, StoredSlot},
    stop::Stop,
};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

mod cost;
mod counters;
mod failures;
mod others;
mod random;
mod release;
mod replay;
mod samples;
mod tiers;

const UUID: [u8; 16] = [7; 16];

fn metric(fake: &Fake, counter: bool) -> FakeMetric {
    let chart = fake.host("host").context("context").instance("chart");
    let metric = chart.metric("metric").set_uuid(Some(UUID));
    metric.set_counter(counter)
}

fn request(start: i64, end: i64, counter: bool) -> SeriesRequest {
    SeriesRequest {
        start_ms: start * 1000,
        end_ms: end * 1000,
        counter,
        tier: None,
        resolution: None,
        settled_s: i64::MIN,
        only_presence: false,
    }
}

fn try_open(fake: &Fake, request: &SeriesRequest) -> Result<Option<Series<FakeAgent>>, ReadError> {
    let uuid = Uuid::from_bytes(UUID);
    Series::open(&fake.agent(), b"host", uuid, request, &Stop::never())
}

fn open(fake: &Fake, request: &SeriesRequest) -> Series<FakeAgent> {
    try_open(fake, request).unwrap().expect("there is data")
}

fn options(start: i64, end: i64) -> CursorOptions {
    CursorOptions {
        start_ms: start * 1000,
        end_ms: end * 1000,
        pin_window: true,
        absolute: false,
    }
}

/// A cursor over the seconds 1 to `end` of the metric.
fn cursor(fake: &Fake, end: i64, counter: bool) -> Cursor<FakeAgent> {
    cursor_from(fake, 1, end, counter)
}

/// The same for a cursor that starts later than its series.
fn cursor_from(fake: &Fake, start: i64, end: i64, counter: bool) -> Cursor<FakeAgent> {
    let series = open(fake, &request(1, end, counter));
    series.cursor(&ReadGroup::new(&fake.agent()), options(start, end))
}

/// A page whose slots have one sample each. A slot of a counter counts it for each second of its interval.
fn page(first: i64, cadence: u32, start: Option<f64>, values: &[f64]) -> StoredPage {
    let slots = values.iter().copied().map(StoredSlot::number).collect();
    StoredPage {
        first,
        cadence,
        start,
        slots,
    }
}

/// The seconds and values of all samples up to `until`.
fn read(cursor: &mut Cursor<FakeAgent>, until: i64) -> Vec<(i64, Option<f64>)> {
    let mut samples = Vec::new();
    while let Next::Sample(sample) = cursor.next(until * 1000, &Stop::never()).unwrap() {
        samples.push((sample.time_ms / 1000, sample.value));
    }
    samples
}

fn replayed(cursor: &mut Cursor<FakeAgent>, first: i64, until: i64) -> Vec<(i64, Option<f64>)> {
    let stop = Stop::never();
    cursor.replay(first * 1000, &stop).unwrap();
    let mut samples = Vec::new();
    while let Next::Sample(sample) = cursor.replay_next(until * 1000, &stop).unwrap() {
        samples.push((sample.time_ms / 1000, sample.value));
    }
    samples
}

fn numbers(samples: &[(i64, f64)]) -> Vec<(i64, Option<f64>)> {
    let samples = samples.iter();
    samples.map(|(time, value)| (*time, Some(*value))).collect()
}

/// 40 slots on one page, with an empty one at second 10, where the counter begins again.
fn forty(fake: &Fake, counter: bool) -> StoredPage {
    let mut page = page(1, 1, counter.then_some(0.0), &[1.0; 40]);
    page.slots[9] = StoredSlot {
        sum: None,
        reset: true,
        ..StoredSlot::number(0.0)
    };
    metric(fake, counter).set_pages(0, vec![page.clone()]);
    page
}

fn forty_samples(counter: bool, first: i64, last: i64) -> Vec<(i64, Option<f64>)> {
    let value = |time| match time {
        10 => None,
        _ if !counter => Some(1.0),
        1..10 => Some(time as f64),
        _ => Some((time - 10) as f64),
    };
    (first..=last).map(|time| (time, value(time))).collect()
}

// ---- more than one tier

/// Tier 1 has the seconds 1 to 60, and tier 0 goes on in the middle of the slot at 60.
fn two_tiers(fake: &Fake, counter: bool, fine: Vec<StoredPage>) {
    let metric = metric(fake, counter);
    metric.set_pages(1, vec![page(10, 10, None, &[1.0; 6])]);
    metric.set_pages(0, fine);
}
