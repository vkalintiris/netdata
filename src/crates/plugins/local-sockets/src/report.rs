// SPDX-License-Identifier: GPL-3.0-or-later
//! How a scan went, for logs and for people who look for the reason of a slow or incomplete one.

use std::time::{Duration, Instant};

#[derive(Debug, Default)]
pub struct Report {
    /// The steps of the scan in their order.
    pub steps: Vec<(&'static str, Duration)>,
    /// Network namespaces besides the own one.
    pub namespaces: usize,
    /// Those of them that could not be read.
    pub namespaces_failed: usize,
    /// Processes that were looked at for sockets.
    pub processes: usize,
    /// Those of them that did not let us look, for want of privileges.
    pub processes_denied: usize,
    /// What went wrong, for the log. Never more than a few lines, and none twice.
    pub warnings: Vec<String>,
}

/// A host with a thousand containers may have the same trouble with each.
const MAX_WARNINGS: usize = 10;

impl Report {
    pub(crate) fn warn(&mut self, warning: String) {
        if self.warnings.len() < MAX_WARNINGS && !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    pub(crate) fn time<T>(&mut self, step: &'static str, work: impl FnOnce(&mut Self) -> T) -> T {
        let start = Instant::now();
        let result = work(self);
        self.steps.push((step, start.elapsed()));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_warning_is_told_once() {
        let mut report = Report::default();
        for warning in ["one", "one", "two", "one"] {
            report.warn(warning.to_owned());
        }
        assert_eq!(report.warnings, ["one", "two"]);
    }
}
