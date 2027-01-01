// SPDX-License-Identifier: GPL-3.0-or-later
//! Tables at work: options, creation, updates and the end of charts.

use std::{collections::HashMap, sync::Arc};

use nd_text::sanitize::fix_chart_name;

use crate::{
    Algorithm, ChartDef, ChartSink, ChartSpec, Cx, DimensionSpec, Every, Label, Reading, Section,
    Switch, Toggle, Value,
};

/// What tells the charts of one device from those of another. `default()` is for charts that exist once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Instance {
    type_id: String,
    id: String,
    name: String,
    family: String,
    context: String,
    title: String,
    priority: i32,
    labels: Vec<Label>,
    sanitizes_id: bool,
}

impl Instance {
    /// `id` is also the type and the family, unless they are given.
    pub fn new(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            type_id: id.clone(),
            family: id.clone(),
            id,
            ..Self::default()
        }
    }
    pub fn type_id(self, type_id: impl Into<String>) -> Self {
        Self {
            type_id: type_id.into(),
            ..self
        }
    }
    /// The id comes from a name that may have any characters, as that of a printer: those that ids cannot have are replaced
    /// when the id is complete. The ids of the charts of Windows have always been made so.
    pub fn sanitized(self) -> Self {
        Self {
            sanitizes_id: true,
            ..self
        }
    }
    /// What users see in place of the id. It goes to the same place in the id of the chart.
    pub fn name(self, name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..self
        }
    }
    pub fn family(self, family: impl Into<String>) -> Self {
        Self {
            family: family.into(),
            ..self
        }
    }
    /// What `{}` in the contexts stands for; nothing by default.
    pub fn context(self, prefix: impl Into<String>) -> Self {
        Self {
            context: prefix.into(),
            ..self
        }
    }
    /// What `{}` in the titles stands for.
    pub fn title(self, title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..self
        }
    }
    /// Added to the priorities of the table.
    pub fn priority(self, priority: i32) -> Self {
        Self { priority, ..self }
    }
    pub fn label(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.push(Label {
            name: name.into(),
            value: value.into(),
            kubernetes: false,
        });
        self
    }
    pub fn labels(mut self, labels: impl IntoIterator<Item = Label>) -> Self {
        self.labels.extend(labels);
        self
    }
}

/// The texts of one chart of one instance.
struct Texts {
    type_id: String,
    id: String,
    name: String,
    context: String,
    family: String,
    title: String,
}

impl Texts {
    fn new<S>(def: &ChartDef<S>, instance: &Instance) -> Self {
        let fill = |text: &str, with: &str| text.replace("{}", with);
        let mut id = fill(def.id, &instance.id);
        if instance.sanitizes_id {
            id = String::from_utf8_lossy(&fix_chart_name(id)).into_owned();
        }
        Self {
            type_id: fill(def.type_id, &instance.type_id),
            id,
            name: if instance.name.is_empty() {
                String::new()
            } else {
                fill(def.id, &instance.name)
            },
            context: def.context.replace("{}", &instance.context),
            family: fill(def.family, &instance.family),
            title: fill(def.title, &instance.title),
        }
    }
    fn same_chart(&self, other: &Self) -> bool {
        self.type_id == other.type_id && self.id == other.id
    }
}

/// Whether the log heard of a name that is empty. Names come from outside, from servers and firmware, and the daemon ends a
/// plugin that sends an empty one.
#[derive(Default)]
struct Nameless {
    is_logged: bool,
}

impl Nameless {
    fn chart<S>(&mut self, def: &ChartDef<S>, instance: &Instance) -> bool {
        let lacks = |text: &str, with: &str| with.is_empty() && text.contains("{}");
        let found = lacks(def.type_id, &instance.type_id) || lacks(def.id, &instance.id);
        if found {
            self.log(def.id);
        }
        found
    }
    fn dimension(&mut self, chart: &str, id: &str) -> bool {
        if id.is_empty() {
            self.log(chart);
        }
        id.is_empty()
    }
    fn log(&mut self, chart: &str) {
        if !std::mem::replace(&mut self.is_logged, true) {
            tracing::error!("something without a name is left out of the chart '{chart}'");
        }
    }
}

/// Who collects a chart, as it is told to the user.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Origin {
    pub plugin: &'static str,
    pub module: &'static str,
}

