// SPDX-License-Identifier: GPL-3.0-or-later
//! The metrics of the server: samples go in, and each flush gives the charts.

use std::{collections::HashMap, sync::Arc};

use indexmap::IndexMap;
use nd_base::{Algorithm, ChartType, Seconds};
use nd_text::{PatternMatch, PrefixMode, SimplePattern, pattern::Separators};

use crate::{
    apps::{App, Apps, ChartLines, DimensionLine, Select},
    chart::{
        ChartDef, ChartUpdate, DimensionDef, Flush, PRIORITY_PRIVATE, chart_id, lossy, rrd_text,
    },
    internal::{self, Network},
    metric::{Data, KINDS, Kind, Metric, Private},
    options::Options,
    parse,
};

/// `RRD_ID_LENGTH_MAX`.
const ID_MAX: usize = 1200;
const TYPES: usize = KINDS.len();

/// The metrics of one type.
#[derive(Default)]
struct Index {
    slots: HashMap<Box<[u8]>, usize>,
    /// Not flushed yet, in the order of arrival.
    fresh: Vec<usize>,
    /// Those that show up in a chart.
    useful: Vec<usize>,
    /// Lines of this type since the start.
    events: i64,
}

/// A dimension of an application chart and what feeds it.
struct AppDimension {
    line: DimensionLine,
    algorithm: Algorithm,
    /// The slot of the metric. Metrics that feed applications are never removed.
    source: Option<usize>,
    /// Its place in the dimensions of the chart, once the chart has it.
    place: Option<usize>,
}

struct AppChart {
    /// `type.id`. Sections with the same one are one chart.
    key: String,
    lines: ChartLines,
    dimensions: Vec<AppDimension>,
    linked: bool,
    created: bool,
}

struct Application {
    app: App,
    charts: Vec<AppChart>,
}

pub struct Statsd {
    options: Options,
    private_matching: SimplePattern,
    /// In the order C walks them: the last one read comes first, for applications and for their charts.
    apps: Vec<Application>,
    app_charts: HashMap<String, Arc<ChartDef>>,
    metrics: Vec<Option<Metric>>,
    free: Vec<usize>,
    indexes: [Index; TYPES],
    unknown: i64,
    private_charts: usize,
    internal: Vec<Arc<ChartDef>>,
    pub(crate) network: Network,
}

impl Statsd {
    pub fn new(mut options: Options, apps: Apps) -> Self {
        options.update_every = options.update_every.max(1);
        if !(0.0..=100.0).contains(&options.percentile) {
            tracing::error!(
                "STATSD: invalid histograms and timers percentile {} given",
                options.percentile
            );
            options.percentile = 95.0;
        }
        let private_matching = SimplePattern::new(
            &options.private_charts_matching,
            Separators::Whitespace,
            PrefixMode::Exact,
            true,
        );
        let apps = apps
            .apps
            .into_iter()
            .rev()
            .map(|mut app| {
                let charts = std::mem::take(&mut app.charts)
                    .into_iter()
                    .rev()
                    .map(|mut lines| AppChart {
                        key: format!("{}.{}", app.name, lines.id),
                        dimensions: std::mem::take(&mut lines.dimensions)
                            .into_iter()
                            .map(|line| AppDimension {
                                line,
                                algorithm: Algorithm::Absolute,
                                source: None,
                                place: None,
                            })
                            .collect(),
                        lines,
                        linked: false,
                        created: false,
                    })
                    .collect();
                Application { app, charts }
            })
            .collect();
        let internal = if options.internal_charts {
            internal::definitions(options.update_every)
        } else {
            Vec::new()
        };
        Self {
            options,
            private_matching,
            apps,
            app_charts: HashMap::new(),
            metrics: Vec::new(),
            free: Vec::new(),
            indexes: Default::default(),
            unknown: 0,
            private_charts: 0,
            internal,
            network: Network::default(),
        }
    }

    pub fn options(&self) -> &Options {
        &self.options
    }

