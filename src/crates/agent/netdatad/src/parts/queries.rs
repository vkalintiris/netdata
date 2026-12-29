// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries of samples: `nd-query`, `nd-weights` and `nd-promql` with `nd-promql-store`. They have no state, no thread and no
//! place in the order: they are given to the endpoints of [`web`](super::web), to health and to Cloud.
//!
//! - Needs: contexts for the selection of metrics, the tiers for the samples, `Smoothing` of `[web]`.
//! - Gives: the endpoints `data`, `weights`, `contexts`, `badge` and PromQL. A query runs on the blocking thread of its web
//!   request, and ends when the client is gone or `Site::stopping` says so.
