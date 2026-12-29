// SPDX-License-Identifier: GPL-3.0-or-later
//! The four codecs, each one a stream that keeps its history from message to message.

use brotli::enc::StandardAlloc;
use brotli::enc::encode::{
    BrotliEncoderOperation, BrotliEncoderParameter, BrotliEncoderStateStruct,
};
use brotli::{BrotliDecompressStream, BrotliResult, BrotliState};
use zstd::zstd_safe::{self, CCtx, DCtx, InBuffer, OutBuffer};

use super::{CompressionAlgorithm, CompressionError, HEADER_MAX_LENGTH, gzip, lz4};
use crate::COMPRESSION_MAX_CHUNK;

/// The most one call may compress.
const MAX_INPUT: usize = 2 * COMPRESSION_MAX_CHUNK;

/// Room for the output of the streaming compressors; more than any accepted frame.
const OUTPUT_SIZE: usize = 4 * COMPRESSION_MAX_CHUNK;

enum Encoder {
    Zstd(CCtx<'static>),
    Lz4(lz4::Encoder),
    Brotli(Box<BrotliEncoderStateStruct<StandardAlloc>>),
    Gzip(gzip::Encoder),
}

impl Encoder {
    fn new(algorithm: CompressionAlgorithm, level: i32) -> Option<Self> {
        Some(match algorithm {
            CompressionAlgorithm::Zstd => {
                let mut context = CCtx::try_create()?;
                context
                    .init(level.clamp(1, zstd_safe::max_c_level()))
                    .ok()?;
                Self::Zstd(context)
            }
            // lz4_flex has one speed: the level, which C passes as the acceleration, has no effect
            CompressionAlgorithm::Lz4 => Self::Lz4(lz4::Encoder::default()),
            CompressionAlgorithm::Brotli => {
                let mut state = BrotliEncoderStateStruct::new(StandardAlloc::default());
                let quality = level.clamp(0, 11) as u32;
                if !state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, quality) {
                    return None;
                }
                Self::Brotli(Box::new(state))
            }
            CompressionAlgorithm::Gzip => Self::Gzip(gzip::Encoder::new(level.clamp(1, 9) as u32)),
        })
    }
}

/// One compressing stream.
pub struct Compressor {
    algorithm: CompressionAlgorithm,
    level: i32,
    encoder: Encoder,
    scratch: Vec<u8>,
}

impl Compressor {
    pub fn new(algorithm: CompressionAlgorithm, level: i32) -> Result<Self, CompressionError> {
        Ok(Self {
            algorithm,
            level,
            encoder: Encoder::new(algorithm, level).ok_or(CompressionError::Init(algorithm))?,
            scratch: vec![0; OUTPUT_SIZE],
        })
    }

    pub fn algorithm(&self) -> CompressionAlgorithm {
        self.algorithm
    }

    /// Starts the stream again, without history.
    pub fn reset(&mut self) -> Result<(), CompressionError> {
        self.encoder = Encoder::new(self.algorithm, self.level)
            .ok_or(CompressionError::Init(self.algorithm))?;
        Ok(())
    }

    /// Appends the next piece of the stream to `out`, enough for the other side to get all of `data`. It fails for an
    /// empty `data`, for more than 32 KiB of it, and when the piece would not fit in a frame.
    pub fn compress(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), CompressionError> {
        let failed = CompressionError::Compress(self.algorithm);
        if data.is_empty() || data.len() > MAX_INPUT {
            return Err(failed);
        }
        let output = self.scratch.as_mut_slice();
        let length = match &mut self.encoder {
            Encoder::Zstd(context) => {
                let mut input = InBuffer::around(data);
                let mut target = OutBuffer::around(output);
                context
                    .compress_stream(&mut target, &mut input)
                    .map_err(|_| failed)?;
                if input.pos() < data.len() {
                    return Err(failed);
                }
                if target.pos() == 0 {
                    context.flush_stream(&mut target).map_err(|_| failed)?;
                }
                target.pos()
            }
            Encoder::Lz4(encoder) => encoder.compress(data, output).ok_or(failed)?,
            Encoder::Brotli(state) => {
                let (mut available_in, mut read) = (data.len(), 0);
                let (mut available_out, mut written) = (output.len(), 0);
                let done = state.compress_stream(
                    BrotliEncoderOperation::BROTLI_OPERATION_FLUSH,
                    &mut available_in,
                    data,
                    &mut read,
                    &mut available_out,
                    output,
                    &mut written,
                    &mut None,
                    &mut |_, _, _, _| {},
                );
                if !done || available_in != 0 || available_out == 0 {
                    return Err(failed);
                }
                written
            }
            Encoder::Gzip(encoder) => encoder.compress(data, output).ok_or(failed)?,
        };
        if length == 0 || length >= COMPRESSION_MAX_CHUNK || length > HEADER_MAX_LENGTH {
            return Err(failed);
        }
        out.extend_from_slice(&output[..length]);
        Ok(())
    }
}

