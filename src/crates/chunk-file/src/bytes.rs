//! Where a container's bytes come from: a slice already in memory, an open
//! file read with `pread` on demand ([`Image`]), or the pieces held of one
//! that lies elsewhere ([`Held`]).
//!
//! Readers hold a [`Bytes`] and ask it for the range they are about to
//! verify or decode. A slice answers with a sub-slice, exactly as slicing
//! did before. An image answers from the file's front, read once when it
//! opens; from a buffer it fills with `pread` and keeps; or, for a large
//! range, from a mapping of the file it makes on the first such read.
//! Every byte a reader borrows lives as long as the image.

use std::fs::File;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::sync::{Mutex, OnceLock};

use crate::held::Held;

/// How much of a file an [`Image`] reads when it opens: in the sealed
/// layout the header, the table of contents and the small chunks at the
/// front of most files fit, so a cheap query's first reads cost no call.
pub const FRONT_BYTES: usize = 4096;

/// Reads of at least this many bytes are served from a mapping of the
/// file. Copying them costs more than mapping once: requests that read
/// many row blocks and whole dictionaries got slower and larger when every
/// read was a copy, and as fast as a mapping from this size on.
pub const LARGE_READ_BYTES: usize = 64 << 10;

/// An open file read on demand. The bytes it hands out stay valid, and
/// unchanged, until the image is dropped.
pub struct Image<'f> {
    file: &'f File,
    len: usize,
    front: Box<[u8]>,
    /// Buffers filled by reads past the front, kept so that every slice
    /// handed out stays valid. Behind a lock so that a reader holding an
    /// image stays `Send`.
    reads: Mutex<Vec<Kept>>,
    /// The mapping large reads come from, made on the first one; `None`
    /// when mapping failed, and the reads are copied instead. Dropped with
    /// the image, which takes its pages out of the process.
    map: OnceLock<Option<memmap2::Mmap>>,
}

impl<'f> Image<'f> {
    /// Learn the file's length and read its front.
    pub fn read(file: &'f File) -> std::io::Result<Self> {
        let len = usize::try_from(file.metadata()?.len())
            .map_err(|_| std::io::Error::other("file larger than the address space"))?;
        let mut front = vec![0u8; len.min(FRONT_BYTES)].into_boxed_slice();
        file.read_exact_at(&mut front, 0)?;
        Ok(Self {
            file,
            len,
            front,
            reads: Mutex::new(Vec::new()),
            map: OnceLock::new(),
        })
    }

    /// The file's length when the image was opened.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes of `range`, which the caller bounds by [`len`](Self::len).
    /// A read that comes back short is an error: the file shrank.
    fn range(&self, range: Range<usize>) -> std::io::Result<&[u8]> {
        if let Some(bytes) = self.front.get(range.clone()) {
            return Ok(bytes);
        }
        if range.len() >= LARGE_READ_BYTES
            && let Some(bytes) = self.mapped().and_then(|map| map.get(range.clone()))
        {
            return Ok(bytes);
        }
        let mut buf = vec![0u8; range.len()].into_boxed_slice();
        self.file.read_exact_at(&mut buf, range.start as u64)?;
        let kept = Kept(std::ptr::NonNull::from(Box::leak(buf)));
        let bytes = kept.0;
        self.reads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(kept);
        // SAFETY: `reads` owns the allocation through this pointer and
        // frees it only when the image is dropped; nothing writes to it
        // after the read above, and the returned slice borrows `self`.
        Ok(unsafe { bytes.as_ref() })
    }

    fn mapped(&self) -> Option<&memmap2::Mmap> {
        self.map
            .get_or_init(|| {
                // SAFETY: sealed container files are immutable once written
                // (producers roll a new file rather than change one), so a
                // read-only mapping cannot observe a change while it lives.
                unsafe { memmap2::Mmap::map(self.file) }.ok()
            })
            .as_ref()
    }
}

/// A buffer an [`Image`] keeps until it is dropped. It is owned through a
/// raw pointer rather than a `Box`, so that keeping it (moving it into the
/// image's list, growing that list) asserts nothing about the slices
/// already handed out over the same bytes.
struct Kept(std::ptr::NonNull<[u8]>);

// SAFETY: a `Kept` owns its heap bytes exactly as the `Box` it was made
// from did; they are only read until it is dropped.
unsafe impl Send for Kept {}

