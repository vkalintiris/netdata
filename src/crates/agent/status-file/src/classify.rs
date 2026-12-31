// SPDX-License-Identifier: GPL-3.0-or-later
//! How the last run ended.

use crate::exit::ExitReason;
use crate::status::{DaemonStatus, DiskSpace, Memory, Status};

/// A syslog priority.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Priority {
    Critical = 2,
    Error = 3,
    Warning = 4,
    Notice = 5,
    Info = 6,
    Debug = 7,
}

/// How the last run ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Exit {
    /// A short name, `exit_cause` in the report.
    pub cause: &'static str,
    pub(crate) message: &'static str,
    pub log_priority: Priority,
    pub(crate) report_priority: Priority,
    /// Reported also when only crashes are reported.
    pub(crate) crash: bool,
}

/// The priority of the local log entry and of the report.
type Priorities = (Priority, Priority);

const NORMAL: Priorities = (Priority::Notice, Priority::Debug);
const USER_SHOULD_FIX: Priorities = (Priority::Warning, Priority::Info);
const FATAL: Priorities = (Priority::Error, Priority::Error);
const DEADLY_SIGNAL: Priorities = (Priority::Critical, Priority::Critical);
const KILLED_HARD: Priorities = (Priority::Error, Priority::Warning);

fn exit(cause: &'static str, message: &'static str, priorities: Priorities, crash: bool) -> Exit {
    Exit {
        cause,
        message,
        log_priority: priorities.0,
        report_priority: priorities.1,
        crash,
    }
}

/// Where the system has no identifier of a boot, one is made from the second in which it started: zeroes, then the number.
/// That can move by a few seconds when the clock is set.
pub(crate) fn same_boot(a: [u8; 16], b: [u8; 16]) -> bool {
    fn second(id: [u8; 16]) -> Option<u64> {
        let (zeroes, second) = id.split_first_chunk::<8>()?;
        (*zeroes == [0; 8]).then_some(u64::from_ne_bytes(second.try_into().ok()?))
    }
    let is_near = |(a, b): (u64, u64)| a.abs_diff(b) <= 3;
    a == b || second(a).zip(second(b)).is_some_and(is_near)
}

/// Classifies the exit of `last`, seen by the run `current`. An update that was not announced is added to the exit
/// reasons of `last`.
pub(crate) fn classify(last: &mut Status, current: &Status) -> Exit {
    let new_version = last.agent.version != current.agent.version;
    match last.agent.status {
        DaemonStatus::None => exit(
            "no last status",
            "No status found for the previous Netdata session (new Netdata, or older version)",
            NORMAL,
            false,
        ),
        DaemonStatus::Exited => stopped(&mut last.agent.exit_reason, new_version),
        DaemonStatus::Initializing => died_starting(
            last.agent.exit_reason,
            rebooted(last, current),
            last.host.disk.db.value,
        ),
        DaemonStatus::Running => died_running(
            last.agent.exit_reason,
            rebooted(last, current),
            last.host.memory.value,
        ),
        DaemonStatus::Exiting => died_exiting(last.agent.exit_reason, new_version),
    }
}

/// The last run gave no reason to end, and the system has started again since.
fn rebooted(last: &Status, current: &Status) -> bool {
    let (boot, last_boot) = (current.host.boot.id, last.host.boot.id);
    last.agent.exit_reason.is_none()
        && !boot.is_zero()
        && !last_boot.is_zero()
        && !same_boot(boot.0, last_boot.0)
}

/// The last run stopped gracefully.
fn stopped(reason: &mut ExitReason, new_version: bool) -> Exit {
    let normal = |cause, message| exit(cause, message, NORMAL, false);
    if reason.is_none() {
        normal(
            "exit no reason",
            "Netdata was last stopped gracefully, without setting a reason",
        )
    } else if reason.intersects(ExitReason::DEADLY_SIGNAL) {
        exit(
            "deadly signal and exit",
            "Netdata was last stopped gracefully after receiving a deadly signal",
            DEADLY_SIGNAL,
            true,
        )
    } else if !reason.is_normal() {
        exit(
            "fatal and exit",
            "Netdata was last stopped gracefully after it encountered a fatal error",
            FATAL,
            true,
        )
    } else if reason.intersects(ExitReason::SYSTEM_SHUTDOWN) {
        normal(
            "exit on system shutdown",
            "Netdata has gracefully stopped due to system shutdown",
        )
    } else if reason.intersects(ExitReason::UPDATE) {
        normal(
            "exit to update",
            "Netdata has gracefully restarted to update to a new version",
        )
    } else if new_version {
        *reason |= ExitReason::UPDATE;
        normal(
            "exit and updated",
            "Netdata has gracefully restarted and updated to a new version",
        )
    } else {
        normal("exit instructed", "Netdata was last stopped gracefully")
    }
}

