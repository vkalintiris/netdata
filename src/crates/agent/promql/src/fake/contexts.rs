// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-agent/src/fake/contexts.rs and objects.rs at 5e09cda807.
//! The contexts, instances and metrics of the fake.
use super::{
    FakeAgent, State, enter,
    hosts::{HostHandle, labels},
    with,
};
use crate::{
    catalogue::{Context, Instance, InstanceInfo, Labels, LabelsError, Metric, MetricInfo, Text},
    stop::Stop,
};
use uuid::Uuid;

pub(super) struct ContextData {
    id: Text,
    seen_without_data: bool,
    deleted: bool,
    instances: Vec<usize>,
}

pub(super) struct InstanceData {
    id: Text,
    name: Text,
    title: Text,
    units: Text,
    labels: Labels,
    label_state: LabelState,
    settled: i64,
    seen_without_data: bool,
    deleted: bool,
    metrics: Vec<usize>,
}

pub(super) struct MetricData {
    id: Text,
    name: Text,
    pub(super) uuid: Option<[u8; 16]>,
    counter: bool,
    seen_without_data: bool,
    deleted: bool,
}

/// Where the labels of an instance are.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LabelState {
    /// In memory.
    Loaded,
    /// In the database. Reading them loads them.
    Stored,
    /// In the database, which cannot be read.
    LoadFails,
}

/// A context of the fake.
#[derive(Clone, Copy)]
pub struct FakeContext(usize);

/// An instance of the fake.
#[derive(Clone, Copy)]
pub struct FakeInstance(usize);

/// A metric of the fake.
#[derive(Clone, Copy)]
pub struct FakeMetric(pub(super) usize);

impl FakeContext {
    pub(super) fn find_or_add(host: usize, id: &str) -> Self {
        with(|state| {
            let same = |&&at: &&usize| {
                let context = &state.contexts[at];
                !context.deleted && context.id.as_bytes() == id.as_bytes()
            };
            if let Some(&at) = state.hosts[host].contexts.iter().find(same) {
                return Self(at);
            }
            state.contexts.push(ContextData {
                id: id.into(),
                seen_without_data: false,
                deleted: false,
                instances: Vec::new(),
            });
            let at = state.contexts.len() - 1;
            state.hosts[host].contexts.push(at);
            Self(at)
        })
    }

    /// The instance with this id. It is added when the context does not have it: named like its id, with no other text,
    /// no label and no metric. It has ended.
    pub fn instance(self, id: &str) -> FakeInstance {
        with(|state| {
            let same = |&&at: &&usize| {
                let instance = &state.instances[at];
                !instance.deleted && instance.id.as_bytes() == id.as_bytes()
            };
            if let Some(&at) = state.contexts[self.0].instances.iter().find(same) {
                return FakeInstance(at);
            }
            state.instances.push(InstanceData {
                id: id.into(),
                name: id.into(),
                title: Text::default(),
                units: Text::default(),
                labels: Vec::new(),
                label_state: LabelState::Loaded,
                settled: i64::MAX,
                seen_without_data: false,
                deleted: false,
                metrics: Vec::new(),
            });
            let at = state.instances.len() - 1;
            state.contexts[self.0].instances.push(at);
            FakeInstance(at)
        })
    }

    /// Changes the flag that says that the context had no data.
    pub fn set_seen_without_data(self, yes: bool) -> Self {
        with(|state| state.contexts[self.0].seen_without_data = yes);
        self
    }

    /// Deletes the context with all instances. The ones that are held stay usable.
    pub fn delete(self) {
        with(|state| {
            state.contexts[self.0].deleted = true;
            for at in state.contexts[self.0].instances.clone() {
                state.delete_instance(at);
            }
        });
    }
}

impl State {
    fn delete_instance(&mut self, at: usize) {
        self.instances[at].deleted = true;
        for &metric in &self.instances[at].metrics {
            self.metrics[metric].deleted = true;
        }
    }
}

impl FakeInstance {
    /// The metric with this id. It is added when the instance does not have it: a gauge that is named like its id, with
    /// an own UUID.
    pub fn metric(self, id: &str) -> FakeMetric {
        with(|state| {
            let same = |&&at: &&usize| {
                let metric = &state.metrics[at];
                !metric.deleted && metric.id.as_bytes() == id.as_bytes()
            };
            if let Some(&at) = state.instances[self.0].metrics.iter().find(same) {
                return FakeMetric(at);
            }
            let mut uuid = [0; 16];
            uuid[8..].copy_from_slice(&(state.metrics.len() as u64 + 1).to_be_bytes());
            state.metrics.push(MetricData {
                id: id.into(),
                name: id.into(),
                uuid: Some(uuid),
                counter: false,
                seen_without_data: false,
                deleted: false,
            });
            let at = state.metrics.len() - 1;
            state.instances[self.0].metrics.push(at);
            FakeMetric(at)
        })
    }

