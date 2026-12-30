// SPDX-License-Identifier: GPL-3.0-or-later
//! Creating charts and dimensions, and describing them again. A definition of an object that is known brings the known one
//! up to date and revives it.

use std::sync::{
    Arc,
    atomic::{AtomicI64, AtomicU32, AtomicUsize, Ordering},
};

use arc_swap::ArcSwap;
use nd_base::{Algorithm, ChartType, DbMode, Seconds};
use nd_text::sanitize;
use parking_lot::Mutex;
use uuid::Uuid;

use super::{
    Told,
    collectors::{MAX_UPDATE_EVERY, collector_update_every},
    name,
};
use crate::{
    Chart, ChartCollection, ChartFlags, ChartInfo, Dimension, DimensionCollection, DimensionFlags,
    DimensionInfo, Hooks, Host, HostFlags, Hosts, LabelSource, Labels, Lane, Slots, Text,
    TierCollection, Variables,
};

/// Samples in the round robin of dbengine, which keeps its own pages.
const DBENGINE_ENTRIES: u32 = 5;
const LABEL_VALUE_SIZE: usize = 800;

/// A `CHART` line, or the chart of an internal collector. Texts that are empty keep what is known, and have a default in a
/// new chart.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChartSpec<'a> {
    /// The part of the id before the first dot.
    pub type_id: &'a str,
    /// The part of the id after it. The whole id is cut to 1199 bytes.
    pub id: &'a str,
    /// Without the type. The id takes its place when it is empty.
    pub name: &'a str,
    pub title: &'a str,
    pub units: &'a str,
    /// The type by default.
    pub family: &'a str,
    /// The whole id by default.
    pub context: &'a str,
    pub plugin: &'a str,
    pub module: &'a str,
    pub priority: i32,
    /// Zero keeps what is known, or takes the interval of the host. So does what is above 2^31 - 1.
    pub update_every: u32,
    pub chart_type: ChartType,
    pub obsolete: bool,
    pub hidden: bool,
    pub store_first: bool,
}

/// A `DIMENSION` line, or the dimension of an internal collector.
#[derive(Clone, Copy, Debug)]
pub struct DimensionSpec<'a> {
    pub id: &'a str,
    /// Empty keeps what is known. A new dimension takes its id.
    pub name: &'a str,
    pub algorithm: Algorithm,
    pub multiplier: i32,
    /// Zero counts as one.
    pub divisor: i32,
    pub hidden: bool,
    pub ignore_resets: bool,
    pub float: bool,
    pub obsolete: bool,
}

impl Default for DimensionSpec<'_> {
    fn default() -> Self {
        Self {
            id: "",
            name: "",
            algorithm: Algorithm::Absolute,
            multiplier: 1,
            divisor: 1,
            hidden: false,
            ignore_resets: false,
            float: false,
            obsolete: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefineError {
    NoId,
    /// The chart was removed: define it again first.
    Removed,
    /// The host is archived or removed, or the daemon ended collection.
    Closed,
}

impl std::fmt::Display for DefineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoId => "it has no id",
            Self::Removed => "its chart was removed",
            Self::Closed => "its host is not collected any more",
        })
    }
}
impl std::error::Error for DefineError {}

/// Takes a text that is not empty. True when it differs from the one before.
fn describe(known: &mut Text, given: &str) -> bool {
    if given.is_empty() {
        return false;
    }
    let given = name::description(given);
    let changed = **known != *given;
    if changed {
        *known = Text::new(&given);
    }
    changed
}

fn describe_or(given: &str, default: &str) -> Text {
    Text::new(&name::description(if given.is_empty() {
        default
    } else {
        given
    }))
}

/// Labels that every chart has, so that alerts can select by them.
fn set_origin_labels(labels: &mut Labels, info: &ChartInfo) {
    for (label, value) in [
        ("_collect_plugin", &info.plugin),
        ("_collect_module", &info.module),
    ] {
        let value = sanitize::label_value(value.as_str(), LABEL_VALUE_SIZE);
        labels.set(
            label,
            &String::from_utf8_lossy(&value),
            LabelSource::AUTO | LabelSource::DONT_DELETE,
        );
    }
}

