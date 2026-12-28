// SPDX-License-Identifier: GPL-3.0-or-later
//! The functions of `sys::charts`, and the charts that a test sets up.
use super::{
    Shared,
    hosts::share_labels,
    objects::{ChartData, Data, Dimension, Kind, Place},
    opaque, with,
};
use crate::sys::{
    Bytes,
    charts::{ChartState, ChartTexts, RRDSET, RRDSET_ACQUIRED, Reading},
    contexts::RRDINSTANCE_ACQUIRED,
    hosts::RRDHOST,
    text::STRING,
};
use std::ffi::{CStr, c_char};

/// A chart of the fake Agent. An instance with the same id belongs to it.
#[derive(Clone, Copy)]
pub struct FakeChart(pub(super) Place);

impl FakeChart {
    pub(super) fn find_or_add(host: Place, id: &str) -> Self {
        Self(Place::find_or_add(Some(host), Kind::Chart, id, |state| {
            Data::Chart(ChartData {
                name: state.share(id),
                context: None,
                family: None,
                units: None,
                labels: Vec::new(),
                state: ChartState {
                    every: 1,
                    is_shown: true,
                    ..ChartState::default()
                },
                stored: (0, 0),
                dimensions: Vec::new(),
                variables: Vec::new(),
            })
        }))
    }

    /// Changes the name, the context, the family and the units.
    pub fn set_texts(self, texts: [&str; 4]) -> Self {
        let texts = with(|state| texts.map(|text| state.share(text)));
        self.change(|chart| {
            [chart.name, chart.context, chart.family, chart.units] = texts;
        })
    }

    /// Replaces all labels.
    pub fn set_labels(self, pairs: &[(&str, &str)]) -> Self {
        let pairs = share_labels(pairs);
        self.change(|chart| {
            chart.labels = pairs;
            chart.state.labels_version += 1;
        })
    }

    /// Changes how it is collected. Whether the host has it in its index comes from [`delete`](Self::delete).
    pub fn set_state(self, change: impl FnOnce(&mut ChartState)) -> Self {
        self.change(|chart| change(&mut chart.state))
    }

    /// Changes the times of the first and of the last sample in the database.
    pub fn set_stored(self, first: i64, last: i64) -> Self {
        self.change(|chart| chart.stored = (first, last))
    }

    /// Adds a dimension with the numbers of its last sample: what is stored, what was collected, and when.
    pub fn add_dimension(self, id: &str, name: &str, last: (f64, f64, i64)) -> Self {
        let (id, name) = with(|state| (state.share(id), state.share(name)));
        let (stored, collected, at) = last;
        self.change(|chart| {
            chart.dimensions.push(Dimension {
                id,
                name,
                stored,
                collected,
                at,
            });
        })
    }

    /// Sets a variable of the chart, which has none with this name yet.
    pub fn add_variable(self, name: &str, value: f64) -> Self {
        let name = name.as_bytes().into();
        self.change(|chart| chart.variables.push((name, value)))
    }

    /// Deletes the chart. When it is held, it stays usable.
    pub fn delete(self) {
        self.0.delete();
    }

    fn change(self, change: impl FnOnce(&mut ChartData)) -> Self {
        self.0.change(|object| {
            let Data::Chart(chart) = &mut object.data else {
                unreachable!("this is a chart");
            };
            change(chart);
        });
        self
    }
}

/// Reads a chart that Rust may use, or gives the empty value.
fn read<R: Default>(
    function: &str,
    chart: *mut RRDSET,
    read: impl FnOnce(&ChartData, bool) -> R,
) -> R {
    with(|state| {
        if !state.usable(function, Kind::Chart, chart) {
            return R::default();
        }
        let object = state.object(chart.addr());
        let Data::Chart(data) = &object.data else {
            unreachable!("this is a chart");
        };
        read(data, !object.deleted)
    })
}

fn is(text: &Shared, wanted: &[u8]) -> bool {
    text.as_ref().map_or(&b""[..], |text| text.as_bytes()) == wanted
}

/// Finds the chart of a host, and takes a reference.
fn acquire(host: usize, id: &CStr) -> *mut RRDSET_ACQUIRED {
    opaque(with(|state| {
        let chart = state.find(Some(host), Kind::Chart, &id.into());
        chart.inspect(|chart| state.object(*chart).held += 1)
    }))
}

