// SPDX-License-Identifier: GPL-3.0-or-later
//! [`Sink`] over a host of the data model.
//!
//! The model cleans titles, units, families, contexts and names; labels are cleaned here, ids are kept. A chart sink keeps the
//! handles of its dimensions by position, so an update needs no lookup and no memory.

use std::sync::Arc;

use nd_base::Seconds;
use nd_model::{
    Chart, ChartFlags, Dimension, Host, LabelSource, Labels,
    collect::{Now, Timing},
};

use crate::{ChartSink, ChartSpec, DimensionSpec, Gone, Label, Reading, Sink, Stored};

type ReadNow = Arc<dyn Fn() -> Now + Send + Sync>;

/// The sink of the collectors of one host.
pub struct HostSink {
    host: Arc<Host>,
    now: ReadNow,
}

impl HostSink {
    pub fn new(host: Arc<Host>) -> Self {
        Self::with_clock(host, Now::read)
    }
    /// With clocks of the caller: they stamp the samples.
    pub fn with_clock(host: Arc<Host>, now: impl Fn() -> Now + Send + Sync + 'static) -> Self {
        Self {
            host,
            now: Arc::new(now),
        }
    }
}

fn seconds(now: Now) -> Seconds {
    Seconds::try_from(now.wall / 1_000_000).unwrap_or(Seconds::MAX)
}

/// None, and then updates say [`Gone`], when the host takes no charts or an id is empty.
fn define(host: &Arc<Host>, spec: &ChartSpec<'_>, now: Now) -> Option<Arc<Chart>> {
    let chart = host.define_chart(
        &nd_model::ChartSpec {
            type_id: spec.type_id,
            id: spec.id,
            name: spec.name,
            title: spec.title,
            units: spec.units,
            family: spec.family,
            context: spec.context,
            plugin: spec.plugin,
            module: spec.module,
            priority: spec.priority,
            update_every: spec.update_every,
            chart_type: spec.kind,
            ..nd_model::ChartSpec::default()
        },
        seconds(now),
    );
    match chart {
        Ok(chart) => {
            set_labels(&chart, spec.labels);
            Some(chart)
        }
        Err(error) => {
            let (type_id, id) = (spec.type_id, spec.id);
            tracing::debug!("cannot create the chart {type_id}.{id}: {error}");
            None
        }
    }
}

/// The labels of the module replace those of before; those of the model itself stay.
fn set_labels(chart: &Arc<Chart>, labels: &[Label]) {
    chart.change_labels(|known| {
        let mut new = Labels::default();
        for label in labels {
            let source = if label.kubernetes {
                LabelSource::K8S
            } else {
                LabelSource::AUTO
            };
            new.add(&label.name, &label.value, source);
        }
        known.replace_all(&new);
    });
}

impl Sink for HostSink {
    fn chart(&self, spec: &ChartSpec<'_>) -> Box<dyn ChartSink> {
        Box::new(ModelChart {
            chart: define(&self.host, spec, (self.now)()),
            host: self.host.clone(),
            now: self.now.clone(),
            dimensions: Vec::new(),
        })
    }
    fn host_variable(&self, name: &str, value: f64) {
        self.host.set_variable(name, value);
    }
}

struct ModelChart {
    host: Arc<Host>,
    now: ReadNow,
    /// None once nothing can be collected: the collector creates the chart again.
    chart: Option<Arc<Chart>>,
    /// By position.
    dimensions: Vec<Arc<Dimension>>,
}

impl ModelChart {
    /// None, and the chart is given up, when the model refuses the dimension.
    fn define_dimension(
        &mut self,
        id: &str,
        name: &str,
        spec: &DimensionSpec<'_>,
    ) -> Option<Arc<Dimension>> {
        let defined = self.chart.as_ref()?.define_dimension(
            &nd_model::DimensionSpec {
                id,
                name,
                algorithm: spec.algorithm,
                multiplier: spec.multiplier,
                divisor: spec.divisor,
                hidden: spec.hidden,
                ..nd_model::DimensionSpec::default()
            },
            seconds((self.now)()),
        );
        defined
            .inspect_err(|error| {
                tracing::debug!("cannot create the dimension {id}: {error}");
                self.chart = None;
            })
            .ok()
    }
}

