// SPDX-License-Identifier: GPL-3.0-or-later
//! A chart whose description comes from another crate, written to the sink without a table.

use nd_collect::{ChartSink, ChartSpec, DimensionSpec, Sink};

#[derive(Default)]
pub(crate) struct Direct {
    chart: Option<Box<dyn ChartSink>>,
    /// The ids of the dimensions, by their positions.
    known: Vec<String>,
}

impl Direct {
    /// Creates the chart and the dimensions that are new, and stores one value for each. `created` is called for a new chart,
    /// before its first values.
    pub fn update<'a>(
        &mut self,
        sink: &dyn Sink,
        spec: &ChartSpec<'_>,
        dims: impl IntoIterator<Item = (DimensionSpec<'a>, i64)>,
        created: impl FnOnce(),
    ) {
        let is_new = self.chart.is_none();
        let chart = self.chart.get_or_insert_with(|| sink.chart(spec));
        if is_new {
            created();
        }
        let mut values = vec![None; self.known.len()];
        for (dim, value) in dims {
            match self.known.iter().position(|id| id == dim.id) {
                Some(at) => {
                    if let Some(slot) = values.get_mut(at) {
                        *slot = Some(value);
                    }
                }
                None => {
                    chart.add_dimension(&dim);
                    self.known.push(dim.id.to_owned());
                    values.push(Some(value));
                }
            }
        }
        if values.iter().any(Option::is_some) && chart.update(&values).is_err() {
            *self = Self::default();
        }
    }
}
