// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries that give one value of a chart.
use crate::{ChartRef, sys::lookup as sys};
use std::{
    ffi::{CStr, c_void},
    ptr::NonNull,
};

pub use sys::LookupAnswer;

/// What a query asks for.
#[derive(Clone, Copy, Debug)]
pub struct Lookup<'a> {
    /// A simple pattern for the dimensions. Empty for all.
    pub dimensions: &'a CStr,
    /// How the samples become one value, such as `average`. An unknown name is the average.
    pub time_group: &'a CStr,
    /// What the time group does with the samples. Empty for one that needs nothing.
    pub condition: &'a CStr,
    /// Where the time starts, in seconds since 1970. Below 0 it is relative to `before`, and 0 is the first sample.
    pub after: i64,
    /// Where it ends, in seconds since 1970. Below 0 it is relative to the clock, and 0 is the last sample.
    pub before: i64,
    /// Bits of the options of a query, `src/web/api/maps/rrdr_options.h`.
    pub options: u64,
}

impl ChartRef<'_> {
    /// One value from the stored samples. It can wait for the disk.
    pub fn lookup(self, lookup: &Lookup<'_>, scratch: &mut Scratch) -> LookupAnswer {
        let condition = lookup.condition;
        let lookup = sys::Lookup {
            dimensions: lookup.dimensions.as_ptr(),
            time_group: lookup.time_group.as_ptr(),
            condition: match condition.is_empty() {
                true => std::ptr::null(),
                false => condition.as_ptr(),
            },
            after: lookup.after,
            before: lookup.before,
            options: lookup.options,
        };
        // SAFETY: the chart is kept, the texts are valid for the call, and nobody else has the memory.
        unsafe { sys::nd_agent_chart_lookup(self.as_ptr(), &lookup, scratch.0.as_ptr()) }
    }
}

/// The memory that queries of one thread use one after the other. It grows with the largest one, so keep it for one round of
/// queries.
///
/// Invariant: it owns a `ONEWAYALLOC` of C.
pub struct Scratch(NonNull<c_void>);

impl Scratch {
    /// It starts small.
    #[expect(clippy::new_without_default, reason = "it is not a value")]
    pub fn new() -> Self {
        // SAFETY: it has no conditions, and never returns null.
        Self(unsafe { NonNull::new_unchecked(sys::onewayalloc_create(0)) })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // SAFETY: this value owns the memory and gives it back once.
        unsafe { sys::onewayalloc_destroy(self.0.as_ptr()) }
    }
}
