// SPDX-License-Identifier: GPL-3.0-or-later
//! What a line is as an event of the event log of Windows.
//!
//! Event Viewer, `Get-WinEvent` and what users built on them know the events by the publisher, channels, numbers and
//! fields of the manifest `event-log/wevt_netdata_manifest.xml`. Nothing here may change without the manifest, and a
//! number that was given once is never given again. The manifest and `event-log/wevt_netdata.mc` are the output of
//! `src/libnetdata/log/wevt_netdata_mc_generate.c`, with and without `--manifest` and without its carriage returns. Of
//! them the installer builds `wevt_netdata.dll`, which has the texts, and registers it. The tests compare them with
//! the tables below.

use crate::field::{Field, Record, Value};
use crate::format;
use crate::types::{Priority, Source};

/// `{96c5ca72-9bd8-4634-81e5-000014e7da7a}`, the publisher `Netdata`.
pub(crate) const PUBLISHER: u128 = 0x96c5_ca72_9bd8_4634_81e5_0000_14e7_da7a;

/// The id as Windows and the manifest write it.
pub(crate) fn publisher_id() -> String {
    uuid::Uuid::from_u128(PUBLISHER).braced().to_string()
}

/// The channels `Netdata/<name>`, in the order of the manifest.
const CHANNELS: [(Source, &str); 5] = [
    (Source::Daemon, "Daemon"),
    (Source::Collector, "Collectors"),
    (Source::Access, "Access"),
    (Source::Health, "Health"),
    (Source::Aclk, "Aclk"),
];

/// Names of the manifest, with what fills them. The first has number 1 in the texts of the messages.
#[rustfmt::skip]
const FIELDS: [(&str, Option<Field>); 65] = [
    ("Timestamp", Some(Field::Time)),
    ("Program", Some(Field::Comm)),
    ("NetdataLogSource", Some(Field::Source)),
    ("Level", Some(Field::Level)),
    // the numbers of errors are those of Windows here
    ("UnixErrno", None),
    ("WindowsLastError", Some(Field::Errno)),
    ("InvocationID", Some(Field::InvocationId)),
    ("CodeLine", Some(Field::CodeLine)),
    ("CodeFile", Some(Field::CodeFile)),
    ("CodeFunction", Some(Field::CodeFunc)),
    ("ThreadID", Some(Field::Tid)),
    ("ThreadName", Some(Field::Thread)),
    ("MessageID", Some(Field::MsgId)),
    ("Module", Some(Field::Module)),
    ("Node", Some(Field::Node)),
    ("Instance", Some(Field::Instance)),
    ("Context", Some(Field::Context)),
    ("Dimension", Some(Field::Dimension)),
    ("SourceTransport", Some(Field::SrcTransport)),
    ("AccountID", Some(Field::Account)),
    ("UserName", Some(Field::User)),
    ("UserRole", Some(Field::Role)),
    ("UserPermissions", Some(Field::Permissions)),
    ("SourceIP", Some(Field::SrcIp)),
    ("SourcePort", Some(Field::SrcPort)),
    ("SourceForwardedHost", Some(Field::SrcForwardedHost)),
    ("SourceForwardedFor", Some(Field::SrcForwardedFor)),
    ("SourceCapabilities", Some(Field::SrcCapabilities)),
    ("DestinationTransport", Some(Field::DstTransport)),
    ("DestinationIP", Some(Field::DstIp)),
    ("DestinationPort", Some(Field::DstPort)),
    ("DestinationCapabilities", Some(Field::DstCapabilities)),
    ("RequestMethod", Some(Field::ReqMethod)),
    ("ResponseCode", Some(Field::Code)),
    ("ConnectionID", Some(Field::Conn)),
    ("TransactionID", Some(Field::Transaction)),
    ("ResponseSentBytes", Some(Field::SentBytes)),
    ("ResponseSizeBytes", Some(Field::SizeBytes)),
    ("ResponsePreparationTimeUsec", Some(Field::PrepUt)),
    ("ResponseSentTimeUsec", Some(Field::SentUt)),
    ("ResponseTotalTimeUsec", Some(Field::TotalUt)),
    ("AlertID", Some(Field::AlertId)),
    ("AlertUniqueID", Some(Field::AlertUniqueId)),
    ("AlertEventID", Some(Field::AlertEventId)),
    ("AlertTransitionID", Some(Field::AlertTransitionId)),
    ("AlertConfig", Some(Field::AlertConfig)),
    ("AlertName", Some(Field::Alert)),
    ("AlertClass", Some(Field::AlertClass)),
    ("AlertComponent", Some(Field::AlertComponent)),
    ("AlertType", Some(Field::AlertType)),
    ("AlertExec", Some(Field::AlertExec)),
    ("AlertRecipient", Some(Field::AlertRecipient)),
    ("AlertDuration", Some(Field::AlertDuration)),
    ("AlertValue", Some(Field::AlertValue)),
    ("AlertOldValue", Some(Field::AlertValueOld)),
    ("AlertStatus", Some(Field::AlertStatus)),
    ("AlertOldStatus", Some(Field::AlertStatusOld)),
    ("Source", None),
    ("AlertUnits", Some(Field::AlertUnits)),
    ("AlertSummary", Some(Field::AlertSummary)),
    ("AlertInfo", Some(Field::AlertInfo)),
    ("AlertNotificationTime", Some(Field::AlertNotificationTimestamp)),
    ("Request", Some(Field::Request)),
    ("Message", Some(Field::Msg)),
    ("StackTrace", None),
];
pub(crate) const FIELD_COUNT: usize = FIELDS.len();

