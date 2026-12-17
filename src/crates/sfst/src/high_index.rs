//! Framed high-card dictionaries: the `HF{i}` payload written as several
//! independent zstd frames, and the `HX{i}` block index that lets a reader
//! decode one block of keys alone (`FORMAT.md`, `HF{i}` framing and
//! `HX{i}`).
//!
//! The decoded bytes of a framed `HF{i}` are exactly the bincode of its
//! [`HighField`]: the writer serializes the field as before and only cuts
//! the serialized bytes into frames, so a reader that decodes the whole
//! payload (the zstd stream API reads concatenated frames as one stream)
//! sees no difference. The cuts fall at block boundaries in each of the
//! three sections (keys, key lengths, masks), and each section's bincode
//! length prefix is a tiny frame of its own, so a block's three frames hold
//! that block's data and nothing else.

use std::cell::RefCell;

use serde::{Deserialize, Serialize};

use crate::{Error, HighField};

/// Key bytes per block. A block is a run of consecutive keys whose bytes
/// fit in this many (a single longer key is a block of its own).
pub const BLOCK_KEY_BYTES: usize = 64 * 1024;

#[cfg(test)]
thread_local! {
    // Tests write the same fixtures in both layouts by shrinking the block.
    static TEST_BLOCK_KEY_BYTES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(BLOCK_KEY_BYTES) };
}

/// The block size the writer uses (tests may override it per thread).
fn block_key_bytes() -> usize {
    #[cfg(test)]
    {
        TEST_BLOCK_KEY_BYTES.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        BLOCK_KEY_BYTES
    }
}

/// Run `f` with the writer's block size set to `bytes` on this thread.
#[cfg(test)]
pub(crate) fn with_block_key_bytes<T>(bytes: usize, f: impl FnOnce() -> T) -> T {
    let previous = TEST_BLOCK_KEY_BYTES.with(|c| c.replace(bytes));
    let out = f();
    TEST_BLOCK_KEY_BYTES.with(|c| c.set(previous));
    out
}

/// Whether a dictionary of `key_count` keys holding `key_bytes` bytes is
/// written framed, with an index. Blocks are cut greedily (a key joins the
/// block unless it would take it past [`BLOCK_KEY_BYTES`]), so there are at
/// least two blocks exactly when there are two keys and the bytes do not
/// fit in one block; key order does not matter.
pub(crate) fn is_framed(key_count: usize, key_bytes: usize) -> bool {
    is_framed_at(key_count, key_bytes, block_key_bytes())
}

fn is_framed_at(key_count: usize, key_bytes: usize, limit: usize) -> bool {
    key_count >= 2 && key_bytes > limit
}

/// The `HX{i}` payload: one entry per block of a framed `HF{i}`.
///
/// Field order is the bincode layout (positional): changing it is a format
/// change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HighFieldIndex {
    /// Keys in the whole dictionary.
    key_count: u32,
    /// Ordinal of each block's first key.
    first_ordinals: Vec<u32>,
    /// Offset of each block's first key byte in the decoded keys blob, then
    /// the blob's length.
    key_byte_starts: Vec<u64>,
    /// Payload offset of each block's keys frame, then the end of the last.
    keys_frames: Vec<u64>,
    /// Payload offset of each block's key-lengths frame, then the end of the
    /// last.
    lens_frames: Vec<u64>,
    /// Payload offset of each block's masks frame, then the end of the last
    /// (the payload's length).
    masks_frames: Vec<u64>,
    /// Length of each block's separator in `separators`.
    separator_lens: Vec<u32>,
    /// Each block's separator, concatenated: empty for block 0, else the
    /// shortest prefix of the block's first key that is greater than the
    /// previous block's last key.
    #[serde(with = "serde_bytes")]
    separators: Vec<u8>,
}

/// Bytes bincode's varint encoding (the standard config) uses for `v`.
fn varint_len(v: u64) -> usize {
    if v < 251 {
        1
    } else if v <= u64::from(u16::MAX) {
        3
    } else if v <= u64::from(u32::MAX) {
        5
    } else {
        9
    }
}