/// The last run ended while it was starting. `disk` is that of the database.
fn died_starting(reason: ExitReason, rebooted: bool, disk: Option<DiskSpace>) -> Exit {
    let failing = |cause, message, priorities| exit(cause, message, priorities, true);
    if rebooted {
        failing(
            "abnormal power off",
            "The system was abnormally powered off while Netdata was starting",
            USER_SHOULD_FIX,
        )
    } else if reason.intersects(ExitReason::DEADLY_SIGNAL) {
        failing(
            "deadly signal on start",
            "Netdata was last crashed while starting after receiving a deadly signal",
            DEADLY_SIGNAL,
        )
    } else if reason.intersects(ExitReason::OUT_OF_MEMORY) {
        failing(
            "out of memory",
            "Netdata was last crashed while starting, because it couldn't allocate memory",
            USER_SHOULD_FIX,
        )
    } else if reason.intersects(ExitReason::ALREADY_RUNNING) {
        failing(
            "already running",
            "Netdata couldn't start, because it was already running",
            USER_SHOULD_FIX,
        )
    } else if let Some((cause, message)) = disk.and_then(disk_trouble) {
        failing(cause, message, USER_SHOULD_FIX)
    } else if !reason.is_normal() {
        failing(
            "fatal on start",
            "Netdata was last crashed while starting, because of a fatal error",
            FATAL,
        )
    } else {
        failing(
            "killed hard on start",
            "Netdata was last killed/crashed while starting",
            KILLED_HARD,
        )
    }
}

/// The cause and message when the state of the disk explains that the start failed.
fn disk_trouble(disk: DiskSpace) -> Option<(&'static str, &'static str)> {
    if disk.read_only {
        Some((
            "disk read-only",
            "Netdata couldn't start because the disk is readonly",
        ))
    } else if disk.free == 0 {
        Some((
            "disk full",
            "Netdata couldn't start because the disk is full",
        ))
    } else if disk.free < 10 * 1024 * 1024 {
        Some((
            "disk almost full",
            "Netdata couldn't start while the disk is almost full",
        ))
    } else {
        None
    }
}

/// The last run ended while it was running.
fn died_running(reason: ExitReason, rebooted: bool, memory: Option<Memory>) -> Exit {
    let low_memory = memory.is_some_and(|m| m.available <= m.oom_protection);
    if rebooted {
        exit(
            "abnormal power off",
            "The system was abnormally powered off while Netdata was running",
            USER_SHOULD_FIX,
            false,
        )
    } else if reason.intersects(ExitReason::OUT_OF_MEMORY) {
        exit(
            "out of memory",
            "Netdata was last crashed because it couldn't allocate memory",
            USER_SHOULD_FIX,
            false,
        )
    } else if reason.intersects(ExitReason::DEADLY_SIGNAL) {
        exit(
            "deadly signal",
            "Netdata was last crashed after receiving a deadly signal",
            DEADLY_SIGNAL,
            true,
        )
    } else if !reason.is_normal() {
        exit(
            "killed fatal",
            "Netdata was last crashed due to a fatal error",
            FATAL,
            false,
        )
    } else if low_memory {
        exit(
            "killed hard low ram",
            "Netdata was last killed/crashed while available memory was critically low",
            KILLED_HARD,
            true,
        )
    } else {
        exit(
            "killed hard",
            "Netdata was last killed/crashed while operating normally",
            KILLED_HARD,
            true,
        )
    }
}

/// The last run ended while it was stopping.
fn died_exiting(reason: ExitReason, new_version: bool) -> Exit {
    let failing = |cause, message, priorities| exit(cause, message, priorities, true);
    if reason.intersects(ExitReason::DEADLY_SIGNAL) {
        failing(
            "deadly signal on exit",
            "Netdata was last crashed while exiting after receiving a deadly signal",
            DEADLY_SIGNAL,
        )
    } else if reason.intersects(ExitReason::SHUTDOWN_TIMEOUT) {
        failing(
            "exit timeout",
            "Netdata was last killed because it couldn't shutdown on time",
            FATAL,
        )
    } else if !reason.is_normal() {
        failing(
            "fatal on exit",
            "Netdata was last killed/crashed while exiting after encountering an error",
            FATAL,
        )
    } else if reason.intersects(ExitReason::SYSTEM_SHUTDOWN) {
        failing(
            "killed hard on shutdown",
            "Netdata was last killed/crashed while exiting due to system shutdown",
            KILLED_HARD,
        )
    } else if new_version || reason.intersects(ExitReason::UPDATE) {
        failing(
            "killed hard on update",
            "Netdata was last killed/crashed while exiting to update to a new version",
            KILLED_HARD,
        )
    } else {
        failing(
            "killed hard on exit",
            "Netdata was last killed/crashed while it was instructed to exit",
            KILLED_HARD,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_boot_known_by_its_second() {
        let made = |second: u64| {
            let mut id = [0; 16];
            id[8..].copy_from_slice(&second.to_ne_bytes());
            id
        };
        assert!(same_boot(made(1_700_000_000), made(1_700_000_003)));
        assert!(!same_boot(made(1_700_000_000), made(1_700_000_004)));
        // UUIDs have to be the same
        let mut other = [7; 16];
        other[15] = 8;
        assert!(same_boot([7; 16], [7; 16]));
        assert!(!same_boot([7; 16], other));
        assert!(!same_boot([7; 16], made(7)));
    }
}
