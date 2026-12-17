//! SFST format reader.
//!
//! [`ChunkReader`] opens a byte slice (typically an mmap) and exposes the
//! log-index file's chunks as typed values. Decompression and
//! deserialization happen lazily — `open` only parses the header and
//! TOC. The metadata chunk is cached on first access since it carries
//! the schema tree (the field descriptor); the flat field table — used
//! to bucket secondary chunks into mid/high subtypes — is derived from
//! it and cached alongside.
//!
//! Consumers (grep-verified): the query plane —
//! [`IndexReader`](crate::IndexReader) (`index_reader.rs`) — wraps a
//! [`ChunkReader`] and is the only non-test user of the crate-internal
//! accessors (`primary`, `mid_field`, `high_field`); `registry` recovers
//! through [`read_summary_path`]; [`ChunkReader`] itself is re-exported
//! under `test-util` for fixtures, the `inspect` example, and
//! `benches/decode.rs`.

use std::cell::{OnceCell, RefCell};

use crate::PrefixMap;
use chunk_file::container::{self, Container};
use serde::de::DeserializeOwned;

use crate::CHUNK_PRIMARY_INDEX;
use crate::primary_index::{Primary, Tree, TreeBytes};
use crate::{
    BitmapValue, CHUNK_DROPPED_ATTRS, CHUNK_DURATION, CHUNK_FLAGS, CHUNK_META, CHUNK_OBSERVED_TS,
    CHUNK_PARENT_SPAN_IDS, CHUNK_PRIMARY, CHUNK_SPAN_IDS, CHUNK_SUMMARY, CHUNK_TIMS,
    CHUNK_TRACE_IDS, CHUNK_TRACE_INDEX, ColumnType, ColumnsTable, DroppedAttributeCounts,
    Durations, Error, FieldTable, FieldTier, Flags, HighField, MAGIC, MAX_STREAM_BATCHES, Metadata,
    ObservedTimestamps, ParentSpanIds, SchemaTree, SpanIds, StreamBatch, Summary, TraceIdIndex,
    TraceIds, VERSION, high_field_id, high_field_index_id, mid_field_id, num_stream_batches,
    stream_batch_id,
};

/// Read just the [`Summary`] of an SFST from its bytes.
///
/// Touches only the header, TOC, and `SUMR` chunk, and works on **every**
/// SFST — including summary-only files (the format's minimal valid shape),
/// which [`IndexReader::open`](crate::IndexReader::open) refuses because
/// they carry no queryable chunks. The cheap path for recovery/registry-style
/// scans that need identity + time range + record count without a query.
pub fn read_summary(data: &[u8]) -> Result<Summary, Error> {
    ChunkReader::open(data)?.summary()
}

/// Read ONLY the [`Summary`] of a sealed SFST on disk, cheaply: the file
/// is memory-mapped and just the header + TOC + `SUMR` pages fault in —
/// never the whole file (`Advice::Random` suppresses readahead, on unix).
/// The pattern the registry's recovery uses, exposed for tools that need
/// a summary without loading the file (e.g. building query candidates).
///
/// Sealed SFSTs are immutable once finalized, so the short-lived read-only
/// mapping is sound.
pub fn read_summary_path(path: &std::path::Path) -> Result<Summary, Error> {
    let file = std::fs::File::open(path)?;
    // SAFETY: sealed SFSTs are immutable (the ingestor rolls new files
    // rather than mutating); a read-only map for the duration of this
    // call cannot observe concurrent modification.
    let mmap = unsafe { memmap2::Mmap::map(&file) }?;
    #[cfg(unix)]
    let _ = mmap.advise(memmap2::Advice::Random);
    read_summary(&mmap)
}

/// Decompress zstd, then deserialize with bincode (the standard config).
/// Crate-internal: consumers read through [`ChunkReader`]'s typed
/// accessors. `benches/decode.rs` mirrors this exact pipeline for its
/// baselines — keep the two in sync.
pub(crate) fn unpack<T: DeserializeOwned>(data: &[u8]) -> Result<T, Error> {
    let decompressed = decompress(data, None)?;
    let (val, _len) =
        bincode::serde::decode_from_slice(&decompressed, bincode::config::standard())?;
    Ok(val)
}

/// Capacity reserved up front from a frame's declared content size, at most:
/// the header is not checked by the chunk's crc alone, so a larger claim is
/// grown into as the output arrives rather than allocated on trust.
pub(crate) const MAX_RESERVE_BYTES: usize = 64 << 20;

/// Smallest growth step of the output while decompressing.
const MIN_GROW_BYTES: usize = 64 << 10;

thread_local! {
    // A zstd context is about a hundred kilobytes: one per thread serves
    // every chunk that thread decompresses.
    static DECODER: RefCell<Option<zstd::stream::raw::Decoder<'static>>> =
        const { RefCell::new(None) };
}