impl Host {
    /// Creates a chart, or brings the known one up to date, and revives it unless `spec` says that it is obsolete. Waits
    /// while the chart is collected or removed, so do not call it with this chart locked.
    pub fn define_chart(
        self: &Arc<Self>,
        spec: &ChartSpec<'_>,
        now: Seconds,
    ) -> Result<Arc<Chart>, DefineError> {
        if spec.type_id.is_empty() || spec.id.is_empty() {
            return Err(DefineError::NoId);
        }
        let hosts = self.hosts.upgrade().ok_or(DefineError::Closed)?;
        let id = Text::new(&name::full(spec.type_id, spec.id));
        loop {
            if let Some(known) = self.chart_by_id(&id) {
                if known.redefine(self, spec, now, &*hosts.hooks) {
                    return Ok(known);
                }
                // It was removed while we waited, and left the index before we got the lock.
                continue;
            }
            let chart = self.new_chart(&id, spec, now, &hosts);
            {
                let mut charts = self.charts.write();
                if charts.closed {
                    return Err(DefineError::Closed);
                }
                if charts.by_id.contains_key(&id) {
                    continue;
                }
                let is_taken = |name: &str| charts.by_name.contains_key(name);
                let name = [spec.name, spec.id]
                    .into_iter()
                    .filter(|wanted| !wanted.is_empty())
                    .find_map(|wanted| name::pick(spec.type_id, &id, wanted, "", is_taken));
                if let Some(name) = name {
                    let name = Text::new(&name);
                    let mut info = ChartInfo::clone(&chart.info());
                    info.name = name.clone();
                    chart.info.store(Arc::new(info));
                    charts.by_name.insert(name, chart.clone());
                }
                charts.by_id.insert(id, chart.clone());
            }
            chart.show_interval();
            if spec.obsolete {
                self.set_flags(HostFlags::PENDING_OBSOLETE_CHARTS);
            }
            self.set_flags(HostFlags::METADATA_UPDATE);
            hosts.hooks.chart_changed(&chart);
            return Ok(chart);
        }
    }