agent_functions! { charts:
    fn rrdset_acquire(host: *mut RRDHOST, id: *const c_char) -> *mut RRDSET_ACQUIRED {
        if !with(|state| state.usable("rrdset_acquire", Kind::Host, host)) {
            return opaque(None);
        }
        // SAFETY: the caller gives a text with a NUL at the end.
        acquire(host.addr(), unsafe { CStr::from_ptr(id) })
    }

    fn rrdset_acquired_release(chart: *mut RRDSET_ACQUIRED) {
        with(|state| state.release("rrdset_acquired_release", Kind::Chart, chart));
    }

    fn rrdset_acquired_to_rrdset(chart: *mut RRDSET_ACQUIRED) -> *mut RRDSET {
        with(|state| state.usable("rrdset_acquired_to_rrdset", Kind::Chart, chart));
        chart.cast()
    }

    fn rrdinstance_rrdset_acquire(instance: *mut RRDINSTANCE_ACQUIRED) -> *mut RRDSET_ACQUIRED {
        let there = with(|state| {
            let usable = state.usable("rrdinstance_rrdset_acquire", Kind::Instance, instance);
            usable.then(|| (state.host_of(instance.addr()), state.object(instance.addr()).id.clone()))
        });
        there.map_or(opaque(None), |(host, id)| acquire(host, &id))
    }

    fn nd_agent_chart_next(host: *mut RRDHOST, after: *mut RRDSET_ACQUIRED) -> *mut RRDSET_ACQUIRED {
        opaque(with(|state| {
            let usable = state.usable("nd_agent_chart_next", Kind::Host, host);
            usable.then(|| state.next("nd_agent_chart_next", Some(host.addr()), Kind::Chart, after)).flatten()
        }))
    }

    fn nd_agent_chart_texts(chart: *mut RRDSET, texts: *mut ChartTexts) {
        let found = read("nd_agent_chart_texts", chart, |chart, _| {
            [&chart.name, &chart.context, &chart.family, &chart.units].map(Clone::clone)
        });
        let id = with(|state| {
            let id = state.objects.get(&chart.addr()).map(|object| object.id.to_string_lossy().into_owned());
            state.share(&id.unwrap_or_default())
        });
        let [name, context, family, units] = found;
        let given = [id, name, context, family, units].map(|text| with(|state| state.give(&text)));
        let [id, name, context, family, units] = given;
        // SAFETY: the caller gives a place to write to.
        unsafe { texts.write(ChartTexts { id, name, context, family, units }) };
    }

    fn nd_agent_chart_labels(chart: *mut RRDSET, pairs: *mut *mut STRING, capacity: usize) -> usize {
        let labels = read("nd_agent_chart_labels", chart, |chart, _| chart.labels.clone());
        // SAFETY: the caller gives the room.
        with(|state| unsafe { state.copy_labels(&labels, pairs, capacity) })
    }

    fn nd_agent_chart_common_labels(a: *mut RRDSET, b: *mut RRDSET) -> usize {
        let of = |chart| read("nd_agent_chart_common_labels", chart, |chart, _| chart.labels.clone());
        let b = of(b);
        of(a).iter().filter(|label| b.contains(label)).count()
    }

    fn nd_agent_chart_state(chart: *mut RRDSET) -> ChartState {
        read("nd_agent_chart_state", chart, |chart, is_indexed| ChartState { is_indexed, ..chart.state })
    }

    fn nd_agent_chart_stored(chart: *mut RRDSET, first: *mut i64, last: *mut i64) {
        let stored = read("nd_agent_chart_stored", chart, |chart, _| chart.stored);
        // SAFETY: the caller gives two places to write to.
        unsafe {
            first.write(stored.0);
            last.write(stored.1);
        }
    }

    fn nd_agent_chart_dimension(
        chart: *mut RRDSET,
        name: Bytes,
        reading: Reading,
        value: *mut f64,
    ) -> bool {
        // SAFETY: the bytes are valid for the call.
        let name = unsafe { name.get() };
        let found = read("nd_agent_chart_dimension", chart, |chart, _| {
            let mut dimensions = chart.dimensions.iter();
            let one = dimensions.find(|one| is(&one.id, name) || is(&one.name, name))?;
            Some(match reading {
                Reading::Stored => one.stored,
                Reading::Collected => one.collected,
                Reading::CollectedAt => one.at as f64,
            })
        });
        // SAFETY: the caller gives a place to write to.
        found.map(|found| unsafe { value.write(found) }).is_some()
    }

    fn nd_agent_chart_variable(chart: *mut RRDSET, name: Bytes, value: *mut f64) -> bool {
        // SAFETY: the bytes are valid for the call.
        let name = unsafe { name.get() };
        let found = read("nd_agent_chart_variable", chart, |chart, _| {
            chart.variables.iter().find(|(its, _)| **its == *name).map(|(_, value)| *value)
        });
        // SAFETY: the caller gives a place to write to.
        found.map(|found| unsafe { value.write(found) }).is_some()
    }
}
