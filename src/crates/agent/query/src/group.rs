// SPDX-License-Identifier: GPL-3.0-or-later
//! Grouping across metrics, in up to two passes. C: `query-group-by-init.c`, `query-group-by-finalize.c`.

use std::collections::{HashMap, hash_map::Entry};

use nd_base::Seconds;

use crate::engine::stopped;
use crate::flags::{Aggregation, DimFlags, GroupBy, Options, ValueFlags};
use crate::labels::{Distinct, Labels};
use crate::request::{Control, MAX_LABEL_KEYS, MetricInput, Pass, QueryError, percentage_of_group};
use crate::stats::Stats;
use crate::table::{Column, Table};

/// The units a query gives its result, from those of the metrics.
#[derive(Clone, Copy)]
pub(crate) struct Units {
    /// Replaces the units of every metric.
    pub replaced: Option<&'static str>,
    /// Sums over time turn rates into volumes.
    pub volume: bool,
}

impl Units {
    pub fn rate_adjusted<'a>(&self, rate: bool, units: &'a str) -> &'a str {
        match units.strip_suffix("/s") {
            Some(volume) if self.volume && rate && !volume.is_empty() => volume,
            _ => units,
        }
    }

    pub fn of<'a>(&self, rate: bool, units: &'a str) -> &'a str {
        match self.replaced {
            Some(replaced) => replaced,
            None => self.rate_adjusted(rate, units),
        }
    }
}

/// The passes as they run: each earlier pass also groups by what the later one needs.
pub(crate) fn normalize(passes: &[Pass; 2]) -> [Pass; 2] {
    let mut passes = passes.clone();
    for pass in &mut passes {
        pass.labels.retain(|key| !key.is_empty());
        pass.labels.truncate(MAX_LABEL_KEYS);
        pass.by.set(GroupBy::LABEL, !pass.labels.is_empty());
    }
    let [first, second] = &mut passes;
    if first.by.is_empty() {
        first.by = GroupBy::DIMENSION;
    }
    if first.by == GroupBy::SELECTED {
        second.by = GroupBy::empty();
    } else if !second.by.is_empty() && second.by != GroupBy::SELECTED {
        first.by |= if second.by.contains(GroupBy::PERCENTAGE_OF_INSTANCE) {
            GroupBy::INSTANCE
        } else {
            second.by
        };
        if second.by.contains(GroupBy::LABEL) {
            for key in &second.labels {
                if !first.labels.contains(key) {
                    first.labels.push(key.clone());
                }
            }
        }
    }
    passes
}

/// Whether a percentage of a group is calculated by passes that run: a second pass without keys does not.
pub(crate) fn calculates_percentage_of_group(passes: &[Pass; 2]) -> bool {
    let used = if passes[1].by.is_empty() { 1 } else { 2 };
    passes.iter().take(used).any(Pass::is_percentage)
}

/// v2 answers make values positive when totals over different things are asked.
pub(crate) fn forces_absolute(passes: &[Pass; 2], options: Options) -> bool {
    options.contains(Options::PERCENTAGE)
        || passes.iter().enumerate().any(|(i, pass)| {
            let by = if !pass.labels.is_empty() {
                pass.by | GroupBy::LABEL
            } else if i == 0 && pass.by.is_empty() {
                GroupBy::DIMENSION
            } else {
                pass.by
            };
            !by.is_empty() && !by.contains(GroupBy::DIMENSION)
        })
}

/// How hidden dimensions are keyed at one pass.
#[derive(Clone, Copy, PartialEq)]
enum HiddenMode {
    /// One bucket for all: they are only needed as a total.
    Global,
    /// One per group, kept apart until the percentage pass.
    Shadow,
    /// With their group.
    Normal,
}

/// A queried metric, as the grouping sees it.
pub(crate) struct Member<'a> {
    pub input: &'a MetricInput,
    pub flags: DimFlags,
}

const HIDDEN_KEY: &str = "__hidden_dimensions__";

