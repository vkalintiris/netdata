// SPDX-License-Identifier: GPL-3.0-or-later
//! The catalogue of hosts, contexts, instances and metrics, as the daemon has to give it.
//!
//! The method names are those of the crate `netdata-agent` at 5e09cda807, so that `agent/` stays close to the branch.
//!
//! Rules for an implementation:
//! - All handles belong to one request and stay on its thread. A handle keeps what it names alive, and its parents too.
//! - Iterators give objects in the order in which the daemon got to know them. They hold no lock between two steps, skip
//!   what was deleted, and meet what was added in the meantime.
//! - Texts are bytes. They are mostly UTF-8, but nothing promises it.
use crate::stop::{Interrupted, Stop};
use std::{fmt, hash::Hash, ops::Deref, sync::Arc};
use uuid::Uuid;

/// A shared text, such as the name of a chart. `From<Arc<str>>` costs no copy.
#[derive(Clone, Default, Eq, Hash, PartialEq)]
pub struct Text(Arc<[u8]>);

impl Text {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl From<&[u8]> for Text {
    fn from(bytes: &[u8]) -> Self {
        Self(bytes.into())
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        Self(text.as_bytes().into())
    }
}

impl From<Arc<str>> for Text {
    fn from(text: Arc<str>) -> Self {
        Self(text.into())
    }
}

impl Deref for Text {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "\"{}\"", self.0.escape_ascii())
    }
}

/// One label. The name is never empty.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Label {
    pub name: Text,
    pub value: Text,
}

/// The labels of one host or chart at one moment. No name comes twice, and the order means nothing.
pub type Labels = Vec<Label>;

/// Why there are no labels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LabelsError {
    /// The stop ended the load. A later call tries again.
    Interrupted(Interrupted),
    /// The labels could not be loaded from the database. A later call tries again.
    Failed,
}

/// Why a host cannot be opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    /// Its contexts are still loading, or something tries to remove it. The query tries again.
    Busy,
    /// The daemon does not have this host any more. When it was added again, only a new search finds it.
    Gone,
    /// Its contexts could not be loaded, and nobody tries again. The query fails.
    LoadFailed,
}

/// The texts of an instance at one moment.
#[derive(Clone, Debug)]
pub struct InstanceInfo {
    /// The name, which people can change. The id cannot be changed.
    pub name: Text,
    /// What the chart shows, in words.
    pub title: Text,
    /// The unit of the values, such as `KiB/s`.
    pub units: Text,
}

/// What the daemon knows about a metric at one moment.
#[derive(Clone, Debug)]
pub struct MetricInfo {
    /// The key of its stored data.
    pub uuid: Uuid,
    /// The name, which people can change.
    pub name: Text,
    /// The algorithm is `incremental`: the metric counts up, so its rate matters and not its value.
    pub counter: bool,
    /// The second up to which nothing is on its way any more, from the C `rrdinstance_settled_unsafe`:
    /// `i64::MAX` when the chart is not in memory, had no arrival since the start, or the time since the last arrival
    /// (boot time clock) is more than `2 * update_every + 30` seconds; else `last_collected - 2 * update_every`.
    /// Replicated samples are not arrivals, but the end of a replication counts as one.
    pub settled_s: i64,
}

/// All hosts that the daemon retains.
pub trait Catalogue: 'static {
    type HostEntry: HostEntry<Self>;
    type Host: Host<Self>;
    type Context: Context<Self>;
    type Instance: Instance<Self>;
    type Metric: Metric<Self>;
    /// Tells whether two handles are the same instance. It need only hold while a handle of the instance is alive.
    type InstanceKey: Copy + Eq + Hash;

    /// All hosts.
    fn hosts(&self) -> Box<dyn Iterator<Item = Self::HostEntry>>;

    /// The host with this machine GUID.
    fn host(&self, guid: &[u8]) -> Option<Self::HostEntry>;
}

/// A host that the daemon knows. Its data needs [`open`](Self::open).
pub trait HostEntry<C: Catalogue + ?Sized> {
    /// The machine GUID.
    fn guid(&self) -> &[u8];

    /// Opens the host for reading, once its contexts are loaded. It does not wait.
    fn open(&self) -> Result<C::Host, Unavailable>;
}

/// An open host. It is not removed while a clone of the handle, or of anything found in it, is alive.
pub trait Host<C: Catalogue + ?Sized>: Clone {
    fn guid(&self) -> &[u8];
    fn name(&self) -> Text;
    fn labels(&self) -> Labels;
    fn context(&self, id: &[u8]) -> Option<C::Context>;
    fn contexts(&self) -> Box<dyn Iterator<Item = C::Context>>;
}

/// All charts of one kind, such as `system.cpu`.
pub trait Context<C: Catalogue + ?Sized>: Clone {
    fn id(&self) -> &[u8];
    fn host(&self) -> &C::Host;
    /// It had no data when the daemon last looked. It can have stored data all the same.
    fn seen_without_data(&self) -> bool;
    fn instances(&self) -> Box<dyn Iterator<Item = C::Instance>>;
}

/// One chart.
pub trait Instance<C: Catalogue + ?Sized>: Clone {
    fn id(&self) -> &[u8];
    fn context(&self) -> &C::Context;
    /// As [`Context::seen_without_data`].
    fn seen_without_data(&self) -> bool;
    fn key(&self) -> C::InstanceKey;
    fn metrics(&self) -> Box<dyn Iterator<Item = C::Metric>>;
    /// The texts. It never loads the labels.
    fn info(&self) -> InstanceInfo;
    /// The value of one label, empty without such a label. It loads the labels of an archived chart.
    fn label(&self, name: &[u8], stop: &Stop<'_>) -> Result<Text, LabelsError>;
    /// The texts and the labels, all of one moment. It loads the labels of an archived chart, which `stop` can end.
    fn read(&self, stop: &Stop<'_>) -> Result<(InstanceInfo, Labels), LabelsError>;
}

/// One dimension of a chart.
pub trait Metric<C: Catalogue + ?Sized> {
    fn id(&self) -> &[u8];
    fn instance(&self) -> &C::Instance;
    /// As [`Context::seen_without_data`].
    fn seen_without_data(&self) -> bool;
    /// As [`MetricInfo::counter`], and much cheaper than [`info`](Self::info). `None` without a UUID.
    fn is_counter(&self) -> Option<bool>;
    /// `None` when the metric has no UUID any more, and so no data: for example because its chart moved to another
    /// context.
    fn info(&self) -> Option<MetricInfo>;
}

/// The name that the Prometheus exporter of the daemon gives to `name`: `system_cpu` for `system.cpu`. It can be empty.
pub fn prometheus_name(name: &[u8]) -> Vec<u8> {
    // Nothing of the daemon has a name with a NUL byte.
    if name.contains(&0) {
        return Vec::new();
    }
    // Tests count how often a name is made, under the name of the C function.
    #[cfg(test)]
    crate::fake::count("prometheus_rrdlabels_sanitize_name");
    nd_text::sanitize::prometheus_label_name(name, name.len() + 1)
}