    /// Without a name and in no index.
    fn new_chart(
        self: &Arc<Self>,
        id: &Text,
        spec: &ChartSpec<'_>,
        now: Seconds,
        hosts: &Hosts,
    ) -> Arc<Chart> {
        let info = ChartInfo {
            name: Text::default(),
            family: describe_or(spec.family, spec.type_id),
            title: describe_or(spec.title, ""),
            units: describe_or(spec.units, ""),
            context: describe_or(spec.context, id),
            plugin: describe_or(spec.plugin, ""),
            module: describe_or(spec.module, ""),
            priority: spec.priority,
            chart_type: spec.chart_type,
        };
        let uuid = hosts
            .hooks
            .known_chart(self, id, &info.context)
            .unwrap_or_else(Uuid::new_v4);
        let mut labels = Labels::default();
        set_origin_labels(&mut labels, &info);

        let update_every = if (1..=MAX_UPDATE_EVERY).contains(&spec.update_every) {
            spec.update_every
        } else {
            // anybody can change the description of a host
            self.info().update_every.clamp(1, MAX_UPDATE_EVERY)
        };
        let mut flags = ChartFlags::SYNC_CLOCK
            | ChartFlags::RECEIVER_REPLICATION_FINISHED
            | ChartFlags::SENDER_REPLICATION_FINISHED
            | ChartFlags::PENDING_HEALTH_INITIALIZATION
            | ChartFlags::METADATA_UPDATE;
        flags.set(ChartFlags::HIDDEN, spec.hidden);
        flags.set(ChartFlags::STORE_FIRST, spec.store_first);
        flags.set(ChartFlags::OBSOLETE, spec.obsolete);

        // The same after a restart, so that a chart keeps its phase.
        let hash =
            nd_text::uuid::from_hash(&[self.machine_guid.as_bytes(), id.as_bytes()].concat());
        let (seed, _) = Uuid::from_bytes(hash).as_u64_pair();
        let collection = ChartCollection {
            dimensions: Vec::new(),
            groups: self
                .tiers
                .iter()
                .map(|tier| tier.engine.group(seed))
                .collect(),
            last_collected: 0,
            last_updated: 0,
            since_last_update: 0,
            counter: 0,
            counter_done: 0,
            current_entry: 0,
            entries: if self.mode == DbMode::DbEngine {
                DBENGINE_ENTRIES
            } else {
                self.history
            },
            restart_rates: false,
            retention_due: 0,
            modulo: next_modulo(),
        };
        Arc::new(Chart {
            uuid,
            id: id.clone(),
            type_id: spec.type_id.into(),
            name_part: spec.name.into(),
            host: Arc::downgrade(self),
            mode: self.mode,
            variables: Variables::default(),
            slots: Slots::default(),
            sent_version: AtomicU32::new(0),
            info: ArcSwap::from_pointee(info),
            labels: ArcSwap::from_pointee(labels),
            dimensions: Default::default(),
            shared: hosts.shared.clone(),
            collection: Arc::new(Mutex::new(collection)),
            flags: AtomicU32::new(flags.bits()),
            // Zero is what a parent knows when it knows nothing.
            version: AtomicU32::new(1),
            update_every: AtomicU32::new(update_every),
            last_accessed: AtomicI64::new(now),
            last_arrival: AtomicI64::new(0),
            last_updated: AtomicI64::new(0),
        })
    }
}

impl Chart {
    /// False when the chart was removed.
    fn redefine(
        self: &Arc<Self>,
        host: &Host,
        spec: &ChartSpec<'_>,
        now: Seconds,
        hooks: &dyn Hooks,
    ) -> bool {
        let mut told = Told::default();
        {
            let mut collection = self.lock_collection();
            if self.flags().contains(ChartFlags::REMOVED) {
                return false;
            }
            let mut info = ChartInfo::clone(&self.info());
            // Alerts select charts by these, so they start again.
            let origin =
                describe(&mut info.plugin, spec.plugin) | describe(&mut info.module, spec.module);
            let selected = origin | describe(&mut info.context, spec.context);
            let mut changed = selected
                | describe(&mut info.title, spec.title)
                | describe(&mut info.units, spec.units)
                | describe(&mut info.family, spec.family)
                | (info.priority != spec.priority)
                | (info.chart_type != spec.chart_type);
            info.priority = spec.priority;
            info.chart_type = spec.chart_type;
            if changed {
                self.info.store(Arc::new(info));
            }
            if origin {
                let info = self.info.load();
                self.labels.rcu(|labels| {
                    let mut labels = Labels::clone(labels);
                    set_origin_labels(&mut labels, &info);
                    labels
                });
            }
            let wanted = if spec.name.is_empty() {
                spec.id
            } else {
                spec.name
            };
            let renamed = host.rename_chart(self, wanted);
            changed |= renamed;
            changed |= collection.follow_update_every(self, spec.update_every);

            let mut options = ChartFlags::empty();
            options.set(ChartFlags::HIDDEN, spec.hidden);
            options.set(ChartFlags::STORE_FIRST, spec.store_first);
            let before = self.update_flags(
                options | ChartFlags::SYNC_CLOCK,
                (ChartFlags::HIDDEN | ChartFlags::STORE_FIRST) - options,
            );
            changed |= before.contains(ChartFlags::HIDDEN) != spec.hidden;

            if changed {
                self.described(host, selected || renamed);
                told.chart = true;
            }
            if spec.obsolete {
                self.make_obsolete(now, &mut told);
            } else {
                self.make_active(now, &mut told);
            }
            self.show_interval();
        }
        told.tell(self, hooks);
        true
    }

