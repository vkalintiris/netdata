// SPDX-License-Identifier: GPL-3.0-or-later
//! The catalogue of all metrics that have samples: `nd-contexts`.
//!
//! - Needs: a `Backend`: writes go to [`metadata`](super::metadata) (`Write::Context`), changes to Cloud, retention comes
//!   from [`storage`](super::storage).
//! - Gives: `Arc<Catalogue>`, for queries, alerts, Cloud, the API and PromQL.
//! - Runs: `tick(now, cloud)` each second with `Parts::every_blocking`; `work()` in two or more blocking loops, until it
//!   gives false. `rotated()` when dbengine dropped old samples.
//! - Start: before the model, which tells it of charts with its hooks. `add_host` for each host, before its first chart.
//! - Stop: `Step::Contexts`: the loops end, after one last `tick` that queues what changed.