type BrotliDecoder = BrotliState<StandardAlloc, StandardAlloc, StandardAlloc>;

enum Decoder {
    Zstd(DCtx<'static>),
    Lz4(lz4::Decoder),
    Brotli(Box<BrotliDecoder>),
    Gzip(gzip::Decoder),
}

/// One decompressing stream.
pub struct Decompressor {
    algorithm: CompressionAlgorithm,
    decoder: Decoder,
    /// One byte more than a message may have, so that a full buffer shows an oversized one. LZ4 has its own.
    output: Vec<u8>,
}

impl Decompressor {
    pub fn new(algorithm: CompressionAlgorithm) -> Result<Self, CompressionError> {
        let init = CompressionError::Init(algorithm);
        let decoder = match algorithm {
            CompressionAlgorithm::Zstd => {
                let mut context = DCtx::try_create().ok_or(init)?;
                context.init().map_err(|_| init)?;
                Decoder::Zstd(context)
            }
            CompressionAlgorithm::Lz4 => Decoder::Lz4(lz4::Decoder::new()),
            CompressionAlgorithm::Brotli => {
                let mut state = BrotliState::new(
                    StandardAlloc::default(),
                    StandardAlloc::default(),
                    StandardAlloc::default(),
                );
                // as the C library: a peer cannot ask for a window of gigabytes
                state.large_window = false;
                Decoder::Brotli(Box::new(state))
            }
            CompressionAlgorithm::Gzip => Decoder::Gzip(gzip::Decoder::new()),
        };
        let output = match algorithm {
            CompressionAlgorithm::Lz4 => Vec::new(),
            _ => vec![0; COMPRESSION_MAX_CHUNK + 1],
        };
        Ok(Self {
            algorithm,
            decoder,
            output,
        })
    }

    pub fn algorithm(&self) -> CompressionAlgorithm {
        self.algorithm
    }

    /// The plain text of the next piece of the stream, between 1 and 16384 bytes. After an error the stream is lost.
    pub fn decompress(&mut self, data: &[u8]) -> Result<&[u8], CompressionError> {
        let failed = CompressionError::Decompress(self.algorithm);
        if data.is_empty() {
            return Err(failed);
        }
        let output = self.output.as_mut_slice();
        let length = match &mut self.decoder {
            Decoder::Lz4(decoder) => {
                let plain = decoder.decompress(data).ok_or(failed)?;
                return if plain.is_empty() || plain.len() > COMPRESSION_MAX_CHUNK {
                    Err(failed)
                } else {
                    Ok(plain)
                };
            }
            Decoder::Zstd(context) => {
                let mut input = InBuffer::around(data);
                let mut target = OutBuffer::around(output);
                context
                    .decompress_stream(&mut target, &mut input)
                    .map_err(|_| failed)?;
                if input.pos() < data.len() {
                    return Err(failed);
                }
                target.pos()
            }
            Decoder::Brotli(state) => {
                let (mut available_in, mut read) = (data.len(), 0);
                let (mut available_out, mut written, mut total) = (output.len(), 0, 0);
                let result = BrotliDecompressStream(
                    &mut available_in,
                    &mut read,
                    data,
                    &mut available_out,
                    &mut written,
                    output,
                    &mut total,
                    state,
                );
                if matches!(result, BrotliResult::ResultFailure)
                    || available_in != 0
                    || available_out == 0
                {
                    return Err(failed);
                }
                written
            }
            Decoder::Gzip(decoder) => decoder.decompress(data, output).ok_or(failed)?,
        };
        if length == 0 || length > COMPRESSION_MAX_CHUNK {
            return Err(failed);
        }
        Ok(&self.output[..length])
    }
}
