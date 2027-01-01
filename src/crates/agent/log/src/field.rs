// SPDX-License-Identifier: GPL-3.0-or-later
//! The fields of a record: their names in each format and the values they hold.

use std::fmt::{self, Write as _};

use nd_text::uuid;

use crate::system::ERROR_NAMES;
use crate::types::Source;

/// How a value is normalised and printed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Plain,
    /// Printed as 32 hex digits, and left out when it is all zeros.
    Uuid,
    /// Microseconds since the epoch: a date in logfmt, left out there when zero.
    Time,
    /// The number of an error of the system: logfmt adds its description.
    Errno,
    Priority,
}

/// The names of a field. `name` is the key of logfmt and JSON, and the name of the `tracing` field.
#[derive(Clone, Copy)]
pub(crate) struct Key {
    pub(crate) name: Option<&'static str>,
    pub(crate) journal: Option<&'static str>,
    pub(crate) kind: Kind,
}

macro_rules! fields {
    ($($id:ident: $name:expr, $journal:expr, $kind:ident;)*) => {
        /// In the order the fields are written.
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub(crate) enum Field { $($id),* }

        const FIELDS: &[Field] = &[$(Field::$id),*];
        pub(crate) const FIELD_COUNT: usize = FIELDS.len();

        impl Field {
            pub(crate) fn key(self) -> Key {
                match self {
                    $(Self::$id => Key { name: $name, journal: $journal, kind: Kind::$kind }),*
                }
            }
        }
    };
}

fields! {
    Time: Some("time"), None, Time;
    Comm: Some("comm"), Some("SYSLOG_IDENTIFIER"), Plain;
    Source: Some("source"), Some("ND_LOG_SOURCE"), Plain;
    Level: Some("level"), Some("PRIORITY"), Priority;
    Errno: Some(ERROR_NAMES.0), Some(ERROR_NAMES.1), Errno;
    InvocationId: None, Some("INVOCATION_ID"), Uuid;
    CodeLine: None, Some("CODE_LINE"), Plain;
    CodeFile: None, Some("CODE_FILE"), Plain;
    CodeFunc: None, Some("CODE_FUNC"), Plain;
    Tid: Some("tid"), Some("TID"), Plain;
    Thread: Some("thread"), Some("THREAD_TAG"), Plain;
    MsgId: Some("msg_id"), Some("MESSAGE_ID"), Uuid;
    Module: Some("module"), Some("ND_MODULE"), Plain;
    Node: Some("node"), Some("ND_NIDL_NODE"), Plain;
    Instance: Some("instance"), Some("ND_NIDL_INSTANCE"), Plain;
    Context: Some("context"), Some("ND_NIDL_CONTEXT"), Plain;
    Dimension: Some("dimension"), Some("ND_NIDL_DIMENSION"), Plain;
    SrcTransport: Some("src_transport"), Some("ND_SRC_TRANSPORT"), Plain;
    Account: Some("account"), Some("ND_ACCOUNT_ID"), Uuid;
    User: Some("user"), Some("ND_USER_NAME"), Plain;
    Role: Some("role"), Some("ND_USER_ROLE"), Plain;
    Permissions: Some("permissions"), Some("ND_USER_PERMISSIONS"), Plain;
    SrcIp: Some("src_ip"), Some("ND_SRC_IP"), Plain;
    SrcPort: Some("src_port"), Some("ND_SRC_PORT"), Plain;
    SrcForwardedHost: Some("src_forwarded_host"), Some("ND_SRC_FORWARDED_HOST"), Plain;
    SrcForwardedFor: Some("src_forwarded_for"), Some("ND_SRC_FORWARDED_FOR"), Plain;
    SrcCapabilities: Some("src_capabilities"), Some("ND_SRC_CAPABILITIES"), Plain;
    DstTransport: Some("dst_transport"), Some("ND_DST_TRANSPORT"), Plain;
    DstIp: Some("dst_ip"), Some("ND_DST_IP"), Plain;
    DstPort: Some("dst_port"), Some("ND_DST_PORT"), Plain;
    DstCapabilities: Some("dst_capabilities"), Some("ND_DST_CAPABILITIES"), Plain;
    ReqMethod: Some("req_method"), Some("ND_REQUEST_METHOD"), Plain;
    Code: Some("code"), Some("ND_RESPONSE_CODE"), Plain;
    Conn: Some("conn"), Some("ND_CONNECTION_ID"), Plain;
    Transaction: Some("transaction"), Some("ND_TRANSACTION_ID"), Uuid;
    SentBytes: Some("sent_bytes"), Some("ND_RESPONSE_SENT_BYTES"), Plain;
    SizeBytes: Some("size_bytes"), Some("ND_RESPONSE_SIZE_BYTES"), Plain;
    PrepUt: Some("prep_ut"), Some("ND_RESPONSE_PREP_TIME_USEC"), Plain;
    SentUt: Some("sent_ut"), Some("ND_RESPONSE_SENT_TIME_USEC"), Plain;
    TotalUt: Some("total_ut"), Some("ND_RESPONSE_TOTAL_TIME_USEC"), Plain;
    AlertId: Some("alert_id"), Some("ND_ALERT_ID"), Plain;
    AlertUniqueId: Some("alert_unique_id"), Some("ND_ALERT_UNIQUE_ID"), Plain;
    AlertEventId: Some("alert_event_id"), Some("ND_ALERT_EVENT_ID"), Plain;
    AlertTransitionId: Some("alert_transition_id"), Some("ND_ALERT_TRANSITION_ID"), Uuid;
    AlertConfig: Some("alert_config"), Some("ND_ALERT_CONFIG"), Uuid;
    Alert: Some("alert"), Some("ND_ALERT_NAME"), Plain;
    AlertClass: Some("alert_class"), Some("ND_ALERT_CLASS"), Plain;
    AlertComponent: Some("alert_component"), Some("ND_ALERT_COMPONENT"), Plain;
    AlertType: Some("alert_type"), Some("ND_ALERT_TYPE"), Plain;
    AlertExec: Some("alert_exec"), Some("ND_ALERT_EXEC"), Plain;
    AlertRecipient: Some("alert_recipient"), Some("ND_ALERT_RECIPIENT"), Plain;
    AlertDuration: Some("alert_duration"), Some("ND_ALERT_DURATION"), Plain;
    AlertValue: Some("alert_value"), Some("ND_ALERT_VALUE"), Plain;
    AlertValueOld: Some("alert_value_old"), Some("ND_ALERT_VALUE_OLD"), Plain;
    AlertStatus: Some("alert_status"), Some("ND_ALERT_STATUS"), Plain;
    AlertStatusOld: Some("alert_status_old"), Some("ND_ALERT_STATUS_OLD"), Plain;
    AlertUnits: Some("alert_units"), Some("ND_ALERT_UNITS"), Plain;
    AlertSummary: Some("alert_summary"), Some("ND_ALERT_SUMMARY"), Plain;
    AlertInfo: Some("alert_info"), Some("ND_ALERT_INFO"), Plain;
    AlertNotificationTimestamp: Some("alert_notification_timestamp"),
        Some("ND_ALERT_NOTIFICATION_TIMESTAMP_USEC"), Time;
    Request: Some("request"), Some("ND_REQUEST"), Plain;
    Msg: Some("msg"), Some("MESSAGE"), Plain;
}