/// Decompress a whole chunk payload, one or more concatenated zstd frames,
/// with the semantics of `zstd::decode_all` (a truncated last frame is an
/// error) but written straight into the returned buffer: `decode_all` goes
/// through an 8 KiB stack buffer, zero-fills the vector's spare capacity
/// before each read and grows it from nothing. The buffer is sized from the
/// first frame's content size when the frame carries one, else from `hint`,
/// else from the compressed size; it still grows when that is short.
/// Public under `test-util` so `benches/decode.rs` prices this pipeline.
pub fn decompress(data: &[u8], hint: Option<usize>) -> Result<Vec<u8>, Error> {
    use zstd::stream::raw::{InBuffer, Operation, OutBuffer};

    let zstd_err = |e: std::io::Error| Error::Zstd(e.to_string());
    let declared = zstd::zstd_safe::get_frame_content_size(data)
        .ok()
        .flatten()
        .and_then(|size| usize::try_from(size).ok());
    let reserve = match (declared, hint) {
        (Some(size), _) => size.min(MAX_RESERVE_BYTES),
        (None, Some(hint)) => hint,
        (None, None) => data.len().saturating_mul(4),
    };
    let mut out = Vec::with_capacity(reserve.max(1));

    DECODER.with(|cell| {
        let mut slot = cell.borrow_mut();
        let decoder = match &mut *slot {
            Some(decoder) => decoder,
            None => slot.insert(zstd::stream::raw::Decoder::new().map_err(zstd_err)?),
        };
        // A previous call that failed may have left a frame half read.
        decoder.reinit().map_err(zstd_err)?;

        let mut input = InBuffer::around(data);
        let mut frame_done = false;
        loop {
            if out.len() == out.capacity() {
                out.reserve(out.capacity().max(MIN_GROW_BYTES));
            }
            // A new frame follows a finished one: start a fresh session,
            // as the stream decoder behind `decode_all` does.
            if frame_done && input.pos() < data.len() {
                decoder.reinit().map_err(zstd_err)?;
                frame_done = false;
            }
            let pos = out.len();
            let mut output = OutBuffer::around_pos(&mut out, pos);
            let remaining = decoder.run(&mut input, &mut output).map_err(zstd_err)?;
            let full = output.pos() == output.capacity();
            if remaining == 0 {
                frame_done = true;
            }
            if input.pos() == data.len() {
                if frame_done {
                    return Ok(());
                }
                // All input was given and zstd had room to write: the
                // frame ends early.
                if !full {
                    return Err(Error::Zstd("incomplete frame".into()));
                }
            }
        }
    })?;
    Ok(out)
}

thread_local! {
    // The decompressed size of the last stream batch this thread read.
    static LAST_BATCH_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Decode a whole `HF{i}` payload, framed or not: the zstd stream decoder
/// reads concatenated frames as one stream.
pub(crate) fn decode_high_field(raw: &[u8]) -> Result<HighField, Error> {
    let mut high: HighField = unpack(raw)?;
    // `offsets` is `#[serde(skip)]`, so it deserializes empty — derive it
    // from the decoded `key_lens` before the chunk is used. A length
    // mismatch is corruption the CRC cannot catch alone.
    if !high.rebuild_offsets() {
        return Err(Error::CorruptIndex(
            "high-card field chunk key lengths disagree with its key blob".into(),
        ));
    }
    Ok(high)
}

/// A high-card field chunk decompressed but not deserialized: its key
/// bytes and masks read in place from the decompressed payload, its key
/// lengths decoded into the offsets of the keys. A walk of every key (a substring or a pattern over the
/// values) needs nothing more; building a [`HighField`] copies the keys
/// again and visits every length through serde.
pub(crate) struct HighFieldKeys {
    decoded: Vec<u8>,
    keys: std::ops::Range<usize>,
    masks: std::ops::Range<usize>,
    /// Key `i` is `keys_blob()[offsets[i]..offsets[i + 1]]`.
    offsets: Vec<u32>,
}

impl HighFieldKeys {
    /// All keys concatenated, in sorted order.
    pub(crate) fn keys_blob(&self) -> &[u8] {
        &self.decoded[self.keys.clone()]
    }

    /// The prefix sums of the key lengths: one more than the keys.
    pub(crate) fn offsets(&self) -> &[u32] {
        &self.offsets
    }

    /// Per-key stream-batch bitmask, parallel to the keys.
    pub(crate) fn masks(&self) -> &[u8] {
        &self.decoded[self.masks.clone()]
    }
}

/// The bincode varint (standard config) at `bytes[*at..]`, moving `at`
/// past it.
fn read_varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let tag = *bytes.get(*at)?;
    let (value, width) = match tag {
        0..=250 => (u64::from(tag), 1),
        251 => (
            u64::from(u16::from_le_bytes(
                bytes.get(*at + 1..*at + 3)?.try_into().ok()?,
            )),
            3,
        ),
        252 => (
            u64::from(u32::from_le_bytes(
                bytes.get(*at + 1..*at + 5)?.try_into().ok()?,
            )),
            5,
        ),
        253 => (
            u64::from_le_bytes(bytes.get(*at + 1..*at + 9)?.try_into().ok()?),
            9,
        ),
        _ => return None,
    };
    *at += width;
    Some(value)
}

/// Decode a whole `HF{i}` payload, framed or not, into [`HighFieldKeys`]:
/// the same bytes [`decode_high_field`] deserializes (the keys, the key
/// lengths, the masks, each with its bincode length), checked the same way
/// and also for one mask per key.
pub(crate) fn decode_high_field_keys(raw: &[u8]) -> Result<HighFieldKeys, Error> {
    let decoded = decompress(raw, None)?;
    let corrupt =
        || Error::CorruptIndex("high-card field chunk does not decode as its layout".into());
    let section = |at: &mut usize| -> Option<std::ops::Range<usize>> {
        let len = usize::try_from(read_varint(&decoded, at)?).ok()?;
        let start = *at;
        let end = start.checked_add(len).filter(|&end| end <= decoded.len())?;
        *at = end;
        Some(start..end)
    };
    let mut at = 0;
    let keys = section(&mut at).ok_or_else(corrupt)?;
    let count = read_varint(&decoded, &mut at)
        .and_then(|count| usize::try_from(count).ok())
        .ok_or_else(corrupt)?;
    // Each length takes at least a byte, which bounds the reservation.
    let mut offsets = Vec::with_capacity(count.min(decoded.len()) + 1);
    offsets.push(0u32);
    let mut sum = 0u32;
    for _ in 0..count {
        let len = read_varint(&decoded, &mut at)
            .and_then(|len| u32::try_from(len).ok())
            .ok_or_else(corrupt)?;
        sum = sum.checked_add(len).ok_or_else(corrupt)?;
        offsets.push(sum);
    }
    let masks = section(&mut at).ok_or_else(corrupt)?;
    if sum as usize != keys.len() {
        return Err(Error::CorruptIndex(
            "high-card field chunk key lengths disagree with its key blob".into(),
        ));
    }
    if masks.len() != count {
        return Err(corrupt());
    }
    Ok(HighFieldKeys {
        decoded,
        keys,
        masks,
        offsets,
    })
}

