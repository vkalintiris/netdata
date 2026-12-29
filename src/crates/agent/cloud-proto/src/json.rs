//! `protomsg_to_json` of `proto_2_json.cc`: the protobuf JSON mapping as `MessageToJsonString` writes it with its
//! default options.

use std::fmt::Write;

use crate::wire::{self, DecodeError, Field, Kind, Message, Value};
use crate::{RxMessage, TxMessage, schema};

const UNKNOWN_NAME: &str = "Don't know this message type by name.";
const CANNOT_PARSE: &str = "Can't parse this message. Malformed or wrong parser used.";
const CANNOT_CONVERT: &str = "Failed to convert this message to JSON.";

fn schema_of(name: &str) -> Option<&'static Message> {
    use RxMessage as Rx;
    use TxMessage as Tx;
    if let Some(tx) = TxMessage::from_name(name) {
        return Some(match tx {
            Tx::UpdateAgentConnection => &schema::AGENT_V1_UPDATE_AGENT_CONNECTION,
            Tx::UpdateNodeInstanceConnection => {
                &schema::NODEINSTANCE_V1_UPDATE_NODE_INSTANCE_CONNECTION
            }
            Tx::CreateNodeInstance => &schema::NODEINSTANCE_CREATE_V1_CREATE_NODE_INSTANCE,
            Tx::UpdateNodeInfo => &schema::NODEINSTANCE_INFO_V1_UPDATE_NODE_INFO,
            Tx::UpdateNodeInstanceManifest => {
                &schema::NODEINSTANCE_MANIFEST_V1_UPDATE_NODE_INSTANCE_MANIFEST
            }
            Tx::ProvideAlarmConfiguration => &schema::ALARMS_V1_PROVIDE_ALARM_CONFIGURATION,
            Tx::AlarmSnapshot => &schema::ALARMS_V1_ALARM_SNAPSHOT,
            Tx::AlarmLogEntry => &schema::ALARMS_V1_ALARM_LOG_ENTRY,
            Tx::UpdateNodeCollectors => &schema::NODEINSTANCE_INFO_V1_UPDATE_NODE_COLLECTORS,
            Tx::ContextsUpdated => &schema::CONTEXT_V1_CONTEXTS_UPDATED,
            Tx::ContextsSnapshot => &schema::CONTEXT_V1_CONTEXTS_SNAPSHOT,
        });
    }
    // "cmd" and the obsolete names have no parser.
    Some(match RxMessage::from_name(name)? {
        Rx::CreateNodeInstanceResult => &schema::NODEINSTANCE_CREATE_V1_CREATE_NODE_INSTANCE_RESULT,
        Rx::SendNodeInstances => &schema::AGENT_V1_SEND_NODE_INSTANCES,
        Rx::StartAlarmStreaming => &schema::ALARMS_V1_START_ALARM_STREAMING,
        Rx::SendAlarmCheckpoint => &schema::ALARMS_V1_SEND_ALARM_CHECKPOINT,
        Rx::SendAlarmConfiguration => &schema::ALARMS_V1_SEND_ALARM_CONFIGURATION,
        Rx::SendAlarmSnapshot => &schema::ALARMS_V1_SEND_ALARM_SNAPSHOT,
        Rx::DisconnectReq => &schema::AGENT_V1_DISCONNECT_REQ,
        Rx::ContextsCheckpoint => &schema::CONTEXT_V1_CONTEXTS_CHECKPOINT,
        Rx::StopStreamingContexts => &schema::CONTEXT_V1_STOP_STREAMING_CONTEXTS,
        Rx::CancelPendingRequest => &schema::AGENT_V1_CANCEL_PENDING_REQUEST,
        Rx::Cmd
        | Rx::StreamChartsAndDimensions
        | Rx::ChartsAndDimensionsAck
        | Rx::UpdateChartConfigs => return None,
    })
}

/// The JSON of the message `name` in `data`. As in C, what goes wrong is told by the returned text.
pub fn to_json(name: &str, data: &[u8]) -> String {
    let Some(schema) = schema_of(name) else {
        return UNKNOWN_NAME.into();
    };
    let Ok(data) = wire::sanitize(schema, data) else {
        return CANNOT_PARSE.into();
    };
    let mut out = String::new();
    match message(&mut out, schema, &data) {
        Ok(()) => out,
        Err(_) => CANNOT_CONVERT.into(),
    }
}

/// The values a field has in a message, packed ones unpacked.
fn values<'a>(field: &Field, mut data: &'a [u8]) -> Result<Vec<Value<'a>>, DecodeError> {
    let mut values = Vec::new();
    while !data.is_empty() {
        let (number, wire_type, value) = wire::field(&mut data, 0)?;
        if number != field.number {
            continue;
        }
        match value {
            Value::Len(mut packed) if wire_type != field.kind.wire_type() => {
                while !packed.is_empty() {
                    values.push(match field.kind.wire_type() {
                        wire::FIXED64 => {
                            let (head, rest) = packed.split_first_chunk().ok_or(DecodeError)?;
                            packed = rest;
                            Value::Fixed64(u64::from_le_bytes(*head))
                        }
                        _ => Value::Varint(wire::varint(&mut packed)?),
                    });
                }
            }
            value => values.push(value),
        }
    }
    Ok(values)
}