/// The text of an event, which shows some of its fields.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Message {
    Plain = 1,
    WithError,
    Request,
    Alert,
    Access,
    AccessForwarded,
    AccessOfUser,
    AccessForwardedOfUser,
    AccessNote,
    AccessNoteWithRequest,
    AccessNoteOfUser,
}

impl Message {
    fn of(source: Source, record: &Record) -> Self {
        let has = |field| record.get(field).is_some();
        let says = |field, nothing: &str| match record.get(field) {
            Some(Value::Text(text)) => text != nothing,
            other => other.is_some(),
        };
        let of_user =
            has(Field::User) || says(Field::Role, "none") || says(Field::Permissions, "0x0");
        match source {
            Source::Health => Self::Alert,
            Source::Access if has(Field::Msg) => match (of_user, has(Field::Request)) {
                (true, _) => Self::AccessNoteOfUser,
                (false, true) => Self::AccessNoteWithRequest,
                (false, false) => Self::AccessNote,
            },
            Source::Access if has(Field::Code) => match (has(Field::SrcForwardedFor), of_user) {
                (false, false) => Self::Access,
                (false, true) => Self::AccessOfUser,
                (true, false) => Self::AccessForwarded,
                (true, true) => Self::AccessForwardedOfUser,
            },
            Source::Access => Self::Request,
            _ if has(Field::Errno) => Self::WithError,
            _ => Self::Plain,
        }
    }
}

/// An event as the calls of Windows take it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Event {
    pub(crate) id: u16,
    pub(crate) channel: u8,
    pub(crate) level: u8,
    pub(crate) keyword: u64,
    /// The fields in UTF-16, each with its final zero, and the end of each.
    text: Vec<u16>,
    ends: [usize; FIELD_COUNT],
}

fn number(source: Source, priority: Priority, message: Message) -> u16 {
    let source: u16 = match source {
        Source::Access => 1,
        Source::Aclk => 2,
        Source::Collector => 3,
        Source::Daemon => 4,
        Source::Health => 5,
    };
    source << 12 | u16::from(priority.number()) << 8 | message as u16
}

fn level(priority: Priority) -> u8 {
    match priority {
        Priority::Emergency | Priority::Alert | Priority::Critical => 1,
        Priority::Error => 2,
        Priority::Warning => 3,
        Priority::Notice | Priority::Info => 4,
        Priority::Debug => 5,
    }
}

