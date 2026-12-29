// SPDX-License-Identifier: GPL-3.0-or-later
//! Metrics to other databases: `nd-exporting`.
//!
//! - Needs: exporting.conf (`Config::from_sections`), the model through `ModelSource`, alerts for `allmetrics`.
//! - Gives: the endpoint of `/api/v1/allmetrics`; its `Report` for [`pulse`](super::pulse).
//! - Runs: `run` is one future, for `Parts::task`.
//! - Start: after the model. Stop: `Step::ExportersHealthWeb`, by dropping the future.
