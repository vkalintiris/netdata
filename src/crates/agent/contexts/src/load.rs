// SPDX-License-Identifier: GPL-3.0-or-later
//! What a host had when the daemon stopped, or when its instances were dropped from memory.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use nd_model::Text;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::{
    Backend, ChartRow, Context, DimensionDescription, DimensionRow, Host, Instance, InstanceInfo,
    LiveChart, Metric, Unreadable, context::Look,
};

fn small(number: i64) -> u32 {
    u32::try_from(number.max(0)).unwrap_or(u32::MAX)
}

/// The instances of a host while its rows come. Those without data are never shown.
struct Loading<'a, L: LiveChart> {
    host: &'a Host<L>,
    /// Charts that were hidden when they were dropped from memory.
    hidden: &'a FxHashSet<Uuid>,
    contexts: FxHashMap<Text, Loaded<L>>,
    /// The instance of the last dimension: they come chart by chart.
    current: Option<(Text, Arc<Instance<L>>)>,
    /// Two stored charts had the same id in the same context. Their dimensions can have the same ids too: the row that
    /// was created last has the current samples.
    doubled: FxHashSet<*const Instance<L>>,
    rows: FxHashMap<(*const Instance<L>, Text), i64>,
}

struct Loaded<L: LiveChart> {
    context: Arc<Context<L>>,
    instances: Vec<Arc<Instance<L>>>,
    by_id: FxHashMap<Text, usize>,
}

impl<L: LiveChart> Loading<'_, L> {
    fn chart(&mut self, row: &ChartRow<'_>, host: &std::sync::Weak<Host<L>>) {
        let info = InstanceInfo {
            uuid: row.uuid,
            name: row.name.filter(|n| !n.is_empty()).unwrap_or(row.id).into(),
            title: row.title.into(),
            units: row.units.into(),
            family: row.family.into(),
            chart_type: row.chart_type,
            priority: small(row.priority),
            update_every: small(row.update_every),
            hidden: self.hidden.contains(&row.uuid),
        };
        let loaded = self
            .contexts
            .entry(row.context.into())
            .or_insert_with_key(|id| {
                let (context, is_new) = self.host.contexts.get_or_insert(id, || {
                    Arc::new(Context::new(id.clone(), &info, host.clone(), true))
                });
                if is_new {
                    self.host.context_added();
                }
                Loaded {
                    context,
                    instances: Vec::new(),
                    by_id: FxHashMap::default(),
                }
            });
        if let Some(known) = loaded
            .by_id
            .get(row.id)
            .and_then(|at| loaded.instances.get(*at))
        {
            known.set_info(info);
            self.doubled.insert(Arc::as_ptr(known));
            return;
        }
        let id = Text::new(row.id);
        loaded.by_id.insert(id.clone(), loaded.instances.len());
        let instance = Instance::new(id, info, &loaded.context);
        loaded.instances.push(Arc::new(instance));
    }

    fn dimension(&mut self, row: &DimensionRow<'_>) {
        // First, because a parent has many old rows without data.
        let Some(stored) = self.host.backend().stored(&self.host.guid, &row.uuid) else {
            remember(self.host, row);
            return;
        };
        let current = self
            .current
            .take()
            .filter(|(context, instance)| **context == *row.context && *instance.id == *row.chart);
        let (context, instance) = match current {
            Some(current) => current,
            None => {
                let Some(loaded) = self.contexts.get(row.context) else {
                    return;
                };
                let at = loaded.by_id.get(row.chart);
                let Some(instance) = at.and_then(|at| loaded.instances.get(*at)) else {
                    return;
                };
                (loaded.context.id.clone(), instance.clone())
            }
        };
        let mut hidden = row.hidden;
        let mut is_newest = true;
        if self.doubled.contains(&Arc::as_ptr(&instance)) {
            let key = (Arc::as_ptr(&instance), Text::new(row.id));
            let before = self.rows.insert(key.clone(), row.rowid);
            if let (Some(before), Some(metric)) = (before, instance.metrics.get(row.id)) {
                hidden |= metric.is_hidden();
                if before > row.rowid {
                    is_newest = false;
                    self.rows.insert(key, before);
                    if hidden {
                        metric.hide();
                    }
                }
            }
        }
        if is_newest {
            let description = DimensionDescription {
                uuid: row.uuid,
                id: row.id.into(),
                name: if row.name.is_empty() {
                    row.id
                } else {
                    row.name
                }
                .into(),
                algorithm: row.algorithm,
                hidden,
                obsolete: false,
            };
            let metric = Metric::archived(description, Arc::downgrade(&instance), stored);
            instance.metrics.put(Arc::new(metric));
        }
        self.current = Some((context, instance));
    }
}

