// SPDX-License-Identifier: GPL-3.0-or-later
//! What the rules need of the daemon: the clock, the nodes, the data and who tells people.

use crate::{Chart, Clocks, Node, cloud::CloudTables, page::Page};
use nd_promql::{catalogue::Catalogue, storage::PageStore};
use std::path::PathBuf;
use std::time::Duration;

/// The daemon as the rules see it. All that changes while it runs comes from here; what does not is [`Options`].
///
/// Methods are called while a lock of the rules is held, except those that [`OtherAlerts`](crate::OtherAlerts) says
/// nothing about. None of them may call [`Alerts`](crate::Alerts), but for the callbacks of [`Page`].
pub trait Daemon {
    type Catalogue: Catalogue;
    type Pages: PageStore;

    fn catalogue(&self) -> &Self::Catalogue;
    fn pages(&self) -> &Self::Pages;

    fn clocks(&self) -> Clocks;

    /// All nodes, the daemon's own first. None, or an empty list, when the daemon ends.
    fn nodes(&self, time_ms: i64) -> Option<Vec<Node>>;

    /// A chart of a node, by their ids. None when it is not in memory, or its node is gone.
    fn chart(&self, node: &str, chart: &str) -> Option<Chart>;

    /// Whether an alert of `health.d` that is on has this name. None while its files are read again.
    fn is_taken(&self, name: &str) -> Option<bool>;

    /// The silencers disabled all alerts: no rule runs.
    fn are_all_disabled(&self) -> bool;

    /// Whether the silencers say that nothing is to be sent for this alert. `node` is a GUID.
    fn is_silenced(&self, node: &str, alert: &str, chart: &str, context: &str) -> bool;

    /// The collectors are not ready, for example while the daemon stops and starts them.
    fn must_wait(&self) -> bool {
        false
    }

    /// What each message says of the daemon and of a node, by its GUID. A node that is not known is the daemon's own.
    fn sender(&self, node: &str) -> Sender;

    /// Runs the notification script, see [`Processes`](nd_process::scripts::Processes).
    fn scripts(&self) -> &dyn nd_process::scripts::Scripts;

    fn page(&self) -> &dyn Page;

    /// The tables of `netdata-meta.db` from which Cloud gets alerts. None without Cloud.
    fn cloud(&self) -> Option<&dyn CloudTables>;
}

/// What each message says of the daemon and of a node.
#[derive(Clone, Debug, Default)]
pub struct Sender {
    /// `script to execute on alarm` of `[health]`.
    pub script: String,
    pub registry_hostname: String,
    pub machine_guid: String,
    /// Of the daemon itself: there a user edits an alert.
    pub own_registry_hostname: String,
    /// The command that edits a file of the user, without its name.
    pub editor: String,
}

/// The settings that do not change while the daemon runs.
#[derive(Clone, Debug)]
pub struct Options {
    /// `alerts config` of `[directories]`.
    pub user_directory: PathBuf,
    /// `stock alerts config`; None when `enable stock health configuration` is off.
    pub stock_directory: Option<PathBuf>,
    /// The directory of `alerts.db`.
    pub cache_directory: PathBuf,
    /// Who gets the messages of a rule without `notify`: `root`.
    pub default_recipient: String,
    /// `use chart summary as alert name` of `[health]`, which is on in C.
    pub is_summary_used: bool,
    /// `notification execution timeout` of `[health]`; None: no limit.
    pub script_time_limit: Option<Duration>,
    /// `health log retention` of `[health]`.
    pub log_retention: Duration,
    /// `postpone alarms during hibernation for` of `[health]`, in seconds.
    pub pause_after_sleep: i32,
    pub promql: nd_promql::Settings,
    pub sqlite: nd_sqlite::Settings,
    /// Those of the daemon's databases, in which `alerts.db` counts its statements too.
    pub sqlite_counters: std::sync::Arc<nd_sqlite::Counters>,
}
