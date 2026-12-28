// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries that give one value of a chart: `src/web/api/queries/query-rust.c`, and two functions of
//! `src/libnetdata/onewayalloc/onewayalloc.c`. The caller may hold the lock of an alert engine.
use super::*;
use charts::RRDSET;

/// What `nd_agent_chart_lookup` asks for. The texts end with a NUL.
#[repr(C)]
pub struct Lookup {
    /// A simple pattern for the dimensions. Empty for all.
    pub dimensions: *const c_char,
    /// How the samples become one value, such as `average`. An unknown name is the average.
    pub time_group: *const c_char,
    /// What the time group does with the samples, or null. Only some time groups have it.
    pub condition: *const c_char,
    /// Where the time starts: seconds since 1970. Below 0 it is relative to `before`, and 0 is the first sample.
    pub after: i64,
    /// Where it ends: seconds since 1970. Below 0 it is relative to the clock, and 0 is the last sample.
    pub before: i64,
    /// Bits of `RRDR_OPTIONS`.
    pub options: u64,
}

/// The answer to a [`Lookup`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LookupAnswer {
    /// As the API gives it: 200 if the query worked. Else the rest says nothing.
    pub status: i32,
    /// There is no sample in the time asked for.
    pub is_empty: bool,
    /// Not a number when there is none.
    pub value: f64,
    /// Where the time that the value is about starts, in seconds since 1970.
    pub after: i64,
    /// Where it ends.
    pub before: i64,
}

unsafe extern "C" {
    /// Asks the chart for one value, from its samples of tier 0, as a query of the alerts in the Agent's statistics. Somebody
    /// keeps the chart for the call. `scratch` is a `ONEWAYALLOC`; what is in it is forgotten first.
    ///
    /// Reads the database and may wait for the disk. Takes the locks of the chart's dimensions and of the database inside.
    pub fn nd_agent_chart_lookup(
        chart: *mut RRDSET,
        lookup: *const Lookup,
        scratch: *mut c_void,
    ) -> LookupAnswer;

    /// Makes a `ONEWAYALLOC`, the memory for the queries of one thread. A `size_hint` of 0 is the usual size. The caller owns
    /// it and gives it back with `onewayalloc_destroy`. Takes no lock.
    pub fn onewayalloc_create(size_hint: usize) -> *mut c_void;

    /// Frees a `ONEWAYALLOC` with all that is in it. Takes no lock.
    pub fn onewayalloc_destroy(owa: *mut c_void);
}
