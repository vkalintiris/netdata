// SPDX-License-Identifier: GPL-3.0-or-later
//! What the framework does in the way of Windows.

use std::{io, sync::Arc, time::Duration};

use crate::perf::{Perflib, Source};

/// A clock that never steps.
pub(crate) fn uptime() -> Duration {
    nd_sys::since_boot()
}

/// Nothing: a thread that waits for the stop uses [`Stop::sleep`](crate::Stop::sleep), which needs no handle.
#[derive(Default)]
pub(crate) struct Signal;

impl Signal {
    pub(crate) fn raise(&self) {}
}

/// The counters of the registry.
struct Registry;

impl Source for Registry {
    fn data(&self, objects: &[u32], into: &mut Vec<u8>) -> io::Result<()> {
        nd_sys::windows::perf_data(objects, into)
    }
    fn names(&self) -> io::Result<Vec<u8>> {
        nd_sys::windows::perf_names()
    }
}

impl Perflib {
    /// Make one for the program, and share it among its modules.
    pub fn of_this_machine() -> Arc<Self> {
        Self::new(Registry)
    }
}