fn label<'a>(input: &'a MetricInput, key: &str) -> &'a str {
    input
        .instance
        .labels
        .iter()
        .find(|(k, _)| k == key)
        .map_or("[unset]", |(_, v)| v)
}

/// The key, id or name of the group of a metric.
#[derive(Clone, Copy, PartialEq)]
enum Text {
    Key,
    Id,
    Name,
}

fn describe(member: &Member, pass: &Pass, mode: HiddenMode, units: Units, text: Text) -> String {
    let input = member.input;
    let instance = &input.instance;
    let hidden = member.flags.contains(DimFlags::HIDDEN) && mode != HiddenMode::Normal;
    if hidden && mode == HiddenMode::Global {
        return HIDDEN_KEY.to_string();
    }
    if pass.by.contains(GroupBy::SELECTED) {
        return "selected".to_string();
    }
    let mut out = String::new();
    if hidden {
        out.push_str(HIDDEN_KEY);
    }
    let mut part = |value: &[&str]| {
        if text == Text::Key {
            out.push('|');
        } else if !out.is_empty() {
            out.push(',');
        }
        value.iter().for_each(|v| out.push_str(v));
    };
    let by = pass.by;
    if by.contains(GroupBy::DIMENSION) {
        part(&[&input.name]);
    }
    if by.intersects(GroupBy::INSTANCE | GroupBy::PERCENTAGE_OF_INSTANCE) {
        // with the node in the key too, the instance alone tells them apart
        let alone = by.contains(GroupBy::NODE);
        match text {
            Text::Key => part(&[&instance.id, "@", &instance.node.machine_guid]),
            Text::Id if alone => part(&[&instance.id]),
            Text::Id => part(&[&instance.id, "@", &instance.node.machine_guid]),
            Text::Name if alone => part(&[&instance.name]),
            Text::Name => part(&[&instance.name, "@", &instance.node.hostname]),
        }
    }
    if by.contains(GroupBy::LABEL) {
        for key in &pass.labels {
            part(&[label(input, key)]);
        }
    }
    if by.contains(GroupBy::NODE) {
        part(&[if text == Text::Name {
            &instance.node.hostname
        } else {
            &instance.node.machine_guid
        }]);
    }
    if by.contains(GroupBy::CONTEXT) {
        part(&[&instance.context.id]);
    }
    if by.contains(GroupBy::UNITS) {
        part(&[units.of(input.stored_as_rate, &instance.units)]);
    }
    out
}

/// The table of one pass while it is filled.
#[derive(Default)]
pub(crate) struct Grid {
    pub columns: Vec<Column>,
    /// Units by which the column was keyed, when grouped by units.
    result_units: Vec<Option<String>>,
    points: usize,
    pub values: Vec<f64>,
    pub anomaly: Vec<f64>,
    pub flags: Vec<ValueFlags>,
    pub counts: Vec<u32>,
    /// Contributors to the anomaly sums, when they differ from `counts`.
    anomaly_counts: Vec<u32>,
    pub hidden: Vec<f64>,
    hidden_counts: Vec<u32>,
    hidden_partial: Vec<bool>,
}

/// One column of values to add to a group.
pub(crate) struct Source<'a> {
    pub values: &'a [f64],
    pub anomaly: &'a [f64],
    pub flags: &'a [ValueFlags],
    pub offset: usize,
    pub stride: usize,
    /// Raw contributions each cell stands for; 1 each when empty.
    pub counts: &'a [u32],
    pub anomaly_counts: &'a [u32],
    pub status: DimFlags,
    pub stats: Stats,
}

fn combine(into: &mut f64, value: f64, aggregation: Aggregation) {
    let replace = match aggregation {
        _ if into.is_nan() => true,
        Aggregation::Average | Aggregation::Sum | Aggregation::Percentage => {
            *into += value;
            false
        }
        Aggregation::Min => value < *into,
        Aggregation::Max => value > *into,
        Aggregation::Extremes => value.abs() > into.abs(),
    };
    if replace {
        *into = value;
    }
}

