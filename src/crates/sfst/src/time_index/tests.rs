//! The framed timestamps chunk against the whole one: the same bytes for a
//! reader of the whole payload, the same answers through the blocks, and
//! damaged chunks refused.

use super::*;

/// A small xorshift generator: the generated columns are the same on every
/// run.
struct Gen(u64);

impl Gen {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Ascending timestamps of `len` rows from `start`: steps of every varint
/// width, and runs of equal times, some longer than a block.
fn generated_times(g: &mut Gen, len: usize, start: i64) -> Vec<i64> {
    let mut times = Vec::with_capacity(len);
    let mut t = start;
    while times.len() < len {
        let step = match g.below(6) {
            0 => 0,
            1 => g.below(250) as i64,
            2 => g.below(60_000) as i64,
            3 => g.below(4_000_000_000) as i64,
            4 => 1_000_000_000 + g.below(1 << 40) as i64,
            _ => 1,
        };
        t = t.saturating_add(step);
        let run = if g.below(10) == 0 { 1 + g.below(40) } else { 1 };
        for _ in 0..run {
            if times.len() < len {
                times.push(t);
            }
        }
    }
    times
}

/// The instants a lookup is asked for: every time of `times`, one below and
/// one above it, and the extremes.
fn probes(times: &[i64]) -> Vec<i64> {
    let mut out = vec![i64::MIN, i64::MAX, 0];
    for &t in times {
        out.push(t);
        out.push(t.saturating_sub(1));
        out.push(t.saturating_add(1));
    }
    out
}

/// Every answer of `column` equals the slice's.
fn assert_same_answers(column: &TimeColumn, times: &[i64], what: &str) {
    assert_eq!(column.len() as usize, times.len(), "{what}: len");
    for p in 0..=times.len() as u32 + 1 {
        assert_eq!(
            column.at(p).unwrap(),
            times.get(p as usize).copied(),
            "{what}: at {p}"
        );
    }
    for ts in probes(times) {
        assert_eq!(
            column.lower_bound(ts).unwrap() as usize,
            times.partition_point(|&t| t < ts),
            "{what}: lower bound of {ts}"
        );
        assert_eq!(
            column.upper_bound(ts).unwrap() as usize,
            times.partition_point(|&t| t <= ts),
            "{what}: upper bound of {ts}"
        );
    }
    assert_eq!(column.to_vec().unwrap(), times, "{what}: every time");
}

#[test]
fn varints_decode_as_bincode_encodes_them() {
    let mut g = Gen(0x7173_0001);
    let mut values = vec![0, 1, -1, 125, 126, -126, 32767, -32768, i64::MAX, i64::MIN];
    for _ in 0..2000 {
        let width = g.below(64);
        let v = (g.next() >> width) as i64;
        values.push(if g.below(2) == 0 { v } else { v.wrapping_neg() });
    }
    let serialized = bincode::serde::encode_to_vec(&values, bincode::config::standard()).unwrap();
    let prefix = varint_len(values.len() as u64);
    assert_eq!(
        decode_times(&serialized[prefix..], values.len()),
        Some(values.clone())
    );
    let mut at = prefix;
    for &v in &values {
        at += varint_len(zigzag(v));
    }
    assert_eq!(at, serialized.len());

    // A longer form of a value bincode writes shorter is not its bytes.
    assert_eq!(decode_times(&[251, 4, 0], 1), None);
    assert_eq!(decode_times(&[4], 1), Some(vec![2]));
    // Too few or too many bytes.
    assert_eq!(decode_times(&[4, 4], 1), None);
    assert_eq!(decode_times(&[253, 1, 2], 1), None);
}

#[test]
fn framed_timestamps_answer_as_the_whole_column() {
    let mut g = Gen(0x7173_0002);
    let block_rows = [1, 2, 7, 64];
    for case in 0..300 {
        let rows = block_rows[case % block_rows.len()];
        let len = g.below(400) as usize;
        let start = match g.below(3) {
            0 => 1_793_000_000_000_000_000,
            1 => -5_000_000_000,
            _ => 0,
        };
        let times = generated_times(&mut g, len, start);
        let what = format!("case {case}, {len} rows in blocks of {rows}");
        let (payload, index) = pack_timestamps_at(&times, 1, rows).unwrap();

        // A reader of the whole payload, as every reader before the index
        // existed, decodes the same timestamps.
        let whole: Vec<i64> = crate::reader::unpack(&payload).unwrap();
        assert_eq!(whole, times, "{what}: whole payload");

        let Some(index) = index else {
            assert!(len <= rows as usize, "{what}: framed");
            // One block packs as every other chunk does.
            assert_eq!(
                payload,
                crate::writer::pack(&times, 1).unwrap(),
                "{what}: one stream"
            );
            continue;
        };
        assert!(len > rows as usize, "{what}: not framed");
        let column = TimeColumn::framed(&payload, &index, len as u32).unwrap();
        assert_same_answers(&column, &times, &what);
        let column = TimeColumn::framed(&payload, &index, len as u32).unwrap();
        assert_eq!(column.into_vec().unwrap(), times, "{what}: into_vec");
        assert_same_answers(&TimeColumn::whole(times.clone()), &times, &what);
    }
}

/// A framed chunk of 10 rows in blocks of 4, and its decoded index.
fn small_chunk() -> (Vec<i64>, Vec<u8>, TimeIndex) {
    let times: Vec<i64> = vec![10, 10, 11, 12, 12, 12, 13, 20, 20, 21];
    let (payload, index) = pack_timestamps_at(&times, 1, 4).unwrap();
    let index: TimeIndex = crate::reader::unpack(&index.unwrap()).unwrap();
    (times, payload, index)
}

/// `TimeColumn::framed` over `payload` with `index` packed.
fn open(payload: &[u8], index: &TimeIndex, count: u32) -> Result<TimeColumn, Error> {
    TimeColumn::framed(payload, &crate::writer::pack(index, 1).unwrap(), count)
}

#[test]
fn a_damaged_index_or_block_is_refused() {
    let (times, payload, index) = small_chunk();
    assert_eq!(index.first_times, vec![10, 12, 20]);
    assert_same_answers(&open(&payload, &index, 10).unwrap(), &times, "intact");

    // Index damage is refused at open.
    let mut cases: Vec<(&str, TimeIndex, u32)> = Vec::new();
    cases.push(("another record count", index.clone(), 11));
    let mut i = index.clone();
    i.block_rows = 0;
    cases.push(("no rows per block", i, 10));
    let mut i = index.clone();
    i.block_rows = 5;
    cases.push(("a block count that disagrees", i, 10));
    let mut i = index.clone();
    i.byte_starts.pop();
    cases.push(("byte starts too short", i, 10));
    let mut i = index.clone();
    i.byte_starts.swap(1, 2);
    cases.push(("byte starts not increasing", i, 10));
    let mut i = index.clone();
    i.frames[0] = 0;
    cases.push(("an empty prefix frame", i, 10));
    let mut i = index.clone();
    *i.frames.last_mut().unwrap() += 1;
    cases.push(("frames past the payload", i, 10));
    let mut i = index.clone();
    i.first_times[1] = 9;
    cases.push(("blocks out of time order", i, 10));
    for (what, index, count) in cases {
        let got = open(&payload, &index, count);
        assert!(
            matches!(got, Err(Error::CorruptIndex(_))),
            "{what}: {:?}",
            got.err()
        );
    }
    assert!(TimeColumn::framed(&payload, b"not an index", 10).is_err());

    // Block damage fails the lookups that need the block, not the open.
    let mut damaged = payload.clone();
    let middle = (index.frames[2] + index.frames[3]) as usize / 2;
    damaged[middle] ^= 0x40;
    let column = open(&damaged, &index, 10).unwrap();
    assert_eq!(column.at(0).unwrap(), Some(10));
    assert!(matches!(column.at(9), Err(Error::CorruptIndex(_))));
    assert!(matches!(column.to_vec(), Err(Error::CorruptIndex(_))));

    // A first time that is not the block's own.
    let mut i = index.clone();
    i.first_times[1] = 11;
    let column = open(&payload, &i, 10).unwrap();
    assert!(matches!(column.at(4), Err(Error::CorruptIndex(_))));
    // A block whose times pass the next block's first.
    let mut i = index.clone();
    i.first_times[2] = 12;
    i.first_times[1] = 12;
    let column = open(&payload, &i, 10).unwrap();
    assert!(matches!(column.at(4), Err(Error::CorruptIndex(_))));
    // Unordered times inside a block.
    let unordered: Vec<i64> = vec![1, 2, 3, 4, 6, 5, 7, 8, 9];
    let (payload, packed) = pack_timestamps_at(&unordered, 1, 4).unwrap();
    let column = TimeColumn::framed(&payload, &packed.unwrap(), 9).unwrap();
    assert!(matches!(column.at(5), Err(Error::CorruptIndex(_))));
}

#[test]
fn files_written_with_framed_timestamps_read_as_before() {
    let mut g = Gen(0x7173_0003);
    for (case, len) in [0usize, 1, 9, 10, 11, 57, 400].into_iter().enumerate() {
        let times = generated_times(&mut g, len, 1_700_000_000_000_000_000);
        let write = |rows: u32| {
            with_time_block_rows(rows, || {
                let arena = bumpalo::Bump::new();
                let mut index = crate::RowIndex::new(&arena, 4);
                for (i, &t) in times.iter().enumerate() {
                    let slot = index.intern(None, &format!("k={}", i % 3));
                    index.row(t, &[slot]);
                }
                let (buf, _, _) = crate::IndexWriter::write_into(
                    &index,
                    std::io::Cursor::new(Vec::new()),
                    Vec::new(),
                )
                .unwrap();
                buf.into_inner()
            })
        };
        let framed = write(10);
        let whole = write(TIME_BLOCK_ROWS);
        let framed_reader = crate::IndexReader::open(&framed).unwrap();
        let whole_reader = crate::IndexReader::open(&whole).unwrap();
        let what = format!("case {case}, {len} rows");
        let framed_chunks = crate::reader::ChunkReader::open(&framed).unwrap();
        let whole_chunks = crate::reader::ChunkReader::open(&whole).unwrap();
        assert_eq!(framed_chunks.has_time_index(), len > 10, "{what}");
        assert!(!whole_chunks.has_time_index(), "{what}");

        // The whole payload, as the code before the index reads it.
        let old: Vec<i64> = crate::reader::unpack(framed_chunks.timestamps_raw().unwrap()).unwrap();
        assert_eq!(old, times, "{what}: the old path");
        assert_eq!(
            framed_reader.load_timestamps().unwrap().as_slice(),
            &times[..],
            "{what}: whole"
        );
        assert_same_answers(&framed_reader.time_column().unwrap(), &times, &what);
        assert_same_answers(&whole_reader.time_column().unwrap(), &times, &what);

        // Time edges inside seconds resolve through the blocks as through
        // the whole column.
        let edges = probes(&times);
        assert_eq!(
            framed_reader.positions_before(&edges).unwrap(),
            whole_reader.positions_before(&edges).unwrap(),
            "{what}: edges"
        );
    }
}

/// A reader reserves no more than the index's sizes that the bytes present
/// and the format allow: a block's bytes are between one and nine per
/// timestamp, and no zstd frame decodes to more than its blocks can hold.
/// A crafted index that claims more is refused before anything of its
/// claimed size is reserved.
#[test]
fn a_crafted_index_does_not_size_allocations() {
    let (_, payload, index) = small_chunk();
    const LARGE: usize = 256 << 20;

    // Refused at open: block bytes the rows cannot fill or cannot fit.
    let mut cases: Vec<(&str, TimeIndex)> = Vec::new();
    let mut i = index.clone();
    i.byte_starts[1] = 3;
    cases.push(("fewer bytes than rows", i));
    let mut i = index.clone();
    i.byte_starts[1] = 37;
    cases.push(("more than nine bytes a row", i));
    for (what, index) in cases {
        let got = open(&payload, &index, 10);
        assert!(matches!(got, Err(Error::CorruptIndex(_))), "{what}");
    }

    // One block of half a billion rows in a frame of a few bytes: the open
    // passes (the counts agree), reading the block or the column is refused
    // without reserving what the index claims.
    let rows: u32 = 500_000_000;
    let size = 4 * u64::from(rows);
    let frame_end = index.frames[1];
    let crafted = TimeIndex {
        count: rows,
        block_rows: rows,
        first_times: vec![10],
        byte_starts: vec![0, size],
        frames: vec![index.frames[0], frame_end],
    };
    let column = open(&payload[..frame_end as usize], &crafted, rows).unwrap();
    type Read = Box<dyn Fn(&TimeColumn) -> Result<(), Error>>;
    let reads: [(&str, Read); 3] = [
        ("one position", Box::new(|c| c.at(7).map(|_| ()))),
        ("every timestamp", Box::new(|c| c.to_vec().map(|_| ()))),
        ("a bound", Box::new(|c| c.lower_bound(11).map(|_| ()))),
    ];
    for (what, read) in reads {
        let (got, largest) = crate::tests::alloc_probe::largest_during(|| read(&column));
        assert!(
            matches!(got, Err(Error::CorruptIndex(_))),
            "{what}: {got:?}"
        );
        assert!(largest < LARGE, "{what}: {largest} bytes reserved");
    }
}