    /// Takes one datagram, or the complete lines of a stream, that arrived at `now`.
    pub fn process(&mut self, data: &[u8], now: Seconds) {
        for line in parse::lines(data) {
            if line.name.is_empty() {
                continue;
            }
            let Some(kind) = Kind::from_field(line.kind) else {
                self.unknown += 1;
                tracing::debug!(
                    "STATSD: metric '{}' is sent with unknown metric type '{}'",
                    lossy(line.name),
                    lossy(line.kind)
                );
                continue;
            };
            let Some(index) = self.indexes.get_mut(kind as usize) else {
                continue;
            };
            index.events += 1;
            let slot = match index.slots.get(line.name) {
                Some(&slot) => slot,
                None => {
                    let mut metric = Metric::new(line.name, kind);
                    metric.plan.gaps = gaps(&self.options, kind);
                    let slot = match self.free.pop() {
                        Some(slot) => slot,
                        None => {
                            self.metrics.push(None);
                            self.metrics.len() - 1
                        }
                    };
                    if let Some(free) = self.metrics.get_mut(slot) {
                        *free = Some(metric);
                    }
                    index.slots.insert(line.name.into(), slot);
                    index.fresh.push(slot);
                    slot
                }
            };
            if let Some(Some(metric)) = self.metrics.get_mut(slot) {
                metric.sample(
                    line.value,
                    line.sampling,
                    self.options.dictionary_max_unique,
                    now,
                );
                for (key, value) in parse::tags(line.tags) {
                    metric.tag(key, value);
                }
            }
        }
    }

    /// Ends the interval at `now` and returns what to collect.
    pub fn flush(&mut self, now: Seconds) -> Flush {
        let mut charts = IndexMap::new();
        let mut obsolete = Vec::new();

        for kind in KINDS {
            let Some(index) = self.indexes.get_mut(kind as usize) else {
                continue;
            };
            let fresh = std::mem::take(&mut index.fresh);
            let mut useful = std::mem::take(&mut index.useful);
            // the newest first, as C does: it decides the order of dimensions that patterns add
            for slot in fresh.into_iter().rev() {
                if self.classify(slot) {
                    useful.push(slot);
                }
            }
            // and in the reverse of that, so where two metrics share a chart id the same one wins
            useful.reverse();
            useful.retain(|&slot| !self.flush_metric(slot, now, &mut charts, &mut obsolete));
            useful.reverse();
            if let Some(index) = self.indexes.get_mut(kind as usize) {
                index.useful = useful;
            }
        }

        self.flush_apps(&mut charts);

        let mut flush = Flush {
            charts: charts.into_values().collect(),
            obsolete,
        };
        if !self.internal.is_empty() {
            // the order of the dimensions is not the order of the flush
            let ordered = |f: &dyn Fn(&Index) -> usize| {
                let i = &self.indexes;
                [0, 1, 3, 2, 4, 5, 6].map(|n: usize| i.get(n).map_or(0, |x| f(x) as i64))
            };
            flush.charts.extend(internal::updates(
                &self.internal,
                ordered(&|i| i.slots.len()),
                ordered(&|i| i.useful.len()),
                ordered(&|i| i.events as usize),
                self.unknown,
                self.private_charts as i64,
                self.network,
            ));
        }
        flush
    }

