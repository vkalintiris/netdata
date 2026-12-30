// SPDX-License-Identifier: GPL-3.0-or-later
//! The Gorilla encoding of 32-bit values: a chain of 512-byte buffers, each decodable on its own.
//!
//! A buffer is `u64 next`, `u32 entries`, `u32 nbits` and 124 data words. In C `next` is a heap pointer that
//! reaches the disk; only whether it is zero matters when a page is read.

/// Bytes of one buffer.
pub const BUFFER_BYTES: usize = 512;
const HEADER_BYTES: usize = 16;
const DATA_WORDS: usize = (BUFFER_BYTES - HEADER_BYTES) / 4;
/// Bits of data a buffer holds. A write must leave at least one of them free.
const CAPACITY: u32 = DATA_WORDS as u32 * 32;
/// What is written in `next` of every buffer but the last one.
const LINKED: u64 = 1;

#[derive(Clone, Debug)]
struct Buffer {
    entries: u32,
    nbits: u32,
    data: [u32; DATA_WORDS],
}

impl Buffer {
    const EMPTY: Self = Self {
        entries: 0,
        nbits: 0,
        data: [0; DATA_WORDS],
    };

    /// Appends the low `bits` bits of `value` unless that would fill the buffer.
    fn push(&mut self, value: u32, bits: u32) -> bool {
        if self.nbits + bits >= CAPACITY {
            return false;
        }
        let index = (self.nbits / 32) as usize;
        let offset = self.nbits % 32;
        self.data[index] |= value << offset;
        if offset + bits > 32 {
            self.data[index + 1] |= value >> (32 - offset);
        }
        self.nbits += bits;
        true
    }

    /// At least 33 bits from `position` on; zeros after the end of the data.
    #[inline]
    fn window(&self, position: u32) -> u64 {
        let index = (position / 32) as usize;
        let word = |index| self.data.get(index).copied().map_or(0, u64::from);
        (word(index) | word(index + 1) << 32) >> (position % 32)
    }
}

/// An encoded sequence of values, being written or loaded from disk.
#[derive(Clone, Debug)]
pub struct Gorilla {
    // never empty
    buffers: Vec<Buffer>,
    previous: u32,
    previous_lzc: u32,
}

impl Default for Gorilla {
    fn default() -> Self {
        Self::new()
    }
}

impl Gorilla {
    pub fn new() -> Self {
        Self {
            buffers: vec![Buffer::EMPTY],
            previous: 0,
            previous_lzc: 0,
        }
    }

    /// Appends a value. Returns true when it needed a new buffer.
    pub fn push(&mut self, value: u32) -> bool {
        if self.try_push(value) {
            return false;
        }
        // A `Vec` would take room for four at once: 1 KB that nobody uses in each page that has just got its second one.
        self.buffers.reserve_exact(1);
        // every buffer restarts the encoder state
        self.buffers.push(Buffer::EMPTY);
        self.previous = 0;
        self.previous_lzc = 0;
        let written = self.try_push(value);
        debug_assert!(written, "an empty buffer takes any value");
        true
    }

    /// The capacity is checked before each field: a value that does not fit leaves its first fields in the
    /// buffer, counted in `nbits` but not in `entries`, exactly as C does.
    fn try_push(&mut self, value: u32) -> bool {
        let (previous, previous_lzc) = (self.previous, self.previous_lzc);
        let buffer = self.buffers.last_mut().expect("never empty");

        if buffer.entries == 0 {
            if !buffer.push(value, 32) {
                return false;
            }
        } else if value == previous {
            if !buffer.push(1, 1) {
                return false;
            }
            buffer.entries += 1;
            return true;
        } else {
            let xor = previous ^ value;
            let lzc = xor.leading_zeros();
            let same_lzc = lzc == previous_lzc;
            if !buffer.push(0, 1) || !buffer.push(u32::from(same_lzc), 1) {
                return false;
            }
            if !same_lzc && !buffer.push(lzc, 5) {
                return false;
            }
            if !buffer.push(xor, 32 - lzc) {
                return false;
            }
            self.previous_lzc = lzc;
        }

        buffer.entries += 1;
        self.previous = value;
        true
    }

    /// The number of values, over all buffers. A loaded page may claim more than its bits hold.
    pub fn entries(&self) -> u32 {
        self.buffers.iter().map(|b| b.entries).sum()
    }

    /// Bytes of the encoded form.
    pub fn byte_len(&self) -> usize {
        self.buffers.len() * BUFFER_BYTES
    }

    /// Writes the disk form. `dst` must be exactly [`Self::byte_len`] bytes.
    pub fn write_to(&self, dst: &mut [u8]) {
        assert_eq!(dst.len(), self.byte_len());
        let last = self.buffers.len() - 1;
        for (i, (buffer, out)) in self
            .buffers
            .iter()
            .zip(dst.as_chunks_mut::<BUFFER_BYTES>().0)
            .enumerate()
        {
            let next = if i == last { 0 } else { LINKED };
            out[0..8].copy_from_slice(&next.to_le_bytes());
            out[8..12].copy_from_slice(&buffer.entries.to_le_bytes());
            out[12..16].copy_from_slice(&buffer.nbits.to_le_bytes());
            for (word, out) in buffer
                .data
                .iter()
                .zip(out[HEADER_BYTES..].as_chunks_mut::<4>().0)
            {
                out.copy_from_slice(&word.to_le_bytes());
            }
        }
    }

