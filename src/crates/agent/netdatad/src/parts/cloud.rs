// SPDX-License-Identifier: GPL-3.0-or-later
//! The connection to Netdata Cloud: `nd-cloud`.
//!
//! - Needs: the claiming state in `cloud.d`, an `Agent` over the model (nodes, capabilities, contexts), and a `QueryExecutor`
//!   that gives raw requests to the [`web`](super::web) handler (`nd_http::execute_cloud`), on a blocking thread, with their
//!   deadline.
//! - Gives: `Arc<Cloud>`: claim id and status for the registry, the API and the status file (`Moment::cloud_status`,
//!   `claim_id`, `node_id`); `send` for contexts, alerts and nodes; the endpoints `Claim`, `BearerProtection`,
//!   `BearerGetToken`.
//! - Runs: `Cloud::run` is a task. Another one takes the messages of the channel given to `Cloud::new` and passes them on; it
//!   tries again when a part is busy.
//! - Start: `load_claiming_state` before the web server, `run` when everything else is up: Cloud asks at once.
//! - Stop: `Step::RefuseWork` stops new queries; `Step::CloudSync` ends the task of the messages; `Step::CloudConnection`
//!   calls `Cloud::stop`, which says goodbye to Cloud, and waits for `run`.
//! - Commands: `reload-claiming-state`, `aclk-state`, `update-node-info`.
