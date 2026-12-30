// SPDX-License-Identifier: GPL-3.0-or-later
//! From the patterns of a request to the input of a query, through the catalogue of contexts. Data, weights, badges and
//! MCP select through it. C: `query_target.c`, `query_scope.c`.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use nd_base::{Algorithm, ChartType, Seconds};
use nd_contexts::{Catalogue, LabelFilter, Role as Chosen, SelectedInstance, Selection};
use nd_model::{Chart, HostTier, Hosts as LiveHosts};
use nd_query::{
    Alert, AlertStatus, Context, Instance, MetricInput, Node, Role, Smoothing, Tier, Timeframe,
};
use nd_text::pattern::{PatternMatch, PrefixMode, SimplePattern};
use uuid::Uuid;

use crate::call::Control;
use crate::data::{AlertInfo, MetricInfo, Scope, Versions};
use crate::error::ApiError;
use crate::host::Hosts;
use crate::transactions::Transactions;

/// What queries ask of health.
pub trait Health: Send + Sync + 'static {
    /// The alerts of a chart, in their order.
    fn alerts(&self, chart: &Arc<Chart>) -> Vec<AlertInfo>;
    /// The alert `name` of a chart.
    fn alert(&self, chart: &Arc<Chart>, name: &str) -> Option<AlertValue>;
    /// The hard and the soft hash of the alerts, which answers carry.
    fn versions(&self) -> (u64, u64);
}

/// The state of one alert.
#[derive(Clone, Debug, PartialEq)]
pub struct AlertValue {
    pub value: Option<f64>,
    pub units: String,
    /// `CRITICAL`, `WARNING`, `CLEAR`, `UNDEFINED`, `UNINITIALIZED` or another.
    pub status: &'static str,
    /// Seconds between evaluations.
    pub every: Seconds,
}

/// Everything that queries of metric data are answered from.
pub struct QueryData {
    pub hosts: Arc<LiveHosts>,
    pub contexts: Arc<Catalogue<Chart>>,
    /// Says who the agent is.
    pub agents: Arc<dyn Hosts>,
    pub health: Arc<dyn Health>,
    /// The configured smoothing, normalized.
    pub smoothing: Smoothing,
    /// The most cells of one table ([`nd_query::Control::max_cells`]).
    pub max_cells: usize,
    /// The most threads of one query.
    pub threads: usize,
    /// A version of the list of nodes.
    pub nodes_version: Box<dyn Fn() -> u64 + Send + Sync>,
    /// Where the progress of a data query is shown.
    pub transactions: Arc<Transactions>,
}

/// What a request selects.
#[derive(Clone, Copy)]
pub struct Selector<'a> {
    /// What the statistics are about.
    pub scope: &'a Scope,
    /// What is queried, within the scope.
    pub select: &'a Scope,
    pub alerts: Option<&'a str>,
    /// Only charts that have a label whose name matches.
    pub label_key: Option<&'a str>,
    pub window: Timeframe,
    /// Which texts of instances and dimensions the patterns match. Neither means both.
    pub match_ids: bool,
    pub match_names: bool,
    /// Dimensions that are not selected are part of totals.
    pub all_dimensions: bool,
    /// Look at one node only.
    pub host: Option<Uuid>,
    /// Look at one chart only, by context and id.
    pub chart: Option<(&'a str, &'a str)>,
    /// Whether to look at a context, by the first and last time of its data and whether it is collected.
    pub covers: Option<&'a dyn Fn(Seconds, Seconds, bool) -> bool>,
}

/// The selected metrics, in the order node, context, instance, dimension.
#[derive(Default)]
pub struct Picked {
    pub metrics: Vec<MetricInput>,
    /// One for each of `metrics`.
    pub infos: Vec<MetricInfo>,
    /// The instances with alerts that the request does not select: their alerts are not counted.
    pub left_out: Vec<Arc<Instance>>,
    /// That of the first context.
    pub chart_type: Option<ChartType>,
}

impl Picked {
    /// How many metrics the engine queries.
    pub(crate) fn queried(&self) -> u64 {
        let queried = |m: &&MetricInput| m.role != nd_query::Role::Excluded;
        self.metrics.iter().filter(queried).count() as u64
    }
}

fn pattern(text: Option<&str>) -> Option<SimplePattern> {
    SimplePattern::from_config(text?, PrefixMode::Exact, true)
}

fn labels(text: Option<&str>) -> Option<LabelFilter> {
    LabelFilter::parse(text?)
}

fn status(name: &str) -> AlertStatus {
    match name {
        "CLEAR" => AlertStatus::Clear,
        "WARNING" => AlertStatus::Warning,
        "CRITICAL" => AlertStatus::Critical,
        _ => AlertStatus::Other,
    }
}

