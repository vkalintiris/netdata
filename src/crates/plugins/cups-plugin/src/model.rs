// SPDX-License-Identifier: GPL-3.0-or-later

//! What the server told, and the numbers that the charts show of it.

use std::collections::BTreeMap;

/// `printer-state` (RFC 8011, 5.4.11).
const IDLE: i32 = 3;
const PRINTING: i32 = 4;
const STOPPED: i32 = 5;

/// `job-state` (RFC 8011, 5.3.7).
const JOB_PENDING: i32 = 3;
const JOB_HELD: i32 = 4;
const JOB_PROCESSING: i32 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Printer {
    pub name: String,
    pub accepting_jobs: bool,
    pub shared: bool,
    pub state: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub destination: String,
    pub state: i32,
    pub kilobytes: i32,
}

/// One number for each state of an active job.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ByState {
    pub pending: i64,
    pub held: i64,
    pub processing: i64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Load {
    pub jobs: ByState,
    pub kilobytes: ByState,
}

impl Load {
    /// Returns false for a state that no dimension counts.
    fn add(&mut self, job: &Job) -> bool {
        let (count, size) = match job.state {
            JOB_PENDING => (&mut self.jobs.pending, &mut self.kilobytes.pending),
            JOB_HELD => (&mut self.jobs.held, &mut self.kilobytes.held),
            JOB_PROCESSING => (&mut self.jobs.processing, &mut self.kilobytes.processing),
            _ => return false,
        };
        *count += 1;
        *size += i64::from(job.kilobytes);
        true
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub idle: i64,
    pub printing: i64,
    pub stopped: i64,
    pub total: i64,
    pub accepting_jobs: i64,
    pub shared: i64,
    /// Active jobs of all destinations; nothing when the server did not tell its jobs.
    pub all: Option<Load>,
    /// Every queue of the server, and every destination that only a job names.
    pub destinations: BTreeMap<String, Option<Load>>,
    /// States that no chart counts, for the log.
    pub uncounted: Vec<String>,
}

impl Snapshot {
    pub fn new(printers: &[Printer], jobs: Option<&[Job]>) -> Self {
        let mut snapshot = Self {
            all: jobs.map(|_| Load::default()),
            ..Self::default()
        };
        let idle = jobs.map(|_| Load::default());
        for printer in printers {
            snapshot.total += 1;
            snapshot.accepting_jobs += i64::from(printer.accepting_jobs);
            snapshot.shared += i64::from(printer.shared);
            match printer.state {
                Some(IDLE) => snapshot.idle += 1,
                Some(PRINTING) => snapshot.printing += 1,
                Some(STOPPED) => snapshot.stopped += 1,
                state => snapshot.uncounted.push(format!(
                    "destination {} has printer state {state:?}",
                    printer.name
                )),
            }
            snapshot
                .destinations
                .entry(printer.name.clone())
                .or_insert(idle);
        }
        let Some(jobs) = jobs else {
            return snapshot;
        };
        for job in jobs {
            let destination = snapshot
                .destinations
                .entry(job.destination.clone())
                .or_insert(idle)
                .get_or_insert_default();
            if destination.add(job) {
                if let Some(all) = &mut snapshot.all {
                    all.add(job);
                }
            } else {
                snapshot.uncounted.push(format!(
                    "a job of {} has job state {}",
                    job.destination, job.state
                ));
            }
        }
        snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printer(name: &str, state: Option<i32>, accepting_jobs: bool) -> Printer {
        Printer {
            name: name.to_string(),
            accepting_jobs,
            shared: !accepting_jobs,
            state,
        }
    }

    fn job(destination: &str, state: i32, kilobytes: i32) -> Job {
        Job {
            destination: destination.to_string(),
            state,
            kilobytes,
        }
    }

    #[test]
    fn counts_printers_and_active_jobs() {
        let printers = [
            printer("a", Some(3), true),
            printer("b", Some(4), true),
            printer("c", Some(5), false),
            printer("d", None, true),
        ];
        let jobs = [
            job("a", 3, 10),
            job("a", 3, 5),
            job("b", 5, 7),
            job("gone", 4, 2),
            job("b", 6, 100),
        ];
        let s = Snapshot::new(&printers, Some(&jobs));
        assert_eq!((s.idle, s.printing, s.stopped), (1, 1, 1));
        assert_eq!((s.total, s.accepting_jobs, s.shared), (4, 3, 1));
        let pending = ByState {
            pending: 2,
            held: 1,
            processing: 1,
        };
        assert_eq!(s.all.map(|all| all.jobs), Some(pending));
        assert_eq!(
            s.all.map(|all| all.kilobytes).unwrap_or_default(),
            ByState {
                pending: 15,
                held: 2,
                processing: 7
            }
        );
        let names: Vec<_> = s.destinations.keys().collect();
        assert_eq!(names, ["a", "b", "c", "d", "gone"]);
        assert_eq!(s.destinations.get("c"), Some(&Some(Load::default())));
        assert_eq!(s.uncounted.len(), 2);
    }
}
