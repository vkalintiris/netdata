// SPDX-License-Identifier: GPL-3.0-or-later
//! The catalogue over the contexts and the live objects, as `src/database/contexts/rrdcontext-rust.c` and
//! `src/database/rrdhost-rust.c` give it in C.
//!
//! Contexts, instances and metrics come from [`nd_contexts`], which has those that have data, collected or not, hidden ones
//! too. Hosts, their names and labels come from [`nd_model`].

use std::{rc::Rc, sync::Arc};

use nd_base::{Algorithm, Seconds};
use nd_model::{Chart, HostPin, Hosts, Labels};
use nd_promql::{
    catalogue::{
        Catalogue, Context, Host, HostEntry, Instance, InstanceInfo, Label, LabelsError, Metric,
        MetricInfo, Text, Unavailable,
    },
    stop::Stop,
};
use nix::time::{ClockId, clock_gettime};
use uuid::Uuid;

/// A chart that is silent for longer than two of its intervals and this has ended. It bridges a busy parent, and a child
/// that connects again and replicates.
const SILENCE_GRACE_S: Seconds = 30;

/// All hosts of the daemon, for one query API or one user of the data.
#[derive(Clone)]
pub struct Contexts {
    hosts: Arc<Hosts>,
    contexts: Arc<nd_contexts::Catalogue<Chart>>,
}

impl Contexts {
    pub fn new(hosts: Arc<Hosts>, contexts: Arc<nd_contexts::Catalogue<Chart>>) -> Self {
        Self { hosts, contexts }
    }

    fn entry(&self, host: Arc<nd_model::Host>) -> Entry {
        Entry {
            host,
            source: self.clone(),
        }
    }
}

/// The host with a machine GUID in any of its two forms.
pub(crate) fn host_by_guid(hosts: &Hosts, guid: &[u8]) -> Option<Arc<nd_model::Host>> {
    hosts.by_guid(&Uuid::try_parse_ascii(guid).ok()?)
}

fn text(text: &nd_model::Text) -> Text {
    Text::from(text.as_str())
}

fn labels(labels: &Labels) -> Vec<Label> {
    let label = |label: &nd_model::Label| Label {
        name: text(&label.name),
        value: text(&label.value),
    };
    labels.iter().map(label).collect()
}

impl Catalogue for Contexts {
    type HostEntry = Entry;
    type Host = OpenedHost;
    type Context = ContextHandle;
    type Instance = InstanceHandle;
    type Metric = MetricHandle;
    /// The address of the instance, which the handle keeps alive.
    type InstanceKey = usize;

    fn hosts(&self) -> Box<dyn Iterator<Item = Entry>> {
        let source = self.clone();
        let hosts = self.hosts.all().into_iter();
        Box::new(hosts.map(move |host| source.entry(host)))
    }

    fn host(&self, guid: &[u8]) -> Option<Entry> {
        host_by_guid(&self.hosts, guid).map(|host| self.entry(host))
    }
}

/// A host of the model.
pub struct Entry {
    host: Arc<nd_model::Host>,
    source: Contexts,
}

impl HostEntry<Contexts> for Entry {
    fn guid(&self) -> &[u8] {
        self.host.machine_guid_text.as_bytes()
    }

    fn open(&self) -> Result<OpenedHost, Unavailable> {
        let Some(pin) = self.host.pin() else {
            // Still in the index: somebody is removing it, and may give up.
            let known = self.source.hosts.by_guid(&self.host.machine_guid);
            let is_known = known.is_some_and(|known| Arc::ptr_eq(&known, &self.host));
            return Err(if is_known {
                Unavailable::Busy
            } else {
                Unavailable::Gone
            });
        };
        let contexts =
            nd_contexts::model::host(&pin).or_else(|| self.source.contexts.host(&pin.machine_guid));
        // A host that the contexts never heard of has no data.
        let contexts = match contexts {
            Some(contexts) if !contexts.is_surveyed() => return Err(Unavailable::Busy),
            contexts => contexts.map(|contexts| contexts.open()),
        };
        Ok(OpenedHost(Rc::new(Opened { pin, contexts })))
    }
}

/// Keeps a host from being removed, and its instances in memory.
struct Opened {
    pin: HostPin,
    contexts: Option<nd_contexts::OpenHost<Chart>>,
}

#[derive(Clone)]
pub struct OpenedHost(Rc<Opened>);

impl Host<Contexts> for OpenedHost {
    fn guid(&self) -> &[u8] {
        self.0.pin.machine_guid_text.as_bytes()
    }

    fn name(&self) -> Text {
        text(&self.0.pin.info().hostname)
    }

    fn labels(&self) -> Vec<Label> {
        labels(&self.0.pin.labels())
    }

    fn context(&self, id: &[u8]) -> Option<ContextHandle> {
        let context = self
            .0
            .contexts
            .as_ref()?
            .context(str::from_utf8(id).ok()?)?;
        Some(ContextHandle {
            host: self.clone(),
            context,
        })
    }

