// SPDX-License-Identifier: GPL-3.0-or-later
//! The logs of the Agent: `src/libnetdata/log/nd_log-rust.c`. The caller may hold any lock of its own component.
use super::*;

/// Which log.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Journal {
    /// What the Agent does.
    Daemon,
    /// Who asks it: the dashboard, Netdata Cloud.
    Access,
    /// What happens to its alerts.
    Health,
}

/// How important a line is.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[expect(missing_docs, reason = "the names of syslog")]
pub enum Priority {
    Debug,
    Info,
    Notice,
    Warning,
    Error,
    Critical,
}

/// The name of a field of a line, as `NDF_*`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
#[expect(missing_docs, reason = "the names of nd_log.h")]
pub enum LogField {
    MessageId,
    NidlNode,
    NidlInstance,
    NidlContext,
    AlertId,
    AlertUniqueId,
    AlertEventId,
    AlertTransitionId,
    AlertConfigHash,
    AlertName,
    AlertClass,
    AlertComponent,
    AlertType,
    AlertExec,
    AlertRecipient,
    AlertUnits,
    AlertSummary,
    AlertInfo,
    AlertSource,
    AlertValue,
    AlertValueOld,
    AlertStatus,
    AlertStatusOld,
    AlertDuration,
    AlertNotificationRealtimeUsec,
    ResponseCode,
}

/// Which member of a [`LogEntry`] has the value.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum LogValue {
    /// `text`. An empty one is no field.
    Text,
    /// `text` has the 16 bytes of it.
    Uuid,
    /// `unsigned_number`.
    Unsigned,
    /// `signed_number`.
    Signed,
    /// `real`.
    Real,
}

/// A field of a line. The members that `value` does not name are 0 or empty.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LogEntry {
    /// Its name.
    pub field: LogField,
    /// The kind of its value.
    pub value: LogValue,
    /// A text or a UUID.
    pub text: Bytes,
    /// A number from 0 on.
    pub unsigned_number: u64,
    /// Any whole number.
    pub signed_number: i64,
    /// Any other number.
    pub real: f64,
}

unsafe extern "C" {
    /// Writes a line. `fields` has at most 32 of them, and may be null when `count` is 0. Without a field, the line also says what
    /// the last error of the thread was (`errno`), if there is one.
    pub fn nd_agent_log(
        journal: Journal,
        priority: Priority,
        text: Bytes,
        fields: *const LogEntry,
        count: usize,
    );
}
