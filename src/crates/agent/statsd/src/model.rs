// SPDX-License-Identifier: GPL-3.0-or-later
//! Applies the charts of a flush to a host of the data model.

use std::{collections::HashMap, sync::Arc};

use nd_base::{DbMode, Seconds};
use nd_model::{
    Chart, ChartFlags, Dimension, Host,
    collect::{Now, Timing},
};

use crate::chart::{ChartDef, ChartUpdate, DimensionDef, Flush};

/// The longest round robin of a memory engine: a year of seconds.
const ENTRIES_MAX: u32 = 86_400 * 365;
const ENTRIES_MIN: u32 = 5;
/// Mode `ram` fills whole memory pages.
const ENTRIES_PER_PAGE: u32 = 1024;

struct Known {
    /// The definition that was applied: a new one is another allocation.
    def: Arc<ChartDef>,
    chart: Arc<Chart>,
    /// In the order of the definition.
    dimensions: Vec<Arc<Dimension>>,
}

/// The charts of StatsD in one host.
pub struct HostCharts {
    host: Arc<Host>,
    /// Those that are collected, by the id of their definition.
    charts: HashMap<String, Known>,
}

impl HostCharts {
    pub fn new(host: Arc<Host>) -> Self {
        Self {
            host,
            charts: HashMap::new(),
        }
    }

    /// Collects what a flush returned: `now` stamps the samples.
    pub fn apply(&mut self, flush: &Flush, now: Now) {
        for update in &flush.charts {
            self.collect(update, now);
        }
        let today = seconds(now);
        for id in &flush.obsolete {
            let known = self.charts.remove(id);
            let chart = known.map(|known| known.chart);
            if let Some(chart) = chart.or_else(|| self.host.chart_by_id(id)) {
                chart.set_obsolete(today);
            }
        }
    }

    fn collect(&mut self, update: &ChartUpdate, now: Now) {
        let id = &update.chart.id;
        // the second time when the model removed what we knew
        for _ in 0..2 {
            let is_current = self.charts.get(id).is_some_and(|known| {
                Arc::ptr_eq(&known.def, &update.chart)
                    && !known.chart.flags().contains(ChartFlags::REMOVED)
            });
            if !is_current {
                let Some(known) = define(&self.host, &update.chart, seconds(now)) else {
                    return;
                };
                self.charts.insert(id.clone(), known);
            }
            if self
                .charts
                .get(id)
                .is_some_and(|known| known.store(&update.values, now))
            {
                return;
            }
            self.charts.remove(id);
        }
    }
}

impl Known {
    /// False when the model does not have the chart or a dimension any more.
    fn store(&self, values: &[Option<i64>], now: Now) -> bool {
        let Ok(mut update) = self.chart.begin_update(now) else {
            return false;
        };
        for (dimension, value) in self.dimensions.iter().zip(values) {
            if let Some(value) = *value
                && update.set(dimension, value).is_err()
            {
                return false;
            }
        }
        update.finish(Timing::Now);
        true
    }
}

fn seconds(now: Now) -> Seconds {
    Seconds::try_from(now.wall / 1_000_000).unwrap_or(Seconds::MAX)
}

/// Without `type.` at its start.
fn without_type<'a>(text: &'a str, type_id: &str) -> &'a str {
    text.strip_prefix(type_id)
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(text)
}

/// Creates the chart or brings it up to date, with all its dimensions. None when the host takes no charts.
fn define(host: &Arc<Host>, def: &Arc<ChartDef>, now: Seconds) -> Option<Known> {
    let chart = host
        .define_chart(
            &nd_model::ChartSpec {
                type_id: &def.type_id,
                id: without_type(&def.id, &def.type_id),
                // a name that only repeats the id would be kept as one of its own, and shown so after a restart
                name: if def.name == def.id {
                    ""
                } else {
                    without_type(&def.name, &def.type_id)
                },
                title: &def.title,
                units: &def.units,
                family: &def.family,
                context: &def.context,
                plugin: def.plugin(),
                module: &def.module,
                priority: i32::try_from(def.priority).unwrap_or(if def.priority < 0 {
                    i32::MIN
                } else {
                    i32::MAX
                }),
                update_every: def.update_every,
                chart_type: def.chart_type,
                obsolete: false,
                hidden: def.hidden,
                store_first: def.store_first,
            },
            now,
        )
        .inspect_err(|error| tracing::debug!("STATSD: cannot create chart {}: {error}", def.id))
        .ok()?;
    if let Some(history) = def.history {
        set_history(&chart, history);
    }
    let dimensions = def
        .dimensions
        .iter()
        .map(|dimension| define_dimension(&chart, dimension, now))
        .collect::<Option<_>>()?;
    Some(Known {
        def: def.clone(),
        chart,
        dimensions,
    })
}

