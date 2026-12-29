// SPDX-License-Identifier: GPL-3.0-or-later
//! Where goes what a peer says about things that are not in the data model.

use std::sync::Arc;

use nd_base::Seconds;
use nd_functions::{Definition, Reply, Uuid};
use nd_model::{Chart, Host};
use nd_plugin_proto::command::Config;

/// One connection's side of the daemon. Every method is called from the thread that feeds the session, and must not block.
pub trait Outward: Send {
    /// `FUNCTION`: register it for `host`, with this connection as its provider.
    fn function_add(&mut self, host: &Arc<Host>, definition: Definition<'_>);
    /// `FUNCTION_DEL`.
    fn function_del(&mut self, host: &Arc<Host>, global: bool, name: &[u8]);
    /// False when nobody waits for the result of this call, so that its body is not kept.
    fn function_expected(&mut self, _transaction: Uuid) -> bool {
        true
    }
    /// A whole `FUNCTION_RESULT`.
    fn function_result(&mut self, transaction: Uuid, reply: Reply);
    /// `FUNCTION_PROGRESS`.
    fn function_progress(&mut self, transaction: Uuid, done: u64, all: u64);
    /// `CONFIG`. False when the line breaks the protocol.
    fn config(&mut self, line: &Config<'_>) -> bool;
    /// The `STREAM_PATH` JSON of a child.
    fn stream_path(&mut self, host: &Arc<Host>, json: &[u8]);
    /// The `ML_MODEL` JSON of a child.
    fn ml_model(&mut self, host: &Arc<Host>, json: &[u8]);
    /// `CLAIMED_ID`: the claim id of the child, none when it is not claimed.
    fn claimed_id(&mut self, host: &Arc<Host>, claim_id: Option<Uuid>);
    /// The higher tiers of a chart need what the lower ones have, before a child replicates it. It reads the storage.
    fn backfill(&mut self, chart: &Arc<Chart>, now: Seconds) {
        chart.backfill(now);
    }
}