impl Field {
    /// The field of a name of the journal.
    #[cfg(any(windows, test))]
    pub(crate) fn of_journal(name: &str) -> Option<Self> {
        FIELDS
            .iter()
            .copied()
            .find(|f| f.key().journal == Some(name))
    }

    /// The field a `tracing` field name sets. The other fields are added by the logger itself.
    pub(crate) fn settable(name: &str) -> Option<Self> {
        // whatever its key is in the logs of this system
        let name = if name == "errno" { ERROR_NAMES.0 } else { name };
        let field = FIELDS
            .iter()
            .copied()
            .find(|f| f.key().name == Some(name))?;
        (!matches!(
            field,
            Self::Time | Self::Comm | Self::Source | Self::Level | Self::Msg
        ))
        .then_some(field)
    }
}

#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Value {
    Text(String),
    Unsigned(u64),
    Signed(i64),
    Real(f64),
}

/// The fields of one line, or of one span.
#[derive(Clone)]
pub(crate) struct Record {
    values: [Option<Value>; FIELD_COUNT],
}

impl Default for Record {
    fn default() -> Self {
        Self {
            values: [const { None }; FIELD_COUNT],
        }
    }
}

impl Record {
    /// Sets a field. An empty text, a null UUID or `errno` 0 leaves what is there, so that an inner context without
    /// a value does not hide the value of an outer one.
    pub(crate) fn set(&mut self, field: Field, value: Value) {
        let value = match (field.key().kind, value) {
            (_, Value::Text(t)) if t.is_empty() => return,
            (Kind::Errno, Value::Signed(0) | Value::Unsigned(0)) => return,
            (Kind::Errno, Value::Text(t)) if t == "0" => return,
            (Kind::Uuid, Value::Text(t)) => match uuid::parse(&t) {
                Some(u) if uuid::is_null(&u) => return,
                Some(u) => Value::Text(uuid::unparse_lower_compact(&u)),
                None => Value::Text(t),
            },
            (_, value) => value,
        };
        if let Some(slot) = self.values.get_mut(field as usize) {
            *slot = Some(value);
        }
    }