impl Drop for Kept {
    fn drop(&mut self) {
        // SAFETY: the pointer came from `Box::leak` and is freed only here.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

/// A range of a container's bytes: a slice in memory, or a window of an
/// [`Image`] or of a [`Held`] that is read when asked for. Copying one reads
/// nothing.
#[derive(Clone, Copy)]
pub enum Bytes<'a> {
    Slice(&'a [u8]),
    Image {
        image: &'a Image<'a>,
        start: usize,
        len: usize,
    },
    Held {
        held: &'a Held,
        start: usize,
        len: usize,
    },
}

impl<'a> From<&'a [u8]> for Bytes<'a> {
    fn from(slice: &'a [u8]) -> Self {
        Bytes::Slice(slice)
    }
}

impl<'a> From<&'a Image<'a>> for Bytes<'a> {
    fn from(image: &'a Image<'a>) -> Self {
        Bytes::Image {
            image,
            start: 0,
            len: image.len(),
        }
    }
}

impl<'a> From<&'a Held> for Bytes<'a> {
    fn from(held: &'a Held) -> Self {
        Bytes::Held {
            held,
            start: 0,
            len: held.len(),
        }
    }
}

impl<'a> Bytes<'a> {
    pub fn len(&self) -> usize {
        match self {
            Bytes::Slice(slice) => slice.len(),
            Bytes::Image { len, .. } | Bytes::Held { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The sub-range `range`, `None` when it is not within these bytes,
    /// as [`slice::get`]. Nothing is read.
    pub fn get(&self, range: Range<usize>) -> Option<Bytes<'a>> {
        match *self {
            Bytes::Slice(slice) => slice.get(range).map(Bytes::Slice),
            Bytes::Image { image, start, len } => {
                if range.start > range.end || range.end > len {
                    return None;
                }
                Some(Bytes::Image {
                    image,
                    start: start + range.start,
                    len: range.len(),
                })
            }
            Bytes::Held { held, start, len } => {
                if range.start > range.end || range.end > len {
                    return None;
                }
                Some(Bytes::Held {
                    held,
                    start: start + range.start,
                    len: range.len(),
                })
            }
        }
    }

    /// The bytes themselves: the slice, or the window read from the image or
    /// from the pieces held.
    pub fn read(&self) -> std::io::Result<&'a [u8]> {
        match *self {
            Bytes::Slice(slice) => Ok(slice),
            Bytes::Image { image, start, len } => image.range(start..start + len),
            Bytes::Held { held, start, len } => held.range(start..start + len),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn file_of(bytes: &[u8]) -> File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file
    }

    #[test]
    fn an_image_reads_what_a_slice_holds() {
        let data: Vec<u8> = (0..(2 * LARGE_READ_BYTES + 3) as u32)
            .map(|i| (i % 251) as u8)
            .collect();
        let file = file_of(&data);
        let image = Image::read(&file).unwrap();
        let slice = Bytes::from(&data[..]);
        let read = Bytes::from(&image);
        assert_eq!(read.len(), slice.len());
        let ends = [
            0,
            1,
            11,
            FRONT_BYTES - 1,
            FRONT_BYTES,
            FRONT_BYTES + 1,
            LARGE_READ_BYTES - 1,
            LARGE_READ_BYTES + FRONT_BYTES + 1,
            data.len() - 1,
            data.len(),
        ];
        for &start in &ends {
            for &end in &ends {
                let (a, b) = (slice.get(start..end), read.get(start..end));
                assert_eq!(a.is_some(), b.is_some(), "{start}..{end}");
                if let (Some(a), Some(b)) = (a, b) {
                    assert_eq!(a.read().unwrap(), b.read().unwrap(), "{start}..{end}");
                    let inner = (a.len() / 3)..(a.len() / 2);
                    assert_eq!(
                        a.get(inner.clone()).unwrap().read().unwrap(),
                        b.get(inner).unwrap().read().unwrap()
                    );
                }
            }
        }
        assert!(read.get(0..data.len() + 1).is_none());
    }

    #[test]
    fn a_short_read_is_an_error() {
        let file = file_of(&vec![7u8; 2 * FRONT_BYTES]);
        let image = Image::read(&file).unwrap();
        file.set_len(FRONT_BYTES as u64 + 10).unwrap();
        let bytes = Bytes::from(&image);
        assert!(bytes.get(0..FRONT_BYTES).unwrap().read().is_ok());
        let err = bytes
            .get(FRONT_BYTES..2 * FRONT_BYTES)
            .unwrap()
            .read()
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn an_image_is_send_and_sync() {
        fn both<T: Send + Sync>() {}
        both::<Image<'static>>();
        both::<Bytes<'static>>();
    }
}
