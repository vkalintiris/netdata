// SPDX-License-Identifier: GPL-3.0-or-later
//! What the sampler needs from the kernel, as traits so that its arithmetic and its handling of refusals are tested
//! without counters.

use std::io;

use crate::events::Spec;

/// One read of a counter: its count since it was opened, and for how many nanoseconds it was wanted and was really
/// counting. The two times differ when the kernel has more counters to run than the processor can hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reading {
    pub value: u64,
    pub time_enabled: u64,
    pub time_running: u64,
}

pub trait Kernel {
    type Counter: Counter;

    /// Opens a counter of everything that runs on one processor, in the group of `leader` if there is one.
    fn open(
        &mut self,
        spec: Spec,
        cpu: u32,
        leader: Option<&Self::Counter>,
    ) -> io::Result<Self::Counter>;
}

/// An open counter. Dropping it closes it.
pub trait Counter {
    fn read(&mut self) -> io::Result<Reading>;

    /// Switches the group that this counter leads off and on again, so that the kernel schedules it anew.
    fn restart_group(&self) -> io::Result<()>;
}