    /// Changes the name.
    pub fn set_name(self, text: &str) -> Self {
        self.change(|instance| instance.name = text.into())
    }

    /// Changes the title.
    pub fn set_title(self, text: &str) -> Self {
        self.change(|instance| instance.title = text.into())
    }

    /// Changes the units.
    pub fn set_units(self, text: &str) -> Self {
        self.change(|instance| instance.units = text.into())
    }

    /// Replaces all labels. This does not change where they are.
    pub fn set_labels(self, pairs: &[(&str, &str)]) -> Self {
        self.change(|instance| instance.labels = labels(pairs))
    }

    /// Changes where the labels are.
    pub fn set_label_state(self, new: LabelState) -> Self {
        self.change(|instance| instance.label_state = new)
    }

    /// Changes the second up to which nothing is on its way any more. [`i64::MAX`] is a chart that has ended.
    pub fn set_settled(self, second: i64) -> Self {
        self.change(|instance| instance.settled = second)
    }

    /// Changes the flag that says that the instance had no data.
    pub fn set_seen_without_data(self, yes: bool) -> Self {
        self.change(|instance| instance.seen_without_data = yes)
    }

    /// Deletes the instance with all metrics. The ones that are held stay usable.
    pub fn delete(self) {
        with(|state| state.delete_instance(self.0));
    }

    fn change(self, change: impl FnOnce(&mut InstanceData)) -> Self {
        with(|state| change(&mut state.instances[self.0]));
        self
    }
}

impl FakeMetric {
    /// Changes the name.
    pub fn set_name(self, text: &str) -> Self {
        self.change(|metric| metric.name = text.into())
    }

    /// Changes the UUID. Without one the metric has no stored data.
    pub fn set_uuid(self, new: Option<[u8; 16]>) -> Self {
        self.change(|metric| metric.uuid = new)
    }

    /// Makes the metric a counter or a gauge.
    pub fn set_counter(self, yes: bool) -> Self {
        self.change(|metric| metric.counter = yes)
    }

    /// Changes the flag that says that the metric had no data.
    pub fn set_seen_without_data(self, yes: bool) -> Self {
        self.change(|metric| metric.seen_without_data = yes)
    }

    /// Deletes the metric. When it is held, it stays usable.
    pub fn delete(self) {
        self.change(|metric| metric.deleted = true);
    }

    fn change(self, change: impl FnOnce(&mut MetricData)) -> Self {
        with(|state| change(&mut state.metrics[self.0]));
        self
    }
}

/// The next place of a list at or after `from` that holds an object which is not deleted. Gives the object and whether it
/// counts, or `None` at the end of the list.
type ListAt = dyn Fn(&State, usize) -> Option<(usize, bool)>;

/// A walk over a list: each step is one call.
pub(super) struct WalkList {
    function: &'static str,
    list: Box<ListAt>,
    at: usize,
    ended: bool,
}

impl WalkList {
    pub(super) fn new(
        function: &'static str,
        list: impl Fn(&State, usize) -> Option<(usize, bool)> + 'static,
    ) -> Self {
        Self {
            function,
            list: Box::new(list),
            at: 0,
            ended: false,
        }
    }
}

impl Iterator for WalkList {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        if self.ended {
            return None;
        }
        enter(self.function);
        let found = with(|state| {
            while let Some((object, there)) = (self.list)(state, self.at) {
                self.at += 1;
                if there {
                    return Some(object);
                }
            }
            None
        });
        self.ended = found.is_none();
        found
    }
}

#[derive(Clone)]
pub struct ContextHandle {
    at: usize,
    id: Text,
    host: HostHandle,
}

#[derive(Clone)]
pub struct InstanceHandle {
    at: usize,
    id: Text,
    context: ContextHandle,
}

pub struct MetricHandle {
    at: usize,
    id: Text,
    instance: InstanceHandle,
}

fn context(host: HostHandle, at: usize) -> ContextHandle {
    let id = with(|state| state.contexts[at].id.clone());
    ContextHandle { at, id, host }
}

pub(super) fn find(host: &HostHandle, id: &[u8]) -> Option<ContextHandle> {
    let found = with(|state| {
        let same = |&&at: &&usize| {
            let context = &state.contexts[at];
            !context.deleted && context.id.as_bytes() == id
        };
        state.hosts[host.at].contexts.iter().find(same).copied()
    });
    found.map(|at| context(host.clone(), at))
}