    /// Changes the name of a chart, as internal collectors do. The type stays. False when the name did not change:
    /// another chart has it, or the chart was removed.
    pub fn set_name(self: &Arc<Self>, name: &str) -> bool {
        let Some(host) = self.host.upgrade().filter(|_| !name.is_empty()) else {
            return false;
        };
        {
            let _collection = self.lock_collection();
            if self.flags().contains(ChartFlags::REMOVED) || !host.rename_chart(self, name) {
                return false;
            }
            self.described(&host, true);
        }
        if let Some(hosts) = host.hosts.upgrade() {
            hosts.hooks.chart_changed(self);
        }
        true
    }

    /// Marks for the subsystems that look at the chart later. `reselect` when alerts may select it differently.
    pub(crate) fn described(&self, host: &Host, reselect: bool) {
        self.version.fetch_add(1, Ordering::Relaxed);
        self.set_flags(
            ChartFlags::METADATA_UPDATE
                | if reselect {
                    ChartFlags::PENDING_LABEL_RECHECK
                } else {
                    ChartFlags::PENDING_HEALTH_INITIALIZATION
                },
        );
        host.set_flags(HostFlags::METADATA_UPDATE);
    }

    /// Creates a dimension, or brings the known one up to date, and revives it unless `spec` says that it is obsolete. Do
    /// not call it with the chart locked.
    pub fn define_dimension(
        self: &Arc<Self>,
        spec: &DimensionSpec<'_>,
        now: Seconds,
    ) -> Result<Arc<Dimension>, DefineError> {
        if spec.id.is_empty() {
            return Err(DefineError::NoId);
        }
        let host = self.host.upgrade().ok_or(DefineError::Closed)?;
        let hosts = host.hosts.upgrade().ok_or(DefineError::Closed)?;
        let mut identity = None;
        loop {
            // The database is asked without the lock.
            if identity.is_none() && self.dimension(spec.id).is_none() {
                let known = hosts.hooks.known_dimension(self, spec.id);
                identity = Some(known.unwrap_or_else(Uuid::new_v4));
            }
            let mut told = Told::default();
            let dimension = {
                let mut collection = self.lock_collection();
                let flags = self.flags();
                if flags.contains(ChartFlags::REMOVED) {
                    return Err(DefineError::Removed);
                }
                if flags.contains(ChartFlags::COLLECTION_FINISHED) {
                    return Err(DefineError::Closed);
                }
                match (self.dimension(spec.id), identity) {
                    (Some(known), _) => {
                        self.redescribe(&host, &mut collection, &known, &mut told, |info| {
                            describe(&mut info.name, spec.name);
                            info.algorithm = spec.algorithm;
                            info.multiplier = spec.multiplier;
                            info.divisor = spec.divisor;
                            info.hidden = spec.hidden;
                            info.ignore_resets = spec.ignore_resets;
                            info.float = spec.float;
                        });
                        if spec.obsolete {
                            self.make_dimension_obsolete(&known, &mut told);
                        } else {
                            self.make_dimension_active(&mut collection, &known, now, &mut told);
                        }
                        known
                    }
                    (None, Some(uuid)) => {
                        let made = self.new_dimension(&host, &mut collection, uuid, spec);
                        told.dimensions.push(made.clone());
                        made
                    }
                    // Removed since we looked.
                    (None, None) => continue,
                }
            };
            told.tell(self, &*hosts.hooks);
            return Ok(dimension);
        }
    }

