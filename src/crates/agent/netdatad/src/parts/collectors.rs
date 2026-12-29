// SPDX-License-Identifier: GPL-3.0-or-later
//! What collects on this machine: the modules of `nd-collect` and the external plugins of `nd-process`.
//!
//! - Needs: the model (`nd_collect` writes to a `ChartSink` over the local host; plugins go through `nd_ingest::Session`),
//!   functions, dynamic configuration, the `Spawner`, and the variables of children, which [`crate::daemon::run`] has ready.
//! - Gives: nothing. `Remote` of each plugin is the way back for functions and configurations.
//! - Runs: one thread for each module of `nd-collect`: they must not be late, and reading `/proc` can block. The plugins are
//!   processes; a task of the runtime reads each. `nd_process::plugins::Supervisor` restarts them.
//! - Start: last of all, when what they collect has somewhere to go. `DynCfg` must exist before the first plugin.
//! - Stop: `Step::CollectorsStreaming`: the modules with `stop(patience)`, which names those that hang; plugins with
//!   `Child::stop`, all at the same time.
