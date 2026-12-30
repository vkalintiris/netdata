// SPDX-License-Identifier: GPL-3.0-or-later
//! What a child says about other things than its charts.

use std::sync::Arc;

use nd_base::Seconds;
use nd_functions::{Definition, Origin, Provider, Remote, Remover, Reply};
use nd_ingest::Outward;
use nd_model::{Chart, Host};
use nd_plugin_proto::command::Config;
use uuid::Uuid;

use super::{Shared, live::ChildLink};
use crate::Link;

pub(super) struct ChildOutward {
    pub shared: Arc<Shared>,
    pub link: Arc<Link>,
    pub remote: Arc<Remote<ChildLink>>,
}

impl Outward for ChildOutward {
    fn function_add(&mut self, host: &Arc<Host>, definition: Definition<'_>) {
        if let Some(calls) = self.shared.environment.calls(host) {
            let provider: Arc<dyn Provider> = self.remote.clone();
            calls.host.register(Origin::Child, definition, provider);
        }
    }
    fn function_del(&mut self, host: &Arc<Host>, _global: bool, name: &[u8]) {
        if let Some(calls) = self.shared.environment.calls(host) {
            calls.host.unregister(name, Remover::Child);
        }
    }
    fn function_result(&mut self, transaction: Uuid, reply: Reply) {
        if !self.remote.result(transaction, reply) {
            tracing::debug!(%transaction, "a child answers a function call that nobody waits for");
        }
    }
    fn function_progress(&mut self, transaction: Uuid, done: u64, all: u64) {
        self.remote.progress_report(transaction, done, all);
    }
    /// Only plugins configure themselves with this line. The configurations of a child are behind its function `config`.
    fn config(&mut self, _line: &Config<'_>) -> bool {
        false
    }
    fn stream_path(&mut self, host: &Arc<Host>, json: &[u8]) {
        let json = String::from_utf8_lossy(json);
        let applied = match self.link.path(|path| path.apply(&json)) {
            Ok(applied) => applied,
            Err(error) => {
                tracing::error!(host = %host.info().hostname, "STREAM PATH: {error}");
                return;
            }
        };
        // a hostile child can send thousands of them
        for why in applied.rejected.iter().take(10) {
            tracing::error!(host = %host.info().hostname, "STREAM PATH: {why}");
        }
        if applied.changed {
            self.shared.sender.path_changed(host);
            // the child does not know what is after it
            self.shared.send_path(host);
        }
    }
    fn ml_model(&mut self, host: &Arc<Host>, json: &[u8]) {
        self.shared.daemon.ml_model(host, json);
    }
    fn backfill(&mut self, chart: &Arc<Chart>, now: Seconds) {
        let _backfilling = self.shared.backfill.start();
        chart.backfill(now);
    }
    fn claimed_id(&mut self, host: &Arc<Host>, claim_id: Option<Uuid>) {
        if self.link.set_claim_of_origin(claim_id) {
            self.shared.daemon.claimed(host, claim_id);
            self.shared.sender.claim_changed(host);
        }
    }
}
