// SPDX-License-Identifier: GPL-3.0-or-later
//! What apps.plugin and the reader say to each other over a sequenced packet socket.
//!
//! The reader greets with the protocol version. Then, one at a time: a request with one open file
//! attached, and the reply. All fields are 64 bit little endian words. The reply comes from the
//! process that parsed untrusted bytes, so [`decode_reply`] accepts only what a reading can be.

use crate::perfdata::{DecodeError, Policy, Reading, Signal, TRIED_VERSIONS};

/// Raise for any change of a message, or of the meaning of a code. A plugin and a reader of
/// different packages then say "incompatible" rather than misread each other.
const VERSION: u64 = 2;
const HELLO: u64 = 0x4a56_4d52_0000_0000 | VERSION;
const REQUEST: u64 = 0x4a56_4d51_0000_0000 | VERSION;
const REPLY: u64 = 0x4a56_4d50_0000_0000 | VERSION;

pub const HELLO_BYTES: usize = 8;
pub const REQUEST_BYTES: usize = 16;
pub const REPLY_WORDS: usize = 19;
pub const REPLY_BYTES: usize = REPLY_WORDS * 8;

pub type Outcome = Result<Reading, DecodeError>;

pub fn hello() -> [u8; HELLO_BYTES] {
    HELLO.to_le_bytes()
}

pub fn request(id: u64) -> [u8; REQUEST_BYTES] {
    let mut bytes = [0; REQUEST_BYTES];
    put(&mut bytes, &[REQUEST, id]);
    bytes
}

/// The id of a request.
pub fn decode_request(bytes: &[u8]) -> Option<u64> {
    let [kind, id] = words(bytes)?;
    (kind == REQUEST).then_some(id)
}

const ERRORS: [DecodeError; 6] = [
    DecodeError::Malformed,
    DecodeError::Unsupported,
    DecodeError::Incomplete,
    DecodeError::Changed,
    DecodeError::Limit,
    DecodeError::Duplicate,
];
const POLICIES: [Policy; 4] = [
    Policy::Unknown,
    Policy::Serial,
    Policy::Parallel,
    Policy::G1,
];

pub fn reply(id: u64, outcome: Outcome) -> [u8; REPLY_BYTES] {
    let mut words = [0u64; REPLY_WORDS];
    let (status, reading) = match outcome {
        Ok(reading) => (0, reading),
        Err(error) => {
            let at = ERRORS.iter().position(|e| *e == error).unwrap_or(0);
            (at as u64 + 1, Reading::default())
        }
    };
    let policy = POLICIES
        .iter()
        .position(|p| *p == reading.policy)
        .unwrap_or(0);
    let head = [
        REPLY,
        id,
        status,
        u64::from(reading.java_major),
        policy as u64,
    ];
    let signals = [
        reading.live_threads,
        reading.loaded_classes,
        reading.heap_used_bytes,
        reading.young_collections,
        reading.full_collections,
        reading.g1_concurrent_phases,
        reading.ticks,
    ];
    let tail = signals.into_iter().flat_map(|signal| match signal {
        Signal::Missing => [0, 0],
        Signal::Present(value) => [1, value],
        Signal::Invalid => [2, 0],
        Signal::Unsupported => [3, 0],
    });
    for (slot, word) in words.iter_mut().zip(head.into_iter().chain(tail)) {
        *slot = word;
    }
    let mut bytes = [0; REPLY_BYTES];
    put(&mut bytes, &words);
    bytes
}

/// The reply to request `id`, if the message can be one.
pub fn decode_reply(bytes: &[u8], id: u64) -> Option<Outcome> {
    let [kind, echoed, status, major, policy, signals @ ..] = words::<REPLY_WORDS>(bytes)?;
    if kind != REPLY || echoed != id {
        return None;
    }
    if status != 0 {
        let error = ERRORS.get(usize::try_from(status - 1).ok()?)?;
        return Some(Err(*error));
    }
    let major = u32::try_from(major).ok()?;
    if major != 0 && !TRIED_VERSIONS.contains(&major) {
        return None;
    }
    let mut pairs = signals.as_chunks::<2>().0.iter().map(|pair| match pair {
        [0, 0] => Some(Signal::Missing),
        [1, value] if *value <= i64::MAX as u64 => Some(Signal::Present(*value)),
        [2, 0] => Some(Signal::Invalid),
        [3, 0] => Some(Signal::Unsupported),
        _ => None,
    });
    let mut next = || pairs.next().flatten();
    let reading = Reading {
        java_major: major,
        policy: *POLICIES.get(usize::try_from(policy).ok()?)?,
        live_threads: next()?,
        loaded_classes: next()?,
        heap_used_bytes: next()?,
        young_collections: next()?,
        full_collections: next()?,
        g1_concurrent_phases: next()?,
        ticks: next()?,
    };
    let threads = reading.live_threads.value();
    if threads.is_some_and(|n| n == 0 || n > i32::MAX as u64) {
        return None;
    }
    Some(Ok(reading))
}

fn put(bytes: &mut [u8], words: &[u64]) {
    for (chunk, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
}

fn words<const N: usize>(bytes: &[u8]) -> Option<[u64; N]> {
    if bytes.len() != N * 8 {
        return None;
    }
    let mut words = [0; N];
    for (word, chunk) in words.iter_mut().zip(bytes.as_chunks::<8>().0) {
        *word = u64::from_le_bytes(*chunk);
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_keep_their_meaning_and_refuse_the_impossible() {
        let reading = Reading {
            java_major: 21,
            policy: Policy::G1,
            live_threads: Signal::Present(3),
            heap_used_bytes: Signal::Invalid,
            ticks: Signal::Unsupported,
            ..Reading::default()
        };
        assert_eq!(decode_reply(&reply(7, Ok(reading)), 7), Some(Ok(reading)));
        for error in ERRORS {
            assert_eq!(decode_reply(&reply(7, Err(error)), 7), Some(Err(error)));
        }
        assert_eq!(decode_request(&request(9)), Some(9));

        let good = reply(7, Ok(reading));
        assert_eq!(decode_reply(&good, 8), None);
        assert_eq!(decode_reply(&good[..REPLY_BYTES - 1], 7), None);
        // status, version, policy, state, value, a present thread count of zero
        for (word, value) in [(2, 7), (3, 9), (4, 4), (5, 4), (6, u64::MAX), (6, 0)] {
            let mut bad = good;
            bad[word * 8..][..8].copy_from_slice(&value.to_le_bytes());
            assert_eq!(decode_reply(&bad, 7), None, "word {word} = {value}");
        }
    }
}