    pub(crate) fn text(&mut self, field: Field, value: impl Into<String>) {
        self.set(field, Value::Text(value.into()));
    }

    pub(crate) fn number(&mut self, field: Field, value: u64) {
        self.set(field, Value::Unsigned(value));
    }

    pub(crate) fn get(&self, field: Field) -> Option<&Value> {
        self.values.get(field as usize).and_then(Option::as_ref)
    }

    /// Lays the fields of an inner context over these.
    pub(crate) fn merge(&mut self, inner: &Self) {
        for (slot, value) in self.values.iter_mut().zip(&inner.values) {
            if value.is_some() {
                slot.clone_from(value);
            }
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (Key, &Value)> {
        FIELDS
            .iter()
            .zip(&self.values)
            .filter_map(|(f, v)| Some((f.key(), v.as_ref()?)))
    }
}

/// A record without its empty places, which are most of it, for the time that it waits.
pub(crate) struct Packed(Vec<(Field, Value)>);

impl From<Record> for Packed {
    fn from(record: Record) -> Self {
        let values = FIELDS.iter().copied().zip(record.values);
        let mut set: Vec<_> = values.filter_map(|(f, v)| Some((f, v?))).collect();
        set.shrink_to_fit();
        Self(set)
    }
}

impl From<Packed> for Record {
    fn from(packed: Packed) -> Self {
        let mut record = Self::default();
        for (field, value) in packed.0 {
            if let Some(slot) = record.values.get_mut(field as usize) {
                *slot = Some(value);
            }
        }
        record
    }
}

impl Packed {
    /// The memory it takes.
    pub(crate) fn size(&self) -> usize {
        let texts = self.0.iter().map(|(_, value)| match value {
            Value::Text(t) => t.capacity(),
            _ => 0,
        });
        self.0.capacity() * size_of::<(Field, Value)>() + texts.sum::<usize>()
    }
}

/// Collects the fields of a span or an event. Names that are no field of the daemon go to `extra`.
#[derive(Default)]
pub(crate) struct Collect {
    pub(crate) record: Record,
    pub(crate) message: String,
    pub(crate) extra: String,
}

impl Collect {
    fn put(&mut self, name: &str, value: Value) {
        if name == "message" {
            if let Value::Text(t) = value {
                self.message = t;
            }
        } else if let Some(field) = Field::settable(name) {
            self.record.set(field, value);
        } else if !is_routing(name, &value) {
            let space = if self.extra.is_empty() { "" } else { " " };
            // writing into a String cannot fail
            let _ = match value {
                Value::Text(t) => write!(self.extra, "{space}{name}={t}"),
                Value::Unsigned(n) => write!(self.extra, "{space}{name}={n}"),
                Value::Signed(n) => write!(self.extra, "{space}{name}={n}"),
                Value::Real(n) => write!(self.extra, "{space}{name}={n}"),
            };
        }
    }
}

/// The field that takes an event out of the flood protection of its source.
pub(crate) const UNLIMITED: &str = "unlimited";

/// Whether the field only says where, or whether, the line goes. A library's own `source` field is not that.
fn is_routing(name: &str, value: &Value) -> bool {
    match (name, value) {
        ("source", Value::Text(t)) => Source::from_name(t).is_some(),
        ("priority" | UNLIMITED | crate::fatal::MARK, _) => true,
        _ => false,
    }
}

impl tracing::field::Visit for Collect {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.put(field.name(), Value::Text(value.to_owned()));
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.put(field.name(), Value::Unsigned(value));
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.put(field.name(), Value::Signed(value));
    }

    fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
        self.put(field.name(), Value::Real(value));
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        // in place, so that what is formatted before an argument panics is not lost
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
            return;
        }
        let mut text = String::new();
        // a failing Debug leaves what it wrote
        let _ = write!(text, "{value:?}");
        self.put(field.name(), Value::Text(text));
    }
}
