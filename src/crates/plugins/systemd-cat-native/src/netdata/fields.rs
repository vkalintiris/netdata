// SPDX-License-Identifier: GPL-3.0-or-later
//! The fields of the logs of Netdata, and the priorities.

/// How logfmt shows a value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Plain,
    /// As it is; JSON has a number.
    Number,
    /// The name of the priority.
    Priority,
    /// The number with its description.
    Errno,
    /// Microseconds since the epoch, shown as a date.
    Time,
}

/// An index into [`TABLE`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Field(usize);

/// Journal name, key of logfmt and JSON, kind. In the order in which logfmt and JSON write them.
const TABLE: &[(&str, Option<&str>, Kind)] = {
    use Kind::{Errno, Number, Plain, Priority, Time};
    &[
        ("SYSLOG_IDENTIFIER", Some("comm"), Plain),
        ("ND_LOG_SOURCE", Some("source"), Plain),
        ("PRIORITY", Some("level"), Priority),
        ("ERRNO", Some("errno"), Errno),
        ("WINERROR", Some("winerror"), Plain),
        ("INVOCATION_ID", None, Plain),
        ("CODE_LINE", None, Plain),
        ("CODE_FILE", None, Plain),
        ("CODE_FUNC", None, Plain),
        ("TID", Some("tid"), Number),
        ("THREAD_TAG", Some("thread"), Plain),
        ("MESSAGE_ID", Some("msg_id"), Plain),
        ("ND_MODULE", Some("module"), Plain),
        ("ND_NIDL_NODE", Some("node"), Plain),
        ("ND_NIDL_INSTANCE", Some("instance"), Plain),
        ("ND_NIDL_CONTEXT", Some("context"), Plain),
        ("ND_NIDL_DIMENSION", Some("dimension"), Plain),
        ("ND_SRC_TRANSPORT", Some("src_transport"), Plain),
        ("ND_ACCOUNT_ID", Some("account"), Plain),
        ("ND_USER_NAME", Some("user"), Plain),
        ("ND_USER_ROLE", Some("role"), Plain),
        ("ND_USER_PERMISSIONS", Some("permissions"), Plain),
        ("ND_SRC_IP", Some("src_ip"), Plain),
        ("ND_SRC_FORWARDED_HOST", Some("src_forwarded_host"), Plain),
        ("ND_SRC_FORWARDED_FOR", Some("src_forwarded_for"), Plain),
        ("ND_SRC_PORT", Some("src_port"), Plain),
        ("ND_SRC_CAPABILITIES", Some("src_capabilities"), Plain),
        ("ND_DST_TRANSPORT", Some("dst_transport"), Plain),
        ("ND_DST_IP", Some("dst_ip"), Plain),
        ("ND_DST_PORT", Some("dst_port"), Plain),
        ("ND_DST_CAPABILITIES", Some("dst_capabilities"), Plain),
        ("ND_REQUEST_METHOD", Some("req_method"), Plain),
        ("ND_RESPONSE_CODE", Some("code"), Plain),
        ("ND_CONNECTION_ID", Some("conn"), Plain),
        ("ND_TRANSACTION_ID", Some("transaction"), Plain),
        ("ND_RESPONSE_SENT_BYTES", Some("sent_bytes"), Plain),
        ("ND_RESPONSE_SIZE_BYTES", Some("size_bytes"), Plain),
        ("ND_RESPONSE_PREP_TIME_USEC", Some("prep_ut"), Plain),
        ("ND_RESPONSE_SENT_TIME_USEC", Some("sent_ut"), Plain),
        ("ND_RESPONSE_TOTAL_TIME_USEC", Some("total_ut"), Plain),
        ("ND_ALERT_ID", Some("alert_id"), Plain),
        ("ND_ALERT_UNIQUE_ID", Some("alert_unique_id"), Plain),
        ("ND_ALERT_TRANSITION_ID", Some("alert_transition_id"), Plain),
        ("ND_ALERT_EVENT_ID", Some("alert_event_id"), Plain),
        ("ND_ALERT_CONFIG", Some("alert_config"), Plain),
        ("ND_ALERT_NAME", Some("alert"), Plain),
        ("ND_ALERT_CLASS", Some("alert_class"), Plain),
        ("ND_ALERT_COMPONENT", Some("alert_component"), Plain),
        ("ND_ALERT_TYPE", Some("alert_type"), Plain),
        ("ND_ALERT_EXEC", Some("alert_exec"), Plain),
        ("ND_ALERT_RECIPIENT", Some("alert_recipient"), Plain),
        ("ND_ALERT_VALUE", Some("alert_value"), Plain),
        ("ND_ALERT_VALUE_OLD", Some("alert_value_old"), Plain),
        ("ND_ALERT_STATUS", Some("alert_status"), Plain),
        ("ND_ALERT_STATUS_OLD", Some("alert_status_old"), Plain),
        ("ND_ALERT_UNITS", Some("alert_units"), Plain),
        ("ND_ALERT_SUMMARY", Some("alert_summary"), Plain),
        ("ND_ALERT_INFO", Some("alert_info"), Plain),
        ("ND_ALERT_DURATION", Some("alert_duration"), Plain),
        (
            "ND_ALERT_NOTIFICATION_TIMESTAMP_USEC",
            Some("alert_notification_timestamp"),
            Time,
        ),
        ("ND_REQUEST", Some("request"), Plain),
        ("MESSAGE", Some("msg"), Plain),
        ("ND_STACK_TRACE", None, Plain),
    ]
};