    /// The first flush of a metric: which applications and whether a private chart want it.
    fn classify(&mut self, slot: usize) -> bool {
        let Some(Some(metric)) = self.metrics.get_mut(slot) else {
            return false;
        };
        let mut decided = false;
        for application in &mut self.apps {
            let app = &application.app;
            if !app
                .metrics
                .as_ref()
                .is_some_and(|p| p.matches(&metric.name))
            {
                continue;
            }
            // of several applications, the last one decides
            metric.plan.private = app.private_charts;
            metric.plan.gaps = app.gaps;
            decided = true;

            for chart in &mut application.charts {
                let mut i = 0;
                // a match of a pattern appends a dimension, which is then linked in this same loop
                while let Some(dimension) = chart.dimensions.get_mut(i) {
                    i += 1;
                    if let Some(pattern) = &dimension.line.pattern {
                        let mut wildcarded = Vec::new();
                        if pattern.check_extract(
                            &metric.name,
                            &mut wildcarded,
                            metric.name.len() + 1,
                        ) != PatternMatch::Positive
                        {
                            continue;
                        }
                        let line = concrete(&dimension.line, &metric.name, &wildcarded, app);
                        chart.dimensions.push(AppDimension {
                            line,
                            algorithm: Algorithm::Absolute,
                            source: None,
                            place: None,
                        });
                    } else if dimension.source.is_none() && *dimension.line.metric == *metric.name {
                        link(dimension, metric, slot, self.options.decimal_detail);
                        chart.linked = true;
                        if let (Some(place), Some(def)) =
                            (dimension.place, self.app_charts.get_mut(&chart.key))
                            && let Some(d) = Arc::make_mut(def).dimensions.get_mut(place)
                        {
                            d.algorithm = dimension.algorithm;
                            d.multiplier = dimension.line.multiplier;
                            d.divisor = dimension.line.divisor;
                        }
                    }
                }
            }
        }

        if !decided {
            // counted here, so that the limit holds also for metrics that arrive together
            metric.plan.private = self.private_charts < self.options.max_private_charts
                && self.private_matching.matches(&metric.name);
        }
        if metric.plan.private {
            self.private_charts += 1;
        }
        metric.plan.checked = true;
        metric.plan.useful = metric.plan.private || metric.plan.linked;
        metric.plan.useful
    }

    /// True when the metric has gone.
    fn flush_metric(
        &mut self,
        slot: usize,
        now: Seconds,
        charts: &mut IndexMap<String, ChartUpdate>,
        obsolete: &mut Vec<String>,
    ) -> bool {
        let Some(Some(metric)) = self.metrics.get_mut(slot) else {
            return true;
        };
        let updated = metric.close_interval(self.options.decimal_detail, self.options.percentile);
        let plan = metric.plan;

        if plan.private && !plan.obsolete && (updated || !plan.gaps) {
            let update = private_update(metric, &self.options);
            // two metrics with one chart id: C keeps the values of the one it flushed first
            charts.entry(update.chart.id.clone()).or_insert(update);
        }

        let after = Seconds::from(self.options.obsolete_after);
        if !plan.obsolete && after > 0 && plan.private && metric.last_collected + after < now {
            if let Some(private) = metric.private_chart.take() {
                obsolete.push(private.chart.id.clone());
            }
            metric.plan.obsolete = true;
        }
        if !metric.plan.obsolete || plan.linked {
            return false;
        }

        if plan.private {
            self.private_charts -= 1;
        }
        if let Some(index) = self.indexes.get_mut(metric.kind as usize) {
            index.slots.remove(&metric.name);
        }
        if let Some(removed) = self.metrics.get_mut(slot) {
            *removed = None;
            self.free.push(slot);
        }
        true
    }

    fn flush_apps(&mut self, charts: &mut IndexMap<String, ChartUpdate>) {
        let mut values: IndexMap<&str, Vec<Option<i64>>> = IndexMap::new();

        for application in &mut self.apps {
            for chart in application.charts.iter_mut().filter(|c| c.linked) {
                let app = &application.app;
                let def = self.app_charts.entry(chart.key.clone()).or_insert_with(|| {
                    Arc::new(app_chart(app, chart, self.options.update_every, Vec::new()))
                });
                if !chart.created {
                    chart.created = true;
                    // a later section with the same id redefines the chart
                    let dimensions = def.dimensions.clone();
                    let new = app_chart(app, chart, self.options.update_every, dimensions);
                    if **def != new {
                        *def = Arc::new(new);
                    }
                }
                for i in 0..chart.dimensions.len() {
                    let needs_place = chart
                        .dimensions
                        .get(i)
                        .is_some_and(|d| d.line.pattern.is_none() && d.place.is_none());
                    if needs_place {
                        place(&mut chart.dimensions, i, Arc::make_mut(def));
                    }
                }

                let values = values.entry(chart.key.as_str()).or_default();
                values.resize(def.dimensions.len(), None);
                for dimension in &chart.dimensions {
                    let Some(Some(metric)) = dimension.source.and_then(|s| self.metrics.get(s))
                    else {
                        continue;
                    };
                    if let Some(value) = dimension.place.and_then(|p| values.get_mut(p)) {
                        *value = Some(selected(metric, dimension.line.select));
                    }
                }
            }
        }

        for (key, mut values) in values {
            if let Some(chart) = self.app_charts.get(key) {
                values.resize(chart.dimensions.len(), None);
                let update = ChartUpdate {
                    chart: chart.clone(),
                    values,
                };
                charts.insert(key.to_string(), update);
            }
        }
    }
}