/// Creates or describes one chart.
fn with_spec<S, T>(
    def: &ChartDef<S>,
    instance: &Instance,
    origin: Origin,
    update_every: u32,
    texts: &Texts,
    use_it: impl FnOnce(&ChartSpec<'_>) -> T,
) -> T {
    use_it(&ChartSpec {
        type_id: &texts.type_id,
        id: &texts.id,
        name: &texts.name,
        context: &texts.context,
        family: &texts.family,
        title: &texts.title,
        units: def.units,
        plugin: if def.plugin.is_empty() {
            origin.plugin
        } else {
            def.plugin
        },
        module: origin.module,
        priority: def.priority.saturating_add(instance.priority),
        kind: def.kind,
        update_every,
        labels: &instance.labels,
    })
}

/// A table with the answers of its options. Make it when the module starts, so that `netdata.conf` shows the options also
/// when there is no device.
pub struct Table<S: 'static> {
    defs: &'static [ChartDef<S>],
    toggles: Arc<[Toggle]>,
    origin: Origin,
}

impl<S> Clone for Table<S> {
    fn clone(&self) -> Self {
        Self {
            defs: self.defs,
            toggles: self.toggles.clone(),
            origin: self.origin,
        }
    }
}

impl<S> Table<S> {
    pub(crate) fn new(
        defs: &'static [ChartDef<S>],
        origin: Origin,
        options: &Section,
        default: impl Fn(&str, Toggle) -> Toggle,
    ) -> Self {
        if cfg!(debug_assertions) {
            defs.iter().for_each(ChartDef::check);
        }
        let read = |def: &ChartDef<S>| match def.switch {
            Switch::None => Toggle::Auto,
            Switch::YesNo(name, on) => {
                let on = default(name, if on { Toggle::Yes } else { Toggle::No });
                if options.boolean(name, on != Toggle::No) {
                    Toggle::Yes
                } else {
                    Toggle::No
                }
            }
            Switch::OnDemand(name, toggle) => options.toggle(name, default(name, toggle)),
        };
        Self {
            defs,
            toggles: defs.iter().map(read).collect(),
            origin,
        }
    }

    /// The table for one device, whose section may override the options.
    pub fn for_device(&self, options: &Section) -> Self {
        let read = |(def, toggle): (&ChartDef<S>, &Toggle)| {
            if def.device_option.is_empty() {
                *toggle
            } else {
                options.toggle(def.device_option, *toggle)
            }
        };
        Self {
            toggles: self.defs.iter().zip(&*self.toggles).map(read).collect(),
            ..self.clone()
        }
    }

    /// The same table without the options.
    pub fn all_off(&self) -> Self {
        Self {
            toggles: self.defs.iter().map(|_| Toggle::No).collect(),
            ..self.clone()
        }
    }

    pub fn is_all_off(&self) -> bool {
        self.toggles.iter().all(|toggle| *toggle == Toggle::No)
    }

    /// The charts of one instance. None of them exists yet.
    pub fn charts(&self, instance: Instance) -> Charts<S> {
        Charts {
            live: self.defs.iter().map(|_| None).collect(),
            values: Vec::new(),
            table: self.clone(),
            instance,
            generation: 0,
            restart: false,
            nameless: Nameless::default(),
        }
    }
}

const NOWHERE: u16 = u16::MAX;

struct Live {
    chart: Box<dyn ChartSink>,
    every: Every,
    /// For each dimension of the table its position in the sink.
    positions: Box<[u16]>,
    dimensions: u16,
    /// The bits of the last value of each variable.
    variables: Box<[Option<u64>]>,
}

/// The charts of a table for one instance.
pub struct Charts<S: 'static> {
    table: Table<S>,
    instance: Instance,
    live: Vec<Option<Live>>,
    values: Vec<Option<i64>>,
    generation: u32,
    /// Charts that the next update creates give no rates either: the data may still have the counters of one before.
    restart: bool,
    nameless: Nameless,
}