/// Decode the bincode varints of `bytes` as `u32`s into `out`, consuming
/// every byte. `None` for a truncated or out-of-range varint.
fn decode_lens(bytes: &[u8], out: &mut Vec<u32>) -> Option<()> {
    let mut i = 0;
    while i < bytes.len() {
        let tag = bytes[i];
        let (value, width) = match tag {
            0..=250 => (u32::from(tag), 1),
            251 => {
                let b: [u8; 2] = bytes.get(i + 1..i + 3)?.try_into().ok()?;
                (u32::from(u16::from_le_bytes(b)), 3)
            }
            252 => {
                let b: [u8; 4] = bytes.get(i + 1..i + 5)?.try_into().ok()?;
                (u32::from_le_bytes(b), 5)
            }
            _ => return None,
        };
        out.push(value);
        i += width;
    }
    Some(())
}

/// Pack a high-card field for its `HF{i}` chunk at `level`: the payload,
/// and the `HX{i}` payload when the field is framed. A field too small to
/// frame packs exactly as every other chunk (one zstd stream).
pub(crate) fn pack_high_field(
    field: &HighField,
    level: i32,
) -> Result<(Vec<u8>, Option<Vec<u8>>), Error> {
    pack_high_field_at(field, level, block_key_bytes())
}

/// The `HF{i}` and `HX{i}` payloads of a reframed dictionary.
#[cfg(feature = "test-util")]
pub type Reframed = (Vec<u8>, Vec<u8>);

/// Repack a `HF{i}` payload `raw` framed in blocks of `block_key_bytes`
/// key bytes, at the level the writer uses: the new `HF{i}` and `HX{i}`
/// payloads, or `None` when the field is too small to frame. For the
/// `reframe` development tool, which rewrites existing files.
#[cfg(feature = "test-util")]
pub fn reframe_high_field(raw: &[u8], block_key_bytes: usize) -> Result<Option<Reframed>, Error> {
    let field = crate::reader::decode_high_field(raw)?;
    let (payload, index) =
        pack_high_field_at(&field, crate::ZSTD_LEVEL_DEFAULT, block_key_bytes.max(1))?;
    Ok(index.map(|index| (payload, index)))
}

fn pack_high_field_at(
    field: &HighField,
    level: i32,
    limit: usize,
) -> Result<(Vec<u8>, Option<Vec<u8>>), Error> {
    if !is_framed_at(field.len(), field.keys_blob().len(), limit) {
        return Ok((crate::writer::pack(field, level)?, None));
    }
    let (payload, index) = frame_high_field(field, level, limit)?;
    Ok((payload, Some(crate::writer::pack(&index, level)?)))
}

