// SPDX-License-Identifier: GPL-3.0-or-later
//! Machine learning: models of each metric, and which samples are anomalous.
//!
//! The maths, the wire format and the SQL of ml.db are in `nd-ml-core`. This crate is what runs them in the daemon:
//!
//! - [`MlConfig`] is the `[ml]` section.
//! - [`MlDimension`], [`MlChart`] and [`MlHost`] are the state that the model keeps in its slots. A collector scores
//!   each sample with [`MlChart::is_anomalous`].
//! - [`Trainer`] owns the training queue, the workers ([`Workers`]), the models waiting to be written, and the models
//!   that children send. It reaches the daemon through [`Registry`] and [`Target`], samples through [`SampleSource`],
//!   and ml.db through [`ModelStore`].
//! - [`MlHost::detect`] is the step that runs once a second; [`charts`] says which charts its results make.
//!
//! Nothing here is global. Locks are taken in this order: the lifecycle of a host, a dimension, then the list of
//! pending models.

mod chart;
pub mod charts;
mod config;
mod dimension;
mod host;
mod queue;
mod store;
mod train;

pub use chart::{Counts, MlChart};
pub use config::{Environment, MlConfig};
pub use dimension::MlDimension;
pub use host::{Detection, HostCounts, MlHost, write_detection_info};
pub use nd_ml_core::{Model, SamplingMask, dbfile, storage, wire};
pub use queue::{PassTiming, QueueSnapshot};
pub use store::{Batch, ModelStore, NewModel, Prune, StoreError};
pub use train::{
    Counters, Lookup, Registry, Resolved, SampleSource, Target, TrainResult, Trainer, Worker,
    WorkerStats, Workers,
};
