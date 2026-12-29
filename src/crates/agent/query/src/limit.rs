// SPDX-License-Identifier: GPL-3.0-or-later
//! The cardinality limit: the largest columns stay, the rest become one. C: `query-cardinality-limit.c`.

use crate::engine::stopped;
use crate::flags::{DimFlags, Options, ValueFlags};
use crate::labels::Labels;
use crate::request::{Control, QueryError};
use crate::stats::Stats;
use crate::table::{Cardinality, Column, Table, exposed};

pub(crate) fn apply(table: &mut Table, limit: usize, control: &Control) -> Result<(), QueryError> {
    let width = table.columns.len();
    if limit == 0 || width <= limit {
        return Ok(());
    }
    let raw = table.options.contains(Options::RAW);
    // hidden columns are only denominators: they are neither shown nor folded
    let mut ranked: Vec<(usize, f64)> = (0..width)
        .filter(|&d| {
            let flags = table.columns[d].flags;
            flags.contains(DimFlags::QUERIED) && (raw || !flags.contains(DimFlags::HIDDEN))
        })
        .map(|d| {
            let total = if table.group_by.is_some() {
                table.columns[d].view.sum.abs()
            } else {
                (0..table.rows)
                    .filter(|&row| !table.flags(row, d).contains(ValueFlags::EMPTY))
                    .map(|row| table.value(row, d))
                    .filter(|v| !v.is_nan())
                    .map(f64::abs)
                    .sum()
            };
            (d, total)
        })
        .collect();
    if ranked.len() <= limit {
        return Ok(());
    }
    ranked.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| table.columns[a.0].id.cmp(&table.columns[b.0].id))
    });
    let folded = ranked.split_off(limit - 1);
    let points = table.window.points;
    let cells = points * limit;
    let mut values = vec![f64::NAN; cells];
    let mut anomaly = vec![0.0; cells];
    let mut flags = vec![ValueFlags::EMPTY; cells];
    let mut counts = vec![0; if table.counts.is_empty() { 0 } else { cells }];
    let mut hidden = vec![f64::NAN; if table.hidden.is_empty() { 0 } else { cells }];

    for row in 0..table.rows {
        let from = row * width;
        let to = row * limit;
        for (i, &(d, _)) in ranked.iter().enumerate() {
            values[to + i] = table.values[from + d];
            anomaly[to + i] = table.anomaly[from + d];
            flags[to + i] = table.flags[from + d];
            if let Some(count) = counts.get_mut(to + i) {
                *count = table.counts[from + d];
            }
            if let Some(cell) = hidden.get_mut(to + i) {
                *cell = table.hidden[from + d];
            }
        }
    }

    // the metadata of the fold
    let first = folded[0].0;
    let count = folded.len();
    let name = format!("remaining {count} dimensions");
    let same_units = folded
        .iter()
        .all(|&(d, _)| table.columns[d].units == table.columns[first].units);
    let mut rest = Column {
        id: name.clone(),
        name,
        units: table.columns[first].units.clone(),
        source_units: table.columns[first].source_units.clone(),
        priority: table.columns[first].priority,
        flags: DimFlags::QUERIED,
        ..Column::default()
    };
    if !same_units {
        rest.units.clone_from(&table.columns[first].source_units);
    }
    let mut labels: Labels<&str> = Labels::default();
    for (i, &(d, _)) in folded.iter().enumerate() {
        if i % 64 == 63 {
            stopped(control)?;
        }
        let column = &table.columns[d];
        rest.flags |= column.flags & DimFlags::NOT_RATE;
        rest.contributors += column.contributors;
        rest.stored.merge(&column.stored);
        for (key, values) in &column.labels {
            for value in values {
                labels.add(key, value);
            }
        }
    }
    rest.labels = labels.into_owned();

    let last = limit - 1;
    let mut view = Stats::ZERO;
    let (mut rates, mut nonzero) = (0.0, false);
    for row in 0..table.rows {
        let from = row * width;
        let to = row * limit + last;
        let (mut sum, mut rate, mut denominator) = (0.0, 0.0, f64::NAN);
        let (mut contributions, mut marks) = (0, ValueFlags::empty());
        let (mut some, mut missing) = (false, false);
        for &(d, _) in &folded {
            let i = from + d;
            if let Some(&h) = table.hidden.get(i)
                && !h.is_nan()
            {
                denominator = if denominator.is_nan() {
                    h
                } else {
                    denominator + h
                };
            }
            if table.flags[i].contains(ValueFlags::EMPTY) || table.values[i].is_nan() {
                missing = true;
                continue;
            }
            sum += table.values[i];
            rate += table.anomaly[i];
            marks |= table.flags[i] & (ValueFlags::RESET | ValueFlags::PARTIAL);
            contributions += table.counts.get(i).copied().unwrap_or(0);
            some = true;
        }
        if let Some(cell) = hidden.get_mut(to) {
            *cell = denominator;
        }
        if !some {
            continue;
        }
        if missing {
            marks |= ValueFlags::PARTIAL;
        }
        values[to] = sum;
        anomaly[to] = rate;
        flags[to] = marks;
        if let Some(cell) = counts.get_mut(to) {
            *cell = contributions;
        }
        nonzero |= sum != 0.0;
        view.sum += sum;
        rates += rate;
        if view.count == 0 {
            (view.min, view.max) = (sum, sum);
        }
        if sum < view.min {
            view.min = sum;
        }
        if sum > view.max {
            view.max = sum;
        }
        view.count += 1;
    }
    if nonzero {
        rest.flags |= DimFlags::NONZERO;
    }
    if table.group_by.is_some() {
        view.anomaly_count = (rates * 1000.0 / 100.0) as u64;
        rest.view = view;
    }

    // where each old column went
    let mut slots = vec![None; width];
    for (new, &(old, _)) in ranked.iter().enumerate() {
        slots[old] = Some(new);
    }
    for &(old, _) in &folded {
        slots[old] = Some(last);
    }
    for metric in &mut table.metrics {
        metric.column = metric
            .column
            .and_then(|old| slots.get(old).copied().flatten());
    }

    let mut columns: Vec<Column> = ranked
        .iter()
        .map(|&(d, _)| std::mem::take(&mut table.columns[d]))
        .collect();
    columns.push(rest);
    table.columns = columns;
    (table.values, table.anomaly, table.flags) = (values, anomaly, flags);
    (table.counts, table.hidden) = (counts, hidden);
    table.cardinality = Some(Cardinality {
        folded: count,
        cut: folded[0].1,
    });

    let (mut low, mut high) = (f64::NAN, f64::NAN);
    for (value, flags) in table
        .values
        .iter()
        .zip(&table.flags)
        .take(table.rows * limit)
    {
        if !flags.contains(ValueFlags::EMPTY) && value.is_finite() {
            low = low.min(*value);
            high = high.max(*value);
        }
    }
    (table.min, table.max) = (low, high);
    if !table
        .columns
        .iter()
        .any(|c| exposed(c.flags, table.options))
    {
        table.options.remove(Options::NONZERO);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, atomic::AtomicBool};

    use super::*;
    use crate::testing::{START, inputs};
    use crate::{Request, execute};

    #[test]
    fn folding_stops_when_asked() {
        let metrics = inputs(200, 10, &Arc::default());
        let request = Request::new(START, START + 10, 1, START + 100);
        let mut table = execute(&request, &metrics, &Control::default()).unwrap();
        let cancelled = AtomicBool::new(true);
        let control = Control {
            cancelled: Some(&cancelled),
            ..Control::default()
        };
        assert_eq!(apply(&mut table, 2, &control), Err(QueryError::Cancelled));
    }
}
