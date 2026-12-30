// SPDX-License-Identifier: GPL-3.0-or-later
//! The catalogue of all metrics that have samples: `nd-contexts`.
//!
//! - Needs: the databases of [`metadata`](super::metadata), the tiers of [`storage`](super::storage), and the hosts of the
//!   [`model`](super::model), which come after it: [`Late`].
//! - Gives: [`Contexts`], for queries, alerts, Cloud, the API and PromQL.
//! - Runs: one task adds up each second what changed. Two others look at the stored hosts after the start, and at the
//!   retention after an engine dropped old samples.
//! - Start: [`open`] before the model, which tells it of charts with its hooks; [`start`] once all hosts are known.
//! - Stop: [`Step::Contexts`], with one more look that stores what the end of collection changed.

use std::ops::ControlFlow;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use nd_cloud_nodes::Nodes;
use nd_config::Config;
use nd_contexts::{
    Backend, CardinalityLimit, Catalogue, ChartRow, ContextRecord, DimensionRow, Settings, Span,
    Stored, Unreadable,
};
use nd_metadata::{Context as ContextRow, Error, Reader, Write};
use nd_model::{Chart, HostFlags, HostTier, Hosts, Labels};
use uuid::Uuid;

use super::metadata::{Metadata, pending};
use super::storage;
use super::streaming::Streaming;
use crate::frame::Parts;
use crate::shutdown::Step;
use crate::status::now_s;

pub type Contexts = Arc<Catalogue<Chart>>;
/// The hosts, for what is made before them.
pub type Late = Arc<OnceLock<Arc<Hosts>>>;

/// Stored hosts are looked at side by side: at the start a parent has many.
const WORKERS: usize = 2;
const EVERY: Duration = Duration::from_secs(1);

struct Database {
    metadata: Arc<Metadata>,
    hosts: Late,
    streaming: Arc<Streaming>,
    cloud: Arc<Nodes>,
    /// Of hosts that are gone from the model.
    tiers: Box<[HostTier]>,
    /// Set when the clean-up keeps the row of a metric without samples: dbengine hides some, or may run again.
    keeps_rows: bool,
    /// Also set without a dbengine tier.
    keeps_identities: bool,
}

impl Database {
    fn read(&self, work: impl FnOnce(&Reader) -> Result<(), Error>) -> Result<(), Unreadable> {
        match self.metadata.read(work) {
            None | Some(Ok(())) => Ok(()),
            Some(Err(e)) => {
                tracing::error!("CONTEXTS: cannot read the metadata: {e}");
                Err(Unreadable)
            }
        }
    }

    fn with_tiers<T>(&self, host: &Uuid, work: impl FnOnce(&[HostTier]) -> T) -> T {
        match self.hosts.get().and_then(|hosts| hosts.by_guid(host)) {
            Some(host) => work(&host.tiers),
            None => work(&self.tiers),
        }
    }
}

impl Backend for Database {
    fn read_contexts(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(ContextRecord),
    ) -> Result<(), Unreadable> {
        self.read(|reader| {
            reader.for_each_context(*host, |c| {
                row(ContextRecord {
                    id: c.id.as_str().into(),
                    version: c.version,
                    title: c.title.as_str().into(),
                    units: c.units.as_str().into(),
                    family: c.family.as_deref().unwrap_or_default().into(),
                    chart_type: c.chart_type,
                    priority: u32::try_from(c.priority).unwrap_or(u32::MAX),
                    first: c.first_time,
                    last: c.last_time,
                    deleted: c.deleted,
                });
                ControlFlow::Continue(())
            })
        })
    }

