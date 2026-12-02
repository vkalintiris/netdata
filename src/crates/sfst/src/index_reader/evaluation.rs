//! One evaluation of one file: the chunks it reads several times, kept
//! until it ends.
//!
//! A logs query asks several questions of the same file (the filter, the
//! matched count, the facets, the histogram; later the page's positions,
//! timestamps and rows), and they read `TIMS` and the mid-card field chunks
//! again and again. A [`DecodedChunks`] made by the caller for that
//! evaluation holds those once decoded, and [`IndexReader::with_chunks`]
//! gives the questions that read through it ([`FileQuery`]). Dropping the
//! `DecodedChunks` frees them.
//!
//! The reader's own query methods keep no chunk: they decode, use and drop,
//! as the traces engine (which holds many readers at once) relies on.

use std::cell::OnceCell;
use std::ops::{Deref, Range};

use crate::{
    BitmapFilter, BitmapValue, FacetResult, FieldTier, Filter, Grid, Histogram, IndexReader,
    MaterializedRow, PrefixMap, Timeline, Timestamps,
};

const NS_PER_S: i64 = 1_000_000_000;

/// The chunks one evaluation of one file decoded and may read again:
/// `TIMS` and the mid-card field chunks, each decoded on first use and freed
/// when this is dropped. Use it with the reader of the file it was made for
/// only.
///
/// The high-card dictionaries and the stream batches are not kept: they are
/// most of a file's bytes and an evaluation seldom reads one twice, so they
/// are decoded, used and freed as the reader's own methods do.
#[derive(Default)]
pub struct DecodedChunks {
    timestamps: OnceCell<Timestamps>,
    // One cell per mid-card chunk, sized from the reader's field table on
    // first use.
    mid: OnceCell<Vec<OnceCell<PrefixMap<BitmapValue>>>>,
}

impl DecodedChunks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `TIMS` has been decoded.
    #[cfg(test)]
    pub(crate) fn has_timestamps(&self) -> bool {
        self.timestamps.get().is_some()
    }

    pub(super) fn timestamps(&self, reader: &IndexReader<'_>) -> Result<&Timestamps, crate::Error> {
        decode_once(&self.timestamps, || reader.load_timestamps())
    }

    pub(super) fn mid(
        &self,
        reader: &IndexReader<'_>,
        index: u16,
    ) -> Result<&PrefixMap<BitmapValue>, crate::Error> {
        let cells = self.mid.get_or_init(|| {
            let mut count = 0;
            for field in reader.field_table().iter() {
                if field.tier == FieldTier::Mid {
                    count += 1;
                }
            }
            (0..count).map(|_| OnceCell::new()).collect()
        });
        match cells.get(usize::from(index)) {
            Some(cell) => decode_once(cell, || reader.sfst.mid_field(index)),
            None => Err(crate::Error::ChunkNotFound(index)),
        }
    }
}

/// The value of `cell`, decoding it first if it is empty. A failed decode
/// leaves the cell empty.
fn decode_once<T>(
    cell: &OnceCell<T>,
    decode: impl FnOnce() -> Result<T, crate::Error>,
) -> Result<&T, crate::Error> {
    if let Some(value) = cell.get() {
        return Ok(value);
    }
    let value = decode()?;
    Ok(cell.get_or_init(|| value))
}

/// A decoded chunk: held by the evaluation's [`DecodedChunks`], or decoded
/// for this one use when the caller keeps none.
pub(super) enum Held<'c, T> {
    Kept(&'c T),
    Fresh(T),
}

impl<T> Deref for Held<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        match self {
            Held::Kept(value) => value,
            Held::Fresh(value) => value,
        }
    }
}

impl<'a> IndexReader<'a> {
    /// The query methods of this reader, reading `TIMS` and the mid-card
    /// chunks through `chunks` so that each decodes once for as long as
    /// `chunks` lives.
    pub fn with_chunks<'r, 'c>(&'r self, chunks: &'c DecodedChunks) -> FileQuery<'r, 'a, 'c> {
        FileQuery {
            reader: self,
            chunks,
        }
    }

    pub(super) fn timestamps_in<'c>(
        &self,
        chunks: Option<&'c DecodedChunks>,
    ) -> Result<Held<'c, Timestamps>, crate::Error> {
        Ok(match chunks {
            Some(chunks) => Held::Kept(chunks.timestamps(self)?),
            None => Held::Fresh(self.load_timestamps()?),
        })
    }

    pub(super) fn mid_field_in<'c>(
        &self,
        chunks: Option<&'c DecodedChunks>,
        index: u16,
    ) -> Result<Held<'c, PrefixMap<BitmapValue>>, crate::Error> {
        Ok(match chunks {
            Some(chunks) => Held::Kept(chunks.mid(self, index)?),
            None => Held::Fresh(self.sfst.mid_field(index)?),
        })
    }

    /// The position range `[lo, hi)` of the records in `window_ns`.
    pub(super) fn window_positions(
        &self,
        chunks: Option<&DecodedChunks>,
        window_ns: Range<i64>,
    ) -> Result<(u32, u32), crate::Error> {
        let bounds = self.lower_bounds(chunks, &[window_ns.start, window_ns.end])?;
        Ok((bounds[0], bounds[1]))
    }

    /// The position range `[lo, hi)` of each bucket of `grid`.
    pub(super) fn bucket_positions(
        &self,
        chunks: Option<&DecodedChunks>,
        grid: Grid,
    ) -> Result<Vec<(u32, u32)>, crate::Error> {
        let edges: Vec<i64> = grid.edges().collect();
        let bounds = self.lower_bounds(chunks, &edges)?;
        Ok(bounds.windows(2).map(|w| (w[0], w[1])).collect())
    }

    /// For each edge, the number of records with a timestamp below it
    /// ([`Timestamps`]' lower bound).
    ///
    /// When every edge is a whole second `S`, the file's per-second count
    /// table (`META` histogram) answers without `TIMS`: a record is below
    /// `S` seconds exactly when its second is below `S`, and the table
    /// holds, for each second that has records, the count up to and
    /// including that second. So the answer is the count of the last table
    /// second below `S`, or zero. Any other edge, or a table that fails
    /// [`table_lower_bounds`]' checks, reads `TIMS` instead: whole into
    /// `chunks` when the caller keeps them, else through a
    /// [`crate::TimeColumn`], which decodes only the blocks around the
    /// edges of a framed `TIMS`.
    pub(super) fn lower_bounds(
        &self,
        chunks: Option<&DecodedChunks>,
        edges_ns: &[i64],
    ) -> Result<Vec<u32>, crate::Error> {
        if let Some(bounds) =
            table_lower_bounds(self.histogram(), self.summary.record_count, edges_ns)
        {
            return Ok(bounds);
        }
        let mut bounds = Vec::with_capacity(edges_ns.len());
        match chunks {
            Some(chunks) => {
                let timestamps = chunks.timestamps(self)?;
                for &edge in edges_ns {
                    bounds.push(timestamps.lower_bound(edge));
                }
            }
            None => {
                let column = self.time_column()?;
                for &edge in edges_ns {
                    bounds.push(column.lower_bound(edge)?);
                }
            }
        }
        Ok(bounds)
    }
}