impl ChartSink for ModelChart {
    fn describe(&mut self, spec: &ChartSpec<'_>) {
        let Some(chart) = &self.chart else { return };
        // defining a removed chart would make a new one, without our dimensions
        if !chart.flags().contains(ChartFlags::REMOVED) {
            let defined = define(&self.host, spec, (self.now)());
            if defined.is_some_and(|defined| Arc::ptr_eq(&defined, chart)) {
                return;
            }
        }
        self.chart = None;
    }

    fn add_dimension(&mut self, spec: &DimensionSpec<'_>) {
        if let Some(dimension) = self.define_dimension(spec.id, spec.name, spec) {
            self.dimensions.push(dimension);
        }
    }

    fn describe_dimension(&mut self, position: usize, spec: &DimensionSpec<'_>) {
        let Some(known) = self.dimensions.get(position) else {
            return;
        };
        let id = known.id.clone();
        // an empty name keeps the one before
        let name = if spec.name.is_empty() {
            &*id
        } else {
            spec.name
        };
        if let Some(dimension) = self.define_dimension(&id, name, spec)
            && let Some(slot) = self.dimensions.get_mut(position)
        {
            *slot = dimension;
        }
    }

    fn retain_dimensions(&mut self, keep: &[bool]) {
        let mut keep = keep.iter();
        self.dimensions.retain(|dimension| {
            let stays = keep.next() != Some(&false);
            if !stays && let Some(chart) = &self.chart {
                chart.set_dimension_obsolete(dimension);
            }
            stays
        });
    }

    fn set_variable(&mut self, name: &str, value: f64) {
        if let Some(chart) = &self.chart
            && chart.variables.set(name, value)
        {
            chart.set_flags(ChartFlags::UPSTREAM_SEND_VARIABLES);
        }
    }

    fn update(&mut self, values: &[Option<i64>]) -> Result<(), Gone> {
        let chart = self.chart.as_ref().ok_or(Gone)?;
        let mut update = chart.begin_update((self.now)()).map_err(|_| Gone)?;
        for (dimension, value) in self.dimensions.iter().zip(values) {
            if let Some(value) = *value {
                update.set(dimension, value).map_err(|_| Gone)?;
            }
        }
        // false when the clock went back: then the model ignores the samples
        update.finish(Timing::Now);
        Ok(())
    }

    fn restart_rates(&mut self) {
        if let Some(chart) = &self.chart {
            chart.lock_collection().restart_rates = true;
        }
    }

    fn reading(&self, position: usize) -> Reading {
        let found = self.dimensions.get(position);
        found.map_or(Reading::NONE, |dimension| {
            Reading::new(Arc::new(LastStored(dimension.clone())))
        })
    }

    fn obsolete(self: Box<Self>) {
        if let Some(chart) = &self.chart {
            chart.set_obsolete(seconds((self.now)()));
        }
    }
}

struct LastStored(Arc<Dimension>);