fn gaps(options: &Options, kind: Kind) -> bool {
    let g = options.gaps;
    match kind {
        Kind::Gauge => g.gauges,
        Kind::Counter => g.counters,
        Kind::Meter => g.meters,
        Kind::Timer => g.timers,
        Kind::Histogram => g.histograms,
        Kind::Set => g.sets,
        Kind::Dictionary => g.dictionaries,
    }
}

/// The dimension that a pattern adds for a metric. Its name is the given name followed by what the wildcards of the
/// pattern covered, looked up in the dictionary; then the name of the metric is looked up.
fn concrete(line: &DimensionLine, metric: &[u8], wildcarded: &[u8], app: &App) -> DimensionLine {
    let mut name = line.name.clone();
    name.extend_from_slice(wildcarded);
    let renamed = if name.is_empty() {
        app.dictionary.get(metric)
    } else {
        app.dictionary
            .get(&name)
            .or_else(|| app.dictionary.get(metric))
    };
    DimensionLine {
        name: renamed.cloned().unwrap_or(name),
        metric: metric.to_vec(),
        pattern: None,
        select: line.select,
        multiplier: line.multiplier,
        divisor: line.divisor,
        hidden: line.hidden,
        ignore_resets: line.ignore_resets,
    }
}

fn link(dimension: &mut AppDimension, metric: &mut Metric, slot: usize, detail: i64) {
    let detail = i32::try_from(detail).unwrap_or(i32::MAX);
    let line = &mut dimension.line;
    if line.select == Select::Events {
        dimension.algorithm = Algorithm::Incremental;
    } else if matches!(metric.kind, Kind::Timer | Kind::Histogram) {
        dimension.algorithm = Algorithm::Absolute;
        line.divisor = line.divisor.saturating_mul(detail);
    } else {
        if line.select != Select::Last {
            tracing::error!(
                "STATSD: unsupported value type for dimension '{}' on metric '{}'",
                lossy(&line.name),
                lossy(&metric.name)
            );
            line.select = Select::Last;
        }
        dimension.algorithm = match metric.kind {
            Kind::Counter | Kind::Meter | Kind::Dictionary => Algorithm::Incremental,
            _ => Algorithm::Absolute,
        };
        if metric.kind == Kind::Gauge {
            line.divisor = line.divisor.saturating_mul(detail);
        }
    }
    dimension.source = Some(slot);
    metric.plan.linked = true;
}

fn selected(metric: &Metric, select: Select) -> i64 {
    match select {
        Select::Events => metric.events,
        Select::Last | Select::Average => metric.last,
        Select::Min => metric.summary.min,
        Select::Max => metric.summary.max,
        Select::Sum => metric.summary.sum,
        Select::Percentile => metric.summary.percentile,
        Select::Median => metric.summary.median,
        Select::Stddev => metric.summary.stddev,
    }
}

/// Gives dimension `i` its id in the chart (`statsd_add_dim_to_app_chart()`): the metric name, with the value type
/// and a number when the chart uses the metric more than once. The last dimension of the list is not counted, which
/// gives ids that databases already hold.
fn place(dimensions: &mut [AppDimension], i: usize, chart: &mut ChartDef) {
    let Some(this) = dimensions.get(i) else {
        return;
    };
    let (mut same_metric, mut same_type, mut position) = (0, 0, 0);
    let counted = dimensions.len().saturating_sub(1);
    for (at, other) in dimensions.iter().take(counted).enumerate() {
        if other.line.metric != this.line.metric {
            continue;
        }
        same_metric += 1;
        if other.line.select == this.line.select {
            same_type += 1;
            if at == i {
                position = same_type;
            }
        }
    }
    let mut id = lossy(&this.line.metric);
    if same_metric > 1 {
        id.push('_');
        id.push_str(this.line.select.name());
        if same_type > 1 {
            id.push_str(&position.to_string());
        }
    }

    let mut def = DimensionDef::new(
        &id,
        &this.line.name,
        this.algorithm,
        this.line.multiplier,
        this.line.divisor,
    );
    def.hidden = this.line.hidden;
    def.ignore_resets = this.line.ignore_resets;
    // the same id twice is one dimension
    let found = chart.dimensions.iter().position(|d| d.id == id);
    let at = found.unwrap_or(chart.dimensions.len());
    match chart.dimensions.get_mut(at) {
        Some(known) => {
            def.hidden |= known.hidden;
            def.ignore_resets |= known.ignore_resets;
            *known = def;
        }
        None => chart.dimensions.push(def),
    }
    if let Some(this) = dimensions.get_mut(i) {
        this.place = Some(at);
    }
}

