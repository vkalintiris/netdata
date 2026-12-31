// SPDX-License-Identifier: GPL-3.0-or-later
//! Netlink bytes for tests, laid out as the kernel does.

use crate::wire::{NLM_F_MULTI, NLMSG_DONE, NLMSG_ERROR, NLMSG_HEADER};

fn padded(mut bytes: Vec<u8>) -> Vec<u8> {
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes
}

pub fn message(kind: u16, flags: u16, seq: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(((NLMSG_HEADER + payload.len()) as u32).to_ne_bytes());
    bytes.extend(kind.to_ne_bytes());
    bytes.extend(flags.to_ne_bytes());
    bytes.extend(seq.to_ne_bytes());
    bytes.extend(1234u32.to_ne_bytes());
    bytes.extend(payload);
    padded(bytes)
}

/// One of the records that a dump is made of.
pub fn record(kind: u16, seq: u32, payload: &[u8]) -> Vec<u8> {
    message(kind, NLM_F_MULTI, seq, payload)
}

pub fn done(seq: u32, code: i32) -> Vec<u8> {
    message(NLMSG_DONE, NLM_F_MULTI, seq, &code.to_ne_bytes())
}

pub fn error(seq: u32, code: i32) -> Vec<u8> {
    let payload = [&code.to_ne_bytes()[..], &[0; NLMSG_HEADER]].concat();
    message(NLMSG_ERROR, 0, seq, &payload)
}

pub fn attribute(kind: u16, value: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(((4 + value.len()) as u16).to_ne_bytes());
    bytes.extend(kind.to_ne_bytes());
    bytes.extend(value);
    padded(bytes)
}
