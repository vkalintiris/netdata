// SPDX-License-Identifier: GPL-3.0-or-later
//! LZ4 blocks that refer back to the earlier ones of the stream (`stream-compression/lz4.c`). An offset in a block is a
//! distance in the plain text of the connection, so each side only keeps the last of it.

use lz4_flex::block::{compress_into_with_dict, decompress_into_with_dict};

use crate::COMPRESSION_MAX_CHUNK;

/// The farthest a block can refer back.
const WINDOW: usize = 64 * 1024;

/// How much of the history the encoder uses. The library reads all of it again for each message, which with the whole
/// window takes far longer than the message itself.
const ENCODER_HISTORY: usize = 4 * 1024;

/// The end of the plain text so far.
#[derive(Default)]
struct History(Vec<u8>);

impl History {
    fn push(&mut self, data: &[u8], limit: usize) {
        let data = &data[data.len().saturating_sub(limit)..];
        let excess = (self.0.len() + data.len()).saturating_sub(limit);
        self.0.drain(..excess);
        self.0.extend_from_slice(data);
    }
}

#[derive(Default)]
pub(super) struct Encoder {
    history: History,
}

impl Encoder {
    /// The bytes written to `output`.
    pub(super) fn compress(&mut self, data: &[u8], output: &mut [u8]) -> Option<usize> {
        let written = compress_into_with_dict(data, output, &self.history.0).ok()?;
        self.history.push(data, ENCODER_HISTORY);
        Some(written)
    }
}

pub(super) struct Decoder {
    history: History,
    plain: Box<[u8; COMPRESSION_MAX_CHUNK]>,
}

impl Decoder {
    pub(super) fn new() -> Self {
        Self {
            history: History::default(),
            plain: Box::new([0; COMPRESSION_MAX_CHUNK]),
        }
    }

    /// The plain text of a block, valid until the next call.
    pub(super) fn decompress(&mut self, data: &[u8]) -> Option<&[u8]> {
        let length = decompress_into_with_dict(data, &mut *self.plain, &self.history.0).ok()?;
        let plain = self.plain.get(..length)?;
        self.history.push(plain, WINDOW);
        Some(plain)
    }
}