/// The manifest leaves the numbers of the channels to its compiler, `mc.exe`, which counts from 16 on and gives each a bit
/// of the keywords from the highest down: the `wevt_netdata.dll` of release 2.13.2 has these. Windows finds the channel of
/// an event by that bit.
fn channel(source: Source) -> (u8, u64) {
    let place = CHANNELS.iter().position(|(of, _)| *of == source);
    let place = place.unwrap_or_default() as u8;
    (16 + place, 1 << (63 - place))
}

/// The most units of a field. More than 64 KiB in one event are refused.
fn limit(field: Field) -> usize {
    match field {
        Field::Request | Field::Msg => 16383,
        Field::Instance => 2047,
        _ => 255,
    }
}

/// Appends a field, with its final zero.
fn append(out: &mut Vec<u16>, text: &str, limit: usize) {
    let start = out.len();
    // a zero would end the field early, and the rest would be taken for the next one
    let units = text
        .encode_utf16()
        .map(|unit| if unit == 0 { 0xFFFD } else { unit });
    out.extend(units.take(limit));
    // not the first half of a character
    if out.len() == start + limit
        && out
            .last()
            .is_some_and(|unit| (0xD800..0xDC00).contains(unit))
    {
        out.pop();
    }
    out.push(0);
    // Windows expands `%1` in the values of fields too, so the sign becomes `℅`
    let digit = u16::from(b'0')..=u16::from(b'9');
    let mut units = out.iter_mut().skip(start).peekable();
    while let Some(unit) = units.next() {
        if *unit == u16::from(b'%') && units.peek().is_some_and(|next| digit.contains(*next)) {
            *unit = 0x2105;
        }
    }
}

impl Event {
    /// The event of a line whose fields are given by their names in the journal, as `systemd-cat-native` has them.
    /// A name that is no field is skipped. The channel is that of `ND_LOG_SOURCE`, else the one of collectors.
    pub(crate) fn of_journal_fields<'a>(
        fields: impl IntoIterator<Item = (&'a str, &'a str)>,
        now_us: u64,
    ) -> Self {
        let mut record = Record::default();
        record.number(Field::Time, now_us);
        let mut source = Source::Collector;
        for (name, text) in fields {
            let Some(field) = Field::of_journal(name) else {
                continue;
            };
            match (field, text.parse()) {
                (Field::Level, number) => {
                    let priority =
                        number.map_or_else(|_| Priority::from_name(text), Priority::from_number);
                    record.number(field, priority.number().into());
                }
                (Field::Errno | Field::AlertNotificationTimestamp, Ok(n)) => {
                    record.number(field, n);
                }
                _ => {
                    if field == Field::Source {
                        source = Source::from_name(text).unwrap_or(source);
                    }
                    record.text(field, text);
                }
            }
        }
        Self::new(source, &record)
    }

    pub(crate) fn new(source: Source, record: &Record) -> Self {
        let priority = match record.get(Field::Level) {
            Some(Value::Unsigned(n)) => Priority::from_number(*n),
            _ => Priority::Info,
        };
        let (channel, keyword) = channel(source);
        let mut text = Vec::with_capacity(512);
        let mut ends = [0; FIELD_COUNT];
        let mut value = Vec::new();
        for ((_, field), end) in FIELDS.iter().zip(&mut ends) {
            value.clear();
            if let Some(field) = *field
                && let Some(set) = record.get(field)
                && format::readable(&mut value, field.key().kind, set)
            {
                append(&mut text, &String::from_utf8_lossy(&value), limit(field));
            } else {
                text.push(0);
            }
            *end = text.len();
        }
        Self {
            id: number(source, priority, Message::of(source, record)),
            channel,
            level: level(priority),
            keyword,
            text,
            ends,
        }
    }

    /// The fields in their order, each with its final zero.
    pub(crate) fn fields(&self) -> impl Iterator<Item = &[u16]> {
        let mut start = 0;
        self.ends.iter().map(move |end| {
            let field = self.text.get(start..*end).unwrap_or_default();
            start = *end;
            field
        })
    }
}

#[cfg(test)]
mod tests;