    fn contexts(&self) -> Box<dyn Iterator<Item = ContextHandle>> {
        let host = self.clone();
        let contexts = self.0.contexts.as_ref().map(|open| open.contexts());
        let handle = move |context| ContextHandle {
            host: host.clone(),
            context,
        };
        Box::new(contexts.into_iter().flatten().map(handle))
    }
}

#[derive(Clone)]
pub struct ContextHandle {
    host: OpenedHost,
    context: Arc<nd_contexts::Context<Chart>>,
}

impl Context<Contexts> for ContextHandle {
    fn id(&self) -> &[u8] {
        self.context.id.as_bytes()
    }

    fn host(&self) -> &OpenedHost {
        &self.host
    }

    fn seen_without_data(&self) -> bool {
        self.context.summary().span.is_none()
    }

    fn instances(&self) -> Box<dyn Iterator<Item = InstanceHandle>> {
        let context = self.clone();
        let open = self.host.0.contexts.as_ref();
        let instances = open.map(|open| open.instances(&self.context));
        let handle = move |instance| InstanceHandle(Rc::new((context.clone(), instance)));
        Box::new(instances.into_iter().flatten().map(handle))
    }
}

#[derive(Clone)]
pub struct InstanceHandle(Rc<(ContextHandle, Arc<nd_contexts::Instance<Chart>>)>);

impl InstanceHandle {
    fn instance(&self) -> &nd_contexts::Instance<Chart> {
        &self.0.1
    }

    /// The second up to which nothing is on its way, from the C `rrdinstance_settled_unsafe`.
    fn settled_s(&self) -> i64 {
        let Some(chart) = self.instance().chart() else {
            return i64::MAX;
        };
        let two_intervals = 2 * Seconds::from(chart.update_every());
        let arrival = chart.last_arrival();
        let since_boot = clock_gettime(ClockId::CLOCK_BOOTTIME).map_or(0, |time| time.tv_sec());
        if arrival == 0 || since_boot - arrival > two_intervals + SILENCE_GRACE_S {
            return i64::MAX;
        }
        // The chart has its new time shortly before its dimensions have their samples.
        chart.last_updated() - two_intervals
    }

    fn texts(&self) -> InstanceInfo {
        let info = self.instance().info();
        InstanceInfo {
            name: text(&info.name),
            title: text(&info.title),
            units: text(&info.units),
        }
    }

    /// Those of the chart, or the stored ones of an archived instance.
    fn stored_labels(&self, stop: &Stop<'_>) -> Result<Arc<Labels>, LabelsError> {
        // The database cannot be interrupted, so the stop is asked before it is read.
        if self.instance().chart().is_none() {
            stop.check().map_err(LabelsError::Interrupted)?;
        }
        self.instance().labels().map_err(|_| LabelsError::Failed)
    }
}

impl Instance<Contexts> for InstanceHandle {
    fn id(&self) -> &[u8] {
        self.instance().id.as_bytes()
    }

    fn context(&self) -> &ContextHandle {
        &self.0.0
    }

    fn seen_without_data(&self) -> bool {
        self.instance().span().is_none()
    }

    fn key(&self) -> usize {
        Arc::as_ptr(&self.0.1).addr()
    }

    fn metrics(&self) -> Box<dyn Iterator<Item = MetricHandle>> {
        let instance = self.clone();
        let handle = move |metric| MetricHandle {
            instance: instance.clone(),
            metric,
        };
        Box::new(self.instance().metrics().map(handle))
    }

    fn info(&self) -> InstanceInfo {
        self.texts()
    }

    fn label(&self, name: &[u8], stop: &Stop<'_>) -> Result<Text, LabelsError> {
        let labels = self.stored_labels(stop)?;
        let value = str::from_utf8(name).ok().and_then(|name| labels.get(name));
        Ok(value.map(text).unwrap_or_default())
    }

    fn read(&self, stop: &Stop<'_>) -> Result<(InstanceInfo, Vec<Label>), LabelsError> {
        let stored = self.stored_labels(stop)?;
        Ok((self.texts(), labels(&stored)))
    }
}

pub struct MetricHandle {
    instance: InstanceHandle,
    metric: Arc<nd_contexts::Metric<Chart>>,
}

impl Metric<Contexts> for MetricHandle {
    fn id(&self) -> &[u8] {
        self.metric.id.as_bytes()
    }

    fn instance(&self) -> &InstanceHandle {
        &self.instance
    }

    fn seen_without_data(&self) -> bool {
        self.metric.span().is_none()
    }

    fn is_counter(&self) -> Option<bool> {
        Some(self.metric.algorithm == Algorithm::Incremental)
    }

    fn info(&self) -> Option<MetricInfo> {
        Some(MetricInfo {
            uuid: self.metric.uuid,
            name: text(&self.metric.name),
            counter: self.metric.algorithm == Algorithm::Incremental,
            settled_s: self.instance.settled_s(),
        })
    }
}