impl Grid {
    pub fn add(&mut self, column: usize, source: &Source, aggregation: Aggregation) {
        if !source.status.contains(DimFlags::QUERIED) {
            return;
        }
        let width = self.columns.len();
        let denominator = source.status.contains(DimFlags::HIDDEN) && !self.hidden.is_empty();
        if !denominator && let Some(meta) = self.columns.get_mut(column) {
            meta.flags |= source.status;
            meta.stored.merge(&source.stats);
        }
        for row in 0..self.points {
            let from = row * source.stride + source.offset;
            let to = row * width + column;
            let (Some(&value), Some(&flags)) = (source.values.get(from), source.flags.get(from))
            else {
                return;
            };
            if flags.contains(ValueFlags::EMPTY) {
                continue;
            }
            if denominator {
                if let Some(cell) = self.hidden.get_mut(to) {
                    combine(cell, value, aggregation);
                }
                if let Some(count) = self.hidden_counts.get_mut(to) {
                    *count += 1;
                }
                if flags.contains(ValueFlags::PARTIAL)
                    && let Some(partial) = self.hidden_partial.get_mut(to)
                {
                    *partial = true;
                }
                continue;
            }
            if let (Some(cell), Some(cell_flags), Some(anomaly), Some(count)) = (
                self.values.get_mut(to),
                self.flags.get_mut(to),
                self.anomaly.get_mut(to),
                self.counts.get_mut(to),
            ) {
                combine(cell, value, aggregation);
                cell_flags.remove(ValueFlags::EMPTY);
                *cell_flags |= flags & (ValueFlags::RESET | ValueFlags::PARTIAL);
                *anomaly += source.anomaly.get(from).copied().unwrap_or(0.0);
                *count += source.counts.get(from).copied().unwrap_or(1);
                if let Some(contributors) = self.anomaly_counts.get_mut(to) {
                    *contributors += source.anomaly_counts.get(from).copied().unwrap_or(1);
                }
            }
        }
    }

    /// Marks the cells that got less than all their sources.
    fn stamp_partial(&mut self, expected: &[u32], expected_hidden: &[u32]) {
        let width = self.columns.len();
        for (i, (&count, flags)) in self.counts.iter().zip(&mut self.flags).enumerate() {
            if count == 0 {
                continue;
            }
            let column = i % width;
            let hidden = self.hidden_counts.get(i).copied().unwrap_or(0);
            if expected.get(column) != Some(&count)
                || expected_hidden.get(column).copied().unwrap_or(0) != hidden
                || self.hidden_partial.get(i) == Some(&true)
            {
                *flags |= ValueFlags::PARTIAL;
            }
        }
    }

    /// Each value becomes its share of itself and the hidden total. With nothing left out each is 100; C answers
    /// the raw sums there, labelled "%".
    fn percentage_of_group(&mut self) {
        for (i, value) in self.values.iter_mut().enumerate() {
            let hidden = self.hidden.get(i).copied().unwrap_or(f64::NAN);
            *value = if value.is_nan() {
                0.0
            } else if hidden.is_nan() {
                100.0
            } else {
                let total = *value + hidden;
                if total != 0.0 {
                    *value * 100.0 / total
                } else {
                    0.0
                }
            };
        }
    }
}

struct Level {
    grid: Grid,
    /// The column of each member.
    slots: Vec<usize>,
}

/// The passes of one query.
pub(crate) struct Grouping {
    passes: [Pass; 2],
    levels: Vec<Level>,
    /// The column of the second pass of each column of the first.
    up: Vec<usize>,
    pub label_keys: Vec<String>,
    percentage_pass: Option<usize>,
}

pub(crate) struct Setup<'a> {
    pub members: &'a [Member<'a>],
    pub options: Options,
    pub units: Units,
    pub points: usize,
    pub max_cells: usize,
    pub control: &'a Control<'a>,
}

