// SPDX-License-Identifier: GPL-3.0-or-later
//! The words of the command line that select charts. The frequency, `debug`, `version` and `help` are those of every
//! plugin.

use std::collections::BTreeSet;

use crate::events::Event;

/// Their part of the usage.
pub const OPTIONS: &str = "  all                     enable all charts
  cycles                  enable CPU cycles chart
  instructions            enable Instructions chart
  branch                  enable Branch instructions chart
  cache                   enable Cache operations chart
  bus                     enable Bus cycles chart
  stalled                 enable Stalled frontend and backend cycles chart
  migrations              enable CPU migrations chart
  alignment               enable Alignment faults chart
  emulation               enable Emulation faults chart
  L1D                     enable L1D cache operations chart
  L1D-prefetch            enable L1D prefetch cache operations chart
  L1I                     enable L1I cache operations chart
  LL                      enable LL cache operations chart
  DTLB                    enable DTLB cache operations chart
  ITLB                    enable ITLB cache operations chart
  PBU                     enable PBU cache operations chart
";

/// Adds the counters that a word stands for. False when it is none of them.
pub fn select(word: &str, events: &mut BTreeSet<Event>) -> bool {
    let mut known = false;
    for event in Event::ALL {
        if word == "all" || word == event.spec().option {
            events.insert(event);
            known = true;
        }
    }
    known
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_add_their_counters() {
        let mut events = BTreeSet::new();
        for word in ["cycles", "L1D-prefetch", "cycles"] {
            assert!(select(word, &mut events), "{word}");
        }
        assert_eq!(
            events.iter().copied().collect::<Vec<_>>(),
            [
                Event::CpuCycles,
                Event::RefCpuCycles,
                Event::L1dPrefetchAccess
            ]
        );
        assert!(!select("l1d", &mut events));
        assert!(select("all", &mut events));
        assert_eq!(events.len(), Event::ALL.len());
    }

    #[test]
    fn every_counter_has_a_word_of_the_usage() {
        for event in Event::ALL {
            let line = format!("  {} ", event.spec().option);
            assert!(
                OPTIONS.lines().any(|one| one.starts_with(&line)),
                "{event:?}"
            );
        }
    }
}