/// The `history` of an application, for a memory engine and only before the first dimension, as C.
fn set_history(chart: &Chart, history: u32) {
    let entries = history.clamp(ENTRIES_MIN, ENTRIES_MAX);
    let entries = match chart.mode {
        DbMode::Alloc => entries,
        DbMode::Ram => entries.next_multiple_of(ENTRIES_PER_PAGE),
        DbMode::None | DbMode::DbEngine => return,
    };
    let mut collection = chart.lock_collection();
    if collection.dimensions().is_empty() {
        collection.entries = entries;
    }
}

fn define_dimension(
    chart: &Arc<Chart>,
    def: &DimensionDef,
    now: Seconds,
) -> Option<Arc<Dimension>> {
    // without a name of its own a new dimension keeps its id as it is, a name that was given is cleaned
    let is_new = chart.dimension(&def.id).is_none();
    let name = if is_new && def.name == def.id {
        ""
    } else {
        &def.name
    };
    chart
        .define_dimension(
            &nd_model::DimensionSpec {
                id: &def.id,
                name,
                algorithm: def.algorithm,
                multiplier: def.multiplier,
                divisor: def.divisor,
                hidden: def.hidden,
                ignore_resets: def.ignore_resets,
                float: false,
                obsolete: false,
            },
            now,
        )
        .inspect_err(|error| {
            tracing::debug!("STATSD: cannot create dimension {}: {error}", def.id);
        })
        .ok()
}

#[cfg(test)]
mod tests {
    use nd_base::Algorithm;
    use nd_memdb::{MemTier, MemoryMode};
    use nd_model::{Backfill, DimensionFlags, HostSpec, HostTier, Hosts, Settings};
    use nd_storage::Priority;
    use nd_system_info::SystemInfo;

    use super::*;
    use crate::{Apps, Gaps, Options, Statsd};

    const T0: Seconds = 1_700_000_000;
    const NAN: f64 = f64::NAN;

    fn localhost() -> (Arc<Hosts>, Arc<Host>) {
        let hosts = Hosts::new(
            Settings {
                gap_when_lost: 3,
                backfill: Backfill::New,
                cleanup_obsolete_charts_after: 100,
                cleanup_orphan_hosts_after: 200,
                cleanup_ephemeral_hosts_after: 0,
            },
            Arc::new(()),
        );
        let engine = Arc::new(MemTier::new(MemoryMode::Alloc, 3600, 1));
        let spec = HostSpec {
            machine_guid: "11111111-1111-1111-1111-111111111111",
            hostname: "here",
            registry_hostname: "",
            os: "linux",
            timezone: "UTC",
            abbreviated_timezone: "UTC",
            utc_offset: 0,
            program_name: "netdata",
            program_version: "v2",
            update_every: 1,
            ephemeral: false,
            system: Arc::new(SystemInfo::default()),
            mode: DbMode::Alloc,
            history: 3600,
            tiers: Box::new([HostTier {
                engine,
                grouping: 1,
            }]),
        };
        let host = hosts.define_localhost(&spec, T0).unwrap();
        (hosts, host)
    }

    /// A server, a model, and a second of traffic at a time.
    struct Daemon {
        statsd: Statsd,
        charts: HostCharts,
        host: Arc<Host>,
        hosts: Arc<Hosts>,
    }