/// Frame a non-empty `field` in blocks of at most `limit` key bytes: the
/// `HF{i}` payload and its index (one block when everything fits).
fn frame_high_field(
    field: &HighField,
    level: i32,
    limit: usize,
) -> Result<(Vec<u8>, HighFieldIndex), Error> {
    let keys_blob = field.keys_blob();
    let key_lens = field.key_lens();
    let serialized = bincode::serde::encode_to_vec(field, bincode::config::standard())?;

    // Greedy blocks over the keys, as `is_framed` assumes: a key starts a
    // new block when the current one holds a key and would grow past the
    // limit. Alongside, each block's first key byte and the bytes its key
    // lengths take in the serialized field.
    let n = key_lens.len();
    let mut starts: Vec<usize> = vec![0];
    let mut key_byte_starts: Vec<usize> = vec![0];
    let mut lens_byte_sizes: Vec<usize> = vec![0];
    let mut block_bytes = 0usize;
    let mut key_bytes = 0usize;
    for (i, &len) in key_lens.iter().enumerate() {
        let len = len as usize;
        if i > *starts.last().expect("starts at 0") && block_bytes + len > limit {
            starts.push(i);
            key_byte_starts.push(key_bytes);
            lens_byte_sizes.push(0);
            block_bytes = 0;
        }
        block_bytes += len;
        key_bytes += len;
        *lens_byte_sizes.last_mut().expect("one per block") += varint_len(len as u64);
    }
    starts.push(n);
    key_byte_starts.push(key_bytes);
    let blocks = starts.len() - 1;

    // Where each piece of the serialized field lies: the three sections'
    // length prefixes and each block's slice of every section.
    let keys_prefix = varint_len(keys_blob.len() as u64);
    let count_prefix = varint_len(n as u64);
    let lens_bytes: usize = lens_byte_sizes.iter().sum();
    if keys_prefix + keys_blob.len() + count_prefix + lens_bytes + count_prefix + n
        != serialized.len()
    {
        return Err(Error::WriterMisuse(
            "high-card field does not serialize as the framing expects".into(),
        ));
    }

    let mut pieces: Vec<&[u8]> = Vec::with_capacity(3 * blocks + 3);
    let mut at = 0usize;
    let mut take = |len: usize| {
        let piece = &serialized[at..at + len];
        at += len;
        piece
    };
    pieces.push(take(keys_prefix));
    for b in 0..blocks {
        pieces.push(take(key_byte_starts[b + 1] - key_byte_starts[b]));
    }
    pieces.push(take(count_prefix));
    for size in &lens_byte_sizes {
        pieces.push(take(*size));
    }
    pieces.push(take(count_prefix));
    for b in 0..blocks {
        pieces.push(take(starts[b + 1] - starts[b]));
    }

    let (payload, offsets) = checksummed_frames(pieces, level)?;

    // pieces: [keys prefix][keys × blocks][count][lens × blocks][count][masks × blocks]
    let keys_frames = offsets[1..blocks + 2].to_vec();
    let lens_frames = offsets[blocks + 2..2 * blocks + 3].to_vec();
    let masks_frames = offsets[2 * blocks + 3..].to_vec();

    let mut separator_lens = Vec::with_capacity(blocks);
    let mut separators = Vec::new();
    for b in 0..blocks {
        if b == 0 {
            separator_lens.push(0);
            continue;
        }
        let first_start = key_byte_starts[b];
        let prev_len = key_lens[starts[b] - 1] as usize;
        let prev = &keys_blob[first_start - prev_len..first_start];
        let first = &keys_blob[first_start..first_start + key_lens[starts[b]] as usize];
        let common = prev.iter().zip(first).take_while(|(a, c)| a == c).count();
        // `first > prev`, so `first` is longer than the common prefix and
        // its next byte makes the prefix greater than `prev`.
        let sep = &first[..(common + 1).min(first.len())];
        separator_lens.push(sep.len() as u32);
        separators.extend_from_slice(sep);
    }

    let index = HighFieldIndex {
        key_count: n as u32,
        first_ordinals: starts[..blocks].iter().map(|&s| s as u32).collect(),
        key_byte_starts: key_byte_starts.iter().map(|&s| s as u64).collect(),
        keys_frames,
        lens_frames,
        masks_frames,
        separator_lens,
        separators,
    };
    Ok((payload, index))
}

/// A framed `HF{i}` payload with its validated `HX{i}` index: the keys can
/// be read one block at a time. The payload is not hashed as a chunk (that
/// would read every page of it); each frame is read and verifies its own
/// checksum when its block is decoded, and opening reads only the payload's
/// length.
pub(crate) struct FramedDict<'a> {
    payload: chunk_file::Bytes<'a>,
    index: HighFieldIndex,
    /// Start of each block's separator in `index.separators`, then its end.
    separator_starts: Vec<usize>,
}

/// The decoded keys, lengths and masks of one block.
#[derive(Default)]
pub(crate) struct DictBlock {
    /// The block's number, `None` before the first decode.
    block: Option<usize>,
    /// Whether `masks` belongs to `block`: a key lookup decodes the keys
    /// alone.
    has_masks: bool,
    /// Ordinal of the block's first key.
    first: u32,
    keys: Vec<u8>,
    /// Prefix sums of the key lengths (`len() + 1` entries).
    offsets: Vec<u32>,
    masks: Vec<u8>,
}

