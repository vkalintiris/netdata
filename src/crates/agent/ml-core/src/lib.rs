// SPDX-License-Identifier: GPL-3.0-or-later
//! Machine learning without the daemon: features, k-means, models and their storage format.
//!
//! The pipeline of one dimension is:
//!
//! 1. [`FeatureShape`] turns raw values into feature vectors ([`Sample`]).
//! 2. [`Model::train`] builds a k=2 model from them.
//! 3. [`Model::score`] judges a later vector against a model.
//!
//! Models travel as ml.db rows ([`storage`]) and as `JSON ML_MODEL` messages ([`wire`]).
//! Results are bit-identical to the C agent for the same input. The floating point
//! operation order is therefore part of the contract and must not be changed.

#[cfg(target_os = "linux")]
pub mod dbfile;
pub mod features;
mod kmeans;
mod model;
mod sort;
pub mod storage;
pub mod wire;

pub use features::{DIMS, FeatureShape, MAX_PREDICT_VALUES, Sample, SamplingMask};
pub use model::{Model, model_time_clamped, model_time_from_i64};
