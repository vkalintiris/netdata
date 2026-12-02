//! The framed timestamps chunk: the `TIMS` payload written as independent
//! zstd frames of [`TIME_BLOCK_ROWS`] timestamps each, the `TIMX` index
//! that locates the frames, and [`TimeColumn`], the reader's view of the
//! timestamps (`FORMAT.md`, `TIMS` framing and `TIMX`).
//!
//! The decoded bytes of a framed `TIMS` are exactly the bincode of its
//! `Vec<i64>`: the writer serializes the timestamps as before and only cuts
//! the serialized bytes into frames, so a reader that decodes the whole
//! payload (the zstd stream API reads concatenated frames as one stream)
//! sees no difference. With the index, a reader that needs the times near
//! a few positions or instants decodes the blocks that hold them, not the
//! whole column.

use std::cell::OnceCell;

use serde::{Deserialize, Serialize};

use crate::Error;

/// Timestamps per block of a framed `TIMS`. A file with more timestamps
/// than one block holds is framed.
pub const TIME_BLOCK_ROWS: u32 = 4096;

#[cfg(any(test, feature = "test-util"))]
thread_local! {
    // Tests frame small fixtures by shrinking the block.
    static TEST_TIME_BLOCK_ROWS: std::cell::Cell<u32> =
        const { std::cell::Cell::new(TIME_BLOCK_ROWS) };
}

/// The block size the writer uses (tests may override it per thread).
fn time_block_rows() -> u32 {
    #[cfg(any(test, feature = "test-util"))]
    {
        TEST_TIME_BLOCK_ROWS.with(std::cell::Cell::get)
    }
    #[cfg(not(any(test, feature = "test-util")))]
    {
        TIME_BLOCK_ROWS
    }
}

/// Run `f` with the writer's block size set to `rows` on this thread, so
/// that a test's small files are framed. The tests of other crates reach
/// it through `test-util`.
#[cfg(any(test, feature = "test-util"))]
pub fn with_time_block_rows<T>(rows: u32, f: impl FnOnce() -> T) -> T {
    let previous = TEST_TIME_BLOCK_ROWS.with(|c| c.replace(rows));
    let out = f();
    TEST_TIME_BLOCK_ROWS.with(|c| c.set(previous));
    out
}

/// The `TIMX` payload: where each block of a framed `TIMS` lies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TimeIndex {
    /// Timestamps in the chunk, the file's record count.
    count: u32,
    /// Timestamps per block; the last block holds the rest.
    block_rows: u32,
    /// Per block: its first timestamp.
    first_times: Vec<i64>,
    /// Per block: offset of its first timestamp in the serialized values
    /// (after the length prefix); then the values' length.
    byte_starts: Vec<u64>,
    /// Per block: payload offset of its frame; then the payload's length.
    /// The length prefix's frame is `payload[0..frames[0]]`.
    frames: Vec<u64>,
}

/// Bytes of the bincode varint of `v` (standard configuration).
fn varint_len(v: u64) -> usize {
    match v {
        0..=250 => 1,
        251..=0xffff => 3,
        0x1_0000..=0xffff_ffff => 5,
        _ => 9,
    }
}

/// The zigzag form bincode encodes an `i64` as.
fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

/// Exactly `rows` bincode `i64` varints filling `bytes`; `None` when the
/// bytes are anything else.
fn decode_times(bytes: &[u8], rows: usize) -> Option<Vec<i64>> {
    // A varint takes a byte at least: `rows` is a claim the bytes bound.
    if bytes.len() < rows {
        return None;
    }
    let mut out = Vec::with_capacity(rows);
    let mut at = 0;
    for _ in 0..rows {
        let (z, len) = match *bytes.get(at)? {
            b @ 0..=250 => (u64::from(b), 1),
            251 => (
                u64::from(u16::from_le_bytes(
                    bytes.get(at + 1..at + 3)?.try_into().ok()?,
                )),
                3,
            ),
            252 => (
                u64::from(u32::from_le_bytes(
                    bytes.get(at + 1..at + 5)?.try_into().ok()?,
                )),
                5,
            ),
            253 => (
                u64::from_le_bytes(bytes.get(at + 1..at + 9)?.try_into().ok()?),
                9,
            ),
            _ => return None,
        };
        // Only the shortest form is bincode's: a longer one is not these bytes.
        if varint_len(z) != len {
            return None;
        }
        out.push((z >> 1) as i64 ^ -((z & 1) as i64));
        at += len;
    }
    (at == bytes.len()).then_some(out)
}

