// SPDX-License-Identifier: GPL-3.0-or-later
//! Machine learning: `nd-ml`, and `nd_sqlite::open_ml` for `ml.db`.
//!
//! - Needs: `[ml]` with the profile (`MlConfig::load`); `ml.db`; samples from [`storage`](super::storage) and hosts from the
//!   model (`Registry`, `Target`, `SampleSource`).
//! - Gives: `Arc<Trainer>` to the hooks of the model, and `may_train = false` while children replicate or users query.
//! - Runs: `Workers::start` makes threads of its own, which calculate all the time. `detect()` for each host and then the
//!   charts, each second with `Parts::every_blocking`.
//! - Start: the trainer before the model, the workers after all hosts are loaded.
//! - Stop: `Step::MachineLearning`: detection first, then `Workers::stop`, which stores the models that wait. `ml.db` closes
//!   in `Step::Databases`.
//! - To the status file: that `ml.db` was replaced, if it could not be opened.