fn remember<L: LiveChart>(host: &Host<L>, row: &DimensionRow<'_>) {
    let mut identities = host.identities.lock();
    identities.add_dimension(row.chart_uuid, row.id, row.rowid, row.uuid);
}

impl<L: LiveChart> Host<L> {
    /// Reads only the identities of what is stored.
    pub(crate) fn remember_identities(&self) -> Result<(), Unreadable> {
        let backend = self.backend();
        let charts = backend.read_charts(&self.guid, &mut |row| {
            self.identities.lock().add_chart(row.id, row.uuid);
        });
        let dimensions = backend.read_dimensions(&self.guid, &mut |row| remember(self, &row));
        self.identities_read.store(self.now(), Relaxed);
        charts.and(dimensions)
    }

    /// Fills the contexts from the database. The caller made sure that nobody else has instances to add.
    pub(crate) fn load(self: &Arc<Self>) -> Result<(), Unreadable> {
        let backend: &dyn Backend = self.backend();
        let this = Arc::downgrade(self);
        // The rows of contexts are read once: from then on, memory is right and they follow.
        let contexts = match self.is_surveyed() {
            true => Ok(()),
            false => backend.read_contexts(&self.guid, &mut |record| {
                if record.version == 0 {
                    return;
                }
                let id = record.id.clone();
                let make = || Arc::new(Context::from_record(record, this.clone()));
                if self.contexts.get_or_insert(&id, make).1 {
                    self.context_added();
                }
            }),
        };
        let mut hidden = self.hidden.lock();
        let mut loading = Loading {
            host: self,
            hidden: &hidden,
            contexts: FxHashMap::default(),
            current: None,
            doubled: FxHashSet::default(),
            rows: FxHashMap::default(),
        };
        let charts = backend.read_charts(&self.guid, &mut |row| loading.chart(&row, &this));
        let dimensions = backend.read_dimensions(&self.guid, &mut |row| loading.dimension(&row));
        let complete = contexts.and(charts).and(dimensions);
        // what could not be read is read again before an identity is made
        *self.retry.lock() = complete.is_err().then(Instant::now);
        self.partly_loaded.store(complete.is_err(), Relaxed);
        self.identities_read.store(self.now(), Relaxed);

        loading.current = None;
        for loaded in loading.contexts.into_values() {
            let mut instances = loaded.instances;
            instances.retain(|instance| {
                if instance.metrics.is_empty() {
                    let uuid = instance.info().uuid;
                    self.identities.lock().add_chart(&instance.id, uuid);
                }
                !instance.metrics.is_empty()
            });
            instances.shrink_to_fit();
            for instance in &instances {
                instance.metrics.shrink();
            }
            loaded.context.instances.replace_all(instances);
        }
        if complete.is_ok() {
            // The instances know it now.
            *hidden = FxHashSet::default();
        }
        drop(hidden);
        for context in self.contexts.snapshot().iter() {
            // What could not be read is not gone.
            if complete.is_ok() || !context.instances.is_empty() {
                context.pass(self, Look::Loaded);
            }
        }
        complete
    }
}