/// The count table's answer for `edges_ns` (see `lower_bounds`), or `None`
/// when it would not be exact: an edge that is not a whole second, or a
/// table that does not describe the file's records in order.
///
/// The writer stores each second `as u32`, so a negative or far-future
/// timestamp wraps and breaks the ordering among the other seconds; the
/// increasing-seconds and first-second-above-zero checks catch that. A
/// file whose every record wraps the same way would still pass: ingest
/// never writes a negative timestamp, so only a file wholly past 2106.
pub(super) fn table_lower_bounds(
    table: &Histogram,
    record_count: u32,
    edges_ns: &[i64],
) -> Option<Vec<u32>> {
    for &edge in edges_ns {
        if edge % NS_PER_S != 0 {
            return None;
        }
    }

    let seconds = &table.timestamps;
    let counts = &table.counts;
    if seconds.len() != counts.len() || seconds.first().is_none_or(|&first| first == 0) {
        return None;
    }
    let mut previous: Option<(u32, u32)> = None;
    for (&second, &count) in seconds.iter().zip(counts) {
        let increasing = match previous {
            Some((last_second, last_count)) => second > last_second && count > last_count,
            None => count > 0,
        };
        if !increasing {
            return None;
        }
        previous = Some((second, count));
    }
    if counts.last() != Some(&record_count) {
        return None;
    }

    let mut bounds = Vec::with_capacity(edges_ns.len());
    for &edge in edges_ns {
        let second = edge / NS_PER_S;
        let after = seconds.partition_point(|&s| i64::from(s) < second);
        bounds.push(if after == 0 { 0 } else { counts[after - 1] });
    }
    Some(bounds)
}

/// The query methods of one reader for one evaluation: the `TIMS` and
/// mid-card chunks they decode stay in the [`DecodedChunks`] the view was
/// made with. Made by
/// [`IndexReader::with_chunks`]; each method answers as the reader's
/// method of the same name.
#[derive(Clone, Copy)]
pub struct FileQuery<'r, 'a, 'c> {
    reader: &'r IndexReader<'a>,
    chunks: &'c DecodedChunks,
}

impl<'c> FileQuery<'_, '_, 'c> {
    /// See [`IndexReader::compile_filter`].
    pub fn compile_filter(
        &self,
        filter: &Filter,
        query: Option<&str>,
    ) -> Result<BitmapFilter, crate::Error> {
        self.reader
            .compile_filter_in(Some(self.chunks), filter, query)
    }

    /// See [`IndexReader::matched_count`].
    pub fn matched_count(
        &self,
        filter: &BitmapFilter,
        window_ns: Range<i64>,
    ) -> Result<u64, crate::Error> {
        self.reader
            .matched_count_in(Some(self.chunks), filter, window_ns)
    }

    /// See [`IndexReader::matched_positions`].
    pub fn matched_positions(
        &self,
        filter: &BitmapFilter,
        window_ns: Range<i64>,
    ) -> Result<Vec<u32>, crate::Error> {
        self.reader
            .matched_positions_in(Some(self.chunks), filter, window_ns)
    }

    /// See [`IndexReader::facets`].
    pub fn facets<S: AsRef<str>>(
        &self,
        fields: &[S],
        filter: &BitmapFilter,
        window_ns: Range<i64>,
    ) -> Result<Vec<FacetResult>, crate::Error> {
        self.reader
            .facets_in(Some(self.chunks), fields, filter, window_ns)
    }

    /// See [`IndexReader::timeline`].
    pub fn timeline(
        &self,
        field: &str,
        filter: &BitmapFilter,
        grid: Grid,
    ) -> Result<Timeline, crate::Error> {
        self.reader
            .timeline_in(Some(self.chunks), field, filter, grid)
    }

    /// See [`IndexReader::load_timestamps`].
    pub fn timestamps(&self) -> Result<&'c Timestamps, crate::Error> {
        self.chunks.timestamps(self.reader)
    }

    /// See [`IndexReader::materialize_rows`].
    pub fn materialize_rows(
        &self,
        positions: &[u32],
    ) -> Result<Vec<MaterializedRow>, crate::Error> {
        self.reader
            .materialize_rows_in(Some(self.chunks), positions)
    }
}

#[cfg(test)]
mod tests;
