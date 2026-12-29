// SPDX-License-Identifier: GPL-3.0-or-later
//! A gzip stream that is flushed after each message and never finished (`stream-compression/gzip.c`): the gzip header
//! and then raw deflate. The trailer never comes.

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

/// Deflate, no optional fields, no time, Unix.
const HEADER: [u8; 10] = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];

pub(super) struct Encoder {
    stream: Compress,
    started: bool,
}

impl Encoder {
    /// `level` is 1 to 9.
    pub(super) fn new(level: u32) -> Self {
        Self {
            stream: Compress::new(Compression::new(level), false),
            started: false,
        }
    }

    /// The bytes written to `output`, which must have room to spare.
    pub(super) fn compress(&mut self, data: &[u8], output: &mut [u8]) -> Option<usize> {
        let mut start = 0;
        if !self.started {
            output.get_mut(..HEADER.len())?.copy_from_slice(&HEADER);
            start = HEADER.len();
        }
        let (read, written) = (self.stream.total_in(), self.stream.total_out());
        self.stream
            .compress(data, output.get_mut(start..)?, FlushCompress::Sync)
            .ok()?;
        let read = (self.stream.total_in() - read) as usize;
        let end = start + (self.stream.total_out() - written) as usize;
        // a filled output may leave part of the flush behind
        if read != data.len() || end == output.len() {
            return None;
        }
        self.started = true;
        Some(end)
    }
}

pub(super) struct Decoder {
    stream: Decompress,
    started: bool,
}

impl Decoder {
    pub(super) fn new() -> Self {
        Self {
            stream: Decompress::new(false),
            started: false,
        }
    }

    /// Fails when `output` is filled: it has one byte more than a message may.
    pub(super) fn decompress(&mut self, mut data: &[u8], output: &mut [u8]) -> Option<usize> {
        if !self.started {
            // the first message starts with the whole header, without optional fields
            let (header, rest) = data.split_first_chunk::<10>()?;
            if header[..4] != HEADER[..4] {
                return None;
            }
            data = rest;
            self.started = true;
        }
        let mut length = 0;
        loop {
            let (read, written) = (self.stream.total_in(), self.stream.total_out());
            let status = self
                .stream
                .decompress(data, output.get_mut(length..)?, FlushDecompress::Sync)
                .ok()?;
            let read = (self.stream.total_in() - read) as usize;
            let written = (self.stream.total_out() - written) as usize;
            data = data.get(read..)?;
            length += written;
            if length == output.len() {
                return None;
            }
            if status == Status::StreamEnd || (read == 0 && written == 0) {
                return data.is_empty().then_some(length);
            }
        }
    }
}