impl DictBlock {
    /// The block's number, `None` before the first decode.
    #[cfg(test)]
    pub(crate) fn number(&self) -> Option<usize> {
        self.block
    }

    /// Keys in the block.
    pub(crate) fn len(&self) -> usize {
        self.masks.len()
    }

    /// The `i`-th key of the block.
    pub(crate) fn key(&self, i: usize) -> &[u8] {
        &self.keys[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }

    /// Binary search the block's keys, as [`slice::binary_search`].
    fn binary_search(&self, key: &[u8]) -> Result<usize, usize> {
        let mut lo = 0usize;
        let mut hi = self.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.key(mid).cmp(key) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Ok(mid),
            }
        }
        Err(lo)
    }
}

/// The scratch space block decodes reuse.
#[derive(Default)]
pub(crate) struct BlockDecoder {
    lens_bytes: Vec<u8>,
    lens: Vec<u32>,
}

/// Decode `frame` into `out`, verifying the frame's content checksum.
/// The decoder writes into `out`'s capacity only, reserved for `at_most`
/// bytes, so a frame that claims more fails instead of allocating what it
/// claims; callers check the length.
fn decode_frame(frame: &[u8], out: &mut Vec<u8>, at_most: usize, what: &str) -> Result<(), Error> {
    decode_checked(frame, out, at_most)?.map_err(|e| corrupt(format!("{what} frame {e}")))
}

/// Compress each of `pieces` as a zstd frame of its own, end to end: the
/// payload, and the offset of each frame then the payload's end. Every
/// frame carries its content checksum: a framed payload is not hashed as a
/// chunk, so [`decode_checked`] refuses a frame without one.
pub(crate) fn checksummed_frames<'p>(
    pieces: impl IntoIterator<Item = &'p [u8]>,
    level: i32,
) -> Result<(Vec<u8>, Vec<u64>), Error> {
    let pieces = pieces.into_iter();
    let zstd_err = |e: std::io::Error| Error::Zstd(e.to_string());
    let mut compressor = zstd::bulk::Compressor::new(level).map_err(zstd_err)?;
    compressor.include_checksum(true).map_err(zstd_err)?;
    let mut payload = Vec::new();
    let mut offsets = Vec::with_capacity(pieces.size_hint().0 + 1);
    for piece in pieces {
        offsets.push(payload.len() as u64);
        let frame = compressor.compress(piece).map_err(zstd_err)?;
        if payload.is_empty() {
            payload = frame;
        } else {
            payload.extend_from_slice(&frame);
        }
    }
    offsets.push(payload.len() as u64);
    Ok((payload, offsets))
}

thread_local! {
    // A zstd context is about a hundred kilobytes: one per thread serves
    // every frame that thread decodes, instead of one per decode or per
    // open file.
    static DECOMPRESSOR: RefCell<Option<zstd::bulk::Decompressor<'static>>> =
        const { RefCell::new(None) };
}

/// [`decode_checked_frame`] with this thread's zstd context, shared by
/// every framed chunk this thread decodes: the outer error is a context
/// that could not be made, the inner one what is wrong with the frame.
pub(crate) fn decode_checked(
    frame: &[u8],
    out: &mut Vec<u8>,
    at_most: usize,
) -> Result<Result<(), String>, Error> {
    DECOMPRESSOR.with(|cell| {
        let mut slot = cell.borrow_mut();
        let zstd = match &mut *slot {
            Some(zstd) => zstd,
            None => slot
                .insert(zstd::bulk::Decompressor::new().map_err(|e| Error::Zstd(e.to_string()))?),
        };
        Ok(decode_checked_frame(zstd, frame, out, at_most))
    })
}

/// The most bytes a zstd frame of `len` bytes can decode to: a block takes
/// four bytes at least (its three-byte header and the one byte of a
/// repeated-byte block) and gives at most 128 KiB.
fn frame_capacity(len: usize) -> usize {
    (len / 4).saturating_add(1).saturating_mul(128 << 10)
}

