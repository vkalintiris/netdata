//! The framed primary chunk: the `PRIM` payload written as independent
//! zstd frames (the key tree, then the values in groups cut at field
//! boundaries), the `PRIX` index that locates the frames, and [`Primary`],
//! the reader's view of the chunk (`FORMAT.md`, `PRIM` framing and
//! `PRIX`).
//!
//! The decoded bytes of a framed `PRIM` are exactly the bincode of its
//! `PrefixMap<BitmapValue>`: the writer serializes the map as before and
//! only cuts the serialized bytes into frames, so a reader that decodes
//! the whole payload (the zstd stream API reads concatenated frames as one
//! stream) sees no difference. With the index, a reader decodes the tree
//! alone when it opens a file and a group of values when a query first
//! asks for one of them: a request that touches one field pays for that
//! field's group, not for every field of the file.
//!
//! Either way the values are not copied one by one: a value is a
//! [`BitmapRef`] into the decoded bytes that hold it.

use std::cell::{OnceCell, RefCell};
use std::ops::Range;

use fst::{IntoStreamer, Streamer};
use serde::{Deserialize, Serialize};

use crate::{BitmapValue, Error, PrefixMap};

/// Serialized value bytes per group. Consecutive fields share a group
/// while it holds at most this many; a larger field is a group of its own.
pub const GROUP_VALUE_BYTES: usize = 8 * 1024;

#[cfg(test)]
thread_local! {
    // Tests write the same fixtures in both layouts by shrinking the group.
    static TEST_GROUP_VALUE_BYTES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(GROUP_VALUE_BYTES) };
}

/// The group size the writer uses (tests may override it per thread).
fn group_value_bytes() -> usize {
    #[cfg(test)]
    {
        TEST_GROUP_VALUE_BYTES.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        GROUP_VALUE_BYTES
    }
}

/// Run `f` with the writer's group size set to `bytes` on this thread.
#[cfg(test)]
pub(crate) fn with_group_value_bytes<T>(bytes: usize, f: impl FnOnce() -> T) -> T {
    let previous = TEST_GROUP_VALUE_BYTES.with(|c| c.replace(bytes));
    let out = f();
    TEST_GROUP_VALUE_BYTES.with(|c| c.set(previous));
    out
}

/// Whether a primary chunk whose values serialize to `value_bytes` bytes
/// is framed: exactly when they do not fit in one group, whatever the keys
/// and their order.
fn is_framed_at(value_bytes: usize, limit: usize) -> bool {
    value_bytes > limit
}

/// The `PRIX` payload: where the frames of a framed `PRIM` lie.
///
/// Field order is the bincode layout (positional): changing it is a format
/// change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PrimaryIndex {
    /// Keys in the tree, and values in the chunk.
    key_count: u32,
    /// Decoded bytes of the tree's frame: the FST's length, the FST and the
    /// value count.
    tree_bytes: u64,
    /// Ordinal of each group's first value.
    first_ordinals: Vec<u32>,
    /// Offset of each group's first value in the serialized values (which
    /// start after the value count), then the end of the last value.
    value_byte_starts: Vec<u64>,
    /// Payload offset of each group's frame, then the payload's length.
    /// The tree's frame runs from 0 to the first group's frame.
    group_frames: Vec<u64>,
}

#[cfg(test)]
impl PrimaryIndex {
    /// Payload range of group `g`'s frame.
    pub(crate) fn group_frame(&self, g: usize) -> Range<usize> {
        self.group_frames[g] as usize..self.group_frames[g + 1] as usize
    }
}

// ── The serialized layout ────────────────────────────────────────────

/// Where the tree of a serialized `PrefixMap<BitmapValue>` lies.
struct TreeLayout {
    /// The FST's bytes.
    fst: Range<usize>,
    /// The value count.
    count: usize,
    /// The first value's offset: the tree's bytes end here.
    values_start: usize,
}

/// The bincode varint at `bytes[at..]` and the offset after it.
fn varint(bytes: &[u8], at: usize) -> Option<(u64, usize)> {
    let (value, len): (u64, usize) =
        bincode::serde::decode_from_slice(bytes.get(at..)?, bincode::config::standard()).ok()?;
    Some((value, at + len))
}