pub(super) const FLOOD_MESSAGE_ID: &str = "ec87a56120d5431bace51e2fb8bba243";

/// The place of a name in the table, found when the program is built.
const fn place(name: &str) -> usize {
    let mut at = 0;
    #[allow(clippy::indexing_slicing)] // evaluated by the compiler only
    while at < TABLE.len() {
        let (candidate, name) = (TABLE[at].0.as_bytes(), name.as_bytes());
        let mut same = candidate.len() == name.len();
        let mut i = 0;
        while same && i < name.len() {
            same = candidate[i] == name[i];
            i += 1;
        }
        if same {
            break;
        }
        at += 1;
    }
    at
}

impl Field {
    pub(super) const IDENTIFIER: Self = Self(const { place("SYSLOG_IDENTIFIER") });
    pub(super) const SOURCE: Self = Self(const { place("ND_LOG_SOURCE") });
    pub(super) const PRIORITY: Self = Self(const { place("PRIORITY") });
    pub(super) const INVOCATION_ID: Self = Self(const { place("INVOCATION_ID") });
    pub(super) const TID: Self = Self(const { place("TID") });
    pub(super) const MESSAGE_ID: Self = Self(const { place("MESSAGE_ID") });
    pub(super) const MESSAGE: Self = Self(const { place("MESSAGE") });

    pub(super) fn by_journal_name(name: &[u8]) -> Option<Self> {
        TABLE
            .iter()
            .position(|(journal, ..)| journal.as_bytes() == name)
            .map(Self)
    }

    fn row(self) -> (&'static str, Option<&'static str>, Kind) {
        TABLE
            .get(self.0)
            .copied()
            .unwrap_or(("", None, Kind::Plain))
    }

    pub(super) fn journal_name(self) -> &'static str {
        self.row().0
    }

    /// Fields without a key are only for the journal.
    pub(super) fn key(self) -> Option<&'static str> {
        self.row().1
    }

    pub(super) fn kind(self) -> Kind {
        self.row().2
    }

    /// The position in the order of writing.
    pub(super) fn order(self) -> usize {
        self.0
    }
}

/// A syslog priority. The smaller, the more severe.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Priority {
    Emergency,
    Alert,
    Critical,
    Error,
    Warning,
    Notice,
    Info,
    Debug,
}

impl Priority {
    const ALL: [Self; 8] = [
        Self::Emergency,
        Self::Alert,
        Self::Critical,
        Self::Error,
        Self::Warning,
        Self::Notice,
        Self::Info,
        Self::Debug,
    ];

    /// From a number, as the scripts give it, or a name. Anything else is info.
    pub(super) fn parse(text: &[u8]) -> Self {
        if let [digit @ b'0'..=b'7'] = text {
            return Self::ALL
                .get(usize::from(digit - b'0'))
                .copied()
                .unwrap_or(Self::Info);
        }
        match text {
            b"emergency" | b"emerg" => Self::Emergency,
            b"alert" => Self::Alert,
            b"critical" | b"crit" => Self::Critical,
            b"error" | b"err" => Self::Error,
            b"warning" | b"warn" => Self::Warning,
            b"notice" => Self::Notice,
            b"debug" => Self::Debug,
            _ => Self::Info,
        }
    }

    pub(super) fn number(self) -> u8 {
        self as u8
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Emergency => "emergency",
            Self::Alert => "alert",
            Self::Critical => "critical",
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Notice => "notice",
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_named_field_is_in_the_table() {
        for field in [
            Field::IDENTIFIER,
            Field::SOURCE,
            Field::PRIORITY,
            Field::INVOCATION_ID,
            Field::TID,
            Field::MESSAGE_ID,
            Field::MESSAGE,
        ] {
            assert!(field.order() < TABLE.len());
        }
        assert_eq!(Field::MESSAGE.journal_name(), "MESSAGE");
    }

    #[test]
    fn priorities_by_number_and_name() {
        assert_eq!(Priority::parse(b"3"), Priority::Error);
        assert_eq!(Priority::parse(b"warn"), Priority::Warning);
        assert_eq!(Priority::parse(b"9"), Priority::Info);
        assert_eq!(Priority::parse(b""), Priority::Info);
    }
}