/// Decode one zstd `frame` that must carry its content checksum into
/// `out`, verifying the checksum. `at_most` comes from an index, a claim:
/// it is checked against the frame first (the content size the frame
/// declares, and what its bytes can hold), then reserved, up to
/// [`crate::reader::MAX_RESERVE_BYTES`]; a larger one is grown into as the
/// output arrives. Up to that, the decoder writes into `out`'s capacity
/// only, so a frame that claims more fails; callers check the length. The
/// error completes a sentence that starts with the frame's name.
fn decode_checked_frame(
    zstd: &mut zstd::bulk::Decompressor<'static>,
    frame: &[u8],
    out: &mut Vec<u8>,
    at_most: usize,
) -> Result<(), String> {
    // The payload was not hashed as a chunk: a frame without its own
    // checksum would be read unverified. The frame header descriptor
    // follows the 4-byte magic; bit 2 is the content checksum flag.
    if frame.get(4).is_none_or(|fhd| fhd & 0x04 == 0) {
        return Err("has no content checksum".into());
    }
    out.clear();
    let declared = zstd::zstd_safe::get_frame_content_size(frame)
        .ok()
        .flatten();
    if declared.is_some_and(|size| size > at_most as u64) {
        return Err(format!(
            "declares more bytes than the {at_most} of the index"
        ));
    }
    if at_most > frame_capacity(frame.len()) {
        return Err(format!(
            "of {} bytes cannot hold the {at_most} of the index",
            frame.len()
        ));
    }
    if at_most > crate::reader::MAX_RESERVE_BYTES {
        let decoded =
            crate::reader::decompress(frame, None).map_err(|e| format!("does not decode: {e}"))?;
        if decoded.len() > at_most {
            return Err(format!("holds more than the {at_most} bytes of the index"));
        }
        *out = decoded;
        return Ok(());
    }
    out.reserve_exact(at_most);
    zstd.decompress_to_buffer(frame, out)
        .map_err(|e| format!("does not decode: {e}"))?;
    Ok(())
}

fn corrupt(what: String) -> Error {
    Error::CorruptIndex(format!("high-card dictionary index: {what}"))
}

impl<'a> FramedDict<'a> {
    /// Validate the `HX{i}` payload `packed_index` against the `HF{i}`
    /// payload it indexes.
    pub(crate) fn open(
        payload: impl Into<chunk_file::Bytes<'a>>,
        packed_index: &[u8],
    ) -> Result<Self, Error> {
        let payload = payload.into();
        let index: HighFieldIndex = crate::reader::unpack(packed_index)?;
        let blocks = index.first_ordinals.len();
        if blocks == 0 {
            return Err(corrupt("no blocks".into()));
        }
        if index.key_byte_starts.len() != blocks + 1
            || index.keys_frames.len() != blocks + 1
            || index.lens_frames.len() != blocks + 1
            || index.masks_frames.len() != blocks + 1
            || index.separator_lens.len() != blocks
        {
            return Err(corrupt("arrays disagree with the block count".into()));
        }
        // Every block holds at least one key.
        if index.first_ordinals[0] != 0
            || index.first_ordinals.windows(2).any(|w| w[0] >= w[1])
            || index.first_ordinals[blocks - 1] >= index.key_count
        {
            return Err(corrupt("block ordinals are not increasing".into()));
        }
        if index.key_byte_starts[0] != 0 || index.key_byte_starts.windows(2).any(|w| w[0] > w[1]) {
            return Err(corrupt("block key bytes are not increasing".into()));
        }
        // The frames of each section follow each other, the sections follow
        // each other, and the last frame ends the payload.
        let frames = || {
            index
                .keys_frames
                .iter()
                .chain(&index.lens_frames)
                .chain(&index.masks_frames)
        };
        let mut prev: Option<u64> = None;
        for (i, &offset) in frames().enumerate() {
            // A section's end may equal the next section's prefix frame start
            // only if the prefix frame were empty, which zstd never writes;
            // between sections only order is required.
            let section_start = i % (blocks + 1) == 0;
            if let Some(p) = prev
                && (offset < p || !section_start && offset == p)
            {
                return Err(corrupt("frame offsets are not increasing".into()));
            }
            prev = Some(offset);
        }
        if index.masks_frames[blocks] != payload.len() as u64 {
            return Err(corrupt("frames do not end at the payload's end".into()));
        }
        let mut separator_starts = Vec::with_capacity(blocks + 1);
        let mut at = 0usize;
        for &len in &index.separator_lens {
            separator_starts.push(at);
            at = at
                .checked_add(len as usize)
                .ok_or_else(|| corrupt("separator lengths overflow".into()))?;
        }
        separator_starts.push(at);
        if at != index.separators.len() {
            return Err(corrupt(
                "separator lengths disagree with their bytes".into(),
            ));
        }
        let dict = Self {
            payload,
            index,
            separator_starts,
        };
        if dict.separator(0).is_some_and(|s| !s.is_empty()) {
            return Err(corrupt("the first block has a separator".into()));
        }
        for b in 2..blocks {
            if dict.separator(b - 1) >= dict.separator(b) {
                return Err(corrupt("separators are not increasing".into()));
            }
        }
        Ok(dict)
    }

