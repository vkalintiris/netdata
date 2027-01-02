// SPDX-License-Identifier: GPL-3.0-or-later
//! What the tests of the trainer share.

use std::time::Duration;

use nd_ml::{
    MlChart, Model, Trainer,
    wire::{MessageIds, encode_payload},
};

use crate::daemon::{Daemon, Handle};

pub const GUID: &str = "11111111-2222-3333-4444-555555555555";

pub fn model(after: u32, before: u32) -> Model {
    Model {
        centers: [[0.0; 6], [1.0; 6]],
        min_dist: 0.5,
        max_dist: 1.5,
        after,
        before,
    }
}

pub fn payload(m: &Model) -> Vec<u8> {
    encode_payload(
        MessageIds {
            machine_guid: GUID,
            chart: "c",
            dimension: "d",
        },
        m,
    )
    .into_bytes()
}

/// Feeds a chart of one dimension and says whether the last value was anomalous.
pub fn feed(trainer: &Trainer<Daemon>, chart: &MlChart, handle: &Handle, values: &[f64]) -> bool {
    let mut last = false;
    for &value in values {
        chart.begin();
        last = chart.is_anomalous(
            trainer.config(),
            &handle.host,
            &handle.metric.state,
            1,
            Some(value),
        );
        chart.end(trainer.counters());
    }
    last
}

/// The time of day in seconds, by which stored models age.
pub fn now() -> u32 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as u32
}

/// Seconds from now, on the clock that decides what is due.
pub fn after(seconds: u64) -> std::time::Instant {
    std::time::Instant::now() + Duration::from_secs(seconds)
}