// ── Writing ──────────────────────────────────────────────────────────

/// Pack `timestamps` for the `TIMS` chunk at `level`: the payload, and the
/// `TIMX` payload when the chunk is framed. A chunk of one block packs
/// exactly as every other chunk (one zstd stream).
pub(crate) fn pack_timestamps(
    timestamps: &[i64],
    level: i32,
) -> Result<(Vec<u8>, Option<Vec<u8>>), Error> {
    pack_timestamps_at(timestamps, level, time_block_rows())
}

/// The `TIMS` and `TIMX` payloads of a reframed timestamps chunk.
#[cfg(feature = "test-util")]
pub type ReframedTimestamps = (Vec<u8>, Vec<u8>);

/// Repack a `TIMS` payload `raw` framed in blocks of `block_rows`
/// timestamps, at the level the writer uses: the new `TIMS` and `TIMX`
/// payloads, or `None` when the chunk is one block. For the `reframe`
/// development tool, which rewrites existing files.
#[cfg(feature = "test-util")]
pub fn reframe_timestamps(
    raw: &[u8],
    block_rows: u32,
) -> Result<Option<ReframedTimestamps>, Error> {
    let timestamps: Vec<i64> = crate::reader::unpack(raw)?;
    let (payload, index) = pack_timestamps_at(&timestamps, crate::ZSTD_LEVEL_DEFAULT, block_rows)?;
    Ok(index.map(|index| (payload, index)))
}

fn pack_timestamps_at(
    timestamps: &[i64],
    level: i32,
    block_rows: u32,
) -> Result<(Vec<u8>, Option<Vec<u8>>), Error> {
    if timestamps.len() <= block_rows as usize {
        return Ok((crate::writer::pack(timestamps, level)?, None));
    }
    let count = u32::try_from(timestamps.len())
        .map_err(|_| Error::WriterMisuse("more than u32::MAX timestamps".into()))?;
    let serialized = bincode::serde::encode_to_vec(timestamps, bincode::config::standard())?;
    let prefix = varint_len(timestamps.len() as u64);

    let zstd_err = |e: std::io::Error| Error::Zstd(e.to_string());
    let mut compressor = zstd::bulk::Compressor::new(level).map_err(zstd_err)?;
    // Each frame checks itself on decode, so a reader of one block need
    // not hash the whole chunk.
    compressor.include_checksum(true).map_err(zstd_err)?;
    let mut payload = compressor
        .compress(&serialized[..prefix])
        .map_err(zstd_err)?;
    let blocks = timestamps.len().div_ceil(block_rows as usize);
    let mut first_times = Vec::with_capacity(blocks);
    let mut byte_starts = Vec::with_capacity(blocks + 1);
    let mut frames = Vec::with_capacity(blocks + 1);
    let mut at = prefix;
    for block in timestamps.chunks(block_rows as usize) {
        let start = at;
        for &t in block {
            at += varint_len(zigzag(t));
        }
        let bytes = serialized.get(start..at).ok_or_else(|| {
            Error::WriterMisuse("timestamps do not serialize as the framing expects".into())
        })?;
        first_times.push(block[0]);
        byte_starts.push((start - prefix) as u64);
        frames.push(payload.len() as u64);
        payload.extend_from_slice(&compressor.compress(bytes).map_err(zstd_err)?);
    }
    if at != serialized.len() {
        return Err(Error::WriterMisuse(
            "timestamps do not serialize as the framing expects".into(),
        ));
    }
    byte_starts.push((at - prefix) as u64);
    frames.push(payload.len() as u64);

    let index = TimeIndex {
        count,
        block_rows,
        first_times,
        byte_starts,
        frames,
    };
    let packed_index = crate::writer::pack(&index, crate::ZSTD_LEVEL_DEFAULT)?;
    Ok((payload, Some(packed_index)))
}

// ── Reading ──────────────────────────────────────────────────────────

fn corrupt(what: String) -> Error {
    Error::CorruptIndex(format!("timestamps: {what}"))
}

/// The timestamps of a file, in position order, as a reader holds them:
/// decoded whole (a file without `TIMX`), or decoded by block on first use
/// (a framed `TIMS` with its index). Positions are the file's record
/// positions; the times ascend with them.
pub struct TimeColumn {
    column: Column,
}

enum Column {
    Whole(Vec<i64>),
    Blocks(Blocks),
}

