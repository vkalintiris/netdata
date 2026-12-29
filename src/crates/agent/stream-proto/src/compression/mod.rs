// SPDX-License-Identifier: GPL-3.0-or-later
//! Compression of the child to parent direction (`stream-compression/`). The other direction is plain text.
//!
//! The bytes after the handshake are frames: a 4 byte header with the length, then a piece of one compressed stream
//! that lasts as long as the connection. A child uses [`StreamEncoder`], a parent [`StreamDecoder`].

mod codec;
mod gzip;
mod lz4;

use nd_text::split;

pub use codec::{Compressor, Decompressor};

use crate::capabilities::Capabilities;
use crate::{COMPRESSION_MAX_CHUNK, COMPRESSION_MAX_MSG_SIZE};

/// A compression algorithm, in the fixed priority both sides use to pick from the agreed capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressionAlgorithm {
    Zstd,
    Lz4,
    Brotli,
    Gzip,
}

impl CompressionAlgorithm {
    pub const ALL: [Self; 4] = [Self::Zstd, Self::Lz4, Self::Brotli, Self::Gzip];

    pub fn capability(self) -> Capabilities {
        match self {
            Self::Zstd => Capabilities::ZSTD,
            Self::Lz4 => Capabilities::LZ4,
            Self::Brotli => Capabilities::BROTLI,
            Self::Gzip => Capabilities::GZIP,
        }
    }

    /// The name in `compression algorithms order`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Zstd => "zstd",
            Self::Lz4 => "lz4",
            Self::Brotli => "brotli",
            Self::Gzip => "gzip",
        }
    }

    /// The algorithm a connection with these capabilities uses; `None` means plain text.
    pub fn from_capabilities(capabilities: Capabilities) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|a| capabilities.contains(a.capability()))
    }
}

/// The compression levels of a child. For LZ4 it is the acceleration of C, which our encoder does not have. The other
/// codecs clamp them to what they support.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompressionLevels {
    pub zstd: i32,
    pub lz4: i32,
    pub brotli: i32,
    pub gzip: i32,
}

impl Default for CompressionLevels {
    fn default() -> Self {
        Self {
            zstd: 3,
            lz4: 1,
            brotli: 3,
            gzip: 3,
        }
    }
}

impl CompressionLevels {
    /// The defaults of the profiles that save CPU.
    pub const FASTEST: Self = Self {
        zstd: 1,
        lz4: 9,
        brotli: 1,
        gzip: 1,
    };

    pub fn of(&self, algorithm: CompressionAlgorithm) -> i32 {
        match algorithm {
            CompressionAlgorithm::Zstd => self.zstd,
            CompressionAlgorithm::Lz4 => self.lz4,
            CompressionAlgorithm::Brotli => self.brotli,
            CompressionAlgorithm::Gzip => self.gzip,
        }
    }
}

/// The preference of a parent, with every algorithm in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompressionOrder([CompressionAlgorithm; 4]);

impl Default for CompressionOrder {
    fn default() -> Self {
        Self(CompressionAlgorithm::ALL)
    }
}

impl CompressionOrder {
    /// Reads `compression algorithms order`: unknown and repeated words are ignored, missing algorithms go last
    /// (`stream_parse_compression_order`).
    pub fn parse(order: &str) -> Self {
        let mut list: Vec<CompressionAlgorithm> = Vec::with_capacity(4);
        let mut line = order.as_bytes().to_vec();
        // C leaves room for this many words
        let words = split::split(&mut line, split::Delimiters::Whitespace, 105);
        let named = words.iter().filter_map(|w| {
            CompressionAlgorithm::ALL
                .into_iter()
                .find(|a| w.eq_ignore_ascii_case(a.name().as_bytes()))
        });
        for algorithm in named.chain(CompressionAlgorithm::ALL) {
            if !list.contains(&algorithm) {
                list.push(algorithm);
            }
        }
        let mut all = CompressionAlgorithm::ALL;
        all.copy_from_slice(&list);
        Self(all)
    }

    pub fn algorithms(&self) -> &[CompressionAlgorithm] {
        &self.0
    }
}

/// What a parent keeps of the agreed capabilities before it replies: one compression, or none when it has compression
/// disabled (`stream_select_receiver_compression_algorithm`).
pub fn select_receiver_compression(
    capabilities: Capabilities,
    enabled: bool,
    order: &CompressionOrder,
) -> Capabilities {
    if !enabled {
        return capabilities - Capabilities::COMPRESSIONS;
    }
    match order
        .0
        .iter()
        .find(|a| capabilities.contains(a.capability()))
    {
        Some(chosen) => (capabilities - Capabilities::COMPRESSIONS) | chosen.capability(),
        None => capabilities,
    }
}

/// The largest payload a header can announce.
const HEADER_MAX_LENGTH: usize = (1 << 14) - 1;

/// The header of a frame with a payload of `length` bytes, which must be below 16384.
fn encode_header(length: usize) -> [u8; 4] {
    debug_assert!(length <= HEADER_MAX_LENGTH);
    [
        b'z' | 0x80,
        0x80 | (length & 0x7f) as u8,
        0x80 | (length >> 7 & 0x7f) as u8,
        b'\n',
    ]
}

