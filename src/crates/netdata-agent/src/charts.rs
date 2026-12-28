// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of a host that are in memory.
use crate::{
    Host, Instance, Labels, Text,
    labels::Pairs,
    sys::{Bytes, charts as sys},
    text::c_text,
    walk::Walk,
};
use std::{
    iter::FusedIterator,
    marker::PhantomData,
    mem::MaybeUninit,
    ptr::{self, NonNull},
    rc::Rc,
};

impl Host {
    /// The charts of the host, in the order in which they were added.
    pub fn charts(&self) -> Charts {
        Charts {
            host: self.clone(),
            walk: Walk::new(),
        }
    }

    /// The chart with this id, such as `system.cpu`. Its name is not enough.
    pub fn chart(&self, id: &[u8]) -> Option<Chart> {
        let id = c_text(id)?;
        // SAFETY: the host is kept, and the id ends with a NUL.
        let raw = unsafe { sys::rrdset_acquire(self.as_ptr(), id.as_ptr()) };
        // SAFETY: the function gives a reference to its caller, or null.
        unsafe { Chart::from_raw(raw, self) }
    }
}

impl Instance {
    /// The chart of the instance. An instance without one is not collected any more.
    pub fn chart(&self) -> Option<Chart> {
        // SAFETY: this value holds the instance.
        let raw = unsafe { sys::rrdinstance_rrdset_acquire(self.as_ptr()) };
        // SAFETY: the function gives a reference to its caller, or null.
        unsafe { Chart::from_raw(raw, self.context().host()) }
    }
}

/// An iterator over the charts of a host. The rules are those of [`Contexts`](crate::Contexts).
pub struct Charts {
    host: Host,
    walk: Walk<Chart>,
}

impl Iterator for Charts {
    type Item = Chart;

    fn next(&mut self) -> Option<Chart> {
        self.walk.step(|last| {
            let after = last.map_or(ptr::null_mut(), |chart| chart.0.reference.0.as_ptr());
            // SAFETY: the walk holds the host and the last chart, which is one of the host.
            let raw = unsafe { sys::nd_agent_chart_next(self.host.as_ptr(), after) };
            // SAFETY: the function gives a reference to its caller, or null.
            unsafe { Chart::from_raw(raw, &self.host) }
        })
    }
}

impl FusedIterator for Charts {}

/// A chart, with a reference that keeps it in memory, also when somebody deletes it. What can be asked of it is in
/// [`ChartRef`].
///
/// It keeps its host open. Hold it for one request, and never store it.
#[derive(Clone)]
pub struct Chart(Rc<Held>);

/// The reference goes back before the host does.
struct Held {
    reference: ChartReference,
    /// Only so that it is kept.
    _host: Host,
}

impl Chart {
    /// # Safety
    /// The caller owns a reference on `raw`, a chart of `host`, and does not use it again; or `raw` is null.
    unsafe fn from_raw(raw: *mut sys::RRDSET_ACQUIRED, host: &Host) -> Option<Self> {
        NonNull::new(raw).map(|raw| {
            Self(Rc::new(Held {
                reference: ChartReference(raw),
                _host: host.clone(),
            }))
        })
    }

    /// The chart itself.
    pub fn get(&self) -> ChartRef<'_> {
        self.0.reference.chart()
    }
}

/// A reference on a chart that does not keep the host. Any thread may give it back. Most code wants a [`Chart`].
///
/// Invariant: it owns one reference on the chart, whose host is not freed before this is dropped.
pub struct ChartReference(NonNull<sys::RRDSET_ACQUIRED>);

// SAFETY: a reference belongs to no thread.
unsafe impl Send for ChartReference {}

impl ChartReference {
    /// # Safety
    /// The caller owns a reference on `raw` and does not use it again. The host of the chart is not freed before this value is
    /// dropped.
    pub unsafe fn from_raw(raw: NonNull<sys::RRDSET_ACQUIRED>) -> Self {
        Self(raw)
    }

    /// The chart itself.
    pub fn chart(&self) -> ChartRef<'_> {
        // SAFETY: this value holds the chart, which is never null.
        unsafe { ChartRef::from_ptr(sys::rrdset_acquired_to_rrdset(self.0.as_ptr())) }
    }
}