    /// Reads the disk form. `None` when the length is not a positive number of buffers, a buffer claims
    /// too many bits, the entries of the chain overflow, or the chain runs past the end. A chain may end before
    /// the bytes do.
    pub fn from_bytes(src: &[u8]) -> Option<Self> {
        if src.is_empty() || !src.len().is_multiple_of(BUFFER_BYTES) {
            return None;
        }
        // no more than that: the page cache counts the length
        let mut buffers = Vec::with_capacity(src.len() / BUFFER_BYTES);
        let mut entries = 0u32;
        for raw in src.as_chunks::<BUFFER_BYTES>().0 {
            // the two halves of `next`, then `entries`, `nbits` and the data
            let [low, high, count, nbits, data @ ..] = raw.as_chunks::<4>().0 else {
                return None;
            };
            let mut buffer = Buffer::EMPTY;
            buffer.entries = u32::from_le_bytes(*count);
            buffer.nbits = u32::from_le_bytes(*nbits);
            entries = entries.checked_add(buffer.entries)?;
            if buffer.nbits >= CAPACITY {
                return None;
            }
            for (word, stored) in buffer.data.iter_mut().zip(data) {
                *word = u32::from_le_bytes(*stored);
            }
            buffers.push(buffer);
            if (*low, *high) == ([0; 4], [0; 4]) {
                return Some(Self {
                    buffers,
                    previous: 0,
                    previous_lzc: 0,
                });
            }
        }
        None
    }
}

/// The position of a reader. It holds no reference, so values can be appended between reads.
#[derive(Clone, Debug)]
pub struct Reader {
    buffer: usize,
    // of the current buffer, as last looked at
    entries: u32,
    nbits: u32,
    index: u32,
    position: u32,
    previous: u32,
    previous_lzc: u32,
}

impl Reader {
    pub fn new(source: &Gorilla) -> Self {
        Self::at(source, 0)
    }

    fn at(source: &Gorilla, buffer: usize) -> Self {
        let b = &source.buffers[buffer];
        Self {
            buffer,
            entries: b.entries,
            nbits: b.nbits,
            index: 0,
            position: 0,
            previous: 0,
            previous_lzc: 0,
        }
    }

    /// Goes over `count` values. Those of whole buffers are not decoded.
    pub fn skip(&mut self, source: &Gorilla, mut count: u32) {
        while let Some(buffer) = source.buffers.get(self.buffer)
            && count >= buffer.entries.saturating_sub(self.index)
            && self.buffer + 1 < source.buffers.len()
        {
            count -= buffer.entries.saturating_sub(self.index);
            *self = Self::at(source, self.buffer + 1);
        }
        for _ in 0..count {
            if self.read(source).is_none() {
                break;
            }
        }
    }

    /// The next value of `source`, which must be the sequence this reader was made for. `None` at the end,
    /// or where the bits run out before the entries do.
    #[inline]
    pub fn read(&mut self, source: &Gorilla) -> Option<u32> {
        while self.index >= self.entries {
            let buffer = &source.buffers[self.buffer];
            self.entries = buffer.entries;
            self.nbits = buffer.nbits;
            if self.index < self.entries {
                break;
            }
            if self.buffer + 1 >= source.buffers.len() {
                return None;
            }
            *self = Self::at(source, self.buffer + 1);
        }

        // As few branches as possible, because the kinds of values follow each other without a pattern.
        let buffer = &source.buffers[self.buffer];
        // what a value starts with, at most 7 bits: is it the same as the last one, has it as many zeros, how many
        let start = buffer.window(self.position);
        let (skip, bits) = if self.index == 0 {
            (0, 32)
        } else if start & 1 != 0 {
            (1, 0)
        } else if start & 2 != 0 {
            (2, 32 - self.previous_lzc)
        } else {
            (7, 32 - (start >> 2 & 31) as u32)
        };
        let end = self.position + skip + bits;
        if end > self.nbits {
            return None;
        }
        if bits != 0 {
            let xor = buffer.window(self.position + skip) & ((1 << bits) - 1);
            self.previous ^= xor as u32;
            if self.index != 0 {
                self.previous_lzc = 32 - bits;
            }
        }
        self.position = end;
        self.index += 1;
        Some(self.previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_from_the_disk_takes_no_more_room_than_it_says() {
        for count in [1, 200, 300, 1024] {
            let mut gorilla = Gorilla::new();
            // values without anything in common
            for n in 1..=count {
                gorilla.push(u32::wrapping_mul(n, 0x9e37_79b1));
            }
            let mut bytes = vec![0; gorilla.byte_len()];
            gorilla.write_to(&mut bytes);
            let loaded = Gorilla::from_bytes(&bytes).unwrap();
            assert_eq!(loaded.buffers.capacity() * BUFFER_BYTES, loaded.byte_len());
        }
    }
}
