// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use nd_base::{Algorithm, ChartType, Seconds};
use nd_model::{Labels, Text};
use nd_storage::Retention;
use uuid::Uuid;

use crate::{Instance, InstanceInfo, Metric, Span};

/// A collected chart, as the catalogue sees it. The catalogue keeps only weak references.
///
/// A change can be told late, even after the removal of the chart, and two threads can tell at once. So the catalogue asks
/// for the present state under a lock of its own, and these must not wait for anything.
pub trait LiveChart: Sized + Send + Sync + 'static {
    /// None once it was removed.
    fn describe(&self) -> Option<ChartDescription>;
    fn labels(&self) -> Arc<Labels>;
    /// What the catalogue kept with this chart.
    fn instance(&self) -> Option<Arc<Instance<Self>>>;
    fn set_instance(&self, instance: Arc<Instance<Self>>);
    /// The time of its newest samples. None when it does not know: then the engines are asked for each metric.
    fn last_update(&self) -> Option<Seconds> {
        None
    }
}

/// A dimension of a collected chart, as [`LiveChart`].
pub trait LiveDimension<L: LiveChart> {
    fn describe(&self) -> Option<DimensionDescription>;
    fn metric(&self) -> Option<Arc<Metric<L>>>;
    fn set_metric(&self, metric: Arc<Metric<L>>);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChartDescription {
    /// `type.id`, unique in the host.
    pub id: Text,
    pub context: Text,
    pub info: InstanceInfo,
    /// It is not collected any more, although it still exists.
    pub obsolete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DimensionDescription {
    pub uuid: Uuid,
    /// Unique in the chart.
    pub id: Text,
    pub name: Text,
    pub algorithm: Algorithm,
    pub hidden: bool,
    /// It is not collected any more, although it still exists.
    pub obsolete: bool,
}

/// A context as Cloud knows it: the row in the database, and the message to Cloud.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextRecord {
    pub id: Text,
    pub version: u64,
    pub title: Text,
    pub units: Text,
    pub family: Text,
    pub chart_type: ChartType,
    pub priority: u32,
    pub first: Seconds,
    /// Zero while it is collected.
    pub last: Seconds,
    pub deleted: bool,
}

/// A stored chart.
#[derive(Clone, Copy, Debug)]
pub struct ChartRow<'a> {
    pub uuid: Uuid,
    /// `type.id`.
    pub id: &'a str,
    pub name: Option<&'a str>,
    pub context: &'a str,
    pub title: &'a str,
    pub units: &'a str,
    pub family: &'a str,
    pub chart_type: ChartType,
    pub priority: i64,
    pub update_every: i64,
}

/// A stored dimension.
#[derive(Clone, Copy, Debug)]
pub struct DimensionRow<'a> {
    pub uuid: Uuid,
    /// `type.id` of its chart.
    pub chart: &'a str,
    /// The identity of its chart.
    pub chart_uuid: Uuid,
    pub context: &'a str,
    pub id: &'a str,
    pub name: &'a str,
    pub algorithm: Algorithm,
    pub hidden: bool,
    /// Grows with the order of creation.
    pub rowid: i64,
}

/// What the engines still have of a metric.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stored {
    /// Over all tiers.
    pub retention: Retention,
    /// Whether the tier with the highest resolution has any of it.
    pub in_tier0: bool,
}

/// The database could not be read. The one who reads it logs why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the metadata database cannot be read")
    }
}
impl std::error::Error for Unreadable {}

/// What the catalogue asks of the rest of the daemon, in the threads that call the catalogue. It must not call the
/// catalogue back. Reading may take long. What stores, deletes and sends must only queue its work.
///
/// `host` is always the machine GUID. What is stored must be in the database before a host is loaded again, which is
/// minutes later: a queue that is written every few seconds is fine.
pub trait Backend: Send + Sync + 'static {
    /// Contexts of version zero may be given too; they are skipped.
    fn read_contexts(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(ContextRecord),
    ) -> Result<(), Unreadable>;
    fn read_charts(&self, host: &Uuid, row: &mut dyn FnMut(ChartRow<'_>))
    -> Result<(), Unreadable>;
    /// Chart by chart.
    fn read_dimensions(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(DimensionRow<'_>),
    ) -> Result<(), Unreadable>;
    fn read_labels(&self, chart: &Uuid) -> Result<Labels, Unreadable>;

    /// From memory: it is asked for every metric, for some of them often. Collected metrics included.
    fn stored(&self, host: &Uuid, metric: &Uuid) -> Option<Stored>;
    /// Makes the engines forget a metric although they have samples of it.
    fn forget_samples(&self, host: &Uuid, metric: &Uuid);

    fn store_context(&self, host: &Uuid, context: &ContextRecord);
    /// Nothing of it is left. Its charts and dimensions can be removed from the database too.
    fn delete_context(&self, host: &Uuid, context: &str);
    /// Nothing is left of a metric that was in the catalogue: its row can be removed, and its chart with the last one.
    fn delete_metric(&self, metric: &Uuid);

    /// Whether the identities of metrics without samples must be found again: their rows may stay in the database, or
    /// no engine can tell what a chart had.
    fn keeps_identities(&self) -> bool {
        false
    }

    /// `version_hash` is the one after these updates.
    fn send_updates(&self, host: &Uuid, updates: Vec<ContextRecord>, version_hash: u64);
    /// All contexts of the host, which replace what Cloud has.
    fn send_snapshot(&self, host: &Uuid, contexts: Vec<ContextRecord>, version_hash: u64);

    /// All that a stored host had is known now, or as much as could be read. Once, some time after the host was added.
    fn host_surveyed(&self, host: &Uuid);
    /// The first time that has data changed. Parents and children are told on the streaming path.
    fn host_retention_changed(&self, host: &Uuid, span: Option<Span>);
}