/// The tree at the start of serialized `bytes`: the FST (a bincode length,
/// then its bytes), then the value count.
fn parse_tree(bytes: &[u8]) -> Option<TreeLayout> {
    let (fst_len, fst_start) = varint(bytes, 0)?;
    let fst_end = fst_start.checked_add(usize::try_from(fst_len).ok()?)?;
    if fst_end > bytes.len() {
        return None;
    }
    let (count, values_start) = varint(bytes, fst_end)?;
    Some(TreeLayout {
        fst: fst_start..fst_end,
        count: usize::try_from(count).ok()?,
        values_start,
    })
}

/// One value of the chunk: its bitmap's descriptor and where its bitmap
/// bytes lie in the decoded bytes that hold it.
#[derive(Debug, Clone, Copy)]
struct ValueSpan {
    desc: treight::Bitmap,
    start: u32,
    end: u32,
}

/// Parse `count` serialized values from `bytes[at..]` into `out`, and the
/// offset where each starts into `starts` when given. The offset after the
/// last value, `None` when they do not parse.
fn parse_values(
    bytes: &[u8],
    mut at: usize,
    count: usize,
    out: &mut Vec<ValueSpan>,
    mut starts: Option<&mut Vec<usize>>,
) -> Option<usize> {
    // A value takes at least three bytes: the count may be corrupt, the
    // bytes bound what it can claim.
    out.reserve(count.min(bytes.len() / 3));
    for _ in 0..count {
        if let Some(starts) = starts.as_deref_mut() {
            starts.push(at);
        }
        let (desc, len): (treight::Bitmap, usize) =
            bincode::serde::decode_from_slice(bytes.get(at..)?, bincode::config::standard())
                .ok()?;
        let (data_len, data_start) = varint(bytes, at + len)?;
        let data_end = data_start.checked_add(usize::try_from(data_len).ok()?)?;
        if data_end > bytes.len() {
            return None;
        }
        out.push(ValueSpan {
            desc,
            start: u32::try_from(data_start).ok()?,
            end: u32::try_from(data_end).ok()?,
        });
        at = data_end;
    }
    Some(at)
}

// ── Writing ──────────────────────────────────────────────────────────

/// Pack a primary map for its `PRIM` chunk at `level`: the payload, and the
/// `PRIX` payload when the chunk is framed. A chunk too small to frame
/// packs exactly as every other chunk (one zstd stream).
pub(crate) fn pack_primary(
    map: &PrefixMap<BitmapValue>,
    level: i32,
) -> Result<(Vec<u8>, Option<Vec<u8>>), Error> {
    pack_primary_at(map, level, group_value_bytes())
}

/// The `PRIM` and `PRIX` payloads of a reframed primary chunk.
#[cfg(feature = "test-util")]
pub type ReframedPrimary = (Vec<u8>, Vec<u8>);

/// Repack a `PRIM` payload `raw` framed in groups of `group_value_bytes`
/// value bytes, at the level the writer uses: the new `PRIM` and `PRIX`
/// payloads, or `None` when the chunk is too small to frame. For the
/// `reframe` development tool, which rewrites existing files.
#[cfg(feature = "test-util")]
pub fn reframe_primary(
    raw: &[u8],
    group_value_bytes: usize,
) -> Result<Option<ReframedPrimary>, Error> {
    let map: PrefixMap<BitmapValue> = crate::reader::unpack(raw)?;
    let (payload, index) = pack_primary_at(&map, crate::ZSTD_LEVEL_FST, group_value_bytes)?;
    Ok(index.map(|index| (payload, index)))
}

