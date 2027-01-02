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
mod tests;
