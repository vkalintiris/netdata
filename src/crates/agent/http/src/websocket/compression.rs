//! `permessage-deflate` (RFC 7692), as `websocket-compression.c` does it.

use zlib_rs::{Deflate, Inflate, InflateFlush, Status};

use crate::response::deflate_sync;

/// An inbound message never inflates beyond this.
const MAX_DECOMPRESSED_SIZE: usize = 200 * 1024 * 1024;
const MAX_RATIO: usize = 100;
const RATIO_FLOOR: usize = 1024 * 1024;
/// Smaller messages are not worth compressing.
const MIN_COMPRESS_SIZE: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Options {
    pub(crate) client_no_context_takeover: bool,
    pub(crate) client_window_bits: u8,
    pub(crate) server_window_bits: u8,
}

/// The sending side. The stream is reset after every message, so messages can be compressed by
/// whoever sends them, in any order.
pub(crate) struct Compressor(Deflate);

impl Compressor {
    /// `None` for a window of 8 bits, which zlib cannot produce: messages go uncompressed.
    pub fn new(options: Options) -> Option<Self> {
        let bits = options.server_window_bits.clamp(8, 15);
        (bits > 8).then(|| Self(Deflate::new(6, false, bits)))
    }

    /// The compressed payload, or `None` when the message goes as it is.
    pub fn compress(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        if data.len() < MIN_COMPRESS_SIZE {
            return None;
        }
        let mut out = Vec::with_capacity(data.len() / 2);
        let ok = deflate_sync(&mut self.0, data, &mut out);
        self.0.reset();
        if !ok || out.len() <= 4 {
            return None;
        }
        out.truncate(out.len() - 4);
        Some(out)
    }
}

/// The receiving side.
pub(crate) struct Decompressor {
    inflate: Inflate,
    client_window_bits: u8,
    client_no_context_takeover: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InflateFailure {
    TooLarge,
    Corrupt,
}

impl Decompressor {
    pub fn new(options: Options) -> Self {
        let client = options.client_window_bits.clamp(8, 15);
        Self {
            inflate: Inflate::new(false, client),
            client_window_bits: client,
            client_no_context_takeover: options.client_no_context_takeover,
        }
    }

    /// Inflates one message. The result is bounded by `limit` and by 100 times the compressed
    /// size (at least 1 MiB).
    pub fn decompress(&mut self, data: &[u8], limit: usize) -> Result<Vec<u8>, InflateFailure> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let cap = data
            .len()
            .saturating_mul(MAX_RATIO)
            .clamp(RATIO_FLOOR, MAX_DECOMPRESSED_SIZE)
            .min(limit);
        let result = self.inflate_message(data, cap);
        if result.is_err() || self.client_no_context_takeover {
            self.inflate = Inflate::new(false, self.client_window_bits);
        }
        result
    }

    fn inflate_message(&mut self, data: &[u8], cap: usize) -> Result<Vec<u8>, InflateFailure> {
        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        for mut input in [data, &[0, 0, 0xff, 0xff]] {
            loop {
                let (in_before, out_before) = (self.inflate.total_in(), self.inflate.total_out());
                let status = self
                    .inflate
                    .decompress(input, &mut buf, InflateFlush::SyncFlush)
                    .map_err(|_| InflateFailure::Corrupt)?;
                let consumed = (self.inflate.total_in() - in_before) as usize;
                let produced = (self.inflate.total_out() - out_before) as usize;
                input = &input[consumed..];
                if produced > cap - out.len() {
                    return Err(InflateFailure::TooLarge);
                }
                out.extend_from_slice(&buf[..produced]);
                if status == Status::StreamEnd {
                    // a final block ends the stream: the next message starts a new one
                    self.inflate = Inflate::new(false, self.client_window_bits);
                    return Ok(out);
                }
                if input.is_empty() && produced < buf.len() {
                    break;
                }
                if consumed == 0 && produced == 0 {
                    return Err(InflateFailure::Corrupt);
                }
            }
        }
        Ok(out)
    }
}