    fn new_dimension(
        self: &Arc<Self>,
        host: &Host,
        collection: &mut ChartCollection,
        uuid: Uuid,
        spec: &DimensionSpec<'_>,
    ) -> Arc<Dimension> {
        let info = DimensionInfo {
            name: if spec.name.is_empty() {
                spec.id.into()
            } else {
                describe_or(spec.name, "")
            },
            algorithm: spec.algorithm,
            multiplier: spec.multiplier,
            divisor: if spec.divisor == 0 { 1 } else { spec.divisor },
            hidden: spec.hidden,
            ignore_resets: spec.ignore_resets,
            float: spec.float,
        };
        if let Some(first) = collection.dimensions.first()
            && !is_alike(&first.dimension.info(), &info)
        {
            self.set_flags(ChartFlags::HETEROGENEOUS);
        }

        let mut flags = DimensionFlags::METADATA_UPDATE;
        flags.set(DimensionFlags::META_HIDDEN, spec.hidden);
        flags.set(DimensionFlags::OBSOLETE, spec.obsolete);
        let update_every = self.update_every();
        let metrics = host
            .tiers
            .iter()
            .map(|tier| {
                let every = collector_update_every(update_every, tier.grouping);
                tier.engine
                    .metric_or_create(&uuid, every, collection.entries)
            })
            .collect();
        let dimension = Arc::new(Dimension {
            uuid,
            id: spec.id.into(),
            chart: Arc::downgrade(self),
            metrics,
            latest: Default::default(),
            slots: Slots::default(),
            sent_version: AtomicU32::new(0),
            info: ArcSwap::from_pointee(info),
            flags: AtomicU32::new(flags.bits()),
            position: AtomicU32::new(u32::MAX),
        });
        let tiers = host
            .tiers
            .iter()
            .map(|tier| TierCollection::new(tier, update_every, collection.modulo))
            .collect();
        let mut state = DimensionCollection {
            dimension: dimension.clone(),
            lane: Lane::zero(spec.float),
            updated: false,
            previous_missing: false,
            // Rates need two values. This makes the first one count as the second.
            counter: u32::from(self.flags().contains(ChartFlags::STORE_FIRST)),
            last_collected_time: 0,
            calculated: 0.0,
            last_calculated: 0.0,
            last_stored: f64::NAN,
            tiers,
            backfilled: false,
        };
        state.start_collectors(update_every, &collection.groups);
        collection.push_dimension(state);
        self.dimensions
            .write()
            .insert(dimension.id.clone(), dimension.clone());

        self.set_flags(ChartFlags::SYNC_CLOCK);
        self.version.fetch_add(1, Ordering::Relaxed);
        if spec.obsolete {
            self.set_flags(ChartFlags::OBSOLETE_DIMENSIONS);
            host.set_flags(HostFlags::PENDING_OBSOLETE_DIMENSIONS);
        }
        host.set_flags(HostFlags::METADATA_UPDATE);
        dimension
    }

    /// Describes a dimension differently, whatever it is that collects it. False when it was removed.
    pub fn change_dimension(
        self: &Arc<Self>,
        dimension: &Arc<Dimension>,
        change: impl FnOnce(&mut DimensionInfo),
    ) -> bool {
        let Some(host) = self.host.upgrade() else {
            return false;
        };
        let Some(hosts) = host.hosts.upgrade() else {
            return false;
        };
        let mut told = Told::default();
        {
            let mut collection = self.lock_collection();
            if collection.dimension_mut(dimension).is_none() {
                return false;
            }
            self.redescribe(&host, &mut collection, dimension, &mut told, change);
        }
        told.tell(self, &*hosts.hooks);
        true
    }