impl Drop for ChartReference {
    fn drop(&mut self) {
        // SAFETY: this value owns the reference and gives it back once.
        unsafe { sys::rrdset_acquired_release(self.0.as_ptr()) }
    }
}

/// A chart that somebody keeps for `'a`.
#[derive(Clone, Copy)]
pub struct ChartRef<'a> {
    raw: NonNull<sys::RRDSET>,
    kept: PhantomData<&'a ChartReference>,
}

/// The texts of a chart at one moment. The Agent can change them at any time, except the id.
#[derive(Clone, Debug)]
pub struct ChartTexts {
    /// The id, such as `disk_space./`. It never changes.
    pub id: Text,
    /// The name, which people can change.
    pub name: Text,
    /// The id of its context.
    pub context: Text,
    /// Where a dashboard shows it below the context.
    pub family: Text,
    /// The unit of the values, such as `KiB/s`.
    pub units: Text,
}

impl<'a> ChartRef<'a> {
    /// The way for a chart that C keeps, and for one that somebody knows by its address.
    ///
    /// # Safety
    /// `chart` is one of the Agent, and it is not freed during `'a`: C keeps it, or somebody has a reference on it, or it stays
    /// in the index of its host.
    pub unsafe fn from_ptr(chart: *mut sys::RRDSET) -> Self {
        Self {
            // SAFETY: the caller promises that it is a chart.
            raw: unsafe { NonNull::new_unchecked(chart) },
            kept: PhantomData,
        }
    }

    /// The chart for C. Its address tells it from all others as long as it is kept.
    pub fn as_ptr(self) -> *mut sys::RRDSET {
        self.raw.as_ptr()
    }

    /// The texts that the chart has now.
    pub fn texts(self) -> ChartTexts {
        let mut texts = MaybeUninit::uninit();
        // SAFETY: the chart is kept, and `texts` is a place to write to.
        unsafe { sys::nd_agent_chart_texts(self.as_ptr(), texts.as_mut_ptr()) };
        // SAFETY: C has written `texts`.
        let texts = unsafe { texts.assume_init() };
        // SAFETY: each reference is ours, and it is used once.
        let text = |raw| unsafe { Text::from_raw(raw) };
        ChartTexts {
            id: text(texts.id),
            name: text(texts.name),
            context: text(texts.context),
            family: text(texts.family),
            units: text(texts.units),
        }
    }

    /// The labels that the chart has now.
    pub fn labels(self) -> Labels {
        // SAFETY: the chart is kept, and C gets the room that it is told of. It writes the labels as this wants them.
        unsafe {
            Pairs::read(|pairs, capacity| {
                sys::nd_agent_chart_labels(self.as_ptr(), pairs, capacity)
            })
        }
    }

    /// How many labels, with their values, both charts have.
    pub fn common_labels(self, other: ChartRef<'_>) -> usize {
        // SAFETY: both charts are kept.
        unsafe { sys::nd_agent_chart_common_labels(self.as_ptr(), other.as_ptr()) }
    }

    /// How the chart is collected.
    pub fn state(self) -> sys::ChartState {
        // SAFETY: the chart is kept.
        unsafe { sys::nd_agent_chart_state(self.as_ptr()) }
    }

    /// The times of the first and of the last sample in the database, 0 without one.
    pub fn stored(self) -> (i64, i64) {
        let (mut first, mut last) = (0, 0);
        // SAFETY: the chart is kept, and the others are places to write to.
        unsafe { sys::nd_agent_chart_stored(self.as_ptr(), &mut first, &mut last) };
        (first, last)
    }

    /// A number of the first dimension with this id or name.
    pub fn dimension(self, name: &[u8], reading: sys::Reading) -> Option<f64> {
        let mut value = 0.0;
        let name = Bytes::of(name);
        // SAFETY: the chart is kept, the name is valid for the call, and `value` is a place to write to.
        unsafe { sys::nd_agent_chart_dimension(self.as_ptr(), name, reading, &mut value) }
            .then_some(value)
    }

    /// The value of a variable that a collector has set for the chart.
    pub fn variable(self, name: &[u8]) -> Option<f64> {
        let mut value = 0.0;
        // SAFETY: as in `dimension`.
        unsafe { sys::nd_agent_chart_variable(self.as_ptr(), Bytes::of(name), &mut value) }
            .then_some(value)
    }
}
