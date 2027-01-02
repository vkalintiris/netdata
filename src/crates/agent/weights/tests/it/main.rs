// SPDX-License-Identifier: GPL-3.0-or-later
//! Scores of metrics as the API asks for them: metrics and two windows in, weights out.

/// The same answers as the C daemon.
mod answers_of_c;
/// The metrics that the C daemon was asked about.
mod fixture;
/// Which metrics are scored, and how, where the answers of C do not show it.
mod scores;
/// Runs with threads of their own.
mod threads;
/// From the times of a request to the windows that are compared.
mod windows;

use nd_weights::{Method, Request, Weights};

use fixture::BASE;

/// The clock of the C daemon when it was asked.
const NOW: i64 = 1_798_571_000;

/// Five minutes in which some metrics changed.
fn request(method: Method) -> Request {
    Request::new(method, BASE + 2400, BASE + 2700, NOW)
}

/// The metrics that have a score, by their place in the input.
fn scores(weights: &Weights) -> Vec<(usize, f64)> {
    weights
        .results
        .iter()
        .map(|w| (w.metric, w.value))
        .collect()
}