impl std::fmt::Debug for TimeColumn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let blocks = match &self.column {
            Column::Whole(_) => None,
            Column::Blocks(blocks) => Some(blocks.decoded.len()),
        };
        f.debug_struct("TimeColumn")
            .field("len", &self.len())
            .field("blocks", &blocks)
            .finish()
    }
}

/// A framed `TIMS` payload with its validated index. The payload is not
/// hashed as a chunk (that would read every page of it); each frame is
/// read and verifies its own checksum when it is decoded.
struct Blocks {
    payload: Vec<u8>,
    index: TimeIndex,
    decoded: Vec<OnceCell<Vec<i64>>>,
}

impl TimeColumn {
    /// Timestamps held whole, for a caller that has them decoded.
    pub fn whole(timestamps: Vec<i64>) -> Self {
        Self {
            column: Column::Whole(timestamps),
        }
    }

    /// `times` framed in blocks of `block_rows` and opened through their
    /// index, as a reader of a framed `TIMS` holds them (one block or fewer
    /// are held whole). For tests of the column's readers.
    #[cfg(feature = "test-util")]
    pub fn in_blocks(times: &[i64], block_rows: u32) -> Result<Self, Error> {
        let count = u32::try_from(times.len())
            .map_err(|_| Error::WriterMisuse("more than u32::MAX timestamps".into()))?;
        match pack_timestamps_at(times, crate::ZSTD_LEVEL_DEFAULT, block_rows)? {
            (payload, Some(index)) => Self::framed(&payload, &index, count),
            (_, None) => Ok(Self::whole(times.to_vec())),
        }
    }

    /// Open a framed `TIMS` `payload` through its `TIMX` payload
    /// `packed_index`, decoding nothing yet. The index is validated against
    /// the payload and `record_count`.
    pub(crate) fn framed(
        payload: &[u8],
        packed_index: &[u8],
        record_count: u32,
    ) -> Result<Self, Error> {
        let index: TimeIndex = crate::reader::unpack(packed_index)?;
        let blocks = index.first_times.len();
        if index.count != record_count {
            return Err(corrupt(
                "the index counts other records than the file".into(),
            ));
        }
        if index.block_rows == 0 || blocks != index.count.div_ceil(index.block_rows) as usize {
            return Err(corrupt("the block count disagrees with the rows".into()));
        }
        if blocks == 0 || index.byte_starts.len() != blocks + 1 || index.frames.len() != blocks + 1
        {
            return Err(corrupt("index arrays disagree with the block count".into()));
        }
        // Every block holds a timestamp, of at least one byte.
        if index.byte_starts[0] != 0
            || index.byte_starts.windows(2).any(|w| w[0] >= w[1])
            || index.byte_starts[blocks] > u64::from(u32::MAX)
        {
            return Err(corrupt("block bytes are not increasing".into()));
        }
        // The prefix's frame is not empty, the blocks' frames follow it and
        // each other, and the last one ends the payload.
        if index.frames[0] == 0 || index.frames.windows(2).any(|w| w[0] >= w[1]) {
            return Err(corrupt("frame offsets are not increasing".into()));
        }
        if index.frames[blocks] != payload.len() as u64 {
            return Err(corrupt("frames do not end at the payload's end".into()));
        }
        if index.first_times.windows(2).any(|w| w[0] > w[1]) {
            return Err(corrupt("blocks are not in time order".into()));
        }
        // A timestamp takes one to nine bytes: a block's bytes, which size
        // its decoding, are bounded by its rows.
        for b in 0..blocks {
            let rows = u64::from(
                index
                    .block_rows
                    .min(index.count - b as u32 * index.block_rows),
            );
            let size = index.byte_starts[b + 1] - index.byte_starts[b];
            if size < rows || size > rows * 9 {
                return Err(corrupt(format!(
                    "block {b} claims {size} bytes for {rows} timestamps"
                )));
            }
        }
        Ok(Self {
            column: Column::Blocks(Blocks {
                payload: payload.to_vec(),
                index,
                decoded: (0..blocks).map(|_| OnceCell::new()).collect(),
            }),
        })
    }

    /// Number of timestamps.
    pub fn len(&self) -> u32 {
        match &self.column {
            Column::Whole(times) => times.len() as u32,
            Column::Blocks(blocks) => blocks.index.count,
        }
    }

    /// Whether there are no timestamps.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The timestamp at `position`, `None` past the last one.
    pub fn at(&self, position: u32) -> Result<Option<i64>, Error> {
        match &self.column {
            Column::Whole(times) => Ok(times.get(position as usize).copied()),
            Column::Blocks(blocks) => {
                if position >= blocks.index.count {
                    return Ok(None);
                }
                let b = (position / blocks.index.block_rows) as usize;
                let at = (position % blocks.index.block_rows) as usize;
                Ok(Some(blocks.block(b)?[at]))
            }
        }
    }