impl<S> Charts<S> {
    /// Changes when charts are created or ended: a [`Reading`] that was taken before may be of a chart that is gone.
    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// Creates the charts that are due and updates those there are. A chart for which `s` has no value at all is left alone.
    pub fn update(&mut self, cx: &Cx<'_>, s: &S) {
        let Table {
            defs,
            toggles,
            origin,
        } = &self.table;
        for ((def, toggle), live) in defs.iter().zip(&**toggles).zip(&mut self.live) {
            if *toggle == Toggle::No {
                continue;
            }
            if live.is_none() {
                let wanted = *toggle == Toggle::Yes || def.when.is_none_or(|when| when(s));
                if !wanted || !def.dims.iter().any(|dim| (dim.get)(s).sample().is_some()) {
                    continue;
                }
                if self.nameless.chart(def, &self.instance) {
                    continue;
                }
                let update_every = cx.tick.update_every.max(def.min_every);
                let texts = Texts::new(def, &self.instance);
                *live = Some(Live {
                    chart: with_spec(def, &self.instance, *origin, update_every, &texts, |spec| {
                        cx.sink.chart(spec)
                    }),
                    every: Every::new(def.min_every),
                    positions: vec![NOWHERE; def.dims.len()].into(),
                    dimensions: 0,
                    variables: vec![None; def.vars.len()].into(),
                });
                self.generation = self.generation.wrapping_add(1);
                if self.restart
                    && let Some(created) = live
                {
                    created.chart.restart_rates();
                }
            }
            let Some(chart) = live else { continue };
            if !chart.every.due(&cx.tick) {
                continue;
            }
            let dimensions = chart.dimensions;
            let updated = chart.update(def, s, &mut self.values);
            // a dimension that appears later has a reading only from now on
            if updated.is_err() || chart.dimensions != dimensions {
                self.generation = self.generation.wrapping_add(1);
            }
            if updated.is_err() {
                *live = None;
            }
        }
        self.restart = false;
    }

    /// Ends the charts that exist. An update creates them again.
    pub fn obsolete(&mut self) {
        for live in &mut self.live {
            if let Some(live) = live.take() {
                live.chart.obsolete();
                self.generation = self.generation.wrapping_add(1);
            }
        }
    }

    /// The next update gives no rates: the source of the counters was replaced.
    pub fn restart_rates(&mut self) {
        self.restart = true;
        for live in self.live.iter_mut().flatten() {
            live.chart.restart_rates();
        }
    }

    /// Names, family, labels or priority changed. A chart whose id changes ends, and the next update creates the new one.
    pub fn set_instance(&mut self, instance: Instance) {
        if self.instance == instance {
            return;
        }
        for (def, slot) in self.table.defs.iter().zip(&mut self.live) {
            let Some(mut live) = slot.take() else {
                continue;
            };
            let texts = Texts::new(def, &instance);
            if texts.same_chart(&Texts::new(def, &self.instance)) {
                let origin = self.table.origin;
                with_spec(def, &instance, origin, 0, &texts, |spec| {
                    live.chart.describe(spec);
                });
                *slot = Some(live);
            } else {
                live.chart.obsolete();
                self.generation = self.generation.wrapping_add(1);
            }
        }
        self.instance = instance;
    }

    /// The stored values of a dimension, found by the texts of the table. [`Reading::NONE`] until the chart exists.
    pub fn reading(&self, context: &str, dimension: &str) -> Reading {
        let charts = self.table.defs.iter().zip(&self.live);
        let found = charts
            .filter(|(def, _)| def.context == context)
            .find_map(|(def, live)| {
                let at = def.dims.iter().position(|dim| dim.id == dimension)?;
                let live = live.as_ref()?;
                let position = live.positions.get(at).filter(|at| **at != NOWHERE)?;
                Some(live.chart.reading(usize::from(*position)))
            });
        found.unwrap_or(Reading::NONE)
    }
}

impl Live {
    fn update<S>(
        &mut self,
        def: &ChartDef<S>,
        s: &S,
        values: &mut Vec<Option<i64>>,
    ) -> Result<(), crate::Gone> {
        values.clear();
        values.resize(self.dimensions.into(), None);
        let mut any = false;
        for (dim, position) in def.dims.iter().zip(&mut self.positions) {
            let value = (dim.get)(s);
            if *position == NOWHERE {
                if value == Value::Absent {
                    continue;
                }
                self.chart.add_dimension(&DimensionSpec {
                    id: dim.id,
                    name: dim.name,
                    algorithm: dim.algorithm,
                    multiplier: dim.multiplier.get(s),
                    divisor: dim.divisor.get(s),
                    hidden: dim.hidden,
                });
                *position = self.dimensions;
                self.dimensions += 1;
                values.push(None);
            }
            if let Some(slot) = values.get_mut(usize::from(*position)) {
                *slot = value.sample();
                any |= slot.is_some();
            }
        }
        if !any {
            return Ok(());
        }
        for (var, known) in def.vars.iter().zip(&mut self.variables) {
            if let Some(value) = (var.get)(s)
                && *known != Some(value.to_bits())
            {
                *known = Some(value.to_bits());
                self.chart.set_variable(var.name, value);
            }
        }
        self.chart.update(values)
    }
}