/// The FST of a packed [`PrefixMap`](crate::PrefixMap) payload. The
/// payload serializes the FST bytes first (a bincode length, then the
/// bytes) and the values after them, so decompression streams only up
/// to the FST's end: listing a dictionary's keys never decompresses its
/// position bitmaps.
fn unpack_fst(data: &[u8]) -> Result<fst::Map<Vec<u8>>, Error> {
    use std::io::Read;
    let zstd_err = |e: std::io::Error| Error::Zstd(e.to_string());
    let mut decoder = zstd::stream::read::Decoder::with_buffer(data).map_err(zstd_err)?;
    let len: u64 = bincode::decode_from_std_read(&mut decoder, bincode::config::standard())?;
    // `take` bounds the read by the stream, not by a length a corrupt
    // payload could inflate.
    let mut fst_bytes = Vec::new();
    decoder
        .take(len)
        .read_to_end(&mut fst_bytes)
        .map_err(zstd_err)?;
    if fst_bytes.len() as u64 != len {
        return Err(Error::CorruptIndex(
            "dictionary FST shorter than its declared length".into(),
        ));
    }
    fst::Map::new(fst_bytes).map_err(|e| Error::CorruptIndex(format!("dictionary FST: {e}")))
}

/// Zero-copy reader over a memory-mapped (or in-memory) SFST file, or one
/// read on demand ([`chunk_file::Image`]).
///
/// `open` parses only the header and TOC. Typed accessors decode their
/// chunks on demand. The [`Metadata`] chunk (histogram, id ranges,
/// schema tree, per-row column manifest) is cached after first access
/// so the bucketing of secondary chunks doesn't repeatedly decompress
/// META.
pub struct ChunkReader<'a> {
    container: Container<'a>,
    /// Lazily-decoded META payload. Populated on first call to any
    /// method that needs it (e.g. `metadata`, `fields`, `num_mid`,
    /// `num_high`).
    metadata: OnceCell<Metadata>,
    /// Flat [`FieldTable`] **derived** from the META schema tree
    /// (`metadata().tree`), cached on first access. The on-disk descriptor is
    /// the tree; the tier machinery and legacy consumers read this derived
    /// view. Same lazy-decode rationale as `metadata`.
    fields: OnceCell<FieldTable>,
    /// The [`cold_region`](Self::cold_region), resolved once at open.
    cold: Option<(usize, usize)>,
}

// The accessor surface is intentionally wider than what the lib alone calls:
// it serves the `test-util` consumers (fixtures, the `inspect` example, the
// decode bench) and the internal format tests, so a feature-off lib build
// sees unused methods.
#[cfg_attr(not(feature = "test-util"), allow(dead_code))]
impl<'a> ChunkReader<'a> {
    /// Open an SFST file from a byte slice (typically an mmap).
    ///
    /// Header, magic, version and TOC validation — including the
    /// num_chunks sanity bound — happen in the shared
    /// [`chunk_file::container`] helper; chunk payloads are
    /// crc32-verified lazily on access.
    pub fn open(data: &'a [u8]) -> Result<Self, Error> {
        Self::open_bytes(chunk_file::Bytes::Slice(data))
    }

    /// [`open`](Self::open) over any [`chunk_file::Bytes`].
    pub fn open_bytes(data: chunk_file::Bytes<'a>) -> Result<Self, Error> {
        let container = Container::open_bytes(data, MAGIC, VERSION)?;
        let len = container.len();
        let cold = container.chunk_meta(CHUNK_PRIMARY).and_then(|meta| {
            let start = (meta.offset + meta.size) as usize;
            (len > start).then(|| (start, len - start))
        });
        Ok(Self {
            container,
            metadata: OnceCell::new(),
            fields: OnceCell::new(),
            cold,
        })
    }

    // ── SUMR ─────────────────────────────────────────────────────────

    /// Decompress and deserialize the summary chunk.
    pub fn summary(&self) -> Result<Summary, Error> {
        unpack(self.summary_raw()?)
    }