fn app_chart(
    app: &App,
    chart: &AppChart,
    update_every: u32,
    dimensions: Vec<DimensionDef>,
) -> ChartDef {
    let lines = &chart.lines;
    let id = chart.key.clone();
    let or = |text: &str, default: &str| {
        if text.is_empty() {
            default.to_string()
        } else {
            text.to_string()
        }
    };
    ChartDef {
        type_id: app.name.clone(),
        name: chart_id(format!("{}.{}", app.name, lines.name).as_bytes()),
        family: or(&rrd_text(&lines.family), &app.name),
        context: or(&rrd_text(lines.context.as_bytes()), &id),
        title: rrd_text(&lines.title),
        units: rrd_text(&lines.units),
        module: lines.module.clone(),
        priority: lines.priority,
        update_every,
        chart_type: lines.chart_type,
        hidden: false,
        store_first: true,
        history: app.history,
        dimensions,
        id,
    }
}

fn truncated(mut text: Vec<u8>) -> Vec<u8> {
    text.truncate(ID_MAX);
    text
}

/// `statsd_<first word>` and `<the rest>_<type>`, split at the first `.` or `_` of the metric name.
fn private_ids(metric: &Metric) -> (String, String) {
    let name = metric.name.get(..ID_MAX).unwrap_or(&metric.name);
    let cut = name.iter().position(|&c| c == b'.' || c == b'_');
    let (first, rest) = match cut {
        Some(at) => {
            let (first, rest) = name.split_at(at);
            (first, rest.get(1..).unwrap_or_default())
        }
        None => (name, &[][..]),
    };
    let kind = metric.kind.name().as_bytes();
    let type_id = truncated([&b"statsd_"[..], first].concat());
    let id = truncated(if rest.is_empty() {
        kind.to_vec()
    } else {
        [rest, b"_", kind].concat()
    });
    let full = truncated([&type_id[..], b".", &id].concat());
    (chart_id(&type_id), chart_id(&full))
}

struct Defaults {
    family: &'static str,
    units: &'static str,
    chart_type: ChartType,
}

fn defaults(kind: Kind) -> Defaults {
    let (family, units, chart_type) = match kind {
        Kind::Gauge => ("gauges", "value", ChartType::Line),
        Kind::Counter => ("counters", "events/s", ChartType::Area),
        Kind::Meter => ("meters", "events/s", ChartType::Area),
        Kind::Timer => ("timers", "milliseconds", ChartType::Area),
        Kind::Histogram => ("histograms", "value", ChartType::Area),
        Kind::Set => ("sets", "entries", ChartType::Line),
        Kind::Dictionary => ("dictionaries", "events/s", ChartType::Stacked),
    };
    Defaults {
        family,
        units,
        chart_type,
    }
}

/// The name of the dimension of a gauge, counter, meter or set, which the `name` tag changes.
fn value_name(metric: &Metric) -> &[u8] {
    let default: &[u8] = if metric.kind == Kind::Set {
        b"unique"
    } else {
        b""
    };
    metric.dimension_name.as_deref().unwrap_or(default)
}

