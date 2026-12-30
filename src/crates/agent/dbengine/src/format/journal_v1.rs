// SPDX-License-Identifier: GPL-3.0-or-later
//! The journal v1: a log of the extents of one datafile, one 4096-byte block per extent.
//!
//! After the superblock, each record is `u8 type, u32 reserved, u64 id, u16 payload_length`, the payload
//! `u64 extent_offset, u32 extent_size, u8 pages`, the page descriptors, and `u32 crc` of header and payload.

use std::io;

use super::descriptor::{DESCRIPTOR_BYTES, PageDescriptor};
use super::extent::valid_extent_size;
use super::{BLOCK_SIZE, MAX_PAGES_PER_EXTENT, crc_matches, put, put_crc, u16_at, u32_at, u64_at};

const HEADER_BYTES: usize = 15;
const TRAILER_BYTES: usize = 4;
const STORE_FIXED_BYTES: usize = 13;
const STORE_PADDING: u8 = 0;
const STORE_DATA: u8 = 1;
/// C reads the log in pieces of this size, and a record cannot cross them.
const READ_BYTES: usize = BLOCK_SIZE * 256;

/// The record of one extent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transaction {
    pub id: u64,
    /// Where the extent starts in the datafile.
    pub extent_offset: u64,
    /// Its size without padding.
    pub extent_size: u32,
    pub descriptors: Vec<PageDescriptor>,
}

impl Transaction {
    /// The block to append to the journal. The rest of the block is zero, which reads as padding.
    ///
    /// # Panics
    /// With more descriptors than an extent can hold.
    pub fn encode(&self) -> Vec<u8> {
        assert!(self.descriptors.len() <= MAX_PAGES_PER_EXTENT);
        let payload = STORE_FIXED_BYTES + DESCRIPTOR_BYTES * self.descriptors.len();
        let mut block = vec![0; BLOCK_SIZE];
        block[0] = STORE_DATA;
        put(&mut block, 5, &self.id.to_le_bytes());
        put(&mut block, 13, &(payload as u16).to_le_bytes());
        put(&mut block, 15, &self.extent_offset.to_le_bytes());
        put(&mut block, 23, &self.extent_size.to_le_bytes());
        block[27] = self.descriptors.len() as u8;
        for (i, descriptor) in self.descriptors.iter().enumerate() {
            descriptor
                .encode(&mut block[HEADER_BYTES + STORE_FIXED_BYTES + i * DESCRIPTOR_BYTES..]);
        }
        put_crc(&mut block, 0, HEADER_BYTES + payload);
        block
    }
}

/// A record that was skipped. Replay goes on after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Damage {
    #[error("record at {0}: its size does not fit")]
    Truncated(u64),
    #[error("record at {0}: CRC32 check failed")]
    Checksum(u64),
    #[error("record at {0}: unknown type")]
    UnknownType(u64),
    #[error("record at {0}: corrupted payload")]
    Payload(u64),
}

/// What a replay found besides the transactions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Replayed {
    /// The highest transaction id seen, at least 1. The next one is one more.
    pub(crate) max_id: u64,
    pub damage: Vec<Damage>,
    /// A read failed: the rest of the journal was not replayed.
    pub(crate) read_error: Option<io::ErrorKind>,
}

/// Replays the transactions of a journal of `size` bytes, a multiple of the block size. `read` fills the buffer
/// from a file position and returns the bytes read.
pub fn replay(
    size: u64,
    mut read: impl FnMut(u64, &mut [u8]) -> io::Result<usize>,
    mut apply: impl FnMut(Transaction),
) -> Replayed {
    let mut result = Replayed {
        max_id: 1,
        ..Replayed::default()
    };
    let mut buffer = Vec::new();
    let mut position = BLOCK_SIZE as u64;
    while position < size {
        let length = (size - position).min(READ_BYTES as u64) as usize;
        buffer.clear();
        buffer.resize(length, 0);
        if let Err(error) = read(position, &mut buffer) {
            result.read_error = Some(error.kind());
            break;
        }

        let mut at = 0;
        while at < length {
            match record(&buffer[at..], position + at as u64, &mut result, &mut apply) {
                Some(size) => at += size,
                // an unknown size: go to the next block
                None => at = (at / BLOCK_SIZE + 1) * BLOCK_SIZE,
            }
        }
        position += READ_BYTES as u64;
    }
    result
}

/// Handles the record at the start of `bytes` and returns its size, or `None` when it has none.
fn record(
    bytes: &[u8],
    position: u64,
    result: &mut Replayed,
    apply: &mut impl FnMut(Transaction),
) -> Option<usize> {
    if bytes[0] == STORE_PADDING {
        return None;
    }
    if bytes.len() < HEADER_BYTES {
        result.damage.push(Damage::Truncated(position));
        return None;
    }
    let id = u64_at(bytes, 5);
    result.max_id = result.max_id.max(id);
    let payload = usize::from(u16_at(bytes, 13));
    let size = HEADER_BYTES + payload + TRAILER_BYTES;
    if size > bytes.len() {
        result.damage.push(Damage::Truncated(position));
        return None;
    }
    if !crc_matches(bytes, 0, HEADER_BYTES + payload) {
        result.damage.push(Damage::Checksum(position));
        return Some(size);
    }
    if bytes[0] != STORE_DATA {
        result.damage.push(Damage::UnknownType(position));
        return Some(size);
    }
    match store_data(&bytes[HEADER_BYTES..HEADER_BYTES + payload], id) {
        Some(transaction) => apply(transaction),
        None => result.damage.push(Damage::Payload(position)),
    }
    Some(size)
}

fn store_data(payload: &[u8], id: u64) -> Option<Transaction> {
    if payload.len() < STORE_FIXED_BYTES {
        return None;
    }
    let extent_size = u32_at(payload, 8);
    let count = usize::from(payload[12]);
    let end = STORE_FIXED_BYTES + DESCRIPTOR_BYTES * count;
    if end > payload.len() || !valid_extent_size(u64::from(extent_size)) {
        return None;
    }
    Some(Transaction {
        id,
        extent_offset: u64_at(payload, 0),
        extent_size,
        descriptors: payload[STORE_FIXED_BYTES..end]
            .as_chunks::<DESCRIPTOR_BYTES>()
            .0
            .iter()
            .map(|d| PageDescriptor::decode(d))
            .collect(),
    })
}