    fn redescribe(
        &self,
        host: &Host,
        collection: &mut ChartCollection,
        dimension: &Arc<Dimension>,
        told: &mut Told,
        change: impl FnOnce(&mut DimensionInfo),
    ) {
        let before = dimension.info.load_full();
        let mut info = DimensionInfo::clone(&before);
        change(&mut info);
        if info.divisor == 0 {
            info.divisor = 1;
        }
        if info == *before {
            return;
        }
        if info.float != before.float
            && let Some(state) = collection.dimension_mut(dimension)
        {
            state.lane.change_type(info.float);
        }
        if info.algorithm != before.algorithm
            && let Some(state) = collection.dimension_mut(dimension)
        {
            // what it carries means something else now, so the next sample is a first one
            state.counter = 0;
            state.last_calculated = 0.0;
        }
        let calculates_alike = info.algorithm == before.algorithm
            && info.multiplier == before.multiplier
            && info.divisor == before.divisor;
        let hidden = info.hidden;
        dimension.info.store(Arc::new(info));

        if !calculates_alike {
            self.set_flags(ChartFlags::SYNC_CLOCK);
            self.compare_dimensions(collection);
        }
        dimension.update_flags(
            if hidden {
                DimensionFlags::META_HIDDEN | DimensionFlags::METADATA_UPDATE
            } else {
                DimensionFlags::METADATA_UPDATE
            },
            DimensionFlags::META_HIDDEN,
        );
        self.version.fetch_add(1, Ordering::Relaxed);
        host.set_flags(HostFlags::METADATA_UPDATE);
        told.dimensions.push(dimension.clone());
    }

    /// Whether the dimensions can be added to each other. `rrdset_update_heterogeneous_flag()` in C.
    fn compare_dimensions(&self, collection: &ChartCollection) {
        let mut infos = collection.dimensions.iter().map(|d| d.dimension.info());
        let first = infos.next();
        let alike = first.is_none_or(|first| infos.all(|info| is_alike(&first, &info)));
        if alike {
            self.clear_flags(ChartFlags::HETEROGENEOUS);
        } else {
            self.set_flags(ChartFlags::HETEROGENEOUS);
        }
    }

    /// Changes the labels in one step for readers. Returns whether anything changed; subsystems learn of it.
    /// `change` may run more than once when others change the labels too.
    pub fn change_labels(self: &Arc<Self>, change: impl Fn(&mut Labels)) -> bool {
        let changed = super::change_labels(&self.labels, change);
        if changed && let Some(host) = self.host.upgrade() {
            self.described(&host, true);
            if let Some(hosts) = host.hosts.upgrade() {
                hosts.hooks.chart_changed(self);
            }
        }
        changed
    }
}

fn is_alike(a: &DimensionInfo, b: &DimensionInfo) -> bool {
    a.algorithm == b.algorithm
        && a.multiplier.unsigned_abs() == b.multiplier.unsigned_abs()
        && a.divisor.unsigned_abs() == b.divisor.unsigned_abs()
}

impl Host {
    /// Call it with the collection of the chart locked. True when the name changed.
    fn rename_chart(&self, chart: &Arc<Chart>, wanted: &str) -> bool {
        let pick = |charts: &crate::host::Charts, current: &str| {
            let is_taken = |name: &str| charts.by_name.contains_key(name);
            name::pick(&chart.type_id, &chart.id, wanted, current, is_taken)
        };
        let mut info = ChartInfo::clone(&chart.info());
        // Definitions repeat, and seldom change the name.
        if pick(&self.charts.read(), &info.name).is_none() {
            return false;
        }
        let mut charts = self.charts.write();
        let Some(name) = pick(&charts, &info.name) else {
            return false;
        };
        let name = Text::new(&name);
        charts.by_name.shift_remove(&info.name);
        charts.by_name.insert(name.clone(), chart.clone());
        info.name = name;
        chart.info.store(Arc::new(info));
        drop(charts);
        // Exporters and parents select by name.
        chart.clear_flags(
            ChartFlags::EXPORTING_SEND
                | ChartFlags::EXPORTING_IGNORE
                | ChartFlags::UPSTREAM_SEND
                | ChartFlags::UPSTREAM_IGNORE,
        );
        true
    }
}

/// Charts take their turns in the order they are made, as in C: who writes a few charts sees the higher tiers of the
/// first ones soon.
fn next_modulo() -> u16 {
    static CHARTS: AtomicUsize = AtomicUsize::new(0);
    let made = CHARTS.fetch_add(1, Ordering::Relaxed);
    u16::try_from(made % usize::from(u16::MAX)).unwrap_or_default()
}
