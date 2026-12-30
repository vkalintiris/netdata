//! Reading the protobuf wire format the way the C++ library does, from the schema tables of `generated/schema.rs`.

use std::fmt;

/// The message is not one C++ would parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError;

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("malformed protobuf message")
    }
}

impl std::error::Error for DecodeError {}

pub(crate) struct Message {
    /// By number.
    pub(crate) fields: &'static [Field],
}

pub(crate) struct Field {
    pub(crate) number: u32,
    pub(crate) json: &'static str,
    pub(crate) repeated: bool,
    pub(crate) map: bool,
    /// Written even when it has the default value.
    pub(crate) presence: bool,
    pub(crate) kind: Kind,
}

pub(crate) enum Kind {
    Bool,
    Int32,
    Uint32,
    Int64,
    Uint64,
    Double,
    String,
    Bytes,
    Enum(&'static [(i32, &'static str)]),
    Message(&'static Message),
    Timestamp(&'static Message),
    Duration(&'static Message),
}

pub(crate) const VARINT: u8 = 0;
pub(crate) const FIXED64: u8 = 1;
pub(crate) const LEN: u8 = 2;
const START_GROUP: u8 = 3;
const END_GROUP: u8 = 4;
const FIXED32: u8 = 5;

impl Kind {
    pub(crate) fn wire_type(&self) -> u8 {
        match self {
            Self::Bool
            | Self::Int32
            | Self::Uint32
            | Self::Int64
            | Self::Uint64
            | Self::Enum(_) => VARINT,
            Self::Double => FIXED64,
            _ => LEN,
        }
    }
}

/// The recursion limit of the C++ parser.
const MAX_DEPTH: u32 = 100;

pub(crate) fn varint(data: &mut &[u8]) -> Result<u64, DecodeError> {
    let mut value = 0;
    for i in 0..10 {
        let (&byte, rest) = data.split_first().ok_or(DecodeError)?;
        *data = rest;
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte < 0x80 {
            return Ok(value);
        }
    }
    Err(DecodeError)
}

/// A tag or a length: C++ reads either in at most 5 bytes, though a value may have 10.
fn short_varint(data: &mut &[u8]) -> Result<u64, DecodeError> {
    let before = data.len();
    let value = varint(data)?;
    if before - data.len() > 5 {
        return Err(DecodeError);
    }
    Ok(value)
}

/// Number and wire type. As in C++, bits of a tag above the 32nd are lost.
fn tag(data: &mut &[u8]) -> Result<(u32, u8), DecodeError> {
    let value = short_varint(data)?;
    let value = value as u32;
    // Field 0 does not exist.
    if value >> 3 == 0 {
        return Err(DecodeError);
    }
    Ok((value >> 3, (value & 7) as u8))
}

fn take<'a>(data: &mut &'a [u8], len: u64) -> Result<&'a [u8], DecodeError> {
    let len = usize::try_from(len).map_err(|_| DecodeError)?;
    let (head, rest) = data.split_at_checked(len).ok_or(DecodeError)?;
    *data = rest;
    Ok(head)
}

/// The value of one field.
pub(crate) enum Value<'a> {
    Varint(u64),
    Fixed64(u64),
    Len(&'a [u8]),
    /// A group or a 32-bit value: no field of these schemas has one.
    Other,
}

/// The next field of a message.
pub(crate) fn field<'a>(
    data: &mut &'a [u8],
    depth: u32,
) -> Result<(u32, u8, Value<'a>), DecodeError> {
    let (number, wire_type) = tag(data)?;
    let value = match wire_type {
        VARINT => Value::Varint(varint(data)?),
        FIXED64 => {
            let bytes = take(data, 8)?.try_into().map_err(|_| DecodeError)?;
            Value::Fixed64(u64::from_le_bytes(bytes))
        }
        LEN => {
            let len = short_varint(data)?;
            Value::Len(take(data, len)?)
        }
        START_GROUP => {
            if depth >= MAX_DEPTH {
                return Err(DecodeError);
            }
            loop {
                let mut peek = *data;
                let (inner, inner_type) = tag(&mut peek)?;
                if inner_type == END_GROUP {
                    if inner != number {
                        return Err(DecodeError);
                    }
                    *data = peek;
                    break;
                }
                field(data, depth + 1)?;
            }
            Value::Other
        }
        FIXED32 => {
            take(data, 4)?;
            Value::Other
        }
        _ => return Err(DecodeError),
    };
    Ok((number, wire_type, value))
}

pub(crate) fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Parses `data` as `message`, and returns the fields the schema knows, with the wire type it expects. As in C++,
/// all other fields are skipped, and a text that is not UTF-8 spoils the message.
pub(crate) fn sanitize(message: &Message, data: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let mut out = Vec::with_capacity(data.len());
    copy(message, data, 0, &mut out)?;
    Ok(out)
}

fn copy(
    message: &Message,
    mut data: &[u8],
    depth: u32,
    out: &mut Vec<u8>,
) -> Result<(), DecodeError> {
    if depth > MAX_DEPTH {
        return Err(DecodeError);
    }
    while !data.is_empty() {
        let (number, wire_type, value) = field(&mut data, depth)?;
        let Some(schema) = message.fields.iter().find(|f| f.number == number) else {
            continue;
        };
        let expected = schema.kind.wire_type();
        // A repeated number may come one by one or packed.
        let packed = schema.repeated && expected != LEN && wire_type == LEN;
        if wire_type != expected && !packed {
            continue;
        }
        put_varint(out, u64::from(number << 3 | u32::from(wire_type)));
        match value {
            Value::Varint(v) => put_varint(out, v),
            Value::Fixed64(v) => out.extend_from_slice(&v.to_le_bytes()),
            Value::Len(mut bytes) => {
                let mut body = Vec::new();
                match &schema.kind {
                    Kind::Message(m) | Kind::Timestamp(m) | Kind::Duration(m) => {
                        copy(m, bytes, depth + 1, &mut body)?;
                    }
                    Kind::String => {
                        std::str::from_utf8(bytes).map_err(|_| DecodeError)?;
                        body.extend_from_slice(bytes);
                    }
                    Kind::Bytes => body.extend_from_slice(bytes),
                    Kind::Double => {
                        if bytes.len() % 8 != 0 {
                            return Err(DecodeError);
                        }
                        body.extend_from_slice(bytes);
                    }
                    _ => {
                        while !bytes.is_empty() {
                            put_varint(&mut body, varint(&mut bytes)?);
                        }
                    }
                }
                put_varint(out, body.len() as u64);
                out.extend_from_slice(&body);
            }
            Value::Other => return Err(DecodeError),
        }
    }
    Ok(())
}