impl Stored for LastStored {
    fn stored(&self) -> f64 {
        self.0.latest.stored()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use nd_base::{Algorithm, ChartType, DbMode};
    use nd_memdb::{MemTier, MemoryMode};
    use nd_model::{ChartFlags, DimensionFlags, HostSpec, HostTier, Hosts, Settings};
    use nd_storage::Priority;
    use nd_system_info::SystemInfo;

    use super::*;

    /// A whole second: the point that ends at a second is then exactly the sample of that second.
    const T0: Seconds = 1_700_000_000;

    fn localhost() -> (Arc<Hosts>, Arc<Host>) {
        let hosts = Hosts::new(Settings::default(), Arc::new(()));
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

    /// A sink whose clock is at the second that the test says.
    struct Fixture {
        hosts: Arc<Hosts>,
        host: Arc<Host>,
        sink: HostSink,
        second: Arc<AtomicU64>,
    }

    fn fixture() -> Fixture {
        let (hosts, host) = localhost();
        let second = Arc::new(AtomicU64::new(T0.cast_unsigned()));
        let clock = second.clone();
        let sink = HostSink::with_clock(host.clone(), move || {
            let second = clock.load(Relaxed);
            Now {
                wall: second * 1_000_000,
                since_boot: second.cast_signed(),
            }
        });
        Fixture {
            hosts,
            host,
            sink,
            second,
        }
    }

    impl Fixture {
        fn at(&self, offset: Seconds) {
            self.second.store((T0 + offset).cast_unsigned(), Relaxed);
        }
        fn chart(&self, id: &str) -> Arc<Chart> {
            self.host.chart_by_id(id).unwrap()
        }
        /// The points of tier 0 after `T0` up to `T0 + until`; NaN is a gap.
        fn points(&self, chart: &str, dimension: &str, until: Seconds) -> Vec<(Seconds, f64)> {
            let dimension = self.chart(chart).dimension(dimension).unwrap();
            let metric = &dimension.metrics[0];
            let mut cursor = metric.query(T0 + 1, T0 + until, Priority::Synchronous);
            let mut points = Vec::new();
            while let Some(point) = cursor.next() {
                if point.end_time > T0 && point.end_time <= T0 + until {
                    points.push((point.end_time - T0, point.sum));
                }
            }
            points
        }
    }

    fn assert_points(got: &[(Seconds, f64)], expected: &[(Seconds, f64)]) {
        assert_eq!(got.len(), expected.len(), "{got:?}");
        for (got, expected) in got.iter().zip(expected) {
            // samples are packed, and lose the last digits
            let same = got.0 == expected.0
                && ((got.1 - expected.1).abs() < 1e-9 || got.1.is_nan() && expected.1.is_nan());
            assert!(same, "{got:?} is not {expected:?}");
        }
    }

    fn chart_spec<'a>(id: &'a str, labels: &'a [Label]) -> ChartSpec<'a> {
        ChartSpec {
            type_id: "test",
            id,
            name: "",
            context: "test.context",
            family: "family",
            title: "Title",
            units: "units",
            plugin: "plugin",
            module: "module",
            priority: 10,
            kind: ChartType::Line,
            update_every: 1,
            labels,
        }
    }

    fn dimension_spec(id: &str, algorithm: Algorithm) -> DimensionSpec<'_> {
        DimensionSpec {
            id,
            name: "",
            algorithm,
            multiplier: 1,
            divisor: 1,
            hidden: false,
        }
    }

    const NAN: f64 = f64::NAN;

    #[test]
    fn samples_come_back_with_gaps_rates_and_factors() {
        let f = fixture();
        let mut chart = f.sink.chart(&chart_spec("values", &[]));
        chart.add_dimension(&dimension_spec("gauge", Algorithm::Absolute));
        chart.add_dimension(&dimension_spec("rate", Algorithm::Incremental));
        chart.add_dimension(&DimensionSpec {
            multiplier: -8,
            divisor: 1000,
            ..dimension_spec("scaled", Algorithm::Absolute)
        });
        let reading = chart.reading(0);
        assert!(reading.get().is_nan());
        assert!(chart.reading(3).is_none());

        let samples = [
            [Some(10), Some(1000), Some(1000)],
            [Some(11), Some(1100), Some(2000)],
            [Some(12), Some(1300), Some(3000)],
            [None, None, Some(4000)],
            [Some(14), Some(2000), Some(5000)],
            [Some(15), Some(2500), Some(6000)],
        ];
        for (at, values) in (0..).zip(samples) {
            f.at(at);
            chart.update(&values).unwrap();
        }

        // the first update only starts the chart
        assert_points(
            &f.points("test.values", "gauge", 5),
            &[(1, 11.0), (2, 12.0), (3, NAN), (4, 14.0), (5, 15.0)],
        );
        // after a gap the model puts the whole increase into one point
        assert_points(
            &f.points("test.values", "rate", 5),
            &[(1, 100.0), (2, 200.0), (3, NAN), (4, 700.0), (5, 500.0)],
        );
        assert_points(
            &f.points("test.values", "scaled", 5),
            &[(1, -16.0), (2, -24.0), (3, -32.0), (4, -40.0), (5, -48.0)],
        );
        assert_eq!(reading.get(), 15.0);

        f.at(6);
        chart.update(&[None, Some(2600), None]).unwrap();
        assert!(reading.get().is_nan());
    }

    /// A collector does not run while the machine sleeps: its next sample is far from the last one.
    #[test]
    fn a_sleep_of_the_machine_is_a_gap_and_no_spike() {
        let f = fixture();
        let mut chart = f.sink.chart(&chart_spec("slept", &[]));
        chart.add_dimension(&dimension_spec("rate", Algorithm::Incremental));
        // 600 s asleep, in which the counter grew as in one second awake
        for (at, value) in [(0, 0), (1, 100), (2, 200), (602, 300), (603, 400)] {
            f.at(at);
            chart.update(&[Some(value)]).unwrap();
        }

        let points = f.points("test.slept", "rate", 603);
        let (before, rest) = points.split_at(2);
        assert_points(before, &[(1, 100.0), (2, 100.0)]);
        let (asleep, after) = rest.split_at(rest.len() - 2);
        assert!(asleep.iter().all(|point| point.1.is_nan()), "{asleep:?}");
        // the first point after the wake is the mean over the whole time
        assert_eq!(after[0].0, 602);
        assert!((after[0].1 - 100.0 / 600.0).abs() < 1e-3, "{after:?}");
        assert_points(&after[1..], &[(603, 100.0)]);
    }

    #[test]
    fn counters_start_again() {
        let f = fixture();
        let mut chart = f.sink.chart(&chart_spec("restart", &[]));
        chart.add_dimension(&dimension_spec("gauge", Algorithm::Absolute));
        chart.add_dimension(&dimension_spec("rate", Algorithm::Incremental));
        for (at, value) in [(0, 100), (1, 200)] {
            f.at(at);
            chart.update(&[Some(value), Some(value)]).unwrap();
        }
        chart.restart_rates();
        for (at, value) in [(2, 7_000_000), (3, 7_000_050)] {
            f.at(at);
            chart.update(&[Some(value), Some(value)]).unwrap();
        }
        assert_points(
            &f.points("test.restart", "rate", 3),
            &[(1, 100.0), (2, NAN), (3, 50.0)],
        );
        assert_points(
            &f.points("test.restart", "gauge", 3),
            &[(1, 200.0), (2, 7_000_000.0), (3, 7_000_050.0)],
        );
    }

    #[test]
    fn texts_are_cleaned_and_variables_set() {
        let f = fixture();
        let label = |name: &str, value: &str, kubernetes| Label {
            name: name.into(),
            value: value.into(),
            kubernetes,
        };
        let labels = [
            label("a label", "x=\"1\"", false),
            label("pod", "web", true),
        ];
        let spec = ChartSpec {
            title: "A \"title\"\nof two lines",
            name: "the name",
            family: "",
            context: "",
            ..chart_spec("an id", &labels)
        };
        let mut chart = f.sink.chart(&spec);
        chart.add_dimension(&DimensionSpec {
            name: "a \"name\"",
            hidden: true,
            ..dimension_spec("first", Algorithm::Absolute)
        });
        chart.set_variable("The Max", 5.0);
        f.sink.host_variable("cpus", 8.0);

        let model = f.chart("test.an id");
        let info = model.info().clone();
        assert_eq!(&*info.name, "test.the_name");
        assert_eq!(&*info.title, "A 'title' of two lines");
        assert_eq!(&*info.family, "test");
        assert_eq!(&*info.context, "test.an id");
        assert_eq!((&*info.plugin, &*info.module), ("plugin", "module"));
        let known = model.labels();
        assert_eq!(known.get("a_label").map(|v| &**v), Some("x:_1_"));
        assert_eq!(known.get("pod").map(|v| &**v), Some("web"));
        assert_eq!(known.get("_collect_plugin").map(|v| &**v), Some("plugin"));
        let source = |name| known.iter().find(|l| &*l.name == name).unwrap().source;
        assert_eq!(source("pod"), LabelSource::K8S);
        assert_eq!(source("a_label"), LabelSource::AUTO);
        let dimension = model.dimension("first").unwrap();
        assert_eq!(&*dimension.info().name, "a 'name'");
        assert!(dimension.flags().contains(DimensionFlags::META_HIDDEN));
        assert_eq!(model.variables.get("The_Max"), Some(5.0));
        assert!(model.flags().contains(ChartFlags::UPSTREAM_SEND_VARIABLES));
        assert_eq!(f.host.variables.get("cpus"), Some(8.0));

        // described again: the labels of the module are replaced, those of the model stay
        let labels = [label("device", "eth0", false)];
        chart.describe(&ChartSpec {
            title: "Other",
            priority: 20,
            update_every: 0,
            labels: &labels,
            ..spec
        });
        let info = model.info().clone();
        assert_eq!((&*info.title, info.priority), ("Other", 20));
        let known = model.labels();
        assert_eq!(known.get("pod"), None);
        assert_eq!(known.get("device").map(|v| &**v), Some("eth0"));
        assert!(known.get("_collect_module").is_some());

        chart.describe_dimension(0, &dimension_spec("first", Algorithm::Incremental));
        let info = dimension.info().clone();
        assert_eq!(&*info.name, "first");
        assert_eq!(info.algorithm, Algorithm::Incremental);
        assert!(!info.hidden);
    }

    #[test]
    fn retirement_and_revival() {
        let f = fixture();
        let spec = chart_spec("life", &[]);
        let create = || {
            let mut chart = f.sink.chart(&spec);
            chart.add_dimension(&dimension_spec("a", Algorithm::Absolute));
            chart.add_dimension(&dimension_spec("b", Algorithm::Absolute));
            chart
        };
        let mut chart = create();
        for at in 0..3 {
            f.at(at);
            chart.update(&[Some(at), Some(at)]).unwrap();
        }
        let model = f.chart("test.life");
        let b = model.dimension("b").unwrap();
        chart.retain_dimensions(&[true, false]);
        assert!(b.flags().contains(DimensionFlags::OBSOLETE));
        f.at(3);
        chart.update(&[Some(3)]).unwrap();
        assert!(b.flags().contains(DimensionFlags::OBSOLETE));

        chart.add_dimension(&dimension_spec("b", Algorithm::Absolute));
        assert!(!b.flags().contains(DimensionFlags::OBSOLETE));
        f.at(4);
        chart.update(&[Some(4), Some(4)]).unwrap();
        // the history goes on in the same metric
        assert_points(
            &f.points("test.life", "b", 4),
            &[(1, 1.0), (2, 2.0), (3, NAN), (4, 4.0)],
        );

        chart.obsolete();
        assert!(model.flags().contains(ChartFlags::OBSOLETE));
        let mut chart = create();
        assert!(!model.flags().contains(ChartFlags::OBSOLETE));
        f.at(5);
        chart.update(&[Some(5), Some(5)]).unwrap();
        assert_eq!(f.points("test.life", "a", 5).last(), Some(&(5, 5.0)));

        assert!(model.remove());
        f.at(6);
        assert_eq!(chart.update(&[Some(6), Some(6)]), Err(Gone));
        // a removed chart is not brought back by its old sink
        chart.describe(&spec);
        assert!(f.host.chart_by_id("test.life").is_none());
        let mut chart = create();
        assert_eq!(chart.update(&[Some(6), Some(6)]), Ok(()));

        // a dimension removed by others
        let model = f.chart("test.life");
        model.set_dimension_obsolete(&model.dimension("a").unwrap());
        // long after, the cleanup removes it
        assert_eq!(f.hosts.clean_up(4_000_000_000).dimensions, 1);
        f.at(7);
        assert_eq!(chart.update(&[Some(7), Some(7)]), Err(Gone));

        let mut chart = create();
        f.chart("test.life").end_collection();
        assert_eq!(chart.update(&[Some(8), Some(8)]), Err(Gone));
        let mut chart = create();
        assert_eq!(chart.update(&[Some(8), Some(8)]), Err(Gone));
    }

    #[cfg(target_os = "linux")]
    mod of_linux {
        use super::*;
        use crate::{Cx, MemoryOptions, Setup, Tick, modules};

        /// Runs a module into the model, over files in `host` that `step` writes before each second.
        fn run(
            f: &Fixture,
            host: &std::path::Path,
            name: &str,
            seconds: Seconds,
            step: impl Fn(Seconds),
        ) {
            let def = modules::ALL.iter().find(|m| m.name == name).unwrap();
            let Some(start) = def.start.module() else {
                panic!("{name} has a loop of its own");
            };
            let setup = Setup::bare(MemoryOptions::new([]), host.into(), 1);
            step(0);
            let mut module = start(&setup.env(def)).unwrap();
            for at in 0..seconds {
                step(at);
                f.at(at);
                let tick = Tick {
                    now: (T0 + at).cast_unsigned() * 1_000_000,
                    uptime: std::time::Duration::from_secs(1000 + at.cast_unsigned()),
                    elapsed: std::time::Duration::from_secs(u64::from(at > 0)),
                    update_every: 1,
                };
                module
                    .collect(&Cx {
                        sink: &f.sink,
                        tick,
                    })
                    .unwrap();
            }
        }

        fn write(host: &std::path::Path, path: &str, text: &str) {
            let path = host.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        #[test]
        fn load_average_into_the_model() {
            let host = tempfile::tempdir().unwrap();
            write(host.path(), "proc/sys/kernel/pid_max", "4194304\n");
            let f = fixture();
            run(&f, host.path(), "/proc/loadavg", 11, |at| {
                let line = format!("0.50 1.25 {at}.00 3/{} 7890\n", 400 + at);
                write(host.path(), "proc/loadavg", &line);
            });
            assert_points(
                &f.points("system.active_processes", "active", 4),
                &[(1, 401.0), (2, 402.0), (3, 403.0), (4, 404.0)],
            );
            let load = f.chart("system.load");
            assert_eq!(load.update_every(), 5);
            assert_eq!(&*load.info().context, "system.load");
            // the samples of seconds 0, 5 and 10 go to points of 5 seconds
            let dimension = load.dimension("load5").unwrap();
            assert_eq!(dimension.latest.stored(), 1.25);
            assert_eq!(dimension.info().divisor, 1000);
            let active = f.chart("system.active_processes");
            assert_eq!(active.variables.get("pidmax"), Some(4_194_304.0));
        }

        #[test]
        fn network_interfaces_into_the_model() {
            let host = tempfile::tempdir().unwrap();
            let f = fixture();
            run(&f, host.path(), "/proc/net/dev", 4, |at| {
                let at = at.cast_unsigned();
                let line = |name: &str, step: u64| {
                    format!(
                        "{name}: {} {at} 0 0 0 0 0 0 {} {at} 0 0 0 0 0 0\n",
                        step * 125_000 * at,
                        step * 250_000 * at
                    )
                };
                let mut text = String::from("header\nheader\n");
                text += &line("eth0", 1);
                // the second interface goes away after two seconds
                if at < 2 {
                    text += &line("eth1", 2);
                }
                write(host.path(), "proc/1/net/dev", &text);
            });
            assert_points(
                &f.points("net.eth0", "received", 3),
                &[(1, 1000.0), (2, 1000.0), (3, 1000.0)],
            );
            assert_points(
                &f.points("net.eth0", "sent", 3),
                &[(1, -2000.0), (2, -2000.0), (3, -2000.0)],
            );
            let chart = f.chart("net.eth0");
            assert_eq!(chart.labels().get("device").map(|v| &**v), Some("eth0"));
            assert!(!chart.flags().contains(ChartFlags::OBSOLETE));
            // no `speed` file: the module says zero
            assert_eq!(chart.variables.get("nic_speed_max"), Some(0.0));
            assert!(f.chart("net.eth1").flags().contains(ChartFlags::OBSOLETE));
            assert_points(
                &f.points("net.eth1", "received", 3),
                &[(1, 2000.0), (2, NAN), (3, NAN)],
            );
            assert!(f.host.chart_by_id("system.net").is_some());
        }
    }

    /// `cargo test --release -p nd-collect cost_of_an_update -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement, not a test"]
    fn cost_of_an_update() {
        const UPDATES: u32 = 200_000;
        for dimensions in [1, 10, 100] {
            let f = fixture();
            let mut chart = f.sink.chart(&chart_spec("cost", &[]));
            for at in 0..dimensions {
                let id = format!("dimension{at}");
                chart.add_dimension(&dimension_spec(&id, Algorithm::Incremental));
            }
            let mut values = vec![Some(0_i64); dimensions];
            let mut best = f64::INFINITY;
            let mut second = 0;
            for _ in 0..5 {
                let started = std::time::Instant::now();
                for _ in 0..UPDATES {
                    f.at(second);
                    values.iter_mut().for_each(|v| *v = Some(second * 100));
                    chart.update(&values).unwrap();
                    second += 1;
                }
                let each = started.elapsed().as_secs_f64() / f64::from(UPDATES);
                best = best.min(each * 1e9);
            }
            println!(
                "{dimensions:>3} dimensions: {best:.0} ns per update, {:.0} ns per dimension",
                best / dimensions as f64
            );
        }
    }
}