    /// Keys in the whole dictionary.
    pub(crate) fn len(&self) -> usize {
        self.index.key_count as usize
    }

    /// Number of blocks.
    pub(crate) fn num_blocks(&self) -> usize {
        self.index.first_ordinals.len()
    }

    fn separator(&self, b: usize) -> Option<&[u8]> {
        let range = self.separator_starts[b]..*self.separator_starts.get(b + 1)?;
        Some(&self.index.separators[range])
    }

    /// The block that would hold `key`.
    fn block_for_key(&self, key: &[u8]) -> usize {
        // Blocks 1.. start at their separators; block 0 takes everything
        // below block 1's.
        let mut lo = 1usize;
        let mut hi = self.num_blocks();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.separator(mid).is_some_and(|s| s <= key) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo - 1
    }

    /// The block holding `ordinal`, `None` past the last key.
    pub(crate) fn block_of(&self, ordinal: u32) -> Option<usize> {
        if ordinal >= self.index.key_count {
            return None;
        }
        Some(
            self.index
                .first_ordinals
                .partition_point(|&first| first <= ordinal)
                - 1,
        )
    }

    /// Ordinals of block `b`.
    fn block_ordinals(&self, b: usize) -> std::ops::Range<u32> {
        let end = self
            .index
            .first_ordinals
            .get(b + 1)
            .copied()
            .unwrap_or(self.index.key_count);
        self.index.first_ordinals[b]..end
    }