fn pack_primary_at(
    map: &PrefixMap<BitmapValue>,
    level: i32,
    limit: usize,
) -> Result<(Vec<u8>, Option<Vec<u8>>), Error> {
    let serialized = bincode::serde::encode_to_vec(map, bincode::config::standard())?;
    let misuse =
        || Error::WriterMisuse("primary chunk does not serialize as the framing expects".into());
    let tree = parse_tree(&serialized).ok_or_else(misuse)?;
    let mut spans = Vec::new();
    let mut starts = Vec::new();
    let end = parse_values(
        &serialized,
        tree.values_start,
        tree.count,
        &mut spans,
        Some(&mut starts),
    )
    .ok_or_else(misuse)?;
    if end != serialized.len() || tree.count != map.len() {
        return Err(misuse());
    }
    if !is_framed_at(end - tree.values_start, limit) {
        let payload =
            zstd::encode_all(&serialized[..], level).map_err(|e| Error::Zstd(e.to_string()))?;
        return Ok((payload, None));
    }
    let key_count = u32::try_from(tree.count)
        .map_err(|_| Error::WriterMisuse("primary chunk holds more than u32::MAX keys".into()))?;
    let value_start = |i: usize| starts.get(i).copied().unwrap_or(end);

    // A field's keys share the `field=` prefix, so they are consecutive in
    // the tree's order (`a.b=` sorts before `a=`, but never between two
    // `a=` keys); so are their values. The ordinal where each field starts:
    let mut field_starts: Vec<usize> = Vec::new();
    let mut previous: Vec<u8> = Vec::new();
    let mut ordinal = 0usize;
    map.for_each(|key, _| {
        let field = key.split(|&b| b == b'=').next().unwrap_or(key);
        if ordinal == 0 || field != previous.as_slice() {
            field_starts.push(ordinal);
            previous.clear();
            previous.extend_from_slice(field);
        }
        ordinal += 1;
    });

    // Greedy groups over the fields: a field starts a new group when the
    // current one holds a field and would grow past the limit.
    let mut group_starts: Vec<usize> = vec![0];
    let mut group_bytes = 0usize;
    for (f, &first) in field_starts.iter().enumerate() {
        let next = field_starts.get(f + 1).copied().unwrap_or(tree.count);
        let bytes = value_start(next) - value_start(first);
        if first > *group_starts.last().expect("starts at 0") && group_bytes + bytes > limit {
            group_starts.push(first);
            group_bytes = 0;
        }
        group_bytes += bytes;
    }
    let groups = group_starts.len();

    let zstd_err = |e: std::io::Error| Error::Zstd(e.to_string());
    let mut compressor = zstd::bulk::Compressor::new(level).map_err(zstd_err)?;
    // Each frame checks itself on decode, so a reader of one group need
    // not hash the whole chunk.
    compressor.include_checksum(true).map_err(zstd_err)?;
    let mut payload = compressor
        .compress(&serialized[..tree.values_start])
        .map_err(zstd_err)?;
    let mut group_frames = Vec::with_capacity(groups + 1);
    let mut value_byte_starts = Vec::with_capacity(groups + 1);
    for g in 0..groups {
        let first = value_start(group_starts[g]);
        let last = value_start(group_starts.get(g + 1).copied().unwrap_or(tree.count));
        group_frames.push(payload.len() as u64);
        value_byte_starts.push((first - tree.values_start) as u64);
        payload.extend_from_slice(
            &compressor
                .compress(&serialized[first..last])
                .map_err(zstd_err)?,
        );
    }
    group_frames.push(payload.len() as u64);
    value_byte_starts.push((end - tree.values_start) as u64);

    let index = PrimaryIndex {
        key_count,
        tree_bytes: tree.values_start as u64,
        first_ordinals: group_starts.iter().map(|&s| s as u32).collect(),
        value_byte_starts,
        group_frames,
    };
    let packed_index = crate::writer::pack(&index, crate::ZSTD_LEVEL_DEFAULT)?;
    Ok((payload, Some(packed_index)))
}

// ── Reading ──────────────────────────────────────────────────────────

/// One value's bitmap, borrowed from the decoded primary chunk: the
/// descriptor and the tree bytes it indexes into, as in [`BitmapValue`].
#[derive(Debug, Clone, Copy)]
pub struct BitmapRef<'a> {
    pub desc: treight::Bitmap,
    pub data: &'a [u8],
}

impl<'a> From<&'a BitmapValue> for BitmapRef<'a> {
    fn from(value: &'a BitmapValue) -> Self {
        Self {
            desc: value.desc,
            data: &value.data,
        }
    }
}

/// Decoded bytes that begin with the tree, and where the FST lies in them:
/// the FST is read in place, without a copy. A whole decode also holds the
/// values after the tree.
pub(crate) struct TreeBytes {
    buf: Vec<u8>,
    fst: Range<usize>,
}

