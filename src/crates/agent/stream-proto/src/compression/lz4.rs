// SPDX-License-Identifier: GPL-3.0-or-later
//! LZ4 block streaming with 64 KiB of history (`stream-compression/lz4.c`). The library finds the history by address,
//! in a ring that never moves. Its size and the wrap rules are those of C.

#![allow(unsafe_code)]

use std::ffi::{c_char, c_int};
use std::ptr::NonNull;

use lz4_sys::{LZ4StreamDecode, LZ4StreamEncode};

use crate::COMPRESSION_MAX_CHUNK;

/// What `simple_ring_buffer_make_room()` of C allocates for a request of 64 KiB and two chunks.
const RING_SIZE: usize = 65536 + 3 * COMPRESSION_MAX_CHUNK;

unsafe extern "C" {
    // in the library that lz4-sys builds, but not in its bindings
    fn LZ4_compress_fast_continue(
        stream: *mut LZ4StreamEncode,
        source: *const c_char,
        destination: *mut c_char,
        source_size: c_int,
        destination_capacity: c_int,
        acceleration: c_int,
    ) -> c_int;
}

/// A zeroed ring behind a raw pointer: the library keeps pointers into it between calls, so no reference may claim it
/// for itself.
struct Ring(NonNull<u8>);

// SAFETY: the ring is owned by one codec and reachable only through it.
unsafe impl Send for Ring {}

impl Ring {
    fn new() -> Self {
        let memory = Box::into_raw(vec![0u8; RING_SIZE].into_boxed_slice());
        // SAFETY: Box::into_raw never returns null.
        Self(unsafe { NonNull::new_unchecked(memory.cast::<u8>()) })
    }

    /// The address of `position`, which must be within the ring.
    fn at(&self, position: usize) -> *mut u8 {
        assert!(position <= RING_SIZE);
        // SAFETY: inside the allocation or one past it.
        unsafe { self.0.as_ptr().add(position) }
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        // SAFETY: the pointer and the length are those of the boxed slice of `new`.
        drop(unsafe {
            Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                self.0.as_ptr(),
                RING_SIZE,
            ))
        });
    }
}

pub(super) struct Encoder {
    stream: NonNull<LZ4StreamEncode>,
    ring: Ring,
    position: usize,
    acceleration: i32,
}

// SAFETY: the stream is owned and only used through `&mut self`.
unsafe impl Send for Encoder {}

impl Encoder {
    pub(super) fn new(acceleration: i32) -> Option<Self> {
        // SAFETY: no preconditions; null is checked.
        let stream = NonNull::new(unsafe { lz4_sys::LZ4_createStream() })?;
        Some(Self {
            stream,
            ring: Ring::new(),
            position: 0,
            acceleration,
        })
    }

    /// The bytes written to `output`; the caller bounds the length of `data`.
    pub(super) fn compress(&mut self, data: &[u8], output: &mut [u8]) -> Option<usize> {
        if data.len() > RING_SIZE {
            return None;
        }
        if self.position + data.len() > RING_SIZE {
            self.position = 0;
        }
        let source = self.ring.at(self.position);
        // SAFETY: `data` fits between `position` and the end of the ring, and cannot overlap it.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), source, data.len()) };

        // SAFETY: the source is the bytes just written and the history stays at the addresses the stream saw. The
        // destination is `output` with its real length.
        let written = unsafe {
            LZ4_compress_fast_continue(
                self.stream.as_ptr(),
                source.cast(),
                output.as_mut_ptr().cast(),
                data.len() as c_int,
                c_int::try_from(output.len()).ok()?,
                self.acceleration,
            )
        };
        let written = usize::try_from(written).ok().filter(|w| *w > 0)?;
        self.position += data.len();
        Some(written)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by LZ4_createStream and freed once.
        unsafe { lz4_sys::LZ4_freeStream(self.stream.as_ptr()) };
    }
}

pub(super) struct Decoder {
    stream: NonNull<LZ4StreamDecode>,
    ring: Ring,
    position: usize,
}

// SAFETY: the stream is owned and only used through `&mut self`.
unsafe impl Send for Decoder {}

impl Decoder {
    pub(super) fn new() -> Option<Self> {
        // SAFETY: no preconditions; null is checked.
        let stream = NonNull::new(unsafe { lz4_sys::LZ4_createStreamDecode() })?;
        Some(Self {
            stream,
            ring: Ring::new(),
            position: 0,
        })
    }

    /// The plain text of a block, valid until the next call.
    pub(super) fn decompress(&mut self, data: &[u8]) -> Option<&[u8]> {
        if self.position + COMPRESSION_MAX_CHUNK > RING_SIZE {
            self.position = 0;
        }
        let destination = self.ring.at(self.position);
        // SAFETY: the safe decoder reads only `data` and writes at most the room left in the ring. Matches are checked
        // against the history it decoded before, which is still in the ring.
        let written = unsafe {
            lz4_sys::LZ4_decompress_safe_continue(
                self.stream.as_ptr(),
                data.as_ptr(),
                destination,
                c_int::try_from(data.len()).ok()?,
                (RING_SIZE - self.position) as c_int,
            )
        };
        let written = usize::try_from(written).ok()?;
        self.position += written;
        // SAFETY: the decoder just wrote these bytes inside the ring, and the borrow of `self` keeps them unchanged.
        Some(unsafe { std::slice::from_raw_parts(destination, written) })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by LZ4_createStreamDecode and freed once.
        unsafe { lz4_sys::LZ4_freeStreamDecode(self.stream.as_ptr()) };
    }
}
