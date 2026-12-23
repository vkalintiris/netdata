// SPDX-License-Identifier: GPL-3.0-or-later

//! What the service tells everybody about itself, in `/run/netdata-manager/status.json`.

use crate::files;
use nd_release::ReleaseId;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub pid: u32,
    /// With this and the pid, a file that a dead service left behind can be told from one of a living one.
    pub process_started: u64,
    /// The release whose Agent runs.
    pub release: Option<ReleaseId>,
    /// Whether the Agent answered when it was last asked.
    pub answers: bool,
    /// Seconds of the clock that counts from the start of the system, which nobody can set.
    pub since: u64,
    /// Why nothing runs, or not what should.
    pub problem: Option<String>,
    pub outcome: Option<Outcome>,
    /// The process that looks for a new release, or installs one.
    pub updater: Option<Updater>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Updater {
    pub pid: u32,
    pub process_started: u64,
}

impl Updater {
    pub fn of(pid: u32) -> Option<Self> {
        let process_started = process_started(pid)?;
        Some(Updater {
            pid,
            process_started,
        })
    }

    /// Also not if it has ended and nobody has asked how.
    pub fn runs(&self) -> bool {
        process_started(self.pid) == Some(self.process_started)
            && !crate::orphans::is_zombie(self.pid)
    }
}

/// What became of a change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    /// The number of the change.
    pub change: u64,
    pub result: Outcomes,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcomes {
    /// The Agent of the new release answers.
    Runs,
    /// The new release failed for this reason, and the one before was started again.
    Returned(String),
    /// The new release fails for this reason, and stays.
    Fails(String),
}

/// None if no service runs, or if this user may not know.
pub fn read(path: &Path) -> Option<Status> {
    let status: Status = files::load(path).ok()?;
    (process_started(status.pid)? == status.process_started).then_some(status)
}

/// When a process started, in ticks since the start of the system.
pub fn process_started(pid: u32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name of the program can have spaces and parentheses.
    let (_, rest) = text.rsplit_once(") ")?;
    rest.split(' ').nth(19)?.parse().ok()
}

/// Since the start of the system, on a clock that nobody can set.
pub fn uptime() -> Duration {
    // SAFETY: timespec is plain data the call fills in.
    let now = unsafe {
        let mut now: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now);
        now
    };
    Duration::new(
        u64::try_from(now.tv_sec).unwrap_or(0),
        u32::try_from(now.tv_nsec).unwrap_or(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_is_of_a_living_process() {
        let path = std::env::temp_dir().join(format!("nd-status-{}", std::process::id()));
        assert_eq!(read(&path), None);
        let pid = std::process::id();
        let mut status = Status {
            pid,
            process_started: process_started(pid).unwrap(),
            outcome: Some(Outcome {
                change: 3,
                result: Outcomes::Returned("why".into()),
            }),
            ..Status::default()
        };
        files::save(&path, &status).unwrap();
        assert_eq!(read(&path).as_ref(), Some(&status));
        status.process_started += 1;
        files::save(&path, &status).unwrap();
        assert_eq!(read(&path), None);
        std::fs::remove_file(path).unwrap();
        // Ticks and seconds count from the same moment.
        let ticks = process_started(pid).unwrap() / 100;
        assert!(uptime().as_secs().abs_diff(ticks) < 3600, "{ticks}");
    }
}