impl TreeBytes {
    /// Bytes that are an FST and nothing else.
    pub(crate) fn fst_only(buf: Vec<u8>) -> Self {
        let fst = 0..buf.len();
        Self { buf, fst }
    }
}

impl AsRef<[u8]> for TreeBytes {
    fn as_ref(&self) -> &[u8] {
        &self.buf[self.fst.clone()]
    }
}

/// The FST of the primary chunk: each key mapped to its ordinal.
pub(crate) type Tree = fst::Map<TreeBytes>;

/// The decoded values of one group.
struct Group {
    bytes: Vec<u8>,
    values: Vec<ValueSpan>,
}

/// The primary chunk as a reader holds it: the tree, always decoded, and
/// the values, decoded with it (a file without `PRIX`) or by group on
/// first use (a framed chunk with its index).
pub(crate) struct Primary<'a> {
    tree: Tree,
    values: Values<'a>,
}

enum Values<'a> {
    /// Spans into the tree's decoded bytes, which hold the whole chunk.
    Whole(Vec<ValueSpan>),
    Framed(Framed<'a>),
}

/// A framed `PRIM` payload with its validated index. The payload is not
/// hashed as a chunk (that would read every page of it); each frame is
/// read and verifies its own checksum when it is decoded.
struct Framed<'a> {
    payload: chunk_file::Bytes<'a>,
    index: PrimaryIndex,
    groups: Vec<OnceCell<Group>>,
}

thread_local! {
    // A zstd context is about a hundred kilobytes: one per thread serves
    // every frame that thread decodes, instead of one per decode or per
    // open file.
    static DECOMPRESSOR: RefCell<Option<zstd::bulk::Decompressor<'static>>> =
        const { RefCell::new(None) };
}

/// Decode one checksummed frame into `out` (at most `at_most` bytes) with
/// this thread's zstd context.
fn decode_frame(frame: &[u8], out: &mut Vec<u8>, at_most: usize, what: &str) -> Result<(), Error> {
    decode_checked(frame, out, at_most)?.map_err(|e| corrupt(format!("{what} frame {e}")))
}

/// [`crate::high_index::decode_checked_frame`] with this thread's zstd
/// context, shared by every framed chunk this thread decodes: the outer
/// error is a context that could not be made, the inner one what is wrong
/// with the frame.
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
        Ok(crate::high_index::decode_checked_frame(
            zstd, frame, out, at_most,
        ))
    })
}

fn corrupt(what: String) -> Error {
    Error::CorruptIndex(format!("primary chunk: {what}"))
}

impl<'a> Primary<'a> {
    /// Decode a whole `PRIM` payload, framed or not (the zstd stream
    /// decoder reads concatenated frames as one stream). The caller
    /// verified the chunk's crc32.
    pub(crate) fn whole(raw: &[u8]) -> Result<Self, Error> {
        let buf = crate::reader::decompress(raw, None)?;
        let layout = parse_tree(&buf).ok_or_else(|| corrupt("the tree does not parse".into()))?;
        let mut values = Vec::new();
        parse_values(&buf, layout.values_start, layout.count, &mut values, None)
            .ok_or_else(|| corrupt("the values do not parse".into()))?;
        let tree = Self::tree_of(buf, layout.fst, layout.count)?;
        Ok(Self {
            tree,
            values: Values::Whole(values),
        })
    }

