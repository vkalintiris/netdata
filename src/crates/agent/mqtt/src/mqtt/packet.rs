// SPDX-License-Identifier: GPL-3.0-or-later
//! Wire format of the packets the client sends and accepts.

use bytes::{Bytes, BytesMut};

pub(crate) const PINGREQ: [u8; 2] = [0xc0, 0x00];
pub(crate) const DISCONNECT: [u8; 2] = [0xe0, 0x00];

/// Options byte of every subscription.
const SUBSCRIPTION_OPTIONS: u8 = 0x09;

/// Largest accepted payload of an inbound PUBLISH: the limit of C's inbound buffer.
pub(crate) const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
/// Room for the variable header of a PUBLISH of the largest payload.
pub(crate) const MAX_REMAINING: usize = MAX_PAYLOAD + 256 * 1024;
/// Largest number the variable byte integer can hold.
const MAX_VBI: usize = 268_435_455;

const PROP_RECEIVE_MAXIMUM: u8 = 0x21;
const PROP_TOPIC_ALIAS_MAXIMUM: u8 = 0x22;
const PROP_TOPIC_ALIAS: u8 = 0x23;
const PROP_MAXIMUM_PACKET_SIZE: u8 = 0x27;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum EncodeError {
    #[error("MQTT field exceeds the 65535-byte protocol limit")]
    FieldTooLong,
    #[error("MQTT packet exceeds the protocol limit")]
    PacketTooLong,
}

pub(crate) fn vbi_len(value: usize) -> usize {
    match value {
        0..128 => 1,
        128..16_384 => 2,
        16_384..2_097_152 => 3,
        _ => 4,
    }
}

fn put_vbi(out: &mut Vec<u8>, mut value: usize) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_field(out: &mut Vec<u8>, field: &[u8]) -> Result<(), EncodeError> {
    let length = u16::try_from(field.len()).map_err(|_| EncodeError::FieldTooLong)?;
    put_u16(out, length);
    out.extend_from_slice(field);
    Ok(())
}

fn fixed_header(kind: u8, remaining: usize) -> Result<Vec<u8>, EncodeError> {
    if remaining > MAX_VBI {
        return Err(EncodeError::PacketTooLong);
    }
    let mut out = Vec::with_capacity(1 + vbi_len(remaining) + remaining.min(256));
    out.push(kind);
    put_vbi(&mut out, remaining);
    Ok(out)
}

#[derive(Clone, Copy)]
pub(crate) struct Connect<'a> {
    pub(crate) client_id: &'a str,
    pub(crate) username: Option<&'a str>,
    pub(crate) password: Option<&'a str>,
    /// Topic and payload, published by the server with QoS 2 and no retain.
    pub(crate) will: Option<(&'a str, &'a [u8])>,
    pub(crate) keepalive: u16,
}

