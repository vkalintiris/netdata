// SPDX-License-Identifier: GPL-3.0-or-later
//! Gives back the memory that a burst of work leaves in the allocator.
//!
//! glibc gives back only the end of an arena. A buffer that lives longer and lies there keeps everything before it, for
//! example hundreds of MB after some large queries at once.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::frame::Parts;
use crate::shutdown::Step;

/// So much more than after the last time is worth the work: less comes and goes all the time.
const WORTH: usize = 32 << 20;
/// Memory that was free at so many looks in a row is not needed.
const LOOKS: usize = 3;
/// A look visits every free piece and blocks the arena meanwhile. With millions of them it is made less often: it takes no
/// more than this part of the time.
const SHARE: u32 = 100;

/// Larger buffers are mapped, and given back at once. glibc raises its limit of 128 KiB by itself, but no longer when the trim
/// threshold is set, and then each answer of some MB is a new mapping: half the answers per second. A higher value than this
/// brings no more speed; memory of an idle daemon stays the same.
const MMAP_THRESHOLD: usize = 4 << 20;

/// Limits the arenas of glibc and when it gives memory back. Zero keeps its default. Other allocators have no such limits.
pub fn tune(arenas: usize, trim_threshold: usize) {
    nd_sys::tune_malloc(arenas, trim_threshold, MMAP_THRESHOLD);
}

#[derive(Default)]
struct Trimmer {
    /// Bytes that are resident and not in use, at the last looks.
    seen: VecDeque<usize>,
    /// What stayed after the last time: stacks, mapped files, free pieces smaller than a page.
    left: Option<usize>,
    pause_until: Option<Instant>,
}

/// Bytes of the process that are in memory and that no buffer uses.
fn unused() -> Option<usize> {
    let held = nd_sys::allocator()?;
    let used = held.arenas.saturating_sub(held.free) + held.mapped;
    let anonymous = nd_sys::anonymous_memory()?;
    Some(anonymous.saturating_sub(used))
}

impl Trimmer {
    const EVERY: Duration = Duration::from_secs(1);

    fn look(&mut self) {
        let start = Instant::now();
        if self.pause_until.is_some_and(|until| start < until) {
            return;
        }
        let Some(unused) = unused() else { return };
        if self.is_due(unused) {
            nd_sys::trim_malloc();
            self.trimmed(self::unused().unwrap_or(unused));
        }
        self.pause_until = start.checked_add(start.elapsed() * SHARE);
    }

    fn is_due(&mut self, unused: usize) -> bool {
        let left = self.left.get_or_insert(unused);
        *left = unused.min(*left);
        let enough = left.saturating_add(WORTH);
        if self.seen.len() == LOOKS {
            self.seen.pop_front();
        }
        self.seen.push_back(unused);
        self.seen.len() == LOOKS && self.seen.iter().all(|unused| *unused > enough)
    }

    fn trimmed(&mut self, left: usize) {
        self.left = Some(left);
        self.seen.clear();
    }
}

pub fn start(parts: &mut Parts) {
    let mut trimmer = Trimmer::default();
    parts.every_blocking(
        Step::Maintenance,
        "unused memory",
        Trimmer::EVERY,
        move || trimmer.look(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: usize = 1 << 20;

    #[test]
    fn memory_goes_back_when_it_stays_unused() {
        let mut trimmer = Trimmer::default();
        let looks = |trimmer: &mut Trimmer, looks: &[usize]| -> Vec<bool> {
            looks.iter().map(|mb| trimmer.is_due(mb * MB)).collect()
        };
        assert_eq!(looks(&mut trimmer, &[10, 11, 40, 41]), [false; 4]);
        // it is used again in between
        assert_eq!(looks(&mut trimmer, &[300, 300, 20, 300, 300]), [false; 5]);
        assert_eq!(looks(&mut trimmer, &[300]), [true]);
        // what cannot go back is not tried again and again
        trimmer.trimmed(100 * MB);
        assert_eq!(looks(&mut trimmer, &[100, 110, 120, 130]), [false; 4]);
        assert_eq!(looks(&mut trimmer, &[140, 140, 140]), [false, false, true]);
    }

    #[test]
    #[cfg(target_env = "gnu")]
    fn free_pieces_between_used_ones_go_back() {
        // the other tests use memory too
        nd_test::alone!(|| {
            // each below the limit from which glibc maps a buffer
            let mut kept: Vec<Vec<u8>> = (0..4096).map(|_| vec![1; 64 << 10]).collect();
            let before = unused().unwrap();
            let mut number = 0;
            kept.retain(|_| {
                number += 1;
                number % 16 == 0
            });
            let freed = unused().unwrap();
            assert!(freed > before + 128 * MB, "{before} {freed}");
            nd_sys::trim_malloc();
            let left = unused().unwrap();
            assert!(left < before + 32 * MB, "{before} {freed} {left}");
            drop(kept);
        });
    }
}
