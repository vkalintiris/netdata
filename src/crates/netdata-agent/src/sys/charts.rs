// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of a host that are in memory: `src/database/rrdset-rust.c`, three functions of `src/database/rrdset-index-id.c`,
//! and one of `src/database/contexts/rrdcontext-instance.c`.
//!
//! A chart that comes as `RRDSET` is one that somebody keeps for the call: the caller with a reference, or its caller. The
//! caller of the functions here may hold the lock of an alert engine: none of them waits for one.
use super::*;
use contexts::RRDINSTANCE_ACQUIRED;
use hosts::RRDHOST;
use text::STRING;

agent_types! {
    /// A chart.
    RRDSET = struct rrdset;
    /// A reference to a chart.
    RRDSET_ACQUIRED = struct rrdset_acquired;
}

/// The texts of a chart, all of one moment. The receiver owns one reference on each, and gives it back with
/// `string_freez`.
#[repr(C)]
pub struct ChartTexts {
    /// Never changes.
    pub id: *mut STRING,
    pub name: *mut STRING,
    pub context: *mut STRING,
    pub family: *mut STRING,
    pub units: *mut STRING,
}

/// How a chart is collected.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ChartState {
    /// Seconds between two samples.
    pub every: i32,
    /// Another number when the labels of the chart are others.
    pub labels_version: u32,
    /// The time of the last sample, 0 without one.
    pub last: i64,
    /// How many there were since the chart is in memory.
    pub samples: u64,
    /// The chart is not collected any more.
    pub is_obsolete: bool,
    /// The API shows the chart: it is not obsolete, or its child still sends its past.
    pub is_shown: bool,
    /// The host has the chart in its index. It has not once somebody deletes the chart.
    pub is_indexed: bool,
}

/// Which number of a dimension.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reading {
    /// The last value in the database.
    Stored,
    /// The last value that was collected.
    Collected,
    /// The time of that.
    CollectedAt,
}

unsafe extern "C" {
    /// Looks up a chart of a host by its id. Returns null when the host does not have it. The caller owns the reference
    /// and gives it back with `rrdset_acquired_release`.
    ///
    /// Also gives an obsolete chart, and does not count as a use that keeps one in memory. Takes the lock of the index of the
    /// charts inside.
    pub fn rrdset_acquire(host: *mut RRDHOST, id: *const c_char) -> *mut RRDSET_ACQUIRED;

    /// Gives back a reference. The host of the chart is still there.
    ///
    /// After the last one, a chart that is not in the index any more is freed by whoever changes the index next, on that thread. May
    /// take the lock of the index inside.
    pub fn rrdset_acquired_release(chart: *mut RRDSET_ACQUIRED);

    /// The chart of a reference. It is valid as long as the reference is held. Takes no lock.
    pub fn rrdset_acquired_to_rrdset(chart: *mut RRDSET_ACQUIRED) -> *mut RRDSET;

    /// The chart of an instance that the caller holds. Returns null when there is none in memory, as for an instance that is not
    /// collected any more. The caller owns the reference and gives it back with `rrdset_acquired_release`.
    ///
    /// Takes the lock of the index of the charts inside.
    pub fn rrdinstance_rrdset_acquire(instance: *mut RRDINSTANCE_ACQUIRED) -> *mut RRDSET_ACQUIRED;

    /// The next chart of a host after `after`, in the order in which they were added, or null at the end. A null `after`
    /// gives the first one. The caller owns the result and gives it back with `rrdset_acquired_release`.
    ///
    /// The caller holds `after` and keeps it. The step also works when that chart was deleted in the meantime, and it skips
    /// deleted charts. Takes the lock of the index's list inside.
    pub fn nd_agent_chart_next(
        host: *mut RRDHOST,
        after: *mut RRDSET_ACQUIRED,
    ) -> *mut RRDSET_ACQUIRED;

    /// Writes the texts of a chart. Takes the lock of the texts of the chart inside.
    pub fn nd_agent_chart_texts(chart: *mut RRDSET, texts: *mut ChartTexts);

    /// Copies references to the labels of a chart, and returns how many it has. The rules are those of
    /// `nd_agent_host_labels`.
    pub fn nd_agent_chart_labels(
        chart: *mut RRDSET,
        pairs: *mut *mut STRING,
        capacity: usize,
    ) -> usize;

    /// How many labels, with their values, both charts have. Takes the locks of both sets inside.
    pub fn nd_agent_chart_common_labels(a: *mut RRDSET, b: *mut RRDSET) -> usize;

    /// Takes no lock: the numbers can be of different moments.
    pub fn nd_agent_chart_state(chart: *mut RRDSET) -> ChartState;

    /// Writes the times of the first and of the last sample in the database, 0 without one. Takes the lock of the index of the
    /// dimensions inside.
    pub fn nd_agent_chart_stored(chart: *mut RRDSET, first: *mut i64, last: *mut i64);

    /// Writes a number of the first dimension with this id or name. Returns false, and writes nothing, if there is none.
    ///
    /// Takes the lock of the index of the dimensions inside.
    pub fn nd_agent_chart_dimension(
        chart: *mut RRDSET,
        name: Bytes,
        reading: Reading,
        value: *mut f64,
    ) -> bool;

    /// Writes the value of a variable that a collector has set for a chart. Returns false, and writes nothing, if there is
    /// none. Takes the lock of the variables inside.
    pub fn nd_agent_chart_variable(chart: *mut RRDSET, name: Bytes, value: *mut f64) -> bool;
}