    fn frame<'p>(
        payload: chunk_file::Bytes<'p>,
        frames: &[u64],
        b: usize,
    ) -> Result<&'p [u8], Error> {
        let frame = usize::try_from(frames[b])
            .ok()
            .zip(usize::try_from(frames[b + 1]).ok())
            .and_then(|(start, end)| payload.get(start..end))
            .ok_or_else(|| corrupt("frame outside the payload".into()))?;
        Ok(frame.read()?)
    }

    /// Decode block `b` into `out` (nothing to do when `out` holds it).
    pub(crate) fn decode_block(
        &self,
        b: usize,
        dec: &mut BlockDecoder,
        out: &mut DictBlock,
    ) -> Result<(), Error> {
        self.decode_block_in(self.payload, b, dec, out, true)
    }

    /// [`decode_block`](Self::decode_block) with the frames read from
    /// `payload`, this dictionary's payload or its bytes already read, and
    /// the masks only `with_masks`.
    fn decode_block_in(
        &self,
        payload: chunk_file::Bytes<'_>,
        b: usize,
        dec: &mut BlockDecoder,
        out: &mut DictBlock,
        with_masks: bool,
    ) -> Result<(), Error> {
        if out.block == Some(b) && (out.has_masks || !with_masks) {
            return Ok(());
        }
        out.block = None;
        out.has_masks = false;
        let ordinals = self.block_ordinals(b);
        let count = (ordinals.end - ordinals.start) as usize;
        let key_bytes =
            usize::try_from(self.index.key_byte_starts[b + 1] - self.index.key_byte_starts[b])
                .map_err(|_| corrupt("block key bytes".into()))?;

        decode_frame(
            Self::frame(payload, &self.index.keys_frames, b)?,
            &mut out.keys,
            key_bytes,
            "keys",
        )?;
        if out.keys.len() != key_bytes {
            return Err(corrupt("a block's keys disagree with the index".into()));
        }
        decode_frame(
            Self::frame(payload, &self.index.lens_frames, b)?,
            &mut dec.lens_bytes,
            count * 5,
            "key lengths",
        )?;
        dec.lens.clear();
        if decode_lens(&dec.lens_bytes, &mut dec.lens).is_none() || dec.lens.len() != count {
            return Err(corrupt(
                "a block's key lengths disagree with its key count".into(),
            ));
        }
        out.offsets.clear();
        out.offsets.push(0);
        let mut acc = 0u32;
        for &len in &dec.lens {
            acc = acc
                .checked_add(len)
                .ok_or_else(|| corrupt("a block's key lengths overflow".into()))?;
            out.offsets.push(acc);
        }
        if acc as usize != key_bytes {
            return Err(corrupt(
                "a block's key lengths do not sum to its key bytes".into(),
            ));
        }
        if with_masks {
            decode_frame(
                Self::frame(payload, &self.index.masks_frames, b)?,
                &mut out.masks,
                count,
                "masks",
            )?;
            if out.masks.len() != count {
                return Err(corrupt(
                    "a block's masks disagree with its key count".into(),
                ));
            }
        }
        out.first = ordinals.start;
        // The separators route lookups: the block's keys must lie between
        // its own and the next block's.
        if let Some(sep) = self.separator(b)
            && out.key(0) < sep
        {
            return Err(corrupt("a block's first key is below its separator".into()));
        }
        if b + 1 < self.num_blocks()
            && let Some(next) = self.separator(b + 1)
            && out.key(count - 1) >= next
        {
            return Err(corrupt(
                "a block's last key is not below the next separator".into(),
            ));
        }
        out.block = Some(b);
        out.has_masks = with_masks;
        Ok(())
    }

    /// Find `key` exactly: its ordinal and mask, decoding at most one block
    /// into `block`.
    pub(crate) fn find(
        &self,
        key: &[u8],
        dec: &mut BlockDecoder,
        block: &mut DictBlock,
    ) -> Result<Option<(u32, u8)>, Error> {
        let b = self.block_for_key(key);
        self.decode_block(b, dec, block)?;
        Ok(block
            .binary_search(key)
            .ok()
            .map(|i| (block.first + i as u32, block.masks[i])))
    }

    /// The key at `ordinal`, decoding at most one block's keys into
    /// `block` (not its masks: a lookup by ordinal wants the string alone);
    /// `None` past the last key.
    pub(crate) fn key_at<'b>(
        &self,
        ordinal: u32,
        dec: &mut BlockDecoder,
        block: &'b mut DictBlock,
    ) -> Result<Option<&'b [u8]>, Error> {
        let Some(b) = self.block_of(ordinal) else {
            return Ok(None);
        };
        self.decode_block_in(self.payload, b, dec, block, false)?;
        let i = (ordinal - block.first) as usize;
        Ok(Some(block.key(i)))
    }

    /// Visit every block whole, in order: the ordinal of its first key, its
    /// keys laid end to end, their offsets in them (one more than the keys)
    /// and their masks.
    pub(crate) fn for_each_block(
        &self,
        mut visit: impl FnMut(u32, &[u8], &[u32], &[u8]),
    ) -> Result<(), Error> {
        // A walk reads every frame: the payload is read at once.
        let payload = chunk_file::Bytes::Slice(self.payload.read()?);
        let mut dec = BlockDecoder::default();
        let mut block = DictBlock::default();
        for b in 0..self.num_blocks() {
            self.decode_block_in(payload, b, &mut dec, &mut block, true)?;
            visit(block.first, &block.keys, &block.offsets, &block.masks);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
