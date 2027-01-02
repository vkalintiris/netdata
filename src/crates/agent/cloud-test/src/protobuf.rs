// SPDX-License-Identifier: GPL-3.0-or-later

/// A field of a protobuf message that is a text or a message.
pub fn field_text(number: u8, text: &str) -> Vec<u8> {
    let mut out = vec![number << 3 | 2];
    put_varint(&mut out, text.len() as u64);
    out.extend(text.as_bytes());
    out
}

/// A field of a protobuf message that is a number or a truth value.
pub fn field_number(number: u8, value: u64) -> Vec<u8> {
    let mut out = vec![number << 3];
    put_varint(&mut out, value);
    out
}

/// Seven bits in each byte, the lowest first. MQTT writes its lengths in the same way.
pub(crate) fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}