impl Grouping {
    /// Fails when the tables would be too large, or the query has to stop.
    pub fn new(passes: [Pass; 2], setup: &Setup) -> Result<Self, QueryError> {
        let has_percentage = percentage_of_group(&passes);
        let used = if passes[1].by.is_empty() { 1 } else { 2 };
        let percentage_pass = passes.iter().take(used).position(Pass::is_percentage);
        let raw = setup.options.contains(Options::RAW);
        let last = &passes[used - 1];
        let needs_anomaly_counts = !raw
            && used > 1
            && (matches!(
                last.aggregation,
                Aggregation::Average | Aggregation::Percentage
            ) || last.by.contains(GroupBy::PERCENTAGE_OF_INSTANCE));

        let mut levels = Vec::new();
        let mut label_keys: Distinct<&str> = Distinct::default();
        for (g, pass) in passes.iter().take(used).enumerate() {
            let mode = if !has_percentage {
                HiddenMode::Global
            } else if percentage_pass.is_some_and(|p| g < p) {
                HiddenMode::Shadow
            } else {
                HiddenMode::Normal
            };
            let final_pass = g + 1 == used;
            let with_labels = final_pass && setup.options.contains(Options::GROUP_BY_LABELS);
            let mut grid = Grid::default();
            let mut slots = Vec::with_capacity(setup.members.len());
            let mut groups: HashMap<String, usize> = HashMap::new();
            let mut hidden_members = 0usize;
            // of each column
            let mut labels: Vec<Labels<&str>> = Vec::new();
            for (i, member) in setup.members.iter().enumerate() {
                if i % 64 == 63 {
                    stopped(setup.control)?;
                }
                let input = member.input;
                if member.flags.contains(DimFlags::HIDDEN) {
                    hidden_members += 1;
                }
                let slot = match groups.entry(describe(member, pass, mode, setup.units, Text::Key))
                {
                    Entry::Occupied(entry) => *entry.get(),
                    Entry::Vacant(entry) => {
                        let column = Column {
                            id: describe(member, pass, mode, setup.units, Text::Id),
                            name: describe(member, pass, mode, setup.units, Text::Name),
                            source_units: input.instance.units.clone(),
                            priority: input.priority,
                            ..Column::default()
                        };
                        grid.result_units
                            .push(pass.by.contains(GroupBy::UNITS).then(|| {
                                setup
                                    .units
                                    .of(input.stored_as_rate, &input.instance.units)
                                    .to_string()
                            }));
                        grid.columns.push(column);
                        *entry.insert(grid.columns.len() - 1)
                    }
                };
                slots.push(slot);
                let Some(column) = grid.columns.get_mut(slot) else {
                    continue;
                };
                column.contributors += 1;
                column.priority = column.priority.min(input.priority);
                let mut flags = member.flags | DimFlags::GROUPED;
                // without hidden columns in the result, only the buckets of the denominator keep the flag
                if has_percentage
                    && (mode == HiddenMode::Normal || !member.flags.contains(DimFlags::HIDDEN))
                {
                    flags.remove(DimFlags::HIDDEN);
                }
                column.flags |= flags;
                if with_labels {
                    labels.resize_with(grid.columns.len(), Labels::default);
                    if let Some(labels) = labels.get_mut(slot) {
                        for (key, value) in &input.instance.labels {
                            label_keys.insert(key);
                            labels.add(key, value);
                        }
                    }
                }
            }
            for (column, labels) in grid.columns.iter_mut().zip(labels) {
                column.labels = labels.into_owned();
            }

            let cells = setup
                .points
                .checked_mul(grid.columns.len())
                .filter(|&cells| cells <= setup.max_cells)
                .ok_or(QueryError::TooLarge)?;
            grid.points = setup.points;
            grid.values = vec![f64::NAN; cells];
            grid.anomaly = vec![0.0; cells];
            grid.flags = vec![ValueFlags::EMPTY; cells];
            grid.counts = vec![0; cells];
            if final_pass && needs_anomaly_counts {
                grid.anomaly_counts = vec![0; cells];
            }
            if hidden_members > 0
                && (pass.by.contains(GroupBy::PERCENTAGE_OF_INSTANCE)
                    || pass.aggregation == Aggregation::Percentage)
            {
                grid.hidden = vec![f64::NAN; cells];
                grid.hidden_counts = vec![0; cells];
                grid.hidden_partial = vec![false; cells];
            }
            levels.push(Level { grid, slots });
        }

        let mut up = Vec::new();
        if let [first, second] = levels.as_slice() {
            up = vec![0; first.grid.columns.len()];
            for (&from, &to) in first.slots.iter().zip(&second.slots) {
                if let Some(slot) = up.get_mut(from) {
                    *slot = to;
                }
            }
        }
        Ok(Self {
            passes,
            levels,
            up,
            label_keys: label_keys
                .into_vec()
                .into_iter()
                .map(String::from)
                .collect(),
            percentage_pass,
        })
    }