    /// Open a framed `PRIM` `payload` through its `PRIX` payload
    /// `packed_index`, decoding the tree alone. The index is validated
    /// against the payload and the tree.
    pub(crate) fn framed(
        payload: impl Into<chunk_file::Bytes<'a>>,
        packed_index: &[u8],
    ) -> Result<Self, Error> {
        let payload = payload.into();
        let index: PrimaryIndex = crate::reader::unpack(packed_index)?;
        let groups = index.first_ordinals.len();
        if groups == 0 {
            return Err(corrupt("the index has no groups".into()));
        }
        if index.value_byte_starts.len() != groups + 1 || index.group_frames.len() != groups + 1 {
            return Err(corrupt("index arrays disagree with the group count".into()));
        }
        // Every group holds a value.
        if index.first_ordinals[0] != 0
            || index.first_ordinals.windows(2).any(|w| w[0] >= w[1])
            || index.first_ordinals[groups - 1] >= index.key_count
        {
            return Err(corrupt("group ordinals are not increasing".into()));
        }
        if index.value_byte_starts[0] != 0
            || index.value_byte_starts.windows(2).any(|w| w[0] >= w[1])
            || index.value_byte_starts[groups] > u64::from(u32::MAX)
        {
            return Err(corrupt("group value bytes are not increasing".into()));
        }
        // The tree's frame is not empty, the groups' frames follow it and
        // each other, and the last one ends the payload.
        if index.group_frames[0] == 0 || index.group_frames.windows(2).any(|w| w[0] >= w[1]) {
            return Err(corrupt("frame offsets are not increasing".into()));
        }
        if index.group_frames[groups] != payload.len() as u64 {
            return Err(corrupt("frames do not end at the payload's end".into()));
        }
        let tree_bytes = usize::try_from(index.tree_bytes)
            .ok()
            .filter(|&b| b <= u32::MAX as usize)
            .ok_or_else(|| corrupt("tree bytes out of range".into()))?;

        let frame = frame_of(payload, 0..index.group_frames[0] as usize)?;
        let mut buf = Vec::new();
        decode_frame(frame, &mut buf, tree_bytes, "tree")?;
        let layout = parse_tree(&buf)
            .filter(|l| l.values_start == buf.len() && buf.len() == tree_bytes)
            .ok_or_else(|| corrupt("the tree frame is not the tree the index says".into()))?;
        if layout.count != index.key_count as usize {
            return Err(corrupt(
                "the tree's value count disagrees with the index".into(),
            ));
        }
        let tree = Self::tree_of(buf, layout.fst, layout.count)?;
        Ok(Self {
            tree,
            values: Values::Framed(Framed {
                payload,
                index,
                groups: (0..groups).map(|_| OnceCell::new()).collect(),
            }),
        })
    }

    /// The FST at `fst` in `buf`, which must hold `count` keys.
    fn tree_of(buf: Vec<u8>, fst: Range<usize>, count: usize) -> Result<Tree, Error> {
        let tree = fst::Map::new(TreeBytes { buf, fst })
            .map_err(|e| corrupt(format!("the tree is not an FST: {e}")))?;
        if tree.len() != count {
            return Err(corrupt(
                "the tree's key count disagrees with its values".into(),
            ));
        }
        Ok(tree)
    }

    /// The tree alone, for a caller that needs only the keys.
    pub(crate) fn into_tree(self) -> Tree {
        self.tree
    }

    /// Keys (and values) in the chunk.
    pub(crate) fn len(&self) -> usize {
        self.tree.len()
    }

    /// Whether the values decode by group.
    #[cfg(test)]
    pub(crate) fn is_framed(&self) -> bool {
        matches!(self.values, Values::Framed(_))
    }

    /// Groups of a framed chunk, and how many are decoded now.
    #[cfg(test)]
    pub(crate) fn groups(&self) -> (usize, usize) {
        match &self.values {
            Values::Whole(_) => (0, 0),
            Values::Framed(f) => (
                f.groups.len(),
                f.groups.iter().filter(|g| g.get().is_some()).count(),
            ),
        }
    }