pub(crate) fn connect(params: &Connect<'_>) -> Result<Vec<u8>, EncodeError> {
    let mut flags = 0x02; // clean start
    let mut payload = Vec::new();
    put_field(&mut payload, params.client_id.as_bytes())?;
    if let Some((topic, message)) = params.will {
        flags |= 0x04 | (2 << 3);
        payload.push(0); // no will properties
        put_field(&mut payload, topic.as_bytes())?;
        put_field(&mut payload, message)?;
    }
    if let Some(username) = params.username {
        flags |= 0x80;
        put_field(&mut payload, username.as_bytes())?;
    }
    if let Some(password) = params.password {
        flags |= 0x40;
        put_field(&mut payload, password.as_bytes())?;
    }

    // name, version, flags, keepalive, properties
    let mut out = fixed_header(0x10, 7 + 1 + 2 + 4 + payload.len())?;
    out.extend_from_slice(b"\x00\x04MQTT\x05");
    out.push(flags);
    put_u16(&mut out, params.keepalive);
    out.extend_from_slice(&[3, PROP_TOPIC_ALIAS_MAXIMUM, 0xff, 0xff]);
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Remaining length of a QoS 1 PUBLISH.
pub(crate) fn publish_size(topic_len: usize, payload_len: usize, aliased: bool) -> usize {
    2 + topic_len + 2 + 1 + payload_len + if aliased { 3 } else { 0 }
}

/// Everything of a QoS 1 PUBLISH before the payload. An empty `topic` relies on the alias.
pub(crate) fn publish_head(
    topic: &str,
    alias: Option<u16>,
    packet_id: u16,
    payload_len: usize,
) -> Result<Vec<u8>, EncodeError> {
    let remaining = publish_size(topic.len(), payload_len, alias.is_some());
    let mut out = fixed_header(0x32, remaining)?;
    put_field(&mut out, topic.as_bytes())?;
    put_u16(&mut out, packet_id);
    match alias {
        Some(alias) => {
            out.extend_from_slice(&[3, PROP_TOPIC_ALIAS]);
            put_u16(&mut out, alias);
        }
        None => out.push(0),
    }
    Ok(out)
}

pub(crate) fn subscribe(topic: &str, packet_id: u16) -> Result<Vec<u8>, EncodeError> {
    let mut out = fixed_header(0x82, 2 + 1 + 2 + topic.len() + 1)?;
    put_u16(&mut out, packet_id);
    out.push(0); // no properties
    put_field(&mut out, topic.as_bytes())?;
    out.push(SUBSCRIPTION_OPTIONS);
    Ok(out)
}

pub(crate) fn puback(packet_id: u16) -> Vec<u8> {
    let id = packet_id.to_be_bytes();
    vec![0x40, 2, id[0], id[1]]
}

/// A packet from the server.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Incoming {
    ConnAck {
        reason: u8,
        maximum_packet_size: Option<u32>,
        receive_maximum: Option<u16>,
    },
    PubAck(u16),
    SubAck(u16),
    PingResp,
    Disconnect(u8),
    Publish(Publish),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Publish {
    /// `None` when the topic name is empty.
    pub(crate) topic: Option<String>,
    pub(crate) qos: u8,
    /// Zero with QoS 0.
    pub(crate) packet_id: u16,
    pub(crate) alias: Option<u16>,
    pub(crate) payload: Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeError {
    Malformed(&'static str),
    TooBig,
}

use DecodeError::Malformed;

/// Takes one complete packet off the front of `buffer`, or `None` when it has not all arrived.
pub(crate) fn decode(buffer: &mut BytesMut) -> Result<Option<Incoming>, DecodeError> {
    let Some(&first) = buffer.first() else {
        return Ok(None);
    };

    let mut remaining = 0usize;
    let mut header = 1;
    loop {
        let Some(&byte) = buffer.get(header) else {
            return Ok(None);
        };
        remaining |= usize::from(byte & 0x7f) << (7 * (header - 1));
        header += 1;
        if byte & 0x80 == 0 {
            break;
        }
        if header > 4 {
            return Err(Malformed("variable byte integer is longer than 4 bytes"));
        }
    }

    let kind = first >> 4;
    match kind {
        // CONNACK, PUBLISH, PUBACK, SUBACK, DISCONNECT
        2 | 3 | 4 | 9 | 14 => {}
        13 if remaining == 0 => {}
        13 => return Err(Malformed("PINGRESP has to be 0 remaining length")),
        _ => return Err(Malformed("unsupported control packet type")),
    }
    if remaining > MAX_REMAINING {
        return Err(DecodeError::TooBig);
    }
    if buffer.len() < header + remaining {
        return Ok(None);
    }

    let packet = buffer.split_to(header + remaining).freeze();
    let body = packet.slice(header..);
    let packet = match kind {
        2 => connack(&body)?,
        3 => publish(first, &body)?,
        4 => Incoming::PubAck(acknowledgement(&body)?),
        9 => Incoming::SubAck(suback(&body)?),
        13 => Incoming::PingResp,
        _ => Incoming::Disconnect(disconnect(&body)?),
    };
    Ok(Some(packet))
}

fn u16_at(body: &[u8], at: usize) -> Result<u16, DecodeError> {
    body.get(at..)
        .and_then(|b| b.first_chunk::<2>())
        .map(|b| u16::from_be_bytes(*b))
        .ok_or(Malformed("packet is too short"))
}

fn connack(body: &[u8]) -> Result<Incoming, DecodeError> {
    let [_flags, reason, ref rest @ ..] = *body else {
        return Err(Malformed("CONNACK is too short"));
    };
    if body.len() < 3 {
        return Err(Malformed("CONNACK is too short"));
    }
    let properties = Properties::parse(rest)?;
    if properties.consumed != rest.len() {
        return Err(Malformed("CONNACK properties do not fill the packet"));
    }
    Ok(Incoming::ConnAck {
        reason,
        maximum_packet_size: properties.maximum_packet_size,
        receive_maximum: properties.receive_maximum,
    })
}

/// PUBACK: the id, then an optional reason code (ignored) and optional properties.
fn acknowledgement(body: &[u8]) -> Result<u16, DecodeError> {
    let id = u16_at(body, 0)?;
    if let Some(rest) = body.get(3..)
        && !rest.is_empty()
        && Properties::parse(rest)?.consumed != rest.len()
    {
        return Err(Malformed("PUBACK properties do not fill the packet"));
    }
    Ok(id)
}

fn suback(body: &[u8]) -> Result<u16, DecodeError> {
    if body.len() < 4 {
        return Err(Malformed("SUBACK is too short"));
    }
    let id = u16_at(body, 0)?;
    // at least one reason code has to follow the properties
    let properties = Properties::parse(&body[2..body.len() - 1])?;
    if 2 + properties.consumed >= body.len() {
        return Err(Malformed("SUBACK has no reason code"));
    }
    Ok(id)
}

fn disconnect(body: &[u8]) -> Result<u8, DecodeError> {
    let Some(&reason) = body.first() else {
        return Ok(0);
    };
    let rest = &body[1..];
    if !rest.is_empty() && Properties::parse(rest)?.consumed != rest.len() {
        return Err(Malformed("DISCONNECT properties do not fill the packet"));
    }
    Ok(reason)
}

fn publish(first: u8, body: &Bytes) -> Result<Incoming, DecodeError> {
    let qos = (first >> 1) & 0x03;
    let topic_len = usize::from(u16_at(body, 0)?);
    if body.len() < 2 + topic_len + if qos > 0 { 2 } else { 0 } + 1 {
        return Err(Malformed("PUBLISH is too short"));
    }
    let mut at = 2;
    let topic = (topic_len > 0).then(|| {
        // a C string: it ends at the first NUL
        let name = &body[at..at + topic_len];
        let name = name.split(|b| *b == 0).next().unwrap_or_default();
        String::from_utf8_lossy(name).into_owned()
    });
    at += topic_len;
    let mut packet_id = 0;
    if qos > 0 {
        packet_id = u16_at(body, at)?;
        at += 2;
    }
    let properties = Properties::parse(&body[at..])?;
    at += properties.consumed;
    if body.len() - at > MAX_PAYLOAD {
        return Err(DecodeError::TooBig);
    }
    Ok(Incoming::Publish(Publish {
        topic,
        qos,
        packet_id,
        alias: properties.topic_alias,
        payload: body.slice(at..),
    }))
}

/// The properties the client reads. The first occurrence counts.
#[derive(Default)]
struct Properties {
    /// Bytes of the whole block, its length field included.
    consumed: usize,
    receive_maximum: Option<u16>,
    maximum_packet_size: Option<u32>,
    topic_alias: Option<u16>,
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let taken = self
            .data
            .get(self.at..self.at + n)
            .ok_or(Malformed("properties exceed packet boundary"))?;
        self.at += n;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, DecodeError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn vbi(&mut self) -> Result<usize, DecodeError> {
        let mut value = 0;
        for i in 0..4 {
            let byte = self.byte()?;
            value |= usize::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(Malformed("variable byte integer is longer than 4 bytes"))
    }

    /// A string or binary field.
    fn skip_field(&mut self) -> Result<(), DecodeError> {
        let length = self.u16()?;
        self.take(usize::from(length))?;
        Ok(())
    }
}

impl Properties {
    /// `data` is everything the block may occupy.
    fn parse(data: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader { data, at: 0 };
        let length = reader.vbi()?;
        let start = reader.at;
        if length > data.len() - start {
            return Err(Malformed("properties exceed packet boundary"));
        }
        let mut properties = Properties::default();
        while reader.at - start < length {
            match reader.byte()? {
                0x01 | 0x17 | 0x19 | 0x24 | 0x25 | 0x28 | 0x29 | 0x2a => {
                    reader.byte()?;
                }
                0x13 | PROP_TOPIC_ALIAS_MAXIMUM => {
                    reader.u16()?;
                }
                PROP_RECEIVE_MAXIMUM => {
                    let value = reader.u16()?;
                    properties.receive_maximum.get_or_insert(value);
                }
                PROP_TOPIC_ALIAS => {
                    let value = reader.u16()?;
                    properties.topic_alias.get_or_insert(value);
                }
                0x02 | 0x11 | 0x18 => {
                    reader.u32()?;
                }
                PROP_MAXIMUM_PACKET_SIZE => {
                    let value = reader.u32()?;
                    properties.maximum_packet_size.get_or_insert(value);
                }
                0x0b => {
                    reader.vbi()?;
                }
                0x03 | 0x08 | 0x09 | 0x12 | 0x15 | 0x16 | 0x1a | 0x1c | 0x1f => {
                    reader.skip_field()?;
                }
                0x26 => {
                    reader.skip_field()?;
                    reader.skip_field()?;
                }
                _ => return Err(Malformed("unsupported property")),
            }
        }
        if reader.at - start != length {
            return Err(Malformed("property exceeds properties length"));
        }
        properties.consumed = reader.at;
        Ok(properties)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(bytes: &[u8]) -> Result<Option<Incoming>, DecodeError> {
        decode(&mut BytesMut::from(bytes))
    }

    // the values of test_uint32_mqtt_vbi() in mqtt_ng.c
    #[test]
    fn variable_byte_integers_are_written_as_in_c() {
        let cases: [(usize, &[u8]); 8] = [
            (0, &[0x00]),
            (127, &[0x7f]),
            (128, &[0x80, 0x01]),
            (16383, &[0xff, 0x7f]),
            (16384, &[0x80, 0x80, 0x01]),
            (2097151, &[0xff, 0xff, 0x7f]),
            (2097152, &[0x80, 0x80, 0x80, 0x01]),
            (268435455, &[0xff, 0xff, 0xff, 0x7f]),
        ];
        for (value, bytes) in cases {
            let mut out = Vec::new();
            put_vbi(&mut out, value);
            assert_eq!(out, bytes);
            assert_eq!(vbi_len(value), bytes.len());
        }
        assert!(fixed_header(0x30, 268_435_456).is_err());
        assert!(decoded(&[0x30, 0x80, 0x80, 0x80, 0x80, 0x01]).is_err());
    }

    #[test]
    fn oversized_fields_are_refused() {
        let long = "x".repeat(65536);
        let base = Connect {
            client_id: "c",
            username: None,
            password: None,
            will: None,
            keepalive: 60,
        };
        for params in [
            Connect {
                client_id: &long,
                ..base
            },
            Connect {
                username: Some(&long),
                ..base
            },
            Connect {
                password: Some(&long),
                ..base
            },
            Connect {
                will: Some((&long, b"")),
                ..base
            },
            Connect {
                will: Some(("t", long.as_bytes())),
                ..base
            },
        ] {
            assert_eq!(connect(&params), Err(EncodeError::FieldTooLong));
        }
        assert_eq!(subscribe(&long, 1), Err(EncodeError::FieldTooLong));
        assert_eq!(
            publish_head(&long, None, 1, 0),
            Err(EncodeError::FieldTooLong)
        );
        assert!(
            connect(&Connect {
                client_id: &long[1..],
                ..base
            })
            .is_ok()
        );
    }

    // the malformed packets of mqtt_ng_unittest_malformed_*(); what follows them stays unread
    #[test]
    fn properties_do_not_reach_the_next_packet() {
        let packets: [&[u8]; 4] = [
            &[0x20, 4, 0, 0, 1, 0x1f, 0xd0, 0],
            &[0xe0, 3, 0, 1, 0x1f, 0xd0, 0],
            &[0x40, 5, 0, 1, 0, 1, 0x1f, 0xd0, 0],
            &[0x90, 4, 0, 1, 2, 0x17, 0xd0, 0],
        ];
        for bytes in packets {
            assert!(
                matches!(decoded(bytes), Err(DecodeError::Malformed(_))),
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn packets_may_leave_out_only_what_is_optional() {
        assert_eq!(decoded(&[0x40, 2, 0, 7]), Ok(Some(Incoming::PubAck(7))));
        assert_eq!(
            decoded(&[0x40, 3, 0, 7, 0x10]),
            Ok(Some(Incoming::PubAck(7)))
        );
        assert_eq!(
            decoded(&[0x40, 4, 0, 7, 0, 0]),
            Ok(Some(Incoming::PubAck(7)))
        );
        assert_eq!(decoded(&[0xe0, 0]), Ok(Some(Incoming::Disconnect(0))));
        assert_eq!(
            decoded(&[0xe0, 1, 0x8e]),
            Ok(Some(Incoming::Disconnect(0x8e)))
        );
        assert_eq!(
            decoded(&[0x90, 4, 0, 9, 0, 0x80]),
            Ok(Some(Incoming::SubAck(9)))
        );
        assert!(decoded(&[0x20, 2, 0, 0]).is_err());
        assert!(decoded(&[0x40, 1, 0]).is_err());
        assert!(decoded(&[0x90, 3, 0, 9, 0]).is_err());
        assert!(decoded(&[0xd0, 1, 0]).is_err());
        assert!(decoded(&[0x50, 2, 0, 1]).is_err());
        assert_eq!(decoded(&[0x40, 2, 0]), Ok(None));
    }

    #[test]
    fn the_limits_in_a_connack_are_read_among_its_other_properties() {
        let bytes = [
            0x20, 20, 0, 0, 17, // properties
            0x21, 0, 10, 0x27, 0, 1, 0, 0, 0x26, 0, 1, b'k', 0, 1, b'v', 0x24, 1,
        ];
        assert_eq!(
            decoded(&bytes),
            Ok(Some(Incoming::ConnAck {
                reason: 0,
                maximum_packet_size: Some(65536),
                receive_maximum: Some(10),
            }))
        );
    }

    #[test]
    fn a_publish_beyond_the_limit_is_too_big() {
        let mut bytes = vec![0x30];
        put_vbi(&mut bytes, MAX_REMAINING + 1);
        assert_eq!(decoded(&bytes), Err(DecodeError::TooBig));
    }
}