    /// The column of the result a member ends in.
    pub fn slot(&self, member: usize) -> Option<usize> {
        self.levels.last()?.slots.get(member).copied()
    }

    /// Adds the values of one member to the first pass.
    pub fn add(&mut self, member: usize, source: &Source) {
        let aggregation = self.passes[0].aggregation;
        if let Some(level) = self.levels.first_mut()
            && let Some(&slot) = level.slots.get(member)
        {
            level.grid.add(slot, source, aggregation);
        }
    }

    fn calculates_percentage(&self, g: usize) -> bool {
        self.passes.get(g).is_some_and(Pass::is_percentage)
    }

    /// Runs the later passes and returns the last one.
    pub fn finish_passes(&mut self, members: &[Member], raw: bool) -> Grid {
        let mut levels = std::mem::take(&mut self.levels);
        let used = levels.len();
        let Some(mut level) = (!levels.is_empty()).then(|| levels.remove(0)) else {
            return Grid::default();
        };
        // a raw answer with the `percentage` aggregation sends both sides for Cloud to divide
        let wire = {
            let mut last = false;
            let mut compatible = true;
            for pass in self.passes.iter().take(used) {
                compatible &= !pass.by.contains(GroupBy::PERCENTAGE_OF_INSTANCE);
                last = pass.aggregation == Aggregation::Percentage;
            }
            compatible && last
        };

        let width = level.grid.columns.len();
        let mut expected = vec![0u32; width];
        let mut expected_hidden = vec![0u32; width];
        for (member, &slot) in members.iter().zip(&level.slots) {
            let target = if member.flags.contains(DimFlags::HIDDEN) && !level.grid.hidden.is_empty()
            {
                &mut expected_hidden
            } else {
                &mut expected
            };
            if let Some(count) = target.get_mut(slot) {
                *count += 1;
            }
        }
        self.close_pass(0, &mut level.grid, &expected, &expected_hidden, raw && wire);

        let mut grid = level.grid;
        if let Some(next) = (!levels.is_empty()).then(|| levels.remove(0)) {
            let mut into = next.grid;
            // a raw answer counts the groups below, a contract with Cloud; an average or a percentage counts
            // those too, the others count the metrics
            let propagate = !raw
                && self.passes.iter().take(2).all(|p| {
                    !matches!(
                        p.aggregation,
                        Aggregation::Average | Aggregation::Percentage
                    ) && !p.by.contains(GroupBy::PERCENTAGE_OF_INSTANCE)
                });
            let mut expected = vec![0u32; into.columns.len()];
            let mut expected_hidden = vec![0u32; into.columns.len()];
            let width = grid.columns.len();
            for (from, column) in grid.columns.iter().enumerate() {
                let Some(&to) = self.up.get(from) else {
                    continue;
                };
                let hidden = column.flags.contains(DimFlags::HIDDEN) && !into.hidden.is_empty();
                let target = if hidden {
                    &mut expected_hidden
                } else {
                    &mut expected
                };
                if let Some(count) = target.get_mut(to) {
                    *count += if !hidden && propagate {
                        column.contributors
                    } else {
                        1
                    };
                }
                let track = !into.anomaly_counts.is_empty();
                into.add(
                    to,
                    &Source {
                        values: &grid.values,
                        anomaly: &grid.anomaly,
                        flags: &grid.flags,
                        offset: from,
                        stride: width,
                        counts: if propagate { &grid.counts } else { &[] },
                        anomaly_counts: if track { &grid.counts } else { &[] },
                        status: column.flags,
                        stats: column.stored,
                    },
                    self.passes[1].aggregation,
                );
            }
            self.close_pass(1, &mut into, &expected, &expected_hidden, raw && wire);
            grid = into;
        }
        grid
    }

