// SPDX-License-Identifier: GPL-3.0-or-later
//! Alerts: `nd-health` for `health.d` and `nd-alerts` for `alerts.d`.
//!
//! - Needs: the model, queries, the contexts and PromQL over them (`nd-promql-store`), the metadata database for its log,
//!   dynamic configuration, the `Spawner` and the variables of children for the notification script, Cloud for its queue of
//!   alerts.
//! - Gives: the answers of the API of alerts, silencing (`Manage` and its key file `netdata.api.key`), the alerts for
//!   `nd-exporting`. Each of the two needs something of the other (`OtherAlerts`): the daemon gives closures over an
//!   `OnceLock`, as for the model.
//! - Runs: `Health::run` and `Alerts::run` each block a thread of their own until they are stopped. Scripts run as child
//!   processes.
//! - Start: after the hosts are loaded, so that no alert is evaluated for half a host, and before children can connect.
//! - Stop: `Step::ExportersHealthWeb` calls `stop` of both and joins their threads. The log is written before that ends.
//! - Commands: `reload-health` (also the signal USR2), `reload-alerts`.
