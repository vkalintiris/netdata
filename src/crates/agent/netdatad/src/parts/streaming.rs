// SPDX-License-Identifier: GPL-3.0-or-later
//! Streaming between children and parents, with replication: `nd-streaming`, and `nd-ingest` for what children send.
//!
//! - Needs: stream.conf, the model, functions (calls go both ways), contexts (`stop_streaming`), ML (models of children) and
//!   an `Environment` that answers the rest.
//! - Gives: `Handler::stream` for [`web`](super::web), the endpoint `StreamInfo`, the hook `update_stream`, the state of hosts
//!   for the API and Cloud. Receivers have to be counted for `may_train` of ML.
//! - Runs: connections are tasks of the runtime. `work()` of the replication blocks and has threads of its own.
//! - Start: receivers work when the web server does, so the model, health and functions must be ready before that. Senders
//!   start when a host is ready.
//! - Stop: `Step::RefuseWork` refuses new children, `Step::CollectorsStreaming` ends receivers and senders,
//!   `Step::Replication` its threads.
