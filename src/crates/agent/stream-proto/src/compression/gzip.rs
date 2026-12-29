// SPDX-License-Identifier: GPL-3.0-or-later
//! A gzip stream that is flushed after each message and never finished (`stream-compression/gzip.c`).

#![allow(unsafe_code)]

use std::ffi::{c_int, c_uint};
use std::mem::{MaybeUninit, size_of};
use std::ptr::NonNull;

use libz_sys as z;

/// A 32 KiB window, in a gzip wrapper.
const WINDOW_BITS: c_int = 15 + 16;

/// A `z_stream` at a fixed address, which zlib points back to. It is only reached through raw pointers: the allocator
/// fields are null, which the Rust type forbids, until zlib sets them.
struct Stream(NonNull<MaybeUninit<z::z_stream>>);

// SAFETY: the stream is owned and only used through `&mut self`.
unsafe impl Send for Stream {}

impl Stream {
    fn zeroed() -> Self {
        let memory = Box::into_raw(Box::new(MaybeUninit::<z::z_stream>::zeroed()));
        // SAFETY: Box::into_raw never returns null.
        Self(unsafe { NonNull::new_unchecked(memory) })
    }

    fn get(&mut self) -> *mut z::z_stream {
        self.0.as_ptr().cast()
    }

    /// Runs `call` over the two buffers. Returns its result with the room left in each, the output as bytes written.
    fn run(
        &mut self,
        data: &[u8],
        output: &mut [u8],
        call: impl FnOnce(*mut z::z_stream) -> c_int,
    ) -> Option<Step> {
        let room = c_uint::try_from(output.len()).ok()?;
        let length = c_uint::try_from(data.len()).ok()?;
        let stream = self.get();
        // SAFETY: an initialized stream; zlib does not write through next_in.
        unsafe {
            (*stream).next_in = data.as_ptr().cast_mut();
            (*stream).avail_in = length;
            (*stream).next_out = output.as_mut_ptr();
            (*stream).avail_out = room;
        }
        let status = call(stream);
        // SAFETY: the same stream.
        let (input_left, output_left) = unsafe { ((*stream).avail_in, (*stream).avail_out) };
        Some(Step {
            status,
            input_left,
            output_left,
            written: (room - output_left) as usize,
        })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: allocated by `zeroed` with this type; zlib's own memory was released first.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

struct Step {
    status: c_int,
    input_left: c_uint,
    output_left: c_uint,
    written: usize,
}

pub(super) struct Encoder(Stream);

impl Encoder {
    /// `level` is 1 to 9.
    pub(super) fn new(level: c_int) -> Option<Self> {
        let mut stream = Stream::zeroed();
        // SAFETY: a zeroed stream asks for the default allocator; the version and size are those of the binding.
        let status = unsafe {
            z::deflateInit2_(
                stream.get(),
                level,
                z::Z_DEFLATED,
                WINDOW_BITS,
                8,
                z::Z_DEFAULT_STRATEGY,
                z::zlibVersion(),
                size_of::<z::z_stream>() as c_int,
            )
        };
        (status == z::Z_OK).then(|| Self(stream))
    }

    pub(super) fn compress(&mut self, data: &[u8], output: &mut [u8]) -> Option<usize> {
        // SAFETY: an initialized deflate stream with valid buffers.
        let step = self
            .0
            .run(data, output, |s| unsafe { z::deflate(s, z::Z_SYNC_FLUSH) })?;
        let done = matches!(step.status, z::Z_OK | z::Z_STREAM_END)
            && step.input_left == 0
            && step.output_left > 0;
        done.then_some(step.written)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: an initialized deflate stream, ended once.
        unsafe { z::deflateEnd(self.0.get()) };
    }
}

pub(super) struct Decoder(Stream);

impl Decoder {
    pub(super) fn new() -> Option<Self> {
        let mut stream = Stream::zeroed();
        // SAFETY: as for deflateInit2_.
        let status = unsafe {
            z::inflateInit2_(
                stream.get(),
                WINDOW_BITS,
                z::zlibVersion(),
                size_of::<z::z_stream>() as c_int,
            )
        };
        (status == z::Z_OK).then(|| Self(stream))
    }

    /// Fails when `output` is filled: it has one byte more than a message may.
    pub(super) fn decompress(&mut self, data: &[u8], output: &mut [u8]) -> Option<usize> {
        // SAFETY: an initialized inflate stream with valid buffers.
        let step = self
            .0
            .run(data, output, |s| unsafe { z::inflate(s, z::Z_SYNC_FLUSH) })?;
        let done = matches!(step.status, z::Z_OK | z::Z_STREAM_END)
            && step.input_left == 0
            && step.output_left > 0;
        done.then_some(step.written)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: an initialized inflate stream, ended once.
        unsafe { z::inflateEnd(self.0.get()) };
    }
}