impl QueryData {
    /// The names and tiers of a node.
    fn tiers(&self, guid: &Uuid) -> (Option<String>, Box<[HostTier]>) {
        match self.hosts.by_guid(guid) {
            Some(host) => (Some(host.machine_guid_text.to_string()), host.tiers.clone()),
            None => (
                None,
                self.hosts
                    .localhost()
                    .map(|host| host.tiers.clone())
                    .unwrap_or_default(),
            ),
        }
    }

    /// How many database tiers the agent has.
    pub fn tier_count(&self) -> usize {
        self.hosts.localhost().map_or(1, |host| host.tiers.len())
    }

    /// The versions that answers carry, of one node or all.
    pub fn versions(&self, only: Option<Uuid>) -> Versions {
        let mut versions = Versions {
            nodes_hard_hash: (self.nodes_version)(),
            ..Versions::default()
        };
        (versions.alerts_hard_hash, versions.alerts_soft_hash) = self.health.versions();
        for host in self.contexts.hosts() {
            if only.is_none_or(|only| host.guid == only) {
                let of = host.versions();
                versions.contexts_hard_hash += of.structure;
                versions.contexts_soft_hash += of.published;
            }
        }
        versions
    }

    /// May read the database, so call it only where waiting is allowed.
    pub fn select(&self, what: &Selector<'_>, control: &Control<'_>) -> Result<Picked, ApiError> {
        let mut picked = Picked::default();
        let host = match what.host {
            Some(guid) => match self.contexts.host(&guid) {
                Some(host) => Some(host),
                None => return Ok(picked),
            },
            None => None,
        };
        let filters_dimensions = pattern(what.select.dimensions.as_deref()).is_some();
        // `Selection::instance` takes a closure that borrows nothing
        let health = self.health.clone();
        let alerts = pattern(what.alerts);
        let by_labels = labels(what.select.labels.as_deref());
        let by_label_keys = pattern(what.label_key);
        // The last condition of the selection, so what holds here is selected. Which instances those are has to be
        // known: their dimensions do not say, when the request leaves all of them out.
        let chosen = Rc::new(RefCell::new(HashSet::new()));
        let remember = chosen.clone();
        let is_selected = move |instance: &nd_contexts::Instance<Chart>| {
            let has_alert = |alerts: &SimplePattern| {
                instance.chart().is_some_and(|chart| {
                    health.alerts(&chart).iter().any(|a| {
                        alerts.matches(&a.name)
                            || alerts.matches(format!("{}:{}", a.name, a.status))
                    })
                })
            };
            let has_labels = || {
                by_labels.is_none() && by_label_keys.is_none()
                    || instance.labels().is_ok_and(|labels| {
                        by_labels.as_ref().is_none_or(|f| f.matches(&labels))
                            && by_label_keys
                                .as_ref()
                                .is_none_or(|p| labels.match_names(p) == PatternMatch::Positive)
                    })
            };
            let holds = alerts.as_ref().is_none_or(has_alert) && has_labels();
            if holds {
                remember.borrow_mut().insert(std::ptr::from_ref(instance));
            }
            holds
        };
        // the clock and the client are not asked for every instance
        let asked = Cell::new(0u32);
        let stop = || {
            asked.set(asked.get().wrapping_add(1));
            asked.get().is_multiple_of(64) && control.check().is_err()
        };

        let mut wanted: Selection<'_, Chart> = Selection::new(nd_contexts::Window {
            after: what.window.after,
            before: what.window.before,
        });
        wanted.scope_nodes = pattern(what.scope.nodes.as_deref());
        wanted.scope_contexts = pattern(what.scope.contexts.as_deref());
        wanted.scope_instances = pattern(what.scope.instances.as_deref());
        wanted.scope_labels = labels(what.scope.labels.as_deref());
        wanted.scope_dimensions = pattern(what.scope.dimensions.as_deref());
        wanted.nodes = pattern(what.select.nodes.as_deref());
        wanted.contexts = pattern(what.select.contexts.as_deref());
        wanted.instances = pattern(what.select.instances.as_deref());
        wanted.dimensions = pattern(what.select.dimensions.as_deref());
        wanted.match_ids = what.match_ids;
        wanted.match_names = what.match_names;
        wanted.all_dimensions = what.all_dimensions;
        wanted.host = host;
        if let Some((context, _)) = what.chart {
            wanted.scope_contexts = pattern(Some(context));
            wanted.contexts = None;
            wanted.instances = None;
        }
        wanted.instance = Some(&is_selected);
        wanted.stop = Some(&stop);
        let found = self.contexts.select(&wanted);
        control.check()?;

        let of_chart =
            |i: &SelectedInstance<Chart>| what.chart.is_none_or(|(_, id)| &*i.instance.id == id);
        for node in &found.nodes {
            let identity = node.host.identity();
            let (guid, tiers) = self.tiers(&node.host.guid);
            let shared_node = Arc::new(Node {
                machine_guid: guid.unwrap_or_else(|| node.host.guid.to_string()),
                hostname: identity.hostname.to_string(),
                node_id: identity.node_id,
            });
            for context in &node.contexts {
                let summary = context.context.summary();
                let span = summary.span.as_ref();
                if !what
                    .covers
                    .is_none_or(|covers| span.is_some_and(|s| covers(s.first, s.last, s.collected)))
                {
                    continue;
                }
                let shared_context = Arc::new(Context {
                    id: context.context.id.to_string(),
                    title: summary.title.to_string(),
                    units: summary.units.to_string(),
                });
                for selected in context.instances.iter().filter(|i| of_chart(i)) {
                    control.check()?;
                    picked.chart_type.get_or_insert(summary.chart_type);
                    let before = picked.metrics.len();
                    self.instance(
                        selected,
                        &shared_node,
                        &shared_context,
                        &tiers,
                        filters_dimensions,
                        &mut picked,
                    );
                    if !chosen.borrow().contains(&Arc::as_ptr(&selected.instance))
                        && let Some(added) = picked.metrics.get(before)
                        && !added.instance.alerts.is_empty()
                    {
                        picked.left_out.push(added.instance.clone());
                    }
                }
            }
        }
        Ok(picked)
    }

    fn instance(
        &self,
        selected: &SelectedInstance<Chart>,
        node: &Arc<Node>,
        context: &Arc<Context>,
        tiers: &[HostTier],
        named: bool,
        picked: &mut Picked,
    ) {
        let instance = &selected.instance;
        let info = instance.info();
        let chart = instance.chart();
        let alerts: Arc<[AlertInfo]> = chart
            .as_ref()
            .map(|chart| self.health.alerts(chart).into())
            .unwrap_or_default();
        let shared = Arc::new(Instance {
            id: instance.id.to_string(),
            name: info.name.to_string(),
            units: info.units.to_string(),
            update_every: info.update_every,
            // labels that cannot be read are not there
            labels: instance.labels().map_or_else(
                |_| Vec::new(),
                |labels| {
                    labels
                        .iter()
                        .map(|l| (l.name.to_string(), l.value.to_string()))
                        .collect()
                },
            ),
            alerts: alerts
                .iter()
                .map(|a| Alert {
                    name: a.name.clone(),
                    status: status(a.status),
                })
                .collect(),
            node: node.clone(),
            context: context.clone(),
        });
        // the position of a dimension counts those that are not in the window too
        let mut all = instance.metrics().enumerate();
        for chosen in &selected.metrics {
            let metric = &chosen.metric;
            let Some((priority, _)) = all.find(|(_, m)| Arc::ptr_eq(m, metric)) else {
                return;
            };
            let role = match chosen.role {
                Chosen::Selected if named => Role::Named,
                Chosen::Selected => Role::Selected,
                Chosen::Hidden => Role::Hidden,
                Chosen::Excluded => Role::Excluded,
            };
            let last_value = chart
                .as_ref()
                .and_then(|chart| chart.dimension(&metric.id))
                .map(|dimension| dimension.latest.stored())
                .filter(|value| value.is_finite());
            let tiers = if role == Role::Excluded {
                Vec::new()
            } else {
                tiers
                    .iter()
                    .map(|tier| {
                        Some(Tier {
                            metric: tier.engine.metric(&metric.uuid)?,
                            update_every: tier.grouping.saturating_mul(info.update_every),
                        })
                    })
                    .collect()
            };
            let id: Arc<str> = Arc::from(&*metric.id);
            let name: Arc<str> = Arc::from(&*metric.name);
            picked.metrics.push(MetricInput {
                instance: shared.clone(),
                id: id.clone(),
                name: name.clone(),
                priority: u32::try_from(priority).unwrap_or(u32::MAX),
                stored_as_rate: metric.algorithm == Algorithm::Incremental,
                role,
                tiers,
                last_value,
            });
            picked.infos.push(MetricInfo {
                instance: shared.clone(),
                id,
                name,
                first: chosen.span.first,
                last: if chosen.span.collected {
                    0
                } else {
                    chosen.span.last
                },
                last_value,
                alerts: alerts.clone(),
            });
        }
    }
}
