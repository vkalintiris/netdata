// SPDX-License-Identifier: GPL-3.0-or-later
//! The hosts, charts and dimensions of `nd-model`, and the hooks that connect all engines.
//!
//! - Needs: tiers from [`storage`](super::storage), the archived hosts of [`metadata`](super::metadata), the system
//!   information for the labels of the local host, one `HostFunctions` for each host.
//! - Gives: `Arc<nd_model::Hosts>`, to nearly every part. In [`web`](super::web) it replaces `Localhost`.
//! - Runs: no thread. A task calls the clean-up of obsolete charts and of hosts that are gone each second, on a blocking
//!   thread (C: the service thread), until `Step::Maintenance`.
//! - Stop: `Step::HostCollection` calls `Hosts::end_collection`, which closes the metrics of all hosts in the engine, before
//!   `Step::Storage` closes that. It waits for charts that are locked, so it goes through `Parts::on_stop_blocking`: the
//!   limit of the step then holds, and a chart that never unlocks is given up.
//! - Commands: `reload-labels`, `remove-stale-node`, `mark-stale-nodes-ephemeral`. Also here: the detection of what changes
//!   while the machine runs (`system-info.sh --runtime`), and the timezone, which C looks at every half hour; both change the
//!   labels and the system information of the local host.
//!
//! # Who gets a hook, in this order
//!
//! | Hook | Goes to |
//! |------|---------|
//! | `known_chart`, `known_dimension` | contexts; if they do not know it, metadata |
//! | `host_changed` | metadata, contexts (`add_host`), ML, health, streaming, Cloud |
//! | `host_revived` | metadata, functions, streaming, health, ML, contexts |
//! | `host_variable_changed` | health, streaming |
//! | `host_archiving` | streaming: the receiver ends, and is waited for; health; ML; streaming: the sender; functions; Cloud |
//! | `host_removed` | Cloud, contexts (`remove_host`, and `add_host` again when `replaced`), health, metadata if not `replaced` |
//! | `disconnect_child` | streaming, waiting for the end of the receiver |
//! | `host_data` | asked of streaming, health, ML, contexts |
//! | `chart_changed` | streaming (its slot), contexts, health, ML, metadata |
//! | `chart_removed` | streaming (its slot), health, contexts, ML, metadata |
//! | `dimension_changed` | contexts, ML, metadata |
//! | `dimension_removed` | contexts, ML, metadata if not `has_retention` |
//! | `update_stream` | streaming |
//! | `collect_point_begin`, `collect_is_anomalous`, `collect_received_anomaly`, `collect_point_end` | ML |
//! | `chart_collected` | contexts |
//!
//! The order matters where one looks at what the other did. The receiver of a child must be gone before anything of the host
//! is taken apart, as it still collects. The sender goes after health and ML, which send through it. Functions go before
//! Cloud tells which functions the host has. Metadata comes last at a removal: the others may ask it until then.
//!
//! `collect_*`, `chart_removed` and `dimension_removed` run with the chart locked: whoever gets them must not wait and must
//! not lock a chart. Metadata and contexts only queue there. `chart_collected` is called for each chart in each second: it
//! must cost next to nothing.