    impl Daemon {
        fn new(options: Options, apps: Apps) -> Self {
            let (hosts, host) = localhost();
            let options = Options {
                internal_charts: false,
                ..options
            };
            Self {
                statsd: Statsd::new(options, apps),
                charts: HostCharts::new(host.clone()),
                host,
                hosts,
            }
        }
        /// The traffic of the second `T0 + at`, and its flush.
        fn second(&mut self, at: Seconds, traffic: &str) -> Flush {
            self.statsd.process(traffic.as_bytes(), T0 + at);
            let flush = self.statsd.flush(T0 + at);
            let wall = (T0 + at).cast_unsigned() * 1_000_000;
            self.charts.apply(
                &flush,
                Now {
                    wall,
                    since_boot: T0 + at,
                },
            );
            flush
        }
        fn chart(&self, id: &str) -> Arc<Chart> {
            self.host.chart_by_id(id).unwrap()
        }
        /// The points of tier 0 from `T0` to `T0 + until`; NaN is a gap.
        fn points(&self, chart: &str, dimension: &str, until: Seconds) -> Vec<f64> {
            let dimension = self.chart(chart).dimension(dimension).unwrap();
            let metric = &dimension.metrics[0];
            let mut cursor = metric.query(T0, T0 + until, Priority::Synchronous);
            let mut points = Vec::new();
            while let Some(point) = cursor.next() {
                if (T0..=T0 + until).contains(&point.end_time) {
                    points.push(point.sum);
                }
            }
            points
        }
    }

    fn assert_points(got: &[f64], expected: &[f64]) {
        assert_eq!(got.len(), expected.len(), "{got:?}");
        for (a, b) in got.iter().zip(expected) {
            // samples are packed, and lose the last digits
            let same = (a - b).abs() < 1e-9 || a.is_nan() && b.is_nan();
            assert!(same, "{got:?} is not {expected:?}");
        }
    }

    #[test]
    fn private_charts_are_collected_from_their_first_sample() {
        let mut d = Daemon::new(Options::default(), Apps::default());
        d.second(0, "a.temp:2.5|g\na.hits:3|c\na.time:4|ms\na.time:8|ms");
        d.second(1, "a.temp:4|g\na.hits:5|c");
        d.second(2, "");

        assert_points(
            &d.points("statsd_a.temp_gauge", "gauge", 2),
            &[2.5, 4.0, 4.0],
        );
        // a counter is a rate, and its first sample counts from zero
        assert_points(
            &d.points("statsd_a.hits_counter", "counter", 2),
            &[3.0, 5.0, 0.0],
        );
        assert_points(&d.points("statsd_a.time_timer", "max", 2), &[8.0, 0.0, 0.0]);
        assert_points(
            &d.points("statsd_a.time_timer", "average", 2),
            &[6.0, 0.0, 0.0],
        );

        let chart = d.chart("statsd_a.temp_gauge");
        let info = chart.info().clone();
        assert_eq!(&*info.name, "statsd_a.temp_gauge");
        assert_eq!(&*chart.name_part, "");
        assert_eq!(&*info.title, "statsd private chart for gauge a.temp");
        assert_eq!(&*info.context, "statsd_a.temp_gauge");
        assert_eq!(
            (&*info.plugin, &*info.module),
            ("statsd.plugin", "private_chart")
        );
        assert_eq!((&*info.units, &*info.family), ("value", "gauges"));
        assert_eq!(info.priority, 90000);
        assert!(chart.flags().contains(ChartFlags::STORE_FIRST));
        let dimension = chart.dimension("gauge").unwrap();
        assert_eq!(&*dimension.info().name, "gauge");
        assert_eq!(dimension.info().divisor, 1000);
    }

    #[test]
    fn silent_metrics_leave_gaps() {
        let options = Options {
            gaps: Gaps {
                gauges: true,
                ..Gaps::default()
            },
            ..Options::default()
        };
        let mut d = Daemon::new(options, Apps::default());
        d.second(0, "g:1|g");
        d.second(1, "g:2|g");
        for at in 2..5 {
            d.second(at, "");
        }
        d.second(5, "g:6|g");
        assert_points(
            &d.points("statsd_g.gauge", "gauge", 5),
            &[1.0, 2.0, NAN, NAN, NAN, 6.0],
        );
    }

    #[test]
    fn a_changed_definition_reaches_the_model() {
        let mut d = Daemon::new(Options::default(), Apps::default());
        d.second(0, "seen:red|d");
        let first = d.second(1, "seen:red|d");
        assert_eq!(d.chart("statsd_seen.dictionary").dimensions().len(), 1);
        d.second(2, "seen:blue|d|#units:colors,family:paint");
        let chart = d.chart("statsd_seen.dictionary");
        assert_eq!(chart.dimensions().len(), 2);
        let info = chart.info().clone();
        assert_eq!((&*info.units, &*info.family), ("colors", "paint"));
        assert_points(
            &d.points("statsd_seen.dictionary", "red", 2),
            &[1.0, 1.0, 0.0],
        );
        assert_eq!(
            d.points("statsd_seen.dictionary", "blue", 2).last(),
            Some(&1.0)
        );
        // the same definition again is not applied again
        let second = d.second(3, "");
        let third = d.second(4, "");
        assert!(Arc::ptr_eq(&second.charts[0].chart, &third.charts[0].chart));
        assert!(!Arc::ptr_eq(&first.charts[0].chart, &third.charts[0].chart));
    }

