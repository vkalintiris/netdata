// SPDX-License-Identifier: GPL-3.0-or-later
//! How the last run ended.

use crate::exit::ExitReason;
use crate::status::{DaemonStatus, Status};

/// The message id of the startup log entry.
pub const STARTUP_MESSAGE_ID: [u8; 16] = [
    0x1e, 0x60, 0x61, 0xa9, 0xfb, 0xd4, 0x45, 0x01, 0xb3, 0xcc, 0xc3, 0x68, 0x11, 0x9f, 0x2b, 0x69,
];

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
    pub message: &'static str,
    pub log_priority: Priority,
    pub report_priority: Priority,
    /// Reported also when only crashes are reported.
    pub crash: bool,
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

/// Identifiers made from the boot time may differ by a few seconds.
pub(crate) fn same_boot(a: [u8; 16], b: [u8; 16]) -> bool {
    let (a, b) = (u128::from_ne_bytes(a), u128::from_ne_bytes(b));
    a == b || (a >> 64 == 0 && b >> 64 == 0 && a.abs_diff(b) <= 3)
}

/// Classifies the exit of `last`, seen by the run `current`. An update that was not announced is added to the exit
/// reasons of `last`.
pub(crate) fn classify(last: &mut Status, current: &Status) -> Exit {
    let new_version = last.agent.version != current.agent.version;
    let reason = last.agent.exit_reason;
    let has = |r| reason.intersects(r);
    let deadly = has(ExitReason::DEADLY_SIGNAL);
    let failed = !reason.is_none() && !reason.is_normal();
    let (boot, last_boot) = (current.host.boot.id, last.host.boot.id);
    let rebooted = reason.is_none()
        && !boot.is_zero()
        && !last_boot.is_zero()
        && !same_boot(boot.0, last_boot.0);

    match last.agent.status {
        DaemonStatus::None => exit(
            "no last status",
            "No status found for the previous Netdata session (new Netdata, or older version)",
            NORMAL,
            false,
        ),
        DaemonStatus::Exited => {
            if reason.is_none() {
                exit(
                    "exit no reason",
                    "Netdata was last stopped gracefully, without setting a reason",
                    NORMAL,
                    false,
                )
            } else if deadly {
                exit(
                    "deadly signal and exit",
                    "Netdata was last stopped gracefully after receiving a deadly signal",
                    DEADLY_SIGNAL,
                    true,
                )
            } else if failed {
                exit(
                    "fatal and exit",
                    "Netdata was last stopped gracefully after it encountered a fatal error",
                    FATAL,
                    true,
                )
            } else if has(ExitReason::SYSTEM_SHUTDOWN) {
                exit(
                    "exit on system shutdown",
                    "Netdata has gracefully stopped due to system shutdown",
                    NORMAL,
                    false,
                )
            } else if has(ExitReason::UPDATE) {
                exit(
                    "exit to update",
                    "Netdata has gracefully restarted to update to a new version",
                    NORMAL,
                    false,
                )
            } else if new_version {
                last.agent.exit_reason |= ExitReason::UPDATE;
                exit(
                    "exit and updated",
                    "Netdata has gracefully restarted and updated to a new version",
                    NORMAL,
                    false,
                )
            } else {
                exit(
                    "exit instructed",
                    "Netdata was last stopped gracefully",
                    NORMAL,
                    false,
                )
            }
        }
        DaemonStatus::Initializing => {
            let disk = last.host.disk.db.value;
            let failing = |cause, message, priorities| exit(cause, message, priorities, true);
            if rebooted {
                failing(
                    "abnormal power off",
                    "The system was abnormally powered off while Netdata was starting",
                    USER_SHOULD_FIX,
                )
            } else if deadly {
                failing(
                    "deadly signal on start",
                    "Netdata was last crashed while starting after receiving a deadly signal",
                    DEADLY_SIGNAL,
                )
            } else if has(ExitReason::OUT_OF_MEMORY) {
                failing(
                    "out of memory",
                    "Netdata was last crashed while starting, because it couldn't allocate memory",
                    USER_SHOULD_FIX,
                )
            } else if has(ExitReason::ALREADY_RUNNING) {
                failing(
                    "already running",
                    "Netdata couldn't start, because it was already running",
                    USER_SHOULD_FIX,
                )
            } else if disk.is_some_and(|d| d.read_only) {
                failing(
                    "disk read-only",
                    "Netdata couldn't start because the disk is readonly",
                    USER_SHOULD_FIX,
                )
            } else if disk.is_some_and(|d| d.free == 0) {
                failing(
                    "disk full",
                    "Netdata couldn't start because the disk is full",
                    USER_SHOULD_FIX,
                )
            } else if disk.is_some_and(|d| d.free < 10 * 1024 * 1024) {
                failing(
                    "disk almost full",
                    "Netdata couldn't start while the disk is almost full",
                    USER_SHOULD_FIX,
                )
            } else if failed {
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
        DaemonStatus::Exiting => {
            let failing = |cause, message, priorities| exit(cause, message, priorities, true);
            if deadly {
                failing(
                    "deadly signal on exit",
                    "Netdata was last crashed while exiting after receiving a deadly signal",
                    DEADLY_SIGNAL,
                )
            } else if has(ExitReason::SHUTDOWN_TIMEOUT) {
                failing(
                    "exit timeout",
                    "Netdata was last killed because it couldn't shutdown on time",
                    FATAL,
                )
            } else if failed {
                failing(
                    "fatal on exit",
                    "Netdata was last killed/crashed while exiting after encountering an error",
                    FATAL,
                )
            } else if has(ExitReason::SYSTEM_SHUTDOWN) {
                failing(
                    "killed hard on shutdown",
                    "Netdata was last killed/crashed while exiting due to system shutdown",
                    KILLED_HARD,
                )
            } else if new_version || has(ExitReason::UPDATE) {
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
        DaemonStatus::Running => {
            let low_memory = last
                .host
                .memory
                .value
                .is_some_and(|m| m.available <= m.oom_protection);
            if rebooted {
                exit(
                    "abnormal power off",
                    "The system was abnormally powered off while Netdata was running",
                    USER_SHOULD_FIX,
                    false,
                )
            } else if has(ExitReason::OUT_OF_MEMORY) {
                exit(
                    "out of memory",
                    "Netdata was last crashed because it couldn't allocate memory",
                    USER_SHOULD_FIX,
                    false,
                )
            } else if deadly {
                exit(
                    "deadly signal",
                    "Netdata was last crashed after receiving a deadly signal",
                    DEADLY_SIGNAL,
                    true,
                )
            } else if failed {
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
    }
}