    /// The value at `ordinal`, decoding its group on first use. A tree
    /// output past the values is [`Error::CorruptIndex`].
    pub(crate) fn value(&self, ordinal: u64) -> Result<BitmapRef<'_>, Error> {
        let i = usize::try_from(ordinal)
            .ok()
            .filter(|&i| i < self.len())
            .ok_or_else(|| corrupt(format!("ordinal {ordinal} past the values")))?;
        match &self.values {
            Values::Whole(spans) => Ok(span_ref(&self.tree.as_fst().as_inner().buf, spans[i])),
            Values::Framed(framed) => {
                let g = framed
                    .index
                    .first_ordinals
                    .partition_point(|&first| first as usize <= i)
                    - 1;
                let group = framed.group(g)?;
                let at = i - framed.index.first_ordinals[g] as usize;
                Ok(span_ref(&group.bytes, group.values[at]))
            }
        }
    }

    /// The value of exactly `key`, `None` when the chunk has no such key.
    pub(crate) fn get(&self, key: &[u8]) -> Result<Option<BitmapRef<'_>>, Error> {
        self.tree.get(key).map(|o| self.value(o)).transpose()
    }

    /// Visit every key that starts with `prefix`, in order, with its
    /// ordinal (no value is decoded); an error from `visit` stops the walk.
    pub(crate) fn try_for_each_key(
        &self,
        prefix: &[u8],
        mut visit: impl FnMut(&[u8], u64) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut keys = self.tree.range().ge(prefix).into_stream();
        while let Some((key, ordinal)) = keys.next() {
            if !key.starts_with(prefix) {
                break;
            }
            visit(key, ordinal)?;
        }
        Ok(())
    }

    /// Visit every key that starts with `prefix`, in order (no value is
    /// decoded).
    pub(crate) fn for_each_key(&self, prefix: &[u8], mut visit: impl FnMut(&[u8])) {
        let _ = self.try_for_each_key(prefix, |key, _| {
            visit(key);
            Ok(())
        });
    }

    /// Visit every key that starts with `prefix` with its value, in order,
    /// decoding the groups that hold them.
    pub(crate) fn prefix_for_each<'s>(
        &'s self,
        prefix: &[u8],
        mut visit: impl FnMut(&[u8], BitmapRef<'s>),
    ) -> Result<(), Error> {
        self.try_for_each_key(prefix, |key, ordinal| {
            visit(key, self.value(ordinal)?);
            Ok(())
        })
    }

    /// The ordinal of the first key that starts with `prefix`, `None` when
    /// no key does. The tree alone answers it.
    pub(crate) fn first_index_with_prefix(&self, prefix: &[u8]) -> Option<u64> {
        let mut keys = self.tree.range().ge(prefix).into_stream();
        match keys.next() {
            Some((key, ordinal)) if key.starts_with(prefix) => Some(ordinal),
            _ => None,
        }
    }

    /// Write the key at `ordinal` into `key` (see
    /// [`crate::prefix_map::key_at`]); `false` past the last key.
    pub(crate) fn key_at(&self, ordinal: u64, key: &mut Vec<u8>) -> bool {
        crate::prefix_map::key_at(&self.tree, ordinal, key)
    }
}

/// The bytes of a frame at `range` of the payload, validated at open to
/// lie within it.
fn frame_of(payload: chunk_file::Bytes<'_>, range: Range<usize>) -> Result<&[u8], Error> {
    Ok(payload.get(range).expect("validated at open").read()?)
}

/// The value `span` of decoded `bytes`.
fn span_ref(bytes: &[u8], span: ValueSpan) -> BitmapRef<'_> {
    BitmapRef {
        desc: span.desc,
        data: &bytes[span.start as usize..span.end as usize],
    }
}

impl Framed<'_> {
    /// Group `g`, decoded once and kept. A failed decode is not kept: it
    /// fails again on the next use, as the same failure does today.
    fn group(&self, g: usize) -> Result<&Group, Error> {
        if let Some(group) = self.groups[g].get() {
            return Ok(group);
        }
        let decoded = self.decode_group(g)?;
        Ok(self.groups[g].get_or_init(|| decoded))
    }

    /// Decode and validate group `g`: exactly the values the index says.
    fn decode_group(&self, g: usize) -> Result<Group, Error> {
        let index = &self.index;
        // Validated at open: increasing, within the payload and within u32.
        let frame = frame_of(
            self.payload,
            index.group_frames[g] as usize..index.group_frames[g + 1] as usize,
        )?;
        let size = (index.value_byte_starts[g + 1] - index.value_byte_starts[g]) as usize;
        let count = index
            .first_ordinals
            .get(g + 1)
            .copied()
            .unwrap_or(index.key_count)
            - index.first_ordinals[g];
        let mut bytes = Vec::new();
        decode_frame(frame, &mut bytes, size, "group")?;
        let mut values = Vec::new();
        if bytes.len() != size
            || parse_values(&bytes, 0, count as usize, &mut values, None) != Some(size)
        {
            return Err(corrupt(format!(
                "group {g} does not hold the values the index says"
            )));
        }
        Ok(Group { bytes, values })
    }
}

#[cfg(test)]
mod tests;