/// The occurrences of an embedded message merge, which for the wire format is their concatenation.
fn merged(values: &[Value]) -> Vec<u8> {
    let mut all = Vec::new();
    for value in values {
        if let Value::Len(bytes) = value {
            all.extend_from_slice(bytes);
        }
    }
    all
}

fn is_default(kind: &Kind, value: &Value) -> bool {
    match (kind, value) {
        (Kind::Bool | Kind::Int64 | Kind::Uint64, Value::Varint(v)) => *v == 0,
        (Kind::Int32 | Kind::Uint32 | Kind::Enum(_), Value::Varint(v)) => *v as u32 == 0,
        (_, Value::Fixed64(v)) => *v == 0,
        (Kind::String | Kind::Bytes, Value::Len(b)) => b.is_empty(),
        _ => false,
    }
}

fn message(out: &mut String, schema: &Message, data: &[u8]) -> Result<(), DecodeError> {
    out.push('{');
    let mut first = true;
    for field in schema.fields {
        let values = values(field, data)?;
        let Some(last) = values.last() else {
            continue;
        };
        if !field.repeated && !field.presence && is_default(&field.kind, last) {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        string(out, field.json.as_bytes());
        out.push(':');
        if field.map {
            map(out, &field.kind, &values)?;
        } else if field.repeated {
            out.push('[');
            for (i, one) in values.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                value(out, &field.kind, one)?;
            }
            out.push(']');
        } else if let Kind::Message(_) | Kind::Timestamp(_) | Kind::Duration(_) = field.kind {
            value(out, &field.kind, &Value::Len(&merged(&values)))?;
        } else {
            value(out, &field.kind, last)?;
        }
    }
    out.push('}');
    Ok(())
}

/// A map: of two entries with one key the last counts.
fn map(out: &mut String, kind: &Kind, entries: &[Value]) -> Result<(), DecodeError> {
    let Kind::Message(entry) = kind else {
        return Err(DecodeError);
    };
    let [key, val] = entry.fields else {
        return Err(DecodeError);
    };
    let mut pairs: Vec<(Vec<u8>, String)> = Vec::new();
    let mut positions = std::collections::HashMap::new();
    for one in entries {
        let Value::Len(data) = one else {
            continue;
        };
        let name = match values(key, data)?.last() {
            Some(Value::Len(b)) => b.to_vec(),
            _ => Vec::new(),
        };
        let mut json = String::new();
        match values(val, data)?.last() {
            Some(v) => value(&mut json, &val.kind, v)?,
            None => json.push_str("\"\""),
        }
        match positions.get(&name) {
            Some(&at) => {
                let pair: &mut (Vec<u8>, String) = &mut pairs[at];
                pair.1 = json;
            }
            None => {
                positions.insert(name.clone(), pairs.len());
                pairs.push((name, json));
            }
        }
    }
    out.push('{');
    for (i, (name, json)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        string(out, name);
        out.push(':');
        out.push_str(json);
    }
    out.push('}');
    Ok(())
}

fn value(out: &mut String, kind: &Kind, value: &Value) -> Result<(), DecodeError> {
    match (kind, value) {
        (Kind::Bool, Value::Varint(v)) => out.push_str(if *v != 0 { "true" } else { "false" }),
        (Kind::Int32, Value::Varint(v)) => write!(out, "{}", *v as i32).unwrap_or_default(),
        (Kind::Uint32, Value::Varint(v)) => write!(out, "{}", *v as u32).unwrap_or_default(),
        // JSON numbers cannot hold 64 bits, so they are texts.
        (Kind::Int64, Value::Varint(v)) => write!(out, "\"{}\"", *v as i64).unwrap_or_default(),
        (Kind::Uint64, Value::Varint(v)) => write!(out, "\"{v}\"").unwrap_or_default(),
        (Kind::Double, Value::Fixed64(v)) => double(out, f64::from_bits(*v)),
        (Kind::Enum(names), Value::Varint(v)) => {
            let number = *v as i32;
            match names.iter().find(|(n, _)| *n == number) {
                Some((_, name)) => string(out, name.as_bytes()),
                None => write!(out, "{number}").unwrap_or_default(),
            }
        }
        (Kind::String, Value::Len(b)) => string(out, b),
        (Kind::Bytes, Value::Len(b)) => base64(out, b),
        (Kind::Message(m), Value::Len(b)) => message(out, m, b)?,
        (Kind::Timestamp(m), Value::Len(b)) => {
            let (seconds, nanos) = seconds_nanos(m, b)?;
            timestamp(out, seconds, nanos)?;
        }
        (Kind::Duration(m), Value::Len(b)) => {
            let (seconds, nanos) = seconds_nanos(m, b)?;
            duration(out, seconds, nanos)?;
        }
        _ => return Err(DecodeError),
    }
    Ok(())
}

