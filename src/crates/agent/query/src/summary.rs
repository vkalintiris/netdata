// SPDX-License-Identifier: GPL-3.0-or-later
//! What the answers say about the nodes, contexts, instances, dimensions and labels behind a result. C:
//! `jsonwrap-summary-*.c`. Writers sort and fold the lists for `cardinality-limit-all`.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use crate::flags::DimFlags;
use crate::request::{AlertStatus, Context, Instance, MetricInput, Node, Role};
use crate::stats::Stats;
use crate::table::MetricReport;

/// Zero members are left out of the answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub selected: u64,
    pub excluded: u64,
    pub queried: u64,
    pub failed: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AlertCounts {
    pub clear: u64,
    pub warning: u64,
    pub critical: u64,
    pub other: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeSummary {
    pub node: Arc<Node>,
    pub instances: Counts,
    pub metrics: Counts,
    pub alerts: AlertCounts,
    pub stats: Stats,
    pub duration: Duration,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextSummary {
    pub context: Arc<Context>,
    pub instances: Counts,
    pub metrics: Counts,
    pub alerts: AlertCounts,
    pub stats: Stats,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstanceSummary {
    pub instance: Arc<Instance>,
    /// Its place in [`Summary::nodes`].
    pub node: usize,
    pub metrics: Counts,
    pub alerts: AlertCounts,
    pub stats: Stats,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DimensionSummary {
    /// The name, which these answers use as the id too.
    pub name: Arc<str>,
    pub priority: u32,
    pub metrics: Counts,
    pub stats: Stats,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LabelValueSummary {
    pub value: String,
    pub metrics: Counts,
    pub stats: Stats,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LabelSummary {
    pub key: String,
    pub metrics: Counts,
    pub stats: Stats,
    pub values: Vec<LabelValueSummary>,
}

/// Lists are in the order of the input, dimensions by priority and name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub nodes: Vec<NodeSummary>,
    pub contexts: Vec<ContextSummary>,
    pub instances: Vec<InstanceSummary>,
    pub dimensions: Vec<DimensionSummary>,
    pub labels: Vec<LabelSummary>,
}

impl Counts {
    fn add(&mut self, other: &Self) {
        self.selected += other.selected;
        self.excluded += other.excluded;
        self.queried += other.queried;
        self.failed += other.failed;
    }

    fn metric(&mut self, report: &MetricReport) {
        match report.role {
            Role::Excluded => self.excluded += 1,
            _ => {
                self.selected += 1;
                self.queried += u64::from(report.flags.contains(DimFlags::QUERIED));
                self.failed += u64::from(report.flags.contains(DimFlags::FAILED));
            }
        }
    }

    /// An instance of a node or context, from its metrics.
    fn instance(&mut self, metrics: &Self) {
        if metrics.selected > 0 {
            self.selected += 1;
        } else {
            self.excluded += 1;
        }
        if metrics.queried > 0 {
            self.queried += 1;
        } else if metrics.failed > 0 {
            self.failed += 1;
        }
    }
}

impl Summary {
    /// Takes the alerts of the instances that the request left out from the counts: those are of what was selected.
    /// The instances keep their alerts, which the list of alerts by name counts.
    pub fn uncount_alerts(&mut self, left_out: &[Arc<Instance>]) {
        if left_out.is_empty() {
            return;
        }
        let left_out: HashSet<_> = left_out.iter().map(Arc::as_ptr).collect();
        let contexts: HashMap<String, usize> = self
            .contexts
            .iter()
            .enumerate()
            .map(|(i, c)| (c.context.id.clone(), i))
            .collect();
        for item in &mut self.instances {
            if !left_out.contains(&Arc::as_ptr(&item.instance)) {
                continue;
            }
            let alerts = std::mem::take(&mut item.alerts);
            if let Some(node) = self.nodes.get_mut(item.node) {
                node.alerts.subtract(&alerts);
            }
            let context = contexts.get(&item.instance.context.id);
            if let Some(context) = context.and_then(|&i| self.contexts.get_mut(i)) {
                context.alerts.subtract(&alerts);
            }
        }
    }
}

impl AlertCounts {
    fn subtract(&mut self, other: &Self) {
        self.clear = self.clear.saturating_sub(other.clear);
        self.warning = self.warning.saturating_sub(other.warning);
        self.critical = self.critical.saturating_sub(other.critical);
        self.other = self.other.saturating_sub(other.other);
    }

    fn add(&mut self, other: &Self) {
        self.clear += other.clear;
        self.warning += other.warning;
        self.critical += other.critical;
        self.other += other.other;
    }
}

/// The index of `key`, pushing `new()` for one not seen.
fn slot<K: std::hash::Hash + Eq, V>(
    index: &mut HashMap<K, usize>,
    list: &mut Vec<V>,
    key: K,
    new: impl FnOnce() -> V,
) -> usize {
    *index.entry(key).or_insert_with(|| {
        list.push(new());
        list.len() - 1
    })
}

/// `reports` are those of the metrics that have data in the window.
pub(crate) fn build(inputs: &[MetricInput], reports: &[MetricReport]) -> Summary {
    let mut summary = Summary::default();
    let (mut nodes, mut contexts, mut instances, mut dimensions) = (
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
    );
    // the context of each instance
    let mut context_of = Vec::new();

    for report in reports {
        let Some(input) = inputs.get(report.input) else {
            continue;
        };
        let instance = &input.instance;
        let node = slot(
            &mut nodes,
            &mut summary.nodes,
            instance.node.machine_guid.as_str(),
            || NodeSummary {
                node: instance.node.clone(),
                instances: Counts::default(),
                metrics: Counts::default(),
                alerts: AlertCounts::default(),
                stats: Stats::default(),
                duration: Duration::ZERO,
            },
        );
        let context = slot(
            &mut contexts,
            &mut summary.contexts,
            instance.context.id.as_str(),
            || ContextSummary {
                context: instance.context.clone(),
                instances: Counts::default(),
                metrics: Counts::default(),
                alerts: AlertCounts::default(),
                stats: Stats::default(),
            },
        );
        let key = (node, context, instance.id.as_str());
        let i = slot(&mut instances, &mut summary.instances, key, || {
            let mut alerts = AlertCounts::default();
            for alert in &instance.alerts {
                match alert.status {
                    AlertStatus::Clear => alerts.clear += 1,
                    AlertStatus::Warning => alerts.warning += 1,
                    AlertStatus::Critical => alerts.critical += 1,
                    AlertStatus::Other => alerts.other += 1,
                }
            }
            context_of.push(context);
            InstanceSummary {
                instance: instance.clone(),
                node,
                metrics: Counts::default(),
                alerts,
                stats: Stats::default(),
            }
        });
        let name: &Arc<str> = if input.name.is_empty() {
            &input.id
        } else {
            &input.name
        };
        let d = slot(&mut dimensions, &mut summary.dimensions, &**name, || {
            DimensionSummary {
                name: name.clone(),
                priority: input.priority,
                metrics: Counts::default(),
                stats: Stats::default(),
            }
        });
        let dimension = &mut summary.dimensions[d];
        dimension.priority = dimension.priority.min(input.priority);
        match report.role {
            Role::Excluded => dimension.metrics.excluded += 1,
            _ => {
                let metrics = &mut dimension.metrics;
                metrics.selected += u64::from(report.flags.contains(DimFlags::SELECTED));
                metrics.queried += u64::from(report.flags.contains(DimFlags::QUERIED));
                metrics.failed += u64::from(report.flags.contains(DimFlags::FAILED));
            }
        }
        summary.instances[i].metrics.metric(report);
        summary.nodes[node].duration += report.duration;
        if report.flags.contains(DimFlags::QUERIED) {
            dimension.stats.merge(&report.stats);
            summary.instances[i].stats.merge(&report.stats);
            summary.nodes[node].stats.merge(&report.stats);
            summary.contexts[context].stats.merge(&report.stats);
        }
    }

    let (mut keys, mut values) = (HashMap::new(), HashMap::new());
    for (instance, &context) in summary.instances.iter().zip(&context_of) {
        let node = &mut summary.nodes[instance.node];
        node.instances.instance(&instance.metrics);
        node.metrics.add(&instance.metrics);
        node.alerts.add(&instance.alerts);
        let context = &mut summary.contexts[context];
        context.instances.instance(&instance.metrics);
        context.metrics.add(&instance.metrics);
        context.alerts.add(&instance.alerts);

        for (key, value) in &instance.instance.labels {
            let k = slot(&mut keys, &mut summary.labels, key.clone(), || {
                LabelSummary {
                    key: key.clone(),
                    metrics: Counts::default(),
                    stats: Stats::default(),
                    values: Vec::new(),
                }
            });
            let label = &mut summary.labels[k];
            let v = slot(&mut values, &mut label.values, (k, value.clone()), || {
                LabelValueSummary {
                    value: value.clone(),
                    metrics: Counts::default(),
                    stats: Stats::default(),
                }
            });
            label.metrics.add(&instance.metrics);
            label.stats.merge(&instance.stats);
            label.values[v].metrics.add(&instance.metrics);
            label.values[v].stats.merge(&instance.stats);
        }
    }
    summary.dimensions.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.name.cmp(&b.name))
    });
    summary
}