    /// The first position whose timestamp is `>= ts`: the number of
    /// timestamps below `ts`.
    pub fn lower_bound(&self, ts: i64) -> Result<u32, Error> {
        self.partition_point(|t| t < ts)
    }

    /// The first position whose timestamp is `> ts`: the number of
    /// timestamps at or below `ts`.
    pub fn upper_bound(&self, ts: i64) -> Result<u32, Error> {
        self.partition_point(|t| t <= ts)
    }

    /// The first position whose timestamp fails `below` (a predicate true
    /// for a prefix of the ascending times). With blocks, the answer is in
    /// the last block whose first time passes, or at the start of the next.
    fn partition_point(&self, below: impl Fn(i64) -> bool) -> Result<u32, Error> {
        match &self.column {
            Column::Whole(times) => Ok(times.partition_point(|&t| below(t)) as u32),
            Column::Blocks(blocks) => {
                let passing = blocks.index.first_times.partition_point(|&t| below(t));
                if passing == 0 {
                    return Ok(0);
                }
                let b = passing - 1;
                let inside = blocks.block(b)?.partition_point(|&t| below(t));
                Ok(b as u32 * blocks.index.block_rows + inside as u32)
            }
        }
    }

    /// Every timestamp, in position order.
    pub fn to_vec(&self) -> Result<Vec<i64>, Error> {
        match &self.column {
            Column::Whole(times) => Ok(times.clone()),
            Column::Blocks(blocks) => {
                let mut out = Vec::with_capacity(blocks.reserve());
                for b in 0..blocks.decoded.len() {
                    out.extend_from_slice(blocks.block(b)?);
                }
                Ok(out)
            }
        }
    }

    /// Every timestamp, in position order, without keeping the decoded
    /// blocks.
    pub(crate) fn into_vec(self) -> Result<Vec<i64>, Error> {
        match self.column {
            Column::Whole(times) => Ok(times),
            Column::Blocks(blocks) => {
                let mut out = Vec::with_capacity(blocks.reserve());
                for b in 0..blocks.decoded.len() {
                    out.extend_from_slice(&blocks.decode(b)?);
                }
                Ok(out)
            }
        }
    }
}

impl Blocks {
    /// The timestamps to reserve for the whole column: the index's count is
    /// a claim, so past [`crate::reader::MAX_RESERVE_BYTES`] the column is
    /// grown into as its blocks decode.
    fn reserve(&self) -> usize {
        (self.index.count as usize).min(crate::reader::MAX_RESERVE_BYTES / size_of::<i64>())
    }

    /// Block `b`, decoded once and kept. A failed decode is not kept: it
    /// fails again on the next use.
    fn block(&self, b: usize) -> Result<&[i64], Error> {
        if let Some(times) = self.decoded[b].get() {
            return Ok(times);
        }
        let decoded = self.decode(b)?;
        Ok(self.decoded[b].get_or_init(|| decoded))
    }

    /// Decode and validate block `b`: exactly its rows, in time order,
    /// starting at its first time and not past the next block's.
    fn decode(&self, b: usize) -> Result<Vec<i64>, Error> {
        let index = &self.index;
        // Validated at open: increasing and within the payload.
        let frame = &self.payload[index.frames[b] as usize..index.frames[b + 1] as usize];
        let size = (index.byte_starts[b + 1] - index.byte_starts[b]) as usize;
        let start = b as u32 * index.block_rows;
        let rows = index.block_rows.min(index.count - start) as usize;
        let mut bytes = Vec::new();
        crate::primary_index::decode_checked(frame, &mut bytes, size)?
            .map_err(|e| corrupt(format!("block {b} frame {e}")))?;
        let times = (bytes.len() == size)
            .then(|| decode_times(&bytes, rows))
            .flatten()
            .ok_or_else(|| corrupt(format!("block {b} does not hold the rows the index says")))?;
        let next = index.first_times.get(b + 1).copied();
        let ordered = times.windows(2).all(|w| w[0] <= w[1])
            && times[0] == index.first_times[b]
            && next.is_none_or(|next| times[times.len() - 1] <= next);
        if !ordered {
            return Err(corrupt(format!("block {b} is not in time order")));
        }
        Ok(times)
    }
}

#[cfg(test)]
mod tests;