    fn close_pass(
        &self,
        g: usize,
        grid: &mut Grid,
        expected: &[u32],
        expected_hidden: &[u32],
        wire: bool,
    ) {
        grid.stamp_partial(expected, expected_hidden);
        // a percentage without any hidden dimension is all of its group, 100; C leaves the raw sums there
        if self.calculates_percentage(g)
            && !wire
            && (!grid.hidden.is_empty() || self.percentage_pass == Some(g))
        {
            grid.percentage_of_group();
        }
    }
}

/// What the last pass needs to become the result.
pub(crate) struct Finish<'a> {
    pub passes: &'a [Pass; 2],
    pub raw: bool,
}

/// Averages, anomaly rates, column statistics and the range of the table. Returns the range.
pub(crate) fn finish(grid: &mut Grid, finish: &Finish, units: Units) -> (f64, f64) {
    let used = if finish.passes[1].by.is_empty() { 1 } else { 2 };
    let last = &finish.passes[used - 1];
    let aggregation = last.aggregation;
    let percentage =
        aggregation == Aggregation::Percentage || last.by.contains(GroupBy::PERCENTAGE_OF_INSTANCE);
    let weighted =
        (aggregation == Aggregation::Average || percentage) && !grid.anomaly_counts.is_empty();
    // only an average is a mean of the contributions; the others are final values, so their statistics are by rows
    let by_rows = aggregation != Aggregation::Average && !finish.raw;

    let width = grid.columns.len();
    let (mut low, mut high) = (f64::NAN, f64::NAN);
    for (d, column) in grid.columns.iter_mut().enumerate() {
        let result_units = grid.result_units.get_mut(d).and_then(Option::take);
        let rates = !column.flags.contains(DimFlags::NOT_RATE);
        column.units = match units.replaced {
            Some(replaced) => replaced.to_string(),
            None => result_units
                .unwrap_or_else(|| units.rate_adjusted(rates, &column.source_units).to_string()),
        };
        if !column.flags.contains(DimFlags::QUERIED) {
            continue;
        }
        let mut stats = Stats::ZERO;
        let (mut rates_sum, mut nonzero) = (0.0, false);
        for i in (d..grid.values.len()).step_by(width.max(1)) {
            let gbc = grid.counts.get(i).copied().unwrap_or(0);
            if gbc == 0 {
                continue;
            }
            let contributors = if weighted {
                grid.anomaly_counts.get(i).copied().unwrap_or(gbc)
            } else {
                gbc
            };
            let (Some(value), Some(anomaly), Some(flags)) = (
                grid.values.get_mut(i),
                grid.anomaly.get_mut(i),
                grid.flags.get_mut(i),
            ) else {
                continue;
            };
            flags.remove(ValueFlags::EMPTY);
            stats.sum += *value;
            rates_sum += if by_rows {
                *anomaly / f64::from(contributors)
            } else {
                *anomaly
            };
            if aggregation == Aggregation::Average && !finish.raw {
                *value /= f64::from(gbc);
            }
            if !finish.raw {
                *anomaly /= f64::from(contributors);
            }
            let value = *value;
            nonzero |= value != 0.0 && !value.is_nan();
            if stats.count == 0 {
                (stats.min, stats.max) = (value, value);
            }
            if value < stats.min {
                stats.min = value;
            }
            if value > stats.max {
                stats.max = value;
            }
            if low.is_nan() {
                (low, high) = (value, value);
            }
            if value < low {
                low = value;
            }
            if value > high {
                high = value;
            }
            stats.count += if by_rows { 1 } else { u64::from(gbc) };
        }
        if nonzero {
            column.flags |= DimFlags::NONZERO;
        }
        stats.anomaly_count = (rates_sum * 1000.0 / 100.0) as u64;
        column.view = stats;
    }
    (low, high)
}