/// One dimension of an update of a [`DynChart`]. Made by [`dyn_dim`].
#[derive(Clone, Copy, Debug)]
pub struct DynDim<'a> {
    pub spec: DimensionSpec<'a>,
    pub value: Value,
}

/// Begins a dimension that is known only at runtime, with its value last:
/// `dyn_dim(&queue.name).scale(1, 1024).incremental(queue.bytes)`.
pub const fn dyn_dim(id: &str) -> DynDimBuilder<'_> {
    DynDimBuilder(DimensionSpec {
        id,
        name: "",
        algorithm: Algorithm::Absolute,
        multiplier: 1,
        divisor: 1,
        hidden: false,
    })
}

/// See [`dyn_dim`].
#[derive(Clone, Copy, Debug)]
#[must_use]
pub struct DynDimBuilder<'a>(DimensionSpec<'a>);

impl<'a> DynDimBuilder<'a> {
    pub const fn named(self, name: &'a str) -> Self {
        Self(DimensionSpec { name, ..self.0 })
    }
    /// The multiplier and the divisor.
    pub const fn scale(self, multiplier: i32, divisor: i32) -> Self {
        Self(DimensionSpec {
            multiplier,
            divisor,
            ..self.0
        })
    }
    pub const fn hidden(self) -> Self {
        Self(DimensionSpec {
            hidden: true,
            ..self.0
        })
    }
    /// The value as it is.
    pub fn absolute(self, value: impl Into<Value>) -> DynDim<'a> {
        self.with(Algorithm::Absolute, value)
    }
    /// A counter, shown per second.
    pub fn incremental(self, value: impl Into<Value>) -> DynDim<'a> {
        self.with(Algorithm::Incremental, value)
    }
    /// A value, shown as its part of all dimensions of the chart.
    pub fn percent_of_absolute(self, value: impl Into<Value>) -> DynDim<'a> {
        self.with(Algorithm::PercentOfAbsoluteRow, value)
    }
    /// A counter, shown as its part of the increase of all dimensions of the chart.
    pub fn percent_of_incremental(self, value: impl Into<Value>) -> DynDim<'a> {
        self.with(Algorithm::PercentOfIncrementalRow, value)
    }
    fn with(self, algorithm: Algorithm, value: impl Into<Value>) -> DynDim<'a> {
        DynDim {
            spec: DimensionSpec {
                algorithm,
                ..self.0
            },
            value: value.into(),
        }
    }
}

/// A chart whose dimensions are found at runtime: interrupts, queues, classes. Its table entry has no dimensions.
#[derive(Clone)]
pub struct DynTable(Table<()>);

impl DynTable {
    pub(crate) fn new(table: Table<()>) -> Self {
        debug_assert!(
            table.defs.len() == 1 && table.defs.iter().all(|d| d.dims.is_empty()),
            "a dynamic table is one chart without dimensions"
        );
        Self(table)
    }
    /// For one device, whose section may override the option.
    pub fn for_device(&self, options: &Section) -> Self {
        Self(self.0.for_device(options))
    }
    pub fn toggle(&self) -> Toggle {
        self.0.toggles.first().copied().unwrap_or(Toggle::No)
    }
    pub fn chart(&self, instance: Instance) -> DynChart {
        DynChart {
            table: self.clone(),
            instance,
            chart: None,
            every: Every::new(self.0.defs.first().map_or(0, |def| def.min_every)),
            known: Vec::new(),
            positions: HashMap::new(),
            values: Vec::new(),
            nameless: Nameless::default(),
        }
    }
}

struct KnownDimension {
    id: Box<str>,
    name: Box<str>,
    multiplier: i32,
    divisor: i32,
    seen: bool,
}

pub struct DynChart {
    table: DynTable,
    instance: Instance,
    chart: Option<Box<dyn ChartSink>>,
    every: Every,
    /// By their positions in the sink.
    known: Vec<KnownDimension>,
    /// The positions by id, made when they come in another order than the last time and there are many.
    positions: HashMap<Box<str>, usize>,
    values: Vec<Option<i64>>,
    nameless: Nameless,
}

