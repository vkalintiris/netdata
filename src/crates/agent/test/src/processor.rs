// SPDX-License-Identifier: GPL-3.0-or-later
use std::time::Duration;

use nix::time::{ClockId, clock_gettime};

/// The processor time that this thread takes for `work`, which a busy machine hardly stretches. For a comparison of a small
/// and a large input. Not on Windows, which counts it in steps that are too long; `getrusage` does so too.
pub fn processor_time(work: impl FnOnce()) -> Duration {
    let used = || -> Duration {
        let time = clock_gettime(ClockId::CLOCK_THREAD_CPUTIME_ID);
        time.expect("the clock of this thread").into()
    };
    let start = used();
    work();
    used() - start
}