pub(super) fn all(host: HostHandle) -> Box<dyn Iterator<Item = ContextHandle>> {
    let of = host.at;
    let walk = WalkList::new("nd_agent_context_next", move |state, place| {
        let &at = state.hosts[of].contexts.get(place)?;
        Some((at, !state.contexts[at].deleted))
    });
    Box::new(walk.map(move |at| context(host.clone(), at)))
}

impl Context<FakeAgent> for ContextHandle {
    fn id(&self) -> &[u8] {
        &self.id
    }

    fn host(&self) -> &HostHandle {
        &self.host
    }

    fn seen_without_data(&self) -> bool {
        with(|state| state.contexts[self.at].seen_without_data)
    }

    fn instances(&self) -> Box<dyn Iterator<Item = InstanceHandle>> {
        let of = self.at;
        let walk = WalkList::new("nd_agent_instance_next", move |state, place| {
            let &at = state.contexts[of].instances.get(place)?;
            Some((at, !state.instances[at].deleted))
        });
        let context = self.clone();
        Box::new(walk.map(move |at| InstanceHandle {
            at,
            id: with(|state| state.instances[at].id.clone()),
            context: context.clone(),
        }))
    }
}

impl InstanceHandle {
    fn texts(&self) -> InstanceInfo {
        with(|state| {
            let instance = &state.instances[self.at];
            InstanceInfo {
                name: instance.name.clone(),
                title: instance.title.clone(),
                units: instance.units.clone(),
            }
        })
    }

    fn label_state(&self) -> LabelState {
        with(|state| state.instances[self.at].label_state)
    }

    fn load_labels(&self, stop: &Stop<'_>) -> Result<(), LabelsError> {
        enter("nd_agent_instance_load_labels");
        stop.check().map_err(LabelsError::Interrupted)?;
        if self.label_state() == LabelState::LoadFails {
            return Err(LabelsError::Failed);
        }
        with(|state| state.instances[self.at].label_state = LabelState::Loaded);
        Ok(())
    }
}

impl Instance<FakeAgent> for InstanceHandle {
    fn id(&self) -> &[u8] {
        &self.id
    }

    fn context(&self) -> &ContextHandle {
        &self.context
    }

    fn seen_without_data(&self) -> bool {
        with(|state| state.instances[self.at].seen_without_data)
    }

    fn key(&self) -> usize {
        self.at
    }

    fn metrics(&self) -> Box<dyn Iterator<Item = MetricHandle>> {
        let of = self.at;
        let walk = WalkList::new("nd_agent_metric_next", move |state, place| {
            let &at = state.instances[of].metrics.get(place)?;
            Some((at, !state.metrics[at].deleted))
        });
        let instance = self.clone();
        Box::new(walk.map(move |at| MetricHandle {
            at,
            id: with(|state| state.metrics[at].id.clone()),
            instance: instance.clone(),
        }))
    }

    fn info(&self) -> InstanceInfo {
        enter("nd_agent_instance_info");
        self.texts()
    }

    fn label(&self, name: &[u8], stop: &Stop<'_>) -> Result<Text, LabelsError> {
        loop {
            enter("nd_agent_instance_label");
            if self.label_state() == LabelState::Loaded {
                return Ok(with(|state| {
                    let labels = &state.instances[self.at].labels;
                    let label = labels.iter().find(|label| label.name.as_bytes() == name);
                    label.map_or_else(Text::default, |label| label.value.clone())
                }));
            }
            self.load_labels(stop)?;
        }
    }

    fn read(&self, stop: &Stop<'_>) -> Result<(InstanceInfo, Labels), LabelsError> {
        loop {
            enter("nd_agent_instance_read");
            if self.label_state() == LabelState::Loaded {
                let labels = with(|state| state.instances[self.at].labels.clone());
                return Ok((self.texts(), labels));
            }
            self.load_labels(stop)?;
        }
    }
}

impl Metric<FakeAgent> for MetricHandle {
    fn id(&self) -> &[u8] {
        &self.id
    }

    fn instance(&self) -> &InstanceHandle {
        &self.instance
    }

    fn seen_without_data(&self) -> bool {
        with(|state| state.metrics[self.at].seen_without_data)
    }

    fn is_counter(&self) -> Option<bool> {
        enter("nd_agent_metric_is_counter");
        with(|state| {
            let metric = &state.metrics[self.at];
            metric.uuid.map(|_| metric.counter)
        })
    }

    fn info(&self) -> Option<MetricInfo> {
        enter("nd_agent_metric_read");
        with(|state| {
            let metric = &state.metrics[self.at];
            Some(MetricInfo {
                uuid: Uuid::from_bytes(metric.uuid?),
                name: metric.name.clone(),
                counter: metric.counter,
                settled_s: state.instances[self.instance.at].settled,
            })
        })
    }
}