fn private_chart(metric: &Metric, options: &Options) -> Private {
    let (type_id, id) = private_ids(metric);
    let defaults = defaults(metric.kind);
    let mut title = format!("statsd private chart for {} ", metric.kind.name()).into_bytes();
    title.extend_from_slice(&metric.name);

    let detail = i32::try_from(options.decimal_detail).unwrap_or(i32::MAX);
    let absolute = |id: &str| DimensionDef::new(id, b"", Algorithm::Absolute, 1, detail);
    let count = |id: &str| DimensionDef::new(id, b"", Algorithm::Incremental, 1, 1);
    let mut dimensions = match metric.kind {
        Kind::Gauge => vec![DimensionDef::new(
            "gauge",
            value_name(metric),
            Algorithm::Absolute,
            1,
            detail,
        )],
        Kind::Counter | Kind::Meter => vec![DimensionDef::new(
            metric.kind.name(),
            value_name(metric),
            Algorithm::Incremental,
            1,
            1,
        )],
        Kind::Set => vec![DimensionDef::new(
            "set",
            value_name(metric),
            Algorithm::Absolute,
            1,
            1,
        )],
        Kind::Timer | Kind::Histogram => {
            let percentile = format!("{:.1}%", options.percentile);
            ["min", "max", "average", &percentile, "median", "stddev"]
                .into_iter()
                .map(absolute)
                .collect()
        }
        Kind::Dictionary => Vec::new(),
    };
    let mut keys = Vec::new();
    if options.events_dimension {
        dimensions.push(count("events"));
        if metric.kind == Kind::Dictionary {
            keys.push(None);
        }
    }

    let chart = ChartDef {
        type_id,
        name: id.clone(),
        context: id.clone(),
        id,
        family: rrd_text(
            metric
                .family
                .as_deref()
                .unwrap_or(defaults.family.as_bytes()),
        ),
        title: rrd_text(&truncated(title)),
        units: rrd_text(metric.units.as_deref().unwrap_or(defaults.units.as_bytes())),
        module: "private_chart".into(),
        priority: PRIORITY_PRIVATE,
        update_every: options.update_every,
        chart_type: defaults.chart_type,
        hidden: options.private_charts_hidden,
        store_first: true,
        history: None,
        dimensions,
    };
    Private {
        chart: Arc::new(chart),
        keys,
        seen: 0,
    }
}

/// The private chart of a metric, brought up to date, and its values.
fn private_update(metric: &mut Metric, options: &Options) -> ChartUpdate {
    let mut private = match metric.private_chart.take() {
        None => private_chart(metric, options),
        Some(mut private) => {
            if metric.retagged {
                let new = private_chart(metric, options).chart;
                let chart = Arc::make_mut(&mut private.chart);
                chart.family.clone_from(&new.family);
                chart.units.clone_from(&new.units);
                if matches!(
                    metric.kind,
                    Kind::Gauge | Kind::Counter | Kind::Meter | Kind::Set
                ) && let (Some(old), Some(new)) =
                    (chart.dimensions.first_mut(), new.dimensions.first())
                {
                    old.name.clone_from(&new.name);
                }
            }
            private
        }
    };
    metric.retagged = false;

    let values = match &metric.data {
        Data::Dictionary(counts) => {
            // new values get their dimensions, the newest first
            for at in (private.seen..counts.len()).rev() {
                let Some((key, _)) = counts.get_index(at) else {
                    continue;
                };
                let id = lossy(key);
                if private.chart.dimensions.iter().all(|d| d.id != id) {
                    let dimension = DimensionDef::new(&id, b"", Algorithm::Incremental, 1, 1);
                    Arc::make_mut(&mut private.chart).dimensions.push(dimension);
                    private.keys.push(Some(at));
                }
            }
            private.seen = counts.len();
            private
                .keys
                .iter()
                .map(|key| match key {
                    Some(at) => counts.get_index(*at).map(|(_, &count)| count),
                    None => Some(metric.events),
                })
                .collect()
        }
        data => {
            let mut values = match data {
                Data::Series(_) => {
                    let s = metric.summary;
                    vec![s.min, s.max, metric.last, s.percentile, s.median, s.stddev]
                }
                _ => vec![metric.last],
            };
            if options.events_dimension {
                values.push(metric.events);
            }
            values.into_iter().map(Some).collect()
        }
    };
    let update = ChartUpdate {
        chart: private.chart.clone(),
        values,
    };
    metric.private_chart = Some(private);
    update
}