/// The payload length of a header, `None` if it is not one or announces nothing.
fn decode_header(header: [u8; 4]) -> Option<usize> {
    let [magic, low, high, newline] = header;
    if magic != b'z' | 0x80 || low & 0x80 == 0 || high & 0x80 == 0 || newline != b'\n' {
        return None;
    }
    Some(usize::from(low & 0x7f) | usize::from(high & 0x7f) << 7).filter(|l| *l != 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CompressionError {
    #[error("{0:?} could not be initialized")]
    Init(CompressionAlgorithm),
    #[error("{0:?} compression failed")]
    Compress(CompressionAlgorithm),
    #[error("uncompressed data in a compressed stream")]
    BadHeader,
    #[error("compressed message of {0} bytes is too big")]
    TooBig(usize),
    #[error("{0:?} decompression failed")]
    Decompress(CompressionAlgorithm),
}

/// How much of `source` goes in the next frame. Without the binary capability a long text is cut after a newline.
fn chunk_length(source: &[u8], binary: bool) -> usize {
    if source.len() <= COMPRESSION_MAX_MSG_SIZE {
        return source.len();
    }
    if !binary {
        // a newline at the very start does not count
        if let Some(at) = source[..COMPRESSION_MAX_MSG_SIZE]
            .iter()
            .rposition(|c| *c == b'\n')
            && at > 0
        {
            return at + 1;
        }
    }
    COMPRESSION_MAX_MSG_SIZE
}

/// The compressing side of a connection: plain text in, frames out.
pub struct StreamEncoder {
    compressor: Compressor,
    binary: bool,
}

impl StreamEncoder {
    /// `Ok(None)` when the capabilities ask for no compression.
    pub fn new(
        capabilities: Capabilities,
        levels: &CompressionLevels,
    ) -> Result<Option<Self>, CompressionError> {
        let Some(algorithm) = CompressionAlgorithm::from_capabilities(capabilities) else {
            return Ok(None);
        };
        Ok(Some(Self {
            compressor: Compressor::new(algorithm, levels.of(algorithm))?,
            binary: capabilities.contains(Capabilities::BINARY),
        }))
    }

    pub fn algorithm(&self) -> CompressionAlgorithm {
        self.compressor.algorithm()
    }

    /// Appends the frames of `source` to `out`.
    ///
    /// A failure is retried once with a fresh compressor. A second one is returned: the child then stops offering the
    /// capability of [`Self::algorithm`] to this parent and reconnects. `out` may hold frames of the start of `source`
    /// at that point, and the connection cannot use them.
    pub fn encode(&mut self, mut source: &[u8], out: &mut Vec<u8>) -> Result<(), CompressionError> {
        while !source.is_empty() {
            let (chunk, rest) = source.split_at(chunk_length(source, self.binary));
            let start = out.len();
            out.extend_from_slice(&[0; 4]);
            if self.compressor.compress(chunk, out).is_err() {
                out.truncate(start + 4);
                self.compressor.reset()?;
                self.compressor.compress(chunk, out)?;
            }
            let header = encode_header(out.len() - start - 4);
            out[start..start + 4].copy_from_slice(&header);
            source = rest;
        }
        Ok(())
    }
}

/// The decompressing side of a connection. Read the socket into [`Self::spare`], report it with [`Self::filled`], then
/// take [`Self::next_message`] until it has none.
pub struct StreamDecoder {
    decompressor: Decompressor,
    buffer: Box<[u8; COMPRESSION_MAX_CHUNK]>,
    start: usize,
    used: usize,
}

impl StreamDecoder {
    /// `Ok(None)` when the capabilities ask for no compression.
    pub fn new(capabilities: Capabilities) -> Result<Option<Self>, CompressionError> {
        let Some(algorithm) = CompressionAlgorithm::from_capabilities(capabilities) else {
            return Ok(None);
        };
        Ok(Some(Self {
            decompressor: Decompressor::new(algorithm)?,
            buffer: Box::new([0; COMPRESSION_MAX_CHUNK]),
            start: 0,
            used: 0,
        }))
    }

    pub fn algorithm(&self) -> CompressionAlgorithm {
        self.decompressor.algorithm()
    }

    /// Room for compressed bytes. It is not empty after [`Self::next_message`] returned `None`.
    pub fn spare(&mut self) -> &mut [u8] {
        &mut self.buffer[self.used..]
    }

    /// `length` bytes of [`Self::spare`] were written.
    pub fn filled(&mut self, length: usize) {
        self.used = self.used.saturating_add(length).min(self.buffer.len());
    }

    /// The plain text of the next complete frame; `None` needs more input. Any error ends the connection.
    pub fn next_message(&mut self) -> Result<Option<&[u8]>, CompressionError> {
        let pending = self.used - self.start;
        let length = match self.buffer[self.start..self.used].first_chunk::<4>() {
            None => None,
            Some(header) => {
                let length = decode_header(*header).ok_or(CompressionError::BadHeader)?;
                if length > COMPRESSION_MAX_MSG_SIZE {
                    return Err(CompressionError::TooBig(length));
                }
                (pending >= 4 + length).then_some(length)
            }
        };
        let Some(length) = length else {
            self.buffer.copy_within(self.start..self.used, 0);
            (self.start, self.used) = (0, pending);
            return Ok(None);
        };
        let payload = self.start + 4..self.start + 4 + length;
        self.start = payload.end;
        self.decompressor
            .decompress(&self.buffer[payload])
            .map(Some)
    }
}

#[cfg(test)]
mod tests;