/// Fewer dimensions than this are searched without an index.
const INDEXED_FROM: usize = 32;

impl DynChart {
    /// The dimensions that exist now; one that is absent or left out becomes obsolete, and so does the chart without any.
    /// It is fast when they come in the same order each time.
    pub fn update<'a>(&mut self, cx: &Cx<'_>, dims: impl IntoIterator<Item = DynDim<'a>>) {
        let Some(def) = self.table.0.defs.first() else {
            return;
        };
        if self.table.toggle() == Toggle::No || !self.every.due(&cx.tick) {
            return;
        }
        self.values.clear();
        self.values.resize(self.known.len(), None);
        self.known.iter_mut().for_each(|known| known.seen = false);

        let mut next = 0;
        for DynDim { spec, value } in dims {
            if value == Value::Absent
                || self.nameless.dimension(def.id, spec.id)
                || (self.chart.is_none() && self.nameless.chart(def, &self.instance))
            {
                continue;
            }
            let chart = self.chart.get_or_insert_with(|| {
                let texts = Texts::new(def, &self.instance);
                let every = cx.tick.update_every.max(def.min_every);
                let origin = self.table.0.origin;
                with_spec(def, &self.instance, origin, every, &texts, |spec| {
                    cx.sink.chart(spec)
                })
            });
            let is_it = |known: &KnownDimension| *known.id == *spec.id;
            let found = if self.known.get(next).is_some_and(is_it) {
                Some(next)
            } else if self.known.len() < INDEXED_FROM {
                self.known.iter().position(is_it)
            } else {
                if self.positions.len() != self.known.len() {
                    let ids = self.known.iter().enumerate();
                    self.positions = ids.map(|(at, known)| (known.id.clone(), at)).collect();
                }
                self.positions.get(spec.id).copied()
            };
            let at = found.unwrap_or_else(|| {
                chart.add_dimension(&spec);
                self.values.push(None);
                self.known.push(KnownDimension {
                    id: spec.id.into(),
                    name: spec.name.into(),
                    multiplier: spec.multiplier,
                    divisor: spec.divisor,
                    seen: true,
                });
                if !self.positions.is_empty() {
                    self.positions.insert(spec.id.into(), self.known.len() - 1);
                }
                self.known.len() - 1
            });
            if let (Some(known), Some(slot)) = (self.known.get_mut(at), self.values.get_mut(at)) {
                if *known.name != *spec.name
                    || (known.multiplier, known.divisor) != (spec.multiplier, spec.divisor)
                {
                    chart.describe_dimension(at, &spec);
                    known.name = spec.name.into();
                    known.multiplier = spec.multiplier;
                    known.divisor = spec.divisor;
                }
                known.seen = true;
                *slot = value.sample();
            }
            next = at + 1;
        }

        let Some(chart) = &mut self.chart else { return };
        if self.known.iter().any(|known| !known.seen) {
            let keep: Vec<bool> = self.known.iter().map(|known| known.seen).collect();
            if keep.contains(&true) {
                chart.retain_dimensions(&keep);
            }
            let mut kept = keep.iter();
            self.values.retain(|_| kept.next() == Some(&true));
            self.known.retain(|known| known.seen);
            self.positions.clear();
        }
        if self.known.is_empty() {
            self.obsolete();
        } else if self.values.iter().any(Option::is_some) && chart.update(&self.values).is_err() {
            self.chart = None;
            self.known.clear();
            self.positions.clear();
        }
    }

    pub fn obsolete(&mut self) {
        self.known.clear();
        self.positions.clear();
        if let Some(chart) = self.chart.take() {
            chart.obsolete();
        }
    }

    /// As [`Charts::set_instance`].
    pub fn set_instance(&mut self, instance: Instance) {
        let Some(def) = self.table.0.defs.first() else {
            return;
        };
        if self.instance == instance {
            return;
        }
        let texts = Texts::new(def, &instance);
        if !texts.same_chart(&Texts::new(def, &self.instance)) {
            self.obsolete();
        } else if let Some(chart) = &mut self.chart {
            with_spec(def, &instance, self.table.0.origin, 0, &texts, |spec| {
                chart.describe(spec);
            });
        }
        self.instance = instance;
    }
}
