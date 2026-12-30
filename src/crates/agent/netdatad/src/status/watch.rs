// SPDX-License-Identifier: GPL-3.0-or-later
//! Saves the status file while the daemon runs.

use std::sync::Arc;
use std::time::Duration;

use super::StatusFile;
use crate::frame::Parts;
use crate::shutdown::Step;

/// Saves the status file every 15 minutes, and when memory becomes short: that may be the last chance to tell.
struct Watch {
    status: Arc<StatusFile>,
    /// The levels of free memory, in percent, and whether it is below them.
    levels: [(f64, bool); 3],
    rounds: u32,
}

impl Watch {
    const EVERY: Duration = Duration::from_secs(13);
    const SAVE_EVERY: Duration = Duration::from_secs(15 * 60);

    fn new(status: Arc<StatusFile>) -> Self {
        Self {
            status,
            levels: [(10.0, false), (5.0, false), (1.0, false)],
            rounds: 0,
        }
    }

    /// Whether free memory fell below a level. It must rise one percent above it before that counts again.
    fn fell(&mut self, free: f64) -> bool {
        let mut fell = false;
        for (level, below) in &mut self.levels {
            if free < *level {
                fell |= !std::mem::replace(below, true);
            } else if free >= *level + 1.0 {
                *below = false;
            }
        }
        fell
    }

    fn look(&mut self) {
        self.rounds += 1;
        let fell = self
            .status
            .free_memory()
            .is_some_and(|free| self.fell(free));
        if fell || Self::EVERY * self.rounds >= Self::SAVE_EVERY {
            self.rounds = 0;
            self.status.save(None);
        }
    }
}

pub fn start(parts: &mut Parts, status: &Arc<StatusFile>) {
    let mut watch = Watch::new(status.clone());
    parts.every_blocking(Step::Maintenance, "status file", Watch::EVERY, move || {
        watch.look();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::tests::status_in;

    #[test]
    fn a_level_of_memory_counts_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut watch = Watch::new(status_in(dir.path()));
        for (free, fell) in [
            (50.0, false),
            (9.0, true),
            (9.0, false),
            (10.5, false),
            (9.9, false),
            (11.0, false),
            (9.0, true),
            (0.5, true),
            (0.5, false),
        ] {
            assert_eq!(watch.fell(free), fell, "{free}");
        }
    }
}
