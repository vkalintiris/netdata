//! - A [`FileQuery`] over one [`DecodedChunks`] answers every question as
//!   the reader's own methods do, when the questions share chunks: a filter
//!   on a low, a mid and a high-card field plus a full-text query, then the
//!   statistics and the page work over it.
//! - Position ranges from the per-second count table equal the ones from
//!   `TIMS` for whole-second edges; other edges, and tables that fail a
//!   validity check, take `TIMS`.

use bumpalo::Bump;

use super::{DecodedChunks, table_lower_bounds};
use crate::{Filter, Grid, Histogram, IndexReader, IndexWriter, RowIndex};

const NS_PER_S: i64 = 1_000_000_000;
const BASE_S: i64 = 1_700_000_000;

/// One row per timestamp; with `fields`, row `i` carries `level` (3
/// values, low tier), `host` (20 values, mid) and `id` (one per row, high
/// once there are 100 rows) at a cardinality threshold of 10.
fn file(timestamps: &[i64], fields: bool) -> Vec<u8> {
    let arena = Bump::new();
    let mut rows = RowIndex::new(&arena, 10);
    for (i, &ts) in timestamps.iter().enumerate() {
        let tokens = if fields {
            vec![
                rows.intern(None, &format!("level=l{}", i % 3)),
                rows.intern(None, &format!("host=h{:02}", i % 20)),
                rows.intern(None, &format!("id=r{i:04}")),
            ]
        } else {
            vec![rows.intern(None, "level=info")]
        };
        rows.row(ts, &tokens);
    }
    let (buf, _summary, _metadata) =
        IndexWriter::write_into(&rows, std::io::Cursor::new(Vec::new()), Vec::new()).unwrap();
    buf.into_inner()
}

#[test]
fn shared_chunks_answer_as_the_reader_does() {
    // 300 rows over 150 seconds, two per second.
    let timestamps: Vec<i64> = (0..300)
        .map(|i| BASE_S * NS_PER_S + i * NS_PER_S / 2)
        .collect();
    let bytes = file(&timestamps, true);
    let reader = IndexReader::open(&bytes).unwrap();

    let filter = Filter::new()
        .select("level", "l1")
        .select("host", "h04")
        .select("host", "h07")
        .select_pattern("id", "r0.*");
    let query = Some("h0");
    let facet_fields = ["level", "host"];
    let grids = [
        Grid::new((BASE_S + 10) * NS_PER_S, 10 * NS_PER_S, 12),
        Grid::new((BASE_S + 10) * NS_PER_S + 1, NS_PER_S * 3 / 2, 40),
    ];

    for grid in grids {
        let window = grid.range_ns();

        let expected_filter = reader.compile_filter(&filter, query).unwrap();
        let matched = reader
            .matched_count(&expected_filter, window.clone())
            .unwrap();
        let facets = reader
            .facets(&facet_fields, &expected_filter, window.clone())
            .unwrap();
        let timeline = reader.timeline("host", &expected_filter, grid).unwrap();
        let positions = reader
            .matched_positions(&expected_filter, window.clone())
            .unwrap();
        let rows = reader.materialize_rows(&positions).unwrap();
        assert!(matched > 0, "the fixture must match some rows");

        let stats_chunks = DecodedChunks::new();
        let stats = reader.with_chunks(&stats_chunks);
        let stats_filter = stats.compile_filter(&filter, query).unwrap();
        assert_eq!(
            stats.matched_count(&stats_filter, window.clone()).unwrap(),
            matched
        );
        assert_eq!(
            stats
                .facets(&facet_fields, &stats_filter, window.clone())
                .unwrap(),
            facets
        );
        assert_eq!(
            stats.timeline("host", &stats_filter, grid).unwrap(),
            timeline
        );

        let page_chunks = DecodedChunks::new();
        let page = reader.with_chunks(&page_chunks);
        let page_filter = page.compile_filter(&filter, query).unwrap();
        let page_positions = page
            .matched_positions(&page_filter, window.clone())
            .unwrap();
        assert_eq!(page_positions, positions);
        let page_timestamps = page.timestamps().unwrap();
        for &position in &positions {
            assert_eq!(
                page_timestamps.at(position),
                Some(timestamps[position as usize])
            );
        }
        assert_eq!(page.materialize_rows(&positions).unwrap(), rows);

        // The same rows from the timestamps the page read.
        let mut timed = Vec::new();
        for &position in &positions {
            timed.push((position, page_timestamps.at(position).unwrap()));
        }
        assert_eq!(reader.materialize_rows_at(&timed).unwrap(), rows);
    }
}

/// Files with adversarial timestamps (given in any order; the writer
/// sorts them).
fn adversarial_files() -> Vec<(&'static str, Vec<i64>)> {
    let second = |s: i64| (BASE_S + s) * NS_PER_S;
    let mut burst: Vec<i64> = (0..500).map(|i| second(10) + i * 1_000).collect();
    burst.extend([second(9), second(11) + 5, second(40)]);
    let hours = vec![
        second(0),
        second(0) + 1,
        second(3 * 3600) + 999_999_999,
        second(5 * 3600),
        second(5 * 3600),
        second(9 * 3600) + 7,
    ];
    let boundary = vec![
        second(20) - 1,
        second(20),
        second(20) + 1,
        second(21) - 1,
        second(21),
        second(22) + 1,
    ];
    vec![
        ("burst", burst),
        ("hours", hours),
        ("boundary", boundary),
        ("single", vec![second(30) + 123]),
    ]
}

