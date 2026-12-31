// SPDX-License-Identifier: GPL-3.0-or-later
//! The layout of netlink bytes: messages in a datagram, attributes in a message.
//!
//! Every length comes from the bytes themselves, so each is checked against what is really there.

use crate::Error;

pub const NLMSG_HEADER: usize = 16;
const ATTRIBUTE_HEADER: usize = 4;

pub const NLMSG_NOOP: u16 = 1;
pub const NLMSG_ERROR: u16 = 2;
pub const NLMSG_DONE: u16 = 3;
pub const NLMSG_OVERRUN: u16 = 4;
/// Types below this one are netlink's own.
pub const NLMSG_MIN_TYPE: u16 = 16;

pub const NLM_F_REQUEST: u16 = 0x001;
pub const NLM_F_MULTI: u16 = 0x002;
pub const NLM_F_DUMP_INTR: u16 = 0x010;
pub const NLM_F_DUMP: u16 = 0x300;

/// The top two bits of an attribute's type say "nested" and "network byte order".
const ATTRIBUTE_TYPE: u16 = 0x3fff;

pub struct Message<'a> {
    pub kind: u16,
    pub flags: u16,
    pub seq: u32,
    pub payload: &'a [u8],
}

pub struct Attribute<'a> {
    pub kind: u16,
    pub value: &'a [u8],
}

impl<'a> Attribute<'a> {
    pub fn be32(&self) -> Result<u32, Error> {
        self.value
            .try_into()
            .map(u32::from_be_bytes)
            .map_err(|_| Error::Malformed)
    }

    pub fn be64(&self) -> Result<u64, Error> {
        self.value
            .try_into()
            .map(u64::from_be_bytes)
            .map_err(|_| Error::Malformed)
    }

    /// A NUL terminated string, without the NUL.
    pub fn string(&self) -> Result<&'a [u8], Error> {
        let end = self.value.iter().position(|&b| b == 0);
        end.and_then(|end| self.value.get(..end))
            .ok_or(Error::Malformed)
    }
}

/// The `N` bytes that begin at `at`, if there are that many.
pub fn bytes_at<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..)?.first_chunk().copied()
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes_at(bytes, at).map(u16::from_ne_bytes)
}

/// A number in the byte order of the machine, as netlink has them.
pub fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes_at(bytes, at).map(u32::from_ne_bytes)
}

/// Netlink pads messages and attributes to four bytes.
fn aligned(length: usize) -> usize {
    length.saturating_add(3) & !3
}

/// Takes the next item, whose first bytes give its own length, off the front of `rest`.
fn split_item<'a>(rest: &mut &'a [u8], length: usize, header: usize) -> Result<&'a [u8], Error> {
    let item = match rest.get(..length) {
        Some(item) if length >= header => item,
        _ => {
            *rest = &[];
            return Err(Error::Malformed);
        }
    };
    // the padding of the last item may be missing
    *rest = rest.get(aligned(length)..).unwrap_or_default();
    Ok(item)
}

pub fn messages(mut rest: &[u8]) -> impl Iterator<Item = Result<Message<'_>, Error>> {
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let length = u32_at(rest, 0).map_or(0, |length| length as usize);
        Some(
            split_item(&mut rest, length, NLMSG_HEADER).and_then(|item| {
                Ok(Message {
                    kind: u16_at(item, 4).ok_or(Error::Malformed)?,
                    flags: u16_at(item, 6).ok_or(Error::Malformed)?,
                    seq: u32_at(item, 8).ok_or(Error::Malformed)?,
                    payload: item.get(NLMSG_HEADER..).ok_or(Error::Malformed)?,
                })
            }),
        )
    })
}

/// The attributes that fill `rest`. A damaged one is the last item.
pub fn attributes(mut rest: &[u8]) -> impl Iterator<Item = Result<Attribute<'_>, Error>> {
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let length = u16_at(rest, 0).map_or(0, usize::from);
        Some(
            split_item(&mut rest, length, ATTRIBUTE_HEADER).and_then(|item| {
                Ok(Attribute {
                    kind: u16_at(item, 2).ok_or(Error::Malformed)? & ATTRIBUTE_TYPE,
                    value: item.get(ATTRIBUTE_HEADER..).ok_or(Error::Malformed)?,
                })
            }),
        )
    })
}

/// A request to dump everything that `message_type` names; `body` is the fixed structure that
/// the protocol wants after the header.
pub fn dump_request(message_type: u16, seq: u32, body: &[u8]) -> Vec<u8> {
    let length = NLMSG_HEADER + body.len();
    let mut request = Vec::with_capacity(length);
    request.extend((length as u32).to_ne_bytes());
    request.extend(message_type.to_ne_bytes());
    request.extend((NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    request.extend(seq.to_ne_bytes());
    // the port id stays zero: any port
    request.resize(NLMSG_HEADER, 0);
    request.extend(body);
    request
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::attribute;

    #[test]
    fn a_damaged_attribute_ends_the_list() {
        let whole = [attribute(0x8001, b"name\0"), attribute(2, b"open")].concat();
        let read: Vec<_> = attributes(&whole).map(Result::unwrap).collect();
        assert_eq!((read[0].kind, read[0].string()), (1, Ok(&b"name"[..])));
        assert_eq!(read[1].string(), Err(Error::Malformed));

        for length in 0..=255 {
            let mut bytes = whole.clone();
            bytes[0] = length;
            let read: Vec<_> = attributes(&bytes).collect();
            assert!(read.len() <= bytes.len() / ATTRIBUTE_HEADER);
            assert!(read.iter().rev().skip(1).all(Result::is_ok));
        }
    }
}
