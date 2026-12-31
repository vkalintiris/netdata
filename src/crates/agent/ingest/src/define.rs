// SPDX-License-Identifier: GPL-3.0-or-later
//! `CHART`, `DIMENSION`, `VARIABLE` and the chart labels.

use nd_model::{ChartFlags, ChartSpec, DimensionSpec, LabelSource, Labels};
use nd_plugin_proto::command::{Chart, ChartLabel, Dimension, ValueType, Variable, VariableScope};
use nd_plugin_proto::number;

use crate::Outward;
use crate::session::{MAX_LABELS, Peer, Session, Stop, broken};

fn lossy(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

pub(crate) fn label_source(source: i64) -> LabelSource {
    LabelSource::from_bits_truncate(source as u32)
}

/// Adds to a group of labels that waits for its end. Labels over the limit are dropped.
pub(crate) fn add_label(
    group: &mut Option<Labels>,
    name: &[u8],
    value: &[u8],
    source: LabelSource,
) {
    let labels = group.get_or_insert_with(Labels::default);
    if labels.len() < MAX_LABELS {
        labels.add(name, value, source);
    }
}

impl<O: Outward> Session<O> {
    pub(crate) fn define_chart(&mut self, line: &Chart<'_>) -> Result<(), Stop> {
        self.leave_chart();
        let (default_every, filename) = match &self.peer {
            Peer::Plugin {
                filename,
                update_every,
            } => (*update_every, filename.as_str()),
            Peer::Child(child) => (child.update_every, ""),
        };
        let update_every = line
            .update_every
            .map_or(default_every, |every| u32::try_from(every).unwrap_or(0));
        let kind = lossy(line.kind);
        let id = lossy(line.id);
        let host = self.host();
        // a definition without options leaves a hidden chart hidden
        let hidden = match line.options {
            Some(options) => options.hidden,
            None => host
                .chart_by_id(&format!("{kind}.{id}"))
                .is_some_and(|c| c.flags().contains(ChartFlags::HIDDEN)),
        };
        let name = line.name.map(lossy).unwrap_or_default();
        let title = lossy(line.title);
        let units = lossy(line.units);
        let family = line.family.map(lossy).unwrap_or_default();
        let context = line.context.map(lossy).unwrap_or_default();
        let plugin = line.plugin.map(lossy);
        let module = line.module.map(lossy).unwrap_or_default();
        let spec = ChartSpec {
            type_id: &kind,
            id: &id,
            name: &name,
            title: &title,
            units: &units,
            family: &family,
            context: &context,
            plugin: plugin.as_deref().unwrap_or(filename),
            module: &module,
            priority: line.priority,
            update_every,
            chart_type: line.chart_type,
            obsolete: line.options.is_some_and(|o| o.obsolete),
            hidden,
            store_first: line.options.is_some_and(|o| o.store_first),
        };
        let (_, now) = self.now();
        let chart = match host.define_chart(&spec, now) {
            Ok(chart) => chart,
            Err(error) => {
                // as C: the lines of this chart then fail for want of one
                tracing::warn!(chart = %format!("{kind}.{id}"), %error, "cannot create the chart");
                return Ok(());
            }
        };
        let obsolete = spec.obsolete;
        self.record_definition(&chart);
        self.sweep(now);
        if let Some(selected) = self.selected.get_mut(self.current) {
            let at = selected.cache.remember(chart);
            if !obsolete {
                selected.cache.put_slot(line.slot, at);
            }
            self.scope = Some(at);
        }
        Ok(())
    }

    pub(crate) fn define_dimension(&mut self, line: &Dimension<'_>) -> Result<(), Stop> {
        let (_, now) = self.now();
        let state = self.chart_state()?;
        let id = lossy(line.id);
        let name = line.name.map(lossy).unwrap_or_default();
        let float = match line.value_type {
            Some(value_type) => value_type == ValueType::Float,
            None => state.chart.dimension(&id).is_some_and(|d| d.info().float),
        };
        let spec = DimensionSpec {
            id: &id,
            name: &name,
            algorithm: line.algorithm,
            // C keeps 32 bits of them
            multiplier: line.multiplier as i32,
            divisor: line.divisor as i32,
            hidden: line.hidden,
            ignore_resets: line.no_reset_detection,
            float,
            obsolete: line.obsolete,
        };
        let dim = match state.chart.define_dimension(&spec, now) {
            Ok(dim) => dim,
            // removed since we looked: the peer did nothing wrong
            Err(nd_model::DefineError::Removed) => return Ok(()),
            // so was its host, or the daemon ends
            Err(nd_model::DefineError::Closed) => return Err(Stop::Retry),
            Err(_) => return Err(broken("cannot create the dimension")),
        };
        let at = state.remember(dim);
        state.put_slot(line.slot, at);
        Ok(())
    }

    pub(crate) fn variable(&mut self, line: &Variable<'_>) -> Result<(), Stop> {
        let Some(value) = line.value else {
            return Ok(());
        };
        let global = match line.scope {
            VariableScope::Host => true,
            VariableScope::Chart => false,
            VariableScope::Current => self.scope.is_none(),
        };
        let name = lossy(line.name);
        let (value, _) = number::f64_prefix(value.raw());
        if global {
            self.host().set_variable(&name, value);
        } else {
            self.chart_state()?.chart.set_variable(&name, value);
        }
        Ok(())
    }

    /// The label shows at once, as in C; `CLABEL_COMMIT` then removes those that were not named again.
    pub(crate) fn chart_label(&mut self, line: &ChartLabel<'_>) -> Result<(), Stop> {
        let chart = self.chart_state()?.chart.clone();
        let mut one = Labels::default();
        one.add(line.name, line.value, label_source(line.source));
        // a label without a usable name counts for `CLABEL_COMMIT` too
        let group = self.chart_labels.get_or_insert_with(Labels::default);
        let Some(label) = one.iter().next() else {
            return Ok(());
        };
        if group.len() < MAX_LABELS {
            group.merge(&one);
        }
        let known = chart.labels().clone();
        let value = known.get(&label.name);
        // definitions repeat: a label that is there costs no copy of the set
        if value != Some(&label.value) && (value.is_some() || known.len() < MAX_LABELS) {
            chart.change_labels(|own| {
                own.merge(&one);
            });
        }
        Ok(())
    }

    pub(crate) fn chart_label_commit(&mut self) -> Result<(), Stop> {
        let labels = self.chart_labels.take();
        let state = self.chart_state()?;
        let labels = labels.ok_or(broken("CLABEL_COMMIT without CLABEL"))?;
        state.chart.change_labels(|known| {
            known.commit(&labels);
        });
        Ok(())
    }
}