/// Whole-second grids around the files' span: 1 s to 1 h buckets from 3 h
/// before to 10 h after the base, plus empty ones.
fn whole_second_grids() -> Vec<Grid> {
    let mut grids = Vec::new();
    for start_s in (-3 * 3600..10 * 3600).step_by(1789) {
        for (width_s, buckets) in [(1, 50), (7, 20), (60, 30), (3600, 4)] {
            grids.push(Grid::new(
                (BASE_S + start_s) * NS_PER_S,
                width_s * NS_PER_S,
                buckets,
            ));
        }
    }
    for start_s in [8, 9, 10, 11, 19, 20, 21, 22, 29, 30, 31] {
        for width_s in [1, 2] {
            grids.push(Grid::new(
                (BASE_S + start_s) * NS_PER_S,
                width_s * NS_PER_S,
                3,
            ));
        }
    }
    // An empty window, before, inside and after the records.
    for start_s in [-100, 10, 20, 100_000] {
        grids.push(Grid::new((BASE_S + start_s) * NS_PER_S, NS_PER_S, 0));
    }
    grids
}

#[test]
fn count_table_ranges_equal_timestamp_ranges() {
    for (name, timestamps) in adversarial_files() {
        let bytes = file(&timestamps, false);
        let reader = IndexReader::open(&bytes).unwrap();
        let expected = reader.load_timestamps().unwrap();
        for grid in whole_second_grids() {
            let chunks = DecodedChunks::new();
            assert_eq!(
                reader.bucket_positions(Some(&chunks), grid).unwrap(),
                expected.bucket_ranges(grid),
                "{name}: buckets of {grid:?}"
            );
            assert_eq!(
                reader
                    .window_positions(Some(&chunks), grid.range_ns())
                    .unwrap(),
                expected.window(grid.range_ns()),
                "{name}: window of {grid:?}"
            );
            assert!(!chunks.has_timestamps(), "{name}: {grid:?} decoded TIMS");
        }
    }
}

#[test]
fn edges_off_whole_seconds_take_the_timestamps() {
    let start = (BASE_S + 9) * NS_PER_S;
    let grids = [
        Grid::new(start + 1, NS_PER_S, 5),
        Grid::new(start - 1, NS_PER_S, 5),
        Grid::new(start, NS_PER_S / 2, 5),
        Grid::new(start, NS_PER_S * 3 / 2, 1),
    ];
    for (name, timestamps) in adversarial_files() {
        let bytes = file(&timestamps, false);
        let reader = IndexReader::open(&bytes).unwrap();
        let expected = reader.load_timestamps().unwrap();
        for grid in grids {
            let chunks = DecodedChunks::new();
            assert_eq!(
                reader.bucket_positions(Some(&chunks), grid).unwrap(),
                expected.bucket_ranges(grid),
                "{name}: buckets of {grid:?}"
            );
            assert!(chunks.has_timestamps(), "{name}: {grid:?} skipped TIMS");
        }
    }
}

#[test]
fn a_wrapped_second_takes_the_timestamps() {
    // A negative timestamp wraps in the writer's `as u32` and lands last
    // in the table, after the larger real seconds.
    let timestamps = [-5 * NS_PER_S, BASE_S * NS_PER_S, (BASE_S + 1) * NS_PER_S];
    let bytes = file(&timestamps, false);
    let reader = IndexReader::open(&bytes).unwrap();
    let expected = reader.load_timestamps().unwrap();
    let grid = Grid::new(0, NS_PER_S, 3);
    let chunks = DecodedChunks::new();
    assert_eq!(
        reader.bucket_positions(Some(&chunks), grid).unwrap(),
        expected.bucket_ranges(grid)
    );
    assert!(chunks.has_timestamps());
}

#[test]
fn an_unsound_count_table_is_not_used() {
    let edges = [10 * NS_PER_S, 20 * NS_PER_S, 30 * NS_PER_S];
    let table = |timestamps: Vec<u32>, counts: Vec<u32>| Histogram { timestamps, counts };
    assert_eq!(
        table_lower_bounds(&table(vec![10, 20, 25], vec![2, 5, 9]), 9, &edges),
        Some(vec![0, 2, 9])
    );

    let unsound = [
        ("no seconds", table(vec![], vec![]), 0),
        ("lengths differ", table(vec![10, 20], vec![2, 5, 9]), 9),
        (
            "first second zero",
            table(vec![0, 20, 25], vec![2, 5, 9]),
            9,
        ),
        ("seconds repeat", table(vec![10, 20, 20], vec![2, 5, 9]), 9),
        ("seconds fall", table(vec![10, 25, 20], vec![2, 5, 9]), 9),
        (
            "first count zero",
            table(vec![10, 20, 25], vec![0, 5, 9]),
            9,
        ),
        ("counts repeat", table(vec![10, 20, 25], vec![2, 5, 5]), 5),
        ("counts fall", table(vec![10, 20, 25], vec![2, 7, 5]), 5),
        (
            "last count short",
            table(vec![10, 20, 25], vec![2, 5, 9]),
            10,
        ),
        ("last count long", table(vec![10, 20, 25], vec![2, 5, 9]), 8),
    ];
    for (name, unsound, record_count) in unsound {
        assert_eq!(
            table_lower_bounds(&unsound, record_count, &edges),
            None,
            "{name}"
        );
    }
}