fn seconds_nanos(schema: &Message, data: &[u8]) -> Result<(i64, i32), DecodeError> {
    let [seconds, nanos] = schema.fields else {
        return Err(DecodeError);
    };
    let number = |field| -> Result<u64, DecodeError> {
        Ok(match values(field, data)?.last() {
            Some(Value::Varint(v)) => *v,
            _ => 0,
        })
    };
    Ok((number(seconds)? as i64, number(nanos)? as i32))
}

/// 3, 6 or 9 digits, as many as needed; nothing for a whole second.
fn fraction(out: &mut String, nanos: u32) {
    if nanos == 0 {
        return;
    }
    let (digits, scale) = if nanos.is_multiple_of(1_000_000) {
        (3, 1_000_000)
    } else if nanos.is_multiple_of(1000) {
        (6, 1000)
    } else {
        (9, 1)
    };
    write!(out, ".{:0digits$}", nanos / scale).unwrap_or_default();
}

/// RFC 3339, for the years 1 to 9999.
fn timestamp(out: &mut String, seconds: i64, nanos: i32) -> Result<(), DecodeError> {
    if !(-62_135_596_800..=253_402_300_799).contains(&seconds)
        || !(0..1_000_000_000).contains(&nanos)
    {
        return Err(DecodeError);
    }
    let (days, second) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days to a date of the Gregorian calendar, counting years from March.
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 {
        march_month + 3
    } else {
        march_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    write!(
        out,
        "\"{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        second / 3600,
        second / 60 % 60,
        second % 60
    )
    .unwrap_or_default();
    fraction(out, nanos.unsigned_abs());
    out.push_str("Z\"");
    Ok(())
}

fn duration(out: &mut String, seconds: i64, nanos: i32) -> Result<(), DecodeError> {
    const LIMIT: i64 = 315_576_000_000;
    if !(-LIMIT..=LIMIT).contains(&seconds)
        || !(-999_999_999..=999_999_999).contains(&nanos)
        || (seconds > 0 && nanos < 0)
        || (seconds < 0 && nanos > 0)
    {
        return Err(DecodeError);
    }
    let sign = if seconds < 0 || nanos < 0 { "-" } else { "" };
    write!(out, "\"{sign}{}", seconds.unsigned_abs()).unwrap_or_default();
    fraction(out, nanos.unsigned_abs());
    out.push_str("s\"");
    Ok(())
}

/// `%.*g` of C.
fn general(value: f64, precision: i32) -> String {
    let scientific = format!("{value:.*e}", (precision - 1) as usize);
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return scientific;
    };
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let trim = |number: &str| {
        if number.contains('.') {
            number
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_string()
        } else {
            number.to_string()
        }
    };
    if exponent < -4 || exponent >= precision {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", trim(mantissa), exponent.unsigned_abs())
    } else {
        trim(&format!("{value:.*}", (precision - 1 - exponent) as usize))
    }
}

/// 15 digits if they read back as the same number, else 17.
fn double(out: &mut String, value: f64) {
    if value.is_nan() {
        out.push_str("\"NaN\"");
    } else if value.is_infinite() {
        out.push_str(if value > 0.0 {
            "\"Infinity\""
        } else {
            "\"-Infinity\""
        });
    } else {
        let short = general(value, 15);
        if short.parse() == Ok(value) {
            out.push_str(&short);
        } else {
            out.push_str(&general(value, 17));
        }
    }
}

/// The characters that the C++ writer escapes so that the JSON is safe inside HTML and JavaScript.
fn needs_escape(c: char) -> bool {
    matches!(u32::from(c),
        0..=0x1f | 0x3c | 0x3e | 0x7f..=0x9f | 0xad | 0x600..=0x603 | 0x6dd | 0x70f | 0x17b4..=0x17b5
        | 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x2064 | 0x206a..=0x206f | 0xfeff | 0xfff9..=0xfffb
        | 0x1d173..=0x1d17a | 0xe0001 | 0xe0020..=0xe007f)
}

fn string(out: &mut String, bytes: &[u8]) {
    out.push('"');
    // Only checked UTF-8 gets here.
    for c in String::from_utf8_lossy(bytes).chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if needs_escape(c) => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    write!(out, "\\u{unit:04x}").unwrap_or_default();
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn base64(out: &mut String, data: &[u8]) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    out.push('"');
    for chunk in data.chunks(3) {
        let mut group = [0; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(bits >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out.push('"');
}