    #[test]
    fn obsolete_and_removed_charts_come_back() {
        let options = Options {
            obsolete_after: 2,
            ..Options::default()
        };
        let mut d = Daemon::new(options, Apps::default());
        d.second(0, "a:1|g");
        for at in 1..=3 {
            d.second(at, "");
        }
        let chart = d.chart("statsd_a.gauge");
        assert!(chart.flags().contains(ChartFlags::OBSOLETE));
        d.second(5, "a:7|g");
        assert!(!chart.flags().contains(ChartFlags::OBSOLETE));
        assert_eq!(d.points("statsd_a.gauge", "gauge", 5).last(), Some(&7.0));

        assert!(chart.remove());
        d.second(6, "a:8|g");
        let again = d.chart("statsd_a.gauge");
        assert!(!Arc::ptr_eq(&chart, &again));
        assert_points(&d.points("statsd_a.gauge", "gauge", 6)[6..], &[8.0]);

        // a dimension that somebody else removed
        again.set_dimension_obsolete(&again.dimension("gauge").unwrap());
        assert_eq!(d.hosts.clean_up(4_000_000_000).dimensions, 1);
        d.second(7, "a:9|g");
        assert_eq!(d.points("statsd_a.gauge", "gauge", 7).last(), Some(&9.0));
    }

    fn apps(conf: &str) -> Apps {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("statsd.d")).unwrap();
        std::fs::write(dir.path().join("statsd.d/app.conf"), conf).unwrap();
        Apps::load(dir.path(), &dir.path().join("none"))
    }

    const APP: &str = "\
[app]
    name = shop
    metrics = shop.*
    history = 7
[orders]
    name = sales
    title = Orders
    family = front
    context = shop.orders
    units = orders/s
    priority = 100
    type = stacked
    dimension = shop.orders 'New Orders' last 1 1
    dimension = shop.stock stock last 1 1 'hidden noreset'
[money]
    name = sales
    dimension = shop.money money
";

    #[test]
    fn application_charts() {
        let mut d = Daemon::new(Options::default(), apps(APP));
        for at in 0..10 {
            d.second(at, &format!("shop.orders:{}|c\nshop.money:5|g", at + 1));
        }
        let orders = d.chart("shop.orders");
        let info = orders.info().clone();
        assert_eq!((&*info.title, &*info.context), ("Orders", "shop.orders"));
        assert_eq!(
            (&*info.family, &*info.units, info.priority),
            ("front", "orders/s", 100)
        );
        // two charts cannot have one name: the model gives the one that came second its id
        let money = d.chart("shop.money");
        let mut names = [info.name.to_string(), money.info().name.to_string()];
        names.sort();
        assert!(
            names[0] != names[1] && names.contains(&"shop.sales".to_string()),
            "{names:?}"
        );

        let new = orders.dimension("shop.orders").unwrap();
        assert_eq!(&*new.info().name, "New Orders");
        assert_eq!(new.info().algorithm, Algorithm::Incremental);
        let stock = orders.dimension("shop.stock").unwrap();
        assert!(stock.info().hidden && stock.info().ignore_resets);
        assert!(stock.flags().contains(DimensionFlags::META_HIDDEN));

        // `history = 7`: only that many points stay
        assert_eq!(orders.lock_collection().entries, 7);
        assert_points(
            &d.points("shop.orders", "shop.orders", 9)[3..],
            &[4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0],
        );
        let kept = new.metrics[0].retention().unwrap();
        // as C, the retention of a full ring starts one interval before its oldest sample
        assert_eq!((kept.first - T0, kept.last - T0), (2, 9));
        // a metric that never came is a gap
        assert!(
            d.points("shop.orders", "shop.stock", 9)
                .iter()
                .all(|v| v.is_nan())
        );
    }
}