    fn read_charts(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(ChartRow<'_>),
    ) -> Result<(), Unreadable> {
        self.read(|reader| {
            reader.for_each_chart(*host, |c| {
                row(ChartRow {
                    uuid: c.id,
                    id: &c.chart_id,
                    name: c.name.as_deref(),
                    context: &c.context,
                    title: &c.title,
                    units: &c.units,
                    family: &c.family,
                    chart_type: c.chart_type,
                    priority: c.priority,
                    update_every: c.update_every.into(),
                });
                ControlFlow::Continue(())
            })
        })
    }

    fn read_dimensions(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(DimensionRow<'_>),
    ) -> Result<(), Unreadable> {
        self.read(|reader| {
            reader.for_each_dimension(*host, |d| {
                row(DimensionRow {
                    uuid: d.id,
                    chart: &d.chart_id,
                    chart_uuid: d.chart,
                    context: &d.context,
                    id: &d.dimension_id,
                    name: &d.name,
                    algorithm: d.algorithm,
                    hidden: d.hidden,
                    rowid: d.rowid,
                });
                ControlFlow::Continue(())
            })
        })
    }

    fn read_labels(&self, chart: &Uuid) -> Result<Labels, Unreadable> {
        let mut labels = Labels::default();
        self.read(|reader| {
            labels = pending::labels(reader.chart_labels(*chart)?);
            Ok(())
        })?;
        Ok(labels)
    }

    fn stored(&self, host: &Uuid, metric: &Uuid) -> Option<Stored> {
        self.with_tiers(host, |tiers| nd_contexts::model::stored(tiers, metric))
    }

    fn forget_samples(&self, host: &Uuid, metric: &Uuid) {
        self.with_tiers(host, |tiers| {
            for tier in tiers {
                tier.engine.delete_retention(metric);
            }
        });
    }

    fn store_context(&self, host: &Uuid, context: &ContextRecord) {
        self.metadata.submit_or_log(vec![Write::Context {
            host: *host,
            context: Box::new(ContextRow {
                id: context.id.to_string(),
                version: context.version,
                title: context.title.to_string(),
                chart_type: context.chart_type,
                units: context.units.to_string(),
                family: Some(context.family.to_string()),
                priority: context.priority.into(),
                first_time: context.first,
                last_time: context.last,
                deleted: context.deleted,
            }),
        }]);
    }

    fn delete_context(&self, host: &Uuid, context: &str) {
        self.metadata.submit_or_log(vec![Write::DeleteContext {
            host: *host,
            context: context.to_owned(),
        }]);
    }

    fn delete_metric(&self, metric: &Uuid) {
        // its samples may be among those that dbengine cannot serve now
        if self.keeps_rows {
            return;
        }
        // the writer keeps the row of a metric that somebody holds: a dimension can have it again
        self.metadata
            .submit_or_log(vec![Write::DeleteDimension(*metric)]);
    }

    fn keeps_identities(&self) -> bool {
        self.keeps_identities
    }

    fn send_updates(&self, host: &Uuid, updates: Vec<ContextRecord>, version_hash: u64) {
        self.cloud
            .send_context_updates(host, &updates, version_hash);
    }
    fn send_snapshot(&self, host: &Uuid, contexts: Vec<ContextRecord>, version_hash: u64) {
        self.cloud.send_contexts(host, &contexts, version_hash);
    }

    fn host_surveyed(&self, host: &Uuid) {
        if let Some(host) = self.hosts.get().and_then(|hosts| hosts.by_guid(host)) {
            host.clear_flags(HostFlags::PENDING_CONTEXT_LOAD);
            self.cloud.contexts_loaded(&host);
        }
    }

    fn host_retention_changed(&self, host: &Uuid, _: Option<Span>) {
        if let Some(host) = self.hosts.get().and_then(|hosts| hosts.by_guid(host)) {
            self.streaming.path_changed(&host);
        }
    }
}

fn settings(config: &Config, has_higher_tiers: bool) -> Settings {
    const DB: &str = "db";
    let usual = CardinalityLimit {
        keep_instances: 1000,
        min_ephemerality: 50,
    };
    let protects = config.get_bool(DB, "extreme cardinality protection", has_higher_tiers);
    let number = |name: &str, default: u32, min, max| {
        let value = config.get_number_range(DB, name, default.into(), min, max);
        u32::try_from(value).unwrap_or(default)
    };
    let limit = CardinalityLimit {
        keep_instances: number(
            "extreme cardinality keep instances",
            usual.keep_instances,
            1,
            1_000_000,
        ),
        min_ephemerality: number(
            "extreme cardinality min ephemerality",
            usual.min_ephemerality,
            0,
            100,
        ),
    };
    Settings {
        cardinality_limit: protects.then_some(limit),
        ..Settings::default()
    }
}

/// The catalogue, empty.
pub fn open(
    config: &Config,
    storage: &storage::Joined,
    metadata: &Arc<Metadata>,
    hosts: &Late,
    streaming: &Arc<Streaming>,
    cloud: &Arc<Nodes>,
) -> Contexts {
    let backend = Database {
        metadata: metadata.clone(),
        hosts: hosts.clone(),
        streaming: streaming.clone(),
        cloud: cloud.clone(),
        tiers: storage.tiers.clone(),
        keeps_rows: storage.keeps_rows(),
        keeps_identities: storage.keeps_identities(),
    };
    let has_higher_tiers = storage.mode == nd_base::DbMode::DbEngine && storage.tiers.len() > 1;
    let contexts = Arc::new(Catalogue::new(
        settings(config, has_higher_tiers),
        Box::new(backend),
        now_s(),
    ));
    storage.tell(&contexts);
    contexts
}

pub fn start(parts: &mut Parts, contexts: &Contexts, cloud: &Arc<Nodes>) {
    let (last, nodes) = (contexts.clone(), cloud.clone());
    parts.on_stop_blocking(Step::Contexts, "changes of the contexts", move || {
        last.tick(now_s(), nodes.contexts_state());
    });
    let (ticking, nodes) = (contexts.clone(), cloud.clone());
    parts.every_blocking(Step::Contexts, "contexts", EVERY, move || {
        ticking.tick(now_s(), nodes.contexts_state());
    });
    for _ in 0..WORKERS {
        let contexts = contexts.clone();
        parts.while_blocking(Step::Contexts, "retention of contexts", EVERY, move || {
            contexts.work()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cardinality_is_limited_only_with_higher_tiers() {
        assert_eq!(settings(&Config::new(), false).cardinality_limit, None);
        let config = Config::new();
        config.set("db", "extreme cardinality keep instances", "0");
        let limit = settings(&config, true).cardinality_limit.unwrap();
        assert_eq!((limit.keep_instances, limit.min_ephemerality), (1, 50));
    }
}