    /// Raw compressed bytes of the summary chunk.
    pub fn summary_raw(&self) -> Result<&'a [u8], Error> {
        self.chunk_raw_by_id(CHUNK_SUMMARY)
    }

    /// Whether a summary chunk is present.
    pub fn has_summary(&self) -> bool {
        self.container.has_chunk(CHUNK_SUMMARY)
    }

    // ── META ─────────────────────────────────────────────────────────

    /// Index metadata (histogram + id ranges + schema tree + the
    /// per-row columns manifest). Decoded on first access; cached for
    /// the lifetime of this `ChunkReader`.
    pub fn metadata(&self) -> Result<&Metadata, Error> {
        if let Some(m) = self.metadata.get() {
            return Ok(m);
        }
        let decoded = unpack::<Metadata>(self.metadata_raw()?)?;
        // Validate the decoded schema tree at the trust boundary: a malformed
        // tree (bad root, out-of-range or non-decreasing parent) must surface
        // as CorruptIndex so the query layer skips the file, not panic/hang the
        // unchecked path/steps walk that derives the field table.
        decoded.tree.validate()?;
        Ok(self.metadata.get_or_init(|| decoded))
    }

    /// Raw compressed bytes of the metadata chunk.
    pub fn metadata_raw(&self) -> Result<&'a [u8], Error> {
        self.chunk_raw_by_id(CHUNK_META)
    }

    /// Whether a metadata chunk is present.
    pub fn has_metadata(&self) -> bool {
        self.container.has_chunk(CHUNK_META)
    }

    /// The typed schema tree (META `tree`) — the on-disk field descriptor.
    pub fn tree(&self) -> Result<&SchemaTree, Error> {
        Ok(&self.metadata()?.tree)
    }

    /// Field table — the flat view **derived** from the schema tree
    /// (`metadata().tree`), cached on first access. Ordered low → mid → high
    /// then by name.
    pub fn fields(&self) -> Result<&FieldTable, Error> {
        if let Some(f) = self.fields.get() {
            return Ok(f);
        }
        let derived = self.metadata()?.tree.derive_field_table();
        Ok(self.fields.get_or_init(|| derived))
    }

    /// The derived field table, taken out of the reader; `None` when it
    /// was never derived.
    pub(crate) fn into_fields(self) -> Option<FieldTable> {
        self.fields.into_inner()
    }

    /// Number of mid-cardinality fields (one secondary chunk per mid
    /// field, at tier-relative chunk indices `0..num_mid`).
    pub fn num_mid(&self) -> Result<u16, Error> {
        let count = self
            .fields()?
            .iter()
            .filter(|f| f.tier == FieldTier::Mid)
            .count();
        Ok(u16::try_from(count).expect("mid-card field count exceeds u16::MAX"))
    }

    /// Number of high-cardinality fields (one secondary chunk per high
    /// field, at tier-relative chunk indices `0..num_high` — each tier
    /// has its own index space, not one shared offset).
    pub fn num_high(&self) -> Result<u16, Error> {
        let count = self
            .fields()?
            .iter()
            .filter(|f| f.tier == FieldTier::High)
            .count();
        Ok(u16::try_from(count).expect("high-card field count exceeds u16::MAX"))
    }

    /// Byte span `(offset, len)` of the **cold suffix** — everything after
    /// the hot prefix (`SUMR`/`META`/`TIMS`, `PRIX` when the primary chunk
    /// is framed, `PRIM`): the optional per-row
    /// column chunks (`OBTS`/`TRCE`/`SPAN`/`FLAG`/`DRAC`/`PSPN`/`DURN`,
    /// when present), the optional trace signal chunks
    /// (`TIDX`/`TBLM`/`EVNB`/`LNKB`/`TRSU`), the mid/high field chunks, and
    /// the stream batches.
    ///
    /// Offsets are relative to the start of the slice, so the span is
    /// usable directly with an mmap's `advise_range`. In the canonical
    /// layout PRIM is the last hot-prefix chunk and the chunk bodies run to
    /// EOF, so the span is `[end of PRIM's span (crc32 trailer included),
    /// end of file)`. Resolved from the TOC alone — no payload byte is
    /// read or verified, so computing the boundary never faults pages in
    /// or pays a CRC pass over PRIM. Returns `None` when the primary
    /// chunk is absent, or when nothing follows it. The span is **not**
    /// page-aligned — a caller advising the kernel should align it inward
    /// to avoid touching the primary's edge page.
    pub fn cold_region(&self) -> Option<(usize, usize)> {
        self.cold
    }

    // ── PRIM ─────────────────────────────────────────────────────────

    /// Decompress and deserialize the whole primary FST, as readers did
    /// before [`primary_view`](Self::primary_view): tests compare against
    /// it.
    #[cfg(test)]
    pub(crate) fn primary(&self) -> Result<PrefixMap<BitmapValue>, Error> {
        unpack(self.primary_raw()?)
    }

    /// The primary chunk's FST alone, without the position bitmaps that
    /// follow it in the payload: the tree's frame of a framed chunk, or the
    /// stream decoded up to the FST's end (see [`unpack_fst`]).
    pub(crate) fn primary_tree(&self) -> Result<Tree, Error> {
        if self.has_primary_index() {
            return Ok(self.primary_view()?.into_tree());
        }
        let bytes = unpack_fst(self.primary_raw()?)?.into_fst().into_inner();
        fst::Map::new(TreeBytes::fst_only(bytes))
            .map_err(|e| Error::CorruptIndex(format!("dictionary FST: {e}")))
    }

    /// Raw compressed bytes of the primary chunk.
    pub fn primary_raw(&self) -> Result<&'a [u8], Error> {
        self.chunk_raw_by_id(CHUNK_PRIMARY)
    }

    /// Whether the primary chunk is framed with an index (`PRIX`).
    pub fn has_primary_index(&self) -> bool {
        self.container.has_chunk(CHUNK_PRIMARY_INDEX)
    }

    /// Raw compressed bytes of the primary chunk's index (crc32-verified).
    pub fn primary_index_raw(&self) -> Result<&'a [u8], Error> {
        self.chunk_raw_by_id(CHUNK_PRIMARY_INDEX)
    }

    /// The primary chunk as a query reader holds it: with an index, the
    /// tree decoded and the values decoded by group on first use, the
    /// payload taken without hashing it (its frames verify themselves);
    /// without one, decoded whole through the chunk's crc32. An index
    /// without its primary chunk is [`Error::CorruptIndex`].
    pub(crate) fn primary_view(&self) -> Result<Primary<'a>, Error> {
        if !self.has_primary_index() {
            return Primary::whole(self.primary_raw()?);
        }
        if !self.container.has_chunk(CHUNK_PRIMARY) {
            return Err(Error::CorruptIndex(
                "primary chunk index without its primary chunk".into(),
            ));
        }
        let packed_index = self.primary_index_raw()?;
        Primary::framed(self.chunk_unverified(CHUNK_PRIMARY)?, packed_index)
    }

    // ── Mid-card per-field FSTs ──────────────────────────────────────

    /// Decompress and deserialize a mid-card field FST by index.
    pub(crate) fn mid_field(&self, index: u16) -> Result<PrefixMap<BitmapValue>, Error> {
        unpack(self.mid_field_raw(index)?)
    }

    /// A mid-card field chunk's FST alone, without its position bitmaps
    /// (see [`unpack_fst`]).
    pub(crate) fn mid_field_fst(&self, index: u16) -> Result<fst::Map<Vec<u8>>, Error> {
        unpack_fst(self.mid_field_raw(index)?)
    }

    /// Raw compressed bytes of a mid-card field chunk (crc32-verified).
    pub fn mid_field_raw(&self, index: u16) -> Result<&'a [u8], Error> {
        self.chunk(mid_field_id(index))
            .map_err(|e| chunk_err(e, index))
    }

    // ── High-card per-field columnar chunks ──────────────────────────

    /// Decompress and deserialize a high-card field's sorted columnar
    /// data: parallel `keys` and `masks` vectors.
    ///
    /// `masks[j]` is a bitmask over the file's stream batches (see
    /// [`crate::num_stream_batches`]): bit `b` is set iff the value
    /// `keys[j]` appears in stream batch `b`. Callers walk the set
    /// bits to decide which [`stream_batch`](Self::stream_batch)
    /// chunks to decompress when materialising matching log positions.
    pub(crate) fn high_field(&self, index: u16) -> Result<HighField, Error> {
        decode_high_field(self.high_field_raw(index)?)
    }

    /// A high-card field's keys, key lengths and masks without building a
    /// [`HighField`] ([`HighFieldKeys`]): for a walk of every key.
    pub(crate) fn high_field_keys(&self, index: u16) -> Result<HighFieldKeys, Error> {
        decode_high_field_keys(self.high_field_raw(index)?)
    }

    /// Raw compressed bytes of a high-card field chunk (crc32-verified).
    pub fn high_field_raw(&self, index: u16) -> Result<&'a [u8], Error> {
        self.chunk(high_field_id(index))
            .map_err(|e| chunk_err(e, index))
    }

    /// Raw compressed bytes of a high-card field chunk WITHOUT its crc32
    /// check: only the span's bounds are checked, so no payload page is
    /// read. For a framed field read block by block, whose frames carry
    /// their own checksums and are verified as they are decoded; every
    /// other read uses [`high_field_raw`](Self::high_field_raw).
    pub(crate) fn high_field_raw_unverified(
        &self,
        index: u16,
    ) -> Result<chunk_file::Bytes<'a>, Error> {
        self.chunk_unverified(high_field_id(index))
            .map_err(|e| chunk_err(e, index))
    }

    /// Whether high-card field `index` is framed with a block index
    /// (`HX{i}`).
    pub fn has_high_field_index(&self, index: u16) -> bool {
        self.container.has_chunk(high_field_index_id(index))
    }

    /// Raw compressed bytes of a high-card field's block index
    /// (crc32-verified).
    pub fn high_field_index_raw(&self, index: u16) -> Result<&'a [u8], Error> {
        self.chunk(high_field_index_id(index))
            .map_err(|e| chunk_err(e, index))
    }

    /// High-card field `index` as a framed dictionary whose blocks decode
    /// one at a time, or `None` when the file has no block index for it
    /// (read it whole with [`high_field`](Self::high_field)). The index is
    /// validated against the `HF{i}` payload; an index without its field is
    /// [`Error::CorruptIndex`].
    pub(crate) fn high_field_dict(
        &self,
        index: u16,
    ) -> Result<Option<crate::high_index::FramedDict<'a>>, Error> {
        if !self.has_high_field_index(index) {
            return Ok(None);
        }
        if !self.container.has_chunk(high_field_id(index)) {
            return Err(Error::CorruptIndex(format!(
                "high-card dictionary index {index} without its field chunk"
            )));
        }
        let packed_index = self.high_field_index_raw(index)?;
        crate::high_index::FramedDict::open(self.high_field_raw_unverified(index)?, packed_index)
            .map(Some)
    }

    /// Visit every key of the high-card field `index`: a framed dictionary
    /// a block at a time, any other decoded whole as one block, neither
    /// deserialized into a [`HighField`]. `visit` takes the ordinal of the
    /// block's first key, its keys laid end to end, their offsets in them
    /// (one more than the keys) and their masks.
    pub(crate) fn for_each_high_block(
        &self,
        index: u16,
        mut visit: impl FnMut(u32, &[u8], &[u32], &[u8]),
    ) -> Result<(), Error> {
        match self.high_field_dict(index)? {
            Some(dict) => dict.for_each_block(visit),
            None => {
                let keys = self.high_field_keys(index)?;
                visit(0, keys.keys_blob(), keys.offsets(), keys.masks());
                Ok(())
            }
        }
    }

    // ── Per-log timestamps ───────────────────────────────────────────

    /// Decompress and deserialize the per-log timestamps chunk.
    ///
    /// Returns a `Vec<i64>` of nanosecond timestamps in chronological
    /// order, parallel-indexed to the concatenation of every
    /// [`stream_batch`](Self::stream_batch) chunk: `timestamps[i]` is
    /// the timestamp of the log whose attribute list lives at global
    /// position `i` in the concatenated stream.
    ///
    /// A framed chunk (with its `TIMX` index) is decoded block by block
    /// into one vector: the same values the whole payload decodes to.
    pub fn timestamps(&self) -> Result<Vec<i64>, Error> {
        if !self.has_time_index() {
            return unpack(self.timestamps_raw()?);
        }
        self.time_column()?.into_vec()
    }

    /// The timestamps as a [`crate::TimeColumn`]: decoded whole from a file
    /// without `TIMX`, by block on first use from a framed chunk, whose
    /// payload is then taken without hashing it (its frames verify
    /// themselves). An index without its timestamps chunk is
    /// [`Error::CorruptIndex`].
    pub fn time_column(&self) -> Result<crate::TimeColumn, Error> {
        if !self.has_time_index() {
            return Ok(crate::TimeColumn::whole(unpack(self.timestamps_raw()?)?));
        }
        if !self.container.has_chunk(CHUNK_TIMS) {
            return Err(Error::CorruptIndex(
                "timestamps index without its timestamps chunk".into(),
            ));
        }
        let packed_index = self.chunk_raw_by_id(crate::CHUNK_TIME_INDEX)?;
        let payload = self.chunk_unverified(CHUNK_TIMS)?.read()?;
        crate::TimeColumn::framed(payload, packed_index, self.summary()?.record_count)
    }

    /// Whether the timestamps are framed in blocks with their index
    /// (`TIMX`).
    pub fn has_time_index(&self) -> bool {
        self.container.has_chunk(crate::CHUNK_TIME_INDEX)
    }

    /// Raw compressed bytes of the timestamps chunk.
    pub fn timestamps_raw(&self) -> Result<&'a [u8], Error> {
        self.chunk_raw_by_id(CHUNK_TIMS)
    }

    // ── Per-row columns (OBTS/TRCE/SPAN/FLAG/DRAC/PSPN/DURN) ────────
    //
    // Each column is its own chunk, so a reader decodes only the one it needs.
    // All are chronological, parallel to `timestamps` and the stream batches:
    // entry `i` is global row `i`. Presence + type are recorded in the META
    // `ColumnsTable` (the authoritative manifest), not by probing for chunks.

    /// The per-row columns manifest (META `columns`): which columns this file
    /// carries and their types. Empty when none. Served from the cached
    /// META decode — no chunk work once `metadata` has run once.
    pub fn columns_table(&self) -> Result<&ColumnsTable, Error> {
        Ok(&self.metadata()?.columns)
    }

    /// Whether this file carries any per-row columns, per the `ColumnsTable`.
    pub fn has_per_row_columns(&self) -> Result<bool, Error> {
        Ok(!self.metadata()?.columns.is_empty())
    }

    /// Confirm the named column is declared with the expected type before its
    /// chunk is decoded — the manifest is authoritative, so a missing or
    /// mistyped entry is an [`Error::ColumnMismatch`] rather than a chunk probe.
    fn require_column(&self, name: &str, expected: ColumnType) -> Result<(), Error> {
        match self.metadata()?.columns.get(name) {
            Some(ty) if ty == expected => Ok(()),
            Some(ty) => Err(Error::ColumnMismatch(format!(
                "column {name:?} has type {ty:?}, expected {expected:?}"
            ))),
            None => Err(Error::ColumnMismatch(format!(
                "column {name:?} not present"
            ))),
        }
    }

    /// The file's row count (`SUMR.record_count`), used to check that each per-row
    /// column has exactly one value per row and to bound the trace-signal
    /// validations. Not cached — every call re-decodes the `SUMR` chunk.
    fn record_count(&self) -> Result<usize, Error> {
        Ok(self.summary()?.record_count as usize)
    }

    /// Reject a column whose decoded row count disagrees with `SUMR.record_count`
    /// — a malformed (but CRC-valid) chunk that would misalign rows.
    fn check_rows(&self, name: &str, got: usize) -> Result<(), Error> {
        let want = self.record_count()?;
        if got != want {
            return Err(Error::ColumnMismatch(format!(
                "column {name:?} has {got} rows, expected {want}"
            )));
        }
        Ok(())
    }

    /// Decode the per-row observed-timestamps column (`OBTS`). Errors with
    /// [`Error::ColumnMismatch`] if the file does not declare it or its row count
    /// disagrees with the record count.
    pub fn observed_timestamps(&self) -> Result<ObservedTimestamps, Error> {
        self.require_column(ObservedTimestamps::NAME, ObservedTimestamps::COLUMN_TYPE)?;
        let col = ObservedTimestamps(unpack(self.chunk_raw_by_id(CHUNK_OBSERVED_TS)?)?);
        self.check_rows(ObservedTimestamps::NAME, col.len())?;
        Ok(col)
    }

    /// Decode the per-row trace-ids column (`TRCE`), a fixed-stride 16-byte arena.
    pub fn trace_ids(&self) -> Result<TraceIds, Error> {
        self.require_column(TraceIds::NAME, TraceIds::COLUMN_TYPE)?;
        let col: TraceIds = unpack(self.chunk_raw_by_id(CHUNK_TRACE_IDS)?)?;
        if !col.well_formed() {
            return Err(Error::ColumnMismatch(
                "trace_id arena is not a whole number of ids".into(),
            ));
        }
        self.check_rows(TraceIds::NAME, col.len())?;
        Ok(col)
    }

    /// Decode the per-row span-ids column (`SPAN`), a fixed-stride 8-byte arena.
    pub fn span_ids(&self) -> Result<SpanIds, Error> {
        self.require_column(SpanIds::NAME, SpanIds::COLUMN_TYPE)?;
        let col: SpanIds = unpack(self.chunk_raw_by_id(CHUNK_SPAN_IDS)?)?;
        if !col.well_formed() {
            return Err(Error::ColumnMismatch(
                "span_id arena is not a whole number of ids".into(),
            ));
        }
        self.check_rows(SpanIds::NAME, col.len())?;
        Ok(col)
    }

    /// Decode the per-row flags column (`FLAG`).
    pub fn flags(&self) -> Result<Flags, Error> {
        self.require_column(Flags::NAME, Flags::COLUMN_TYPE)?;
        let col = Flags(unpack(self.chunk_raw_by_id(CHUNK_FLAGS)?)?);
        self.check_rows(Flags::NAME, col.len())?;
        Ok(col)
    }

    /// Decode the per-row dropped-attributes-count column (`DRAC`).
    pub fn dropped_attribute_counts(&self) -> Result<DroppedAttributeCounts, Error> {
        self.require_column(
            DroppedAttributeCounts::NAME,
            DroppedAttributeCounts::COLUMN_TYPE,
        )?;
        let col = DroppedAttributeCounts(unpack(self.chunk_raw_by_id(CHUNK_DROPPED_ATTRS)?)?);
        self.check_rows(DroppedAttributeCounts::NAME, col.len())?;
        Ok(col)
    }

    /// Decode the per-row parent-span-ids column (`PSPN`), a fixed-stride 8-byte arena.
    pub fn parent_span_ids(&self) -> Result<ParentSpanIds, Error> {
        self.require_column(ParentSpanIds::NAME, ParentSpanIds::COLUMN_TYPE)?;
        let col: ParentSpanIds = unpack(self.chunk_raw_by_id(CHUNK_PARENT_SPAN_IDS)?)?;
        if !col.well_formed() {
            return Err(Error::ColumnMismatch(
                "parent_span_id arena is not a whole number of ids".into(),
            ));
        }
        self.check_rows(ParentSpanIds::NAME, col.len())?;
        Ok(col)
    }

    /// Decode the per-row span-duration column (`DURN`).
    pub fn durations(&self) -> Result<Durations, Error> {
        self.require_column(Durations::NAME, Durations::COLUMN_TYPE)?;
        let col = Durations(unpack(self.chunk_raw_by_id(CHUNK_DURATION)?)?);
        self.check_rows(Durations::NAME, col.len())?;
        Ok(col)
    }

    // ── TIDX (trace_id index) ────────────────────────────────────────

    /// Whether this file carries the optional `trace_id` index (`TIDX`).
    pub fn has_trace_id_index(&self) -> bool {
        self.container.has_chunk(CHUNK_TRACE_INDEX)
    }

    /// Decode and validate the `trace_id` index (`TIDX`). Errors with
    /// [`Error::CorruptIndex`] if the decoded fanout/permutation is structurally
    /// inconsistent or references a row beyond `SUMR.record_count`; a file
    /// without the chunk surfaces the container's not-found error (the
    /// `From` mapping lands it on [`Error::Toc`]).
    ///
    /// Validation is **panic-safety only** — it does NOT re-verify that
    /// `sort_perm` is actually sorted by `trace_id` (a trusted-producer
    /// invariant enforced at write time; see `TraceIdIndex::validate`). A
    /// CRC-valid file from a non-conforming producer would yield wrong lookup
    /// results, never a panic.
    pub fn trace_id_index(&self) -> Result<TraceIdIndex, Error> {
        // The index resolves positions against the `TRCE` column, so the column
        // must be present — the writer guarantees TIDX ⟹ trace_id at write
        // time; this is the symmetric read-side guard for a file produced
        // out-of-band.
        self.require_column(TraceIds::NAME, TraceIds::COLUMN_TYPE)?;
        let index: TraceIdIndex = unpack(self.chunk_raw_by_id(CHUNK_TRACE_INDEX)?)?;
        index.validate(self.record_count()?)?;
        Ok(index)
    }

    // ── TBLM (trace-id bloom) ────────────────────────────────────────

    /// Whether this file carries the optional per-file trace-id bloom (`TBLM`).
    pub fn has_trace_id_bloom(&self) -> bool {
        self.container.has_chunk(crate::CHUNK_TRACE_BLOOM)
    }

    /// Decode and validate the trace-id bloom (`TBLM`). Same trust-boundary
    /// contract as [`trace_id_index`](Self::trace_id_index); callers gate on
    /// [`has_trace_id_bloom`](Self::has_trace_id_bloom).
    pub fn trace_id_bloom(&self) -> Result<crate::TraceIdBloom, Error> {
        // Guard the full dependency chain TBLM ⟹ TIDX ⟹ TRCE — the writer
        // guarantees it at write time; this is the read-side check for
        // files produced out-of-band. Without it, a definite bloom miss on
        // such a file would silently answer "trace absent" instead of
        // surfacing the corruption.
        if !self.has_trace_id_index() {
            return Err(Error::CorruptIndex(
                "trace_id bloom without the trace_id index it derives from".into(),
            ));
        }
        self.require_column(TraceIds::NAME, TraceIds::COLUMN_TYPE)?;
        let bloom: crate::TraceIdBloom = unpack(self.chunk_raw_by_id(crate::CHUNK_TRACE_BLOOM)?)?;
        bloom.validate(self.record_count()?)?;
        Ok(bloom)
    }

    // ── MVAL (multi-valued fields) ───────────────────────────────────

    /// The positions in the field table of the low- and mid-card fields some
    /// record holds two or more distinct values of (`MVAL`), or `None` for a
    /// file without the chunk. Validated: ascending, and each the position of
    /// a low- or mid-card field; anything else is [`Error::CorruptIndex`].
    ///
    /// That every field left out holds at most one value per record is a
    /// trusted-producer invariant, as `TIDX`'s order is: a file whose list
    /// leaves out a multi-valued field counts the records holding it too
    /// high, but never above the records counted (`count_values` refuses a
    /// sum above them as [`Error::CorruptIndex`]).
    pub fn multi_valued(&self) -> Result<Option<Vec<u32>>, Error> {
        if !self.container.has_chunk(crate::CHUNK_MULTI_VALUED) {
            return Ok(None);
        }
        let fields: Vec<u32> = unpack(self.chunk_raw_by_id(crate::CHUNK_MULTI_VALUED)?)?;
        let table: &[crate::FieldEntry] = self.fields()?;
        let mut previous = None;
        for &position in &fields {
            let tier = table.get(position as usize).map(|f| f.tier);
            if !matches!(tier, Some(FieldTier::Low | FieldTier::Mid)) {
                return Err(Error::CorruptIndex(format!(
                    "multi-valued fields: {position} is not a low- or mid-card field"
                )));
            }
            if previous.is_some_and(|p| p >= position) {
                return Err(Error::CorruptIndex(
                    "multi-valued fields are not ascending".into(),
                ));
            }
            previous = Some(position);
        }
        Ok(Some(fields))
    }

    // ── EVNB / LNKB (span event / link structures) ───────────────────

    /// Whether this file carries the optional span event structure (`EVNB`).
    pub fn has_event_index(&self) -> bool {
        self.container.has_chunk(crate::CHUNK_EVENTS)
    }

    /// Whether this file carries the optional span link structure (`LNKB`).
    pub fn has_link_index(&self) -> bool {
        self.container.has_chunk(crate::CHUNK_LINKS)
    }

    /// Decode and validate the span event structure (`EVNB`). Same trust-boundary
    /// contract as [`trace_id_index`](Self::trace_id_index): panic-safety-only
    /// validation (skeleton consistency + token refs in range); callers gate on
    /// [`has_event_index`](Self::has_event_index).
    pub fn event_index(&self) -> Result<crate::EventIndex, Error> {
        let index: crate::EventIndex = unpack(self.chunk_raw_by_id(crate::CHUNK_EVENTS)?)?;
        let kv_total = self.metadata()?.id_ranges.high_end.0;
        index.validate(self.record_count()?, kv_total)?;
        Ok(index)
    }

    /// Whether the file carries the optional per-file trace rollup (`TRSU`).
    pub fn has_trace_rollup(&self) -> bool {
        self.container.has_chunk(crate::CHUNK_TRACE_ROLLUP)
    }

    /// Decode and validate the per-file trace rollup (`TRSU`): every
    /// struct-of-arrays field must be index-parallel (the corrupt-file
    /// guard — a length mismatch is a decode error, not a panic later).
    pub fn trace_rollup(&self) -> Result<crate::TraceRollup, Error> {
        // The rollup summarizes the `TRCE` column — the writer guarantees
        // TRSU ⟹ trace_id at write time; this is the read-side guard for
        // files produced out-of-band, same as TIDX and TBLM (without it a
        // missing rollup row would answer "trace absent" instead of
        // surfacing it).
        self.require_column(TraceIds::NAME, TraceIds::COLUMN_TYPE)?;
        let rollup: crate::TraceRollup = unpack(self.chunk_raw_by_id(crate::CHUNK_TRACE_ROLLUP)?)?;
        // Structural validation lives on the type (unit-tested there):
        // index-parallelism, ref ranges, flags, strictly increasing ids.
        rollup.validate(self.metadata()?.id_ranges.high_end.0)?;
        Ok(rollup)
    }

    /// Whether the file carries the optional per-row rollup stats (`TRSS`).
    pub fn has_trace_rollup_stats(&self) -> bool {
        self.container.has_chunk(crate::CHUNK_TRACE_ROLLUP_STATS)
    }

    /// Decode the per-row rollup stats (`TRSS`) and validate them against
    /// the file's decoded `rollup` (`trace_rollup`).
    pub fn trace_rollup_stats(
        &self,
        rollup: &crate::TraceRollup,
    ) -> Result<crate::TraceRollupStats, Error> {
        let stats: crate::TraceRollupStats =
            unpack(self.chunk_raw_by_id(crate::CHUNK_TRACE_ROLLUP_STATS)?)?;
        stats.validate(rollup, self.metadata()?.id_ranges.high_end.0)?;
        Ok(stats)
    }

    /// Decode and validate the span link structure (`LNKB`). See
    /// [`event_index`](Self::event_index).
    pub fn link_index(&self) -> Result<crate::LinkIndex, Error> {
        let index: crate::LinkIndex = unpack(self.chunk_raw_by_id(crate::CHUNK_LINKS)?)?;
        let kv_total = self.metadata()?.id_ranges.high_end.0;
        index.validate(self.record_count()?, kv_total)?;
        Ok(index)
    }

    // ── Stream-batch chunks ──────────────────────────────────────────

    /// Decompress and deserialize one stream-batch chunk by index.
    ///
    /// `index` must be in `0..num_stream_batches(summary.record_count)`
    /// (see [`crate::num_stream_batches`]). The returned [`StreamBatch`]
    /// holds the attribute lists for the logs in that batch, in
    /// chronological order; concatenating all batches in order yields the
    /// full chronological log stream.
    pub fn stream_batch(&self, index: u8) -> Result<StreamBatch, Error> {
        // The batch keeps the decompressed bytes and reads its rows' ids
        // in place, so they are not copied out. Batches of one file are
        // about the same size, so the last one sizes the next buffer.
        let hint = LAST_BATCH_BYTES.get();
        let bytes = decompress(self.stream_batch_raw(index)?, (hint > 0).then_some(hint))?;
        LAST_BATCH_BYTES.set(bytes.len());
        let mut batch = StreamBatch::decode(bytes)?;
        // `row_offsets` is not serialized — derive it from the decoded
        // `row_lens` before the batch is used. A length mismatch is
        // corruption the CRC cannot catch alone.
        if !batch.rebuild_offsets() {
            return Err(Error::CorruptIndex(
                "stream batch row lengths disagree with its kv bytes".into(),
            ));
        }
        Ok(batch)
    }

    /// Raw compressed bytes of one stream-batch chunk (crc32-verified).
    pub fn stream_batch_raw(&self, index: u8) -> Result<&'a [u8], Error> {
        if index >= MAX_STREAM_BATCHES {
            return Err(Error::ChunkNotFound(index as u16));
        }
        self.chunk(stream_batch_id(index))
            .map_err(|e| chunk_err(e, index as u16))
    }

    /// Number of stream-batch chunks in this file, derived from
    /// `summary.record_count` via [`crate::num_stream_batches`].
    ///
    /// Reads the `SUMR` chunk; callers that already hold a [`Summary`]
    /// should call [`crate::num_stream_batches`] directly.
    pub fn num_stream_batches(&self) -> Result<u8, Error> {
        Ok(num_stream_batches(self.summary()?.record_count))
    }

    /// Resolve a chunk's payload through the shared container, letting
    /// container errors convert with `From`. The crc32 check itself
    /// lives in `Container::chunk`, which the index-addressed accessors
    /// call directly — every read path is verified there except the block
    /// reads of a framed high-card field and the group reads of a framed
    /// primary chunk, whose frames verify themselves
    /// (`high_field_raw_unverified`, `primary_view`).
    fn chunk_raw_by_id(&self, id: chunk_file::ChunkId) -> Result<&'a [u8], Error> {
        self.chunk(id).map_err(Error::from)
    }

    /// Every verified chunk read resolves its span here.
    fn chunk(&self, id: chunk_file::ChunkId) -> Result<&'a [u8], container::Error> {
        self.container.chunk(id)
    }

    /// Every unverified chunk read resolves its span here.
    fn chunk_unverified(
        &self,
        id: chunk_file::ChunkId,
    ) -> Result<chunk_file::Bytes<'a>, container::Error> {
        self.container.chunk_unverified(id)
    }
}

/// Map a container error for an index-addressed chunk (mid/high field,
/// stream batch): a TOC miss keeps the historical
/// [`Error::ChunkNotFound`] shape with the caller's index; everything
/// else (CRC mismatch, malformed span) converts via `From`.
fn chunk_err(e: container::Error, index: u16) -> Error {
    match e {
        container::Error::ChunkNotFound { .. } => Error::ChunkNotFound(index),
        other => other.into(),
    }
}

#[cfg(test)]
mod tests;