/// Cuts off the newest rows when fewer sources reached them: the data is still arriving. Returns the rows to keep
/// and the time of the first one cut.
pub(crate) fn trim(table: &Table, expected_after: Seconds) -> Option<(usize, Seconds)> {
    let points = table.window.points;
    let start = (0..points)
        .rev()
        .find(|&i| table.time(i) < expected_after)?;
    let mut previous = 0u64;
    for row in start..points {
        let total: u64 = (0..table.columns.len())
            .filter(|&d| table.columns[d].flags.contains(DimFlags::QUERIED))
            .map(|d| u64::from(table.count(row, d)))
            .sum();
        let time = table.time(row);
        if time >= expected_after && (total < previous || total == 0) {
            return Some((row, time));
        }
        previous = total;
    }
    None
}

/// The `percentage` option: each value becomes its share of the row.
pub(crate) fn percentage_of_total(table: &mut Table) {
    let width = table.columns.len();
    if width == 0 {
        return;
    }
    let queried: Vec<bool> = table
        .columns
        .iter()
        .map(|c| c.flags.contains(DimFlags::QUERIED))
        .collect();
    let (mut low, mut high) = (f64::NAN, f64::NAN);
    for (row, flags) in table
        .values
        .chunks_mut(width)
        .zip(table.flags.chunks(width))
    {
        let used =
            |d: usize| queried.get(d) == Some(&true) && !flags[d].contains(ValueFlags::EMPTY);
        let mut total: f64 = row
            .iter()
            .enumerate()
            .filter(|&(d, _)| used(d))
            .map(|(_, v)| v)
            .sum();
        if total == 0.0 {
            total = 1.0;
        }
        for (_, value) in row.iter_mut().enumerate().filter(|&(d, _)| used(d)) {
            *value = *value * 100.0 / total;
            if low.is_nan() {
                (low, high) = (*value, *value);
            }
            if *value < low {
                low = *value;
            }
            if *value > high {
                high = *value;
            }
        }
    }
    (table.min, table.max) = (low, high);
    if table.group_by.is_none() {
        return;
    }
    for d in 0..width {
        if queried.get(d) != Some(&true) {
            continue;
        }
        let mut stats = Stats::ZERO;
        let mut rates = 0.0;
        for row in 0..table.rows {
            if table.flags(row, d).contains(ValueFlags::EMPTY) {
                continue;
            }
            rates += table.anomaly_rate(row, d);
            let value = table.value(row, d);
            stats.sum += value;
            if stats.count == 0 {
                (stats.min, stats.max) = (value, value);
            }
            if value < stats.min {
                stats.min = value;
            }
            if value > stats.max {
                stats.max = value;
            }
            stats.count += 1;
        }
        stats.anomaly_count = (rates * 1000.0 / 100.0) as u64;
        if let Some(column) = table.columns.get_mut(d) {
            column.view = stats;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, atomic::AtomicBool};

    use super::*;
    use crate::testing::inputs;

    #[test]
    fn collecting_labels_stops_when_asked() {
        let inputs = inputs(200, 1, &Arc::default());
        let members: Vec<Member> = inputs
            .iter()
            .map(|input| Member {
                input,
                flags: DimFlags::SELECTED,
            })
            .collect();
        let cancelled = AtomicBool::new(true);
        let control = Control {
            cancelled: Some(&cancelled),
            ..Control::default()
        };
        let setup = Setup {
            members: &members,
            options: Options::GROUP_BY_LABELS,
            units: Units {
                replaced: None,
                volume: false,
            },
            points: 1,
            max_cells: 1000,
            control: &control,
        };
        let passes = normalize(&Default::default());
        assert_eq!(
            Grouping::new(passes, &setup).err(),
            Some(QueryError::Cancelled)
        );
    }
}
